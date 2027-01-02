//! One page fetch at a time per HTTPS host, shared by this gateway's runs.
//! Never queue a burst or keep a lock across DNS, network I/O or a timer.
use super::{Failure, Url, digest, header};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::time::Instant;

const GAP: Duration = Duration::from_secs(1);
const DEFAULT_BACKOFF: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_SLOTS: usize = 1024;

enum Slot {
    Active,
    Gap(Instant),
    Backoff(Instant),
}

#[derive(Clone, Default)]
pub(super) struct Pages(Arc<Mutex<HashMap<String, Slot>>>);

pub(super) struct Permit<'a> {
    pages: &'a Pages,
    host: String,
    page: String,
    backoff: Option<Duration>,
}

impl Pages {
    pub(super) async fn acquire(&self, url: &Url) -> Result<Permit<'_>, Failure> {
        // Keep only digests. A DNS name and an absolute HTTPS URL have disjoint forms.
        let host = digest(url.domain().ok_or(Failure::Destination)?);
        let page = digest(url.as_str());
        loop {
            let until = {
                let mut slots = self.0.lock().unwrap();
                let now = Instant::now();
                slots.retain(|_, slot| match slot {
                    Slot::Active => true,
                    Slot::Gap(end) | Slot::Backoff(end) => *end > now,
                });
                if slots.contains_key(&page) {
                    return Err(Failure::PageCooldown);
                }
                match slots.get(&host) {
                    Some(Slot::Active) => return Err(Failure::PageBusy),
                    Some(Slot::Backoff(_)) => return Err(Failure::PageCooldown),
                    Some(Slot::Gap(end)) => *end,
                    None if slots.len() >= MAX_SLOTS => return Err(Failure::PageBusy),
                    None => {
                        slots.insert(host.clone(), Slot::Active);
                        return Ok(Permit {
                            pages: self,
                            host,
                            page,
                            backoff: None,
                        });
                    }
                }
            };
            tokio::time::sleep_until(until).await;
        }
    }
}

fn retry_after(headers: &header::HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    let delay = if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        Duration::from_secs(value.parse().unwrap_or(u64::MAX))
    } else {
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .ok()?
    };
    Some(delay.clamp(GAP, MAX_BACKOFF))
}

impl Permit<'_> {
    pub(super) fn observe(
        &mut self,
        status: u16,
        headers: &header::HeaderMap,
    ) -> Result<(), Failure> {
        // An explicit challenge is never article text, even with a 200 status.
        // A plain 403 gives no evidence of the reason for refusal.
        let challenge = headers
            .get("cf-mitigated")
            .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"challenge"));
        if challenge || matches!(status, 401 | 403 | 429 | 503) {
            self.backoff = retry_after(headers, SystemTime::now())
                .or_else(|| (challenge || status == 429).then_some(DEFAULT_BACKOFF));
        }
        if matches!(status, 401 | 403) && self.backoff.is_none() {
            // A refusal can be path-specific. Leave other pages on this host available.
            let mut slots = self.pages.0.lock().unwrap();
            if slots.len() < MAX_SLOTS {
                slots.insert(
                    self.page.clone(),
                    Slot::Backoff(Instant::now() + DEFAULT_BACKOFF),
                );
            }
        }
        if challenge {
            return Err(Failure::Challenge(status));
        }
        Ok(())
    }
}

// Also release on cancellation, timeouts, redirects and dropped futures.
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let now = Instant::now();
        let next = match self.backoff {
            Some(delay) => Slot::Backoff(now + delay),
            None => Slot::Gap(now + GAP),
        };
        self.pages
            .0
            .lock()
            .unwrap()
            .insert(std::mem::take(&mut self.host), next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn runs_share_host_slots_and_release_on_drop() {
        let pages = Pages::default();
        let sibling = pages.clone();
        let one = Url::parse("https://one.example/").unwrap();
        let two = Url::parse("https://two.example/").unwrap();
        let permit = pages.acquire(&one).await.unwrap();
        assert!(matches!(
            sibling.acquire(&one).await,
            Err(Failure::PageBusy)
        ));
        let start = Instant::now();
        drop(sibling.acquire(&two).await.unwrap());
        assert_eq!(Instant::now(), start);
        drop(permit);
        drop(sibling.acquire(&one).await.unwrap());
        assert_eq!(start.elapsed(), GAP);
    }

    #[test]
    fn retry_delays_accept_dates_and_seconds_but_are_bounded() {
        let mut headers = header::HeaderMap::new();
        let now = SystemTime::UNIX_EPOCH;
        for (raw, expected) in [
            ("12", Some(Duration::from_secs(12))),
            (
                "Thu, 01 Jan 1970 00:01:00 GMT",
                Some(Duration::from_secs(60)),
            ),
            ("0", Some(GAP)),
            ("99999999999999999999999999", Some(MAX_BACKOFF)),
            ("private detail", None),
        ] {
            headers.insert(header::RETRY_AFTER, raw.parse().unwrap());
            assert_eq!(retry_after(&headers, now), expected);
        }
    }
}
