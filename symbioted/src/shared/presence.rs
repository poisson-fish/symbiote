//! In-memory liveness of an authenticated connection. This clock has no
//! authority over a worker lease, provider deadline or local policy check.
use super::*;
use tokio::time::Instant;

pub(super) const GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Serialize, serde::Deserialize)]
#[serde(try_from = "u8")]
pub(super) struct Cadence(u8);

// Direct connections retain their original timer. Relayed roles send the
// configured interval in their authenticated hello, even at the default.
const MAX_SECONDS: u8 = 240;

impl Default for Cadence {
    fn default() -> Self {
        Self(60)
    }
}

impl TryFrom<u8> for Cadence {
    type Error = anyhow::Error;

    fn try_from(seconds: u8) -> Result<Self> {
        ensure!(
            (5..=MAX_SECONDS).contains(&seconds),
            "invalid presence interval"
        );
        Ok(Self(seconds))
    }
}

impl Cadence {
    pub fn relay_default() -> Self {
        Self(MAX_SECONDS)
    }

    // The coordinator cannot read the encrypted role hello. Allow the
    // longest supported interval plus grace and forwarding headroom.
    #[cfg(feature = "gateway")]
    pub fn stream_timeout() -> Duration {
        Duration::from_secs(u64::from(MAX_SECONDS) + 20)
    }

    pub fn interval(self) -> Duration {
        Duration::from_secs(self.0.into())
    }
}

pub(super) struct Presence {
    cadence: Cadence,
    last: Instant,
    #[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
    probing: bool,
}

impl Presence {
    pub fn new(cadence: Cadence) -> Self {
        Self {
            cadence,
            last: Instant::now(),
            #[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
            probing: false,
        }
    }

    pub fn check(&self, active: bool) -> Result<()> {
        let limit = if active {
            LEASE
        } else {
            self.cadence.interval() + GRACE
        };
        ensure!(self.last.elapsed() < limit, "peer unresponsive");
        Ok(())
    }

    // Only incoming authenticated traffic or a change between idle and
    // active starts a fresh window. Late frames cannot revive a stale link.
    pub fn observe(&mut self, was_active: bool) -> Result<()> {
        self.check(was_active)?;
        *self = Self::new(self.cadence);
        Ok(())
    }

    #[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
    pub async fn probe(&mut self) -> Result<()> {
        if self.probing {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep_until(self.last + self.cadence.interval()).await;
        self.check(false)?;
        self.probing = true;
        Ok(())
    }
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
pub(super) struct Backoff(u64);

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
impl Default for Backoff {
    fn default() -> Self {
        Self(1000)
    }
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
impl Backoff {
    pub fn next(&mut self) -> Duration {
        // Independent jitter for each outbound socket, including at the cap.
        let half = self.0 / 2;
        self.0 = (self.0 * 2).min(15_000);
        Duration::from_millis(half + Uuid::new_v4().as_u128() as u64 % (half + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::advance;

    #[test]
    fn cadence_is_bounded_on_disk_and_on_the_wire() {
        assert_eq!(Cadence::default().interval(), Duration::from_secs(60));
        assert_eq!(
            Cadence::relay_default().interval(),
            Duration::from_secs(240)
        );
        for raw in ["0", "4", "241", "255", "256", "-1", "null"] {
            assert!(serde_json::from_str::<Cadence>(raw).is_err());
        }
    }

    #[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
    #[tokio::test(start_paused = true)]
    async fn quiet_interval_restarts_on_traffic_and_unanswered_probes_expire() -> Result<()> {
        for seconds in [5, 60, 90, 240] {
            let cadence = Cadence::try_from(seconds)?;
            let mut link = Presence::new(cadence);
            advance(cadence.interval() - TICK).await;
            link.observe(false)?;
            let start = Instant::now();
            link.probe().await?;
            assert_eq!(start.elapsed(), cadence.interval());
            assert!(tokio::time::timeout(GRACE, link.probe()).await.is_err());
            assert!(link.check(false).is_err());
            assert!(link.observe(false).is_err());
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn dispatch_after_idle_starts_a_short_response_window() -> Result<()> {
        let mut link = Presence::new(Cadence::relay_default());
        advance(Duration::from_secs(239)).await;
        link.observe(false)?;
        advance(LEASE - TICK).await;
        link.check(true)?;
        advance(TICK).await;
        assert!(link.observe(true).is_err());
        Ok(())
    }

    #[cfg(any(feature = "gateway", feature = "remote-worker"))]
    #[test]
    fn reconnects_have_jitter_and_a_hard_cap() {
        let mut delay = Backoff::default();
        for ceiling in [1000, 2000, 4000, 8000, 15000] {
            assert!((ceiling / 2..=ceiling).contains(&delay.next().as_millis()));
        }
        let samples = (0..16).map(|_| delay.next()).collect::<Vec<_>>();
        assert!(
            samples
                .iter()
                .all(|d| (7500..=15000).contains(&d.as_millis()))
        );
        assert!(samples.iter().any(|d| *d != samples[0]));
    }
}
