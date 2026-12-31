//! Provider-local accounting. Each host has its own TLS link and process.
//! The same profile on B has one daily journal and one set of OS-locked slots.
use super::*;
use crate::protocol::Usage;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Quota {
    pub daily_calls: usize,
    pub daily_tokens: u64,
    pub concurrent: u32,
}

impl Default for Quota {
    fn default() -> Self {
        Self {
            daily_calls: 100,
            daily_tokens: 1_000_000,
            concurrent: 1,
        }
    }
}

impl Quota {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.daily_calls <= 10_000 && (1..=32).contains(&self.concurrent),
            "invalid provider quota"
        );
        Ok(())
    }
}

// No prompt, response, account, model path, key or peer-supplied strings.
#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Reserved {
        request: String,
        input: u64,
        reply: u64,
    },
    Settled {
        request: String,
        usage: Usage,
        uncertain: bool,
    },
}

#[cfg(windows)]
fn journal(path: &Path) -> Result<File> {
    let f = symbiote_windows::write_private(path, false)?;
    f.lock()?;
    Ok(f)
}

#[cfg(unix)]
fn journal(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let m = f.metadata()?;
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o077 == 0,
        "unsafe ledger"
    );
    f.lock()?;
    Ok(f)
}

fn append(mut file: &File, item: &Entry) -> Result<()> {
    let mut line = serde_json::to_vec(item)?;
    line.push(b'\n');
    // Win32 private files are opened read/write. The exclusive journal
    // lock covers both the seek and the write, including settlement.
    #[cfg(windows)]
    std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0))?;
    file.write_all(&line)?;
    file.sync_all()?;
    Ok(())
}

fn totals(mut file: &File) -> Result<(usize, u64)> {
    // A torn record blocks admission. Never silently reset today's allowance.
    ensure!(
        file.metadata()?.len() <= 16 * 1024 * 1024,
        "oversize ledger"
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut charges = BTreeMap::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        ensure!(line.last() == Some(&b'\n'), "incomplete ledger");
        match serde_json::from_slice(line)? {
            Entry::Reserved {
                request,
                input,
                reply,
            } => {
                ensure!(
                    charges
                        .insert(request, (input.saturating_add(reply), false))
                        .is_none(),
                    "duplicate reservation"
                );
            }
            Entry::Settled {
                request,
                usage,
                uncertain,
            } => {
                let (charge, settled) = charges.get_mut(&request).context("missing reservation")?;
                ensure!(!*settled, "duplicate settlement");
                *settled = true;
                let cost = usage
                    .estimated_input_tokens
                    .max(usage.reported_input_tokens.unwrap_or(0))
                    .saturating_add(
                        usage
                            .estimated_output_tokens
                            .max(usage.reported_output_tokens.unwrap_or(0)),
                    );
                *charge = if uncertain { cost.max(*charge) } else { cost };
            }
        }
    }
    Ok((
        charges.len(),
        charges
            .values()
            .fold(0_u64, |sum, (n, _)| sum.saturating_add(*n)),
    ))
}

pub(super) struct Reservation {
    pub reply: u64,
    // Held until the HTTP reader actually stops, even on cancellation.
    _slot: File,
    path: PathBuf,
    request: String,
}

impl Quota {
    pub fn reserve(
        self,
        dir: &Path,
        profile: &str,
        issuer: &str,
        id: Uuid,
        input: u64,
        reply: u64,
    ) -> Result<Reservation, ErrorCode> {
        self.admit(dir, profile, issuer, id, input, reply)
            .unwrap_or(Err(ErrorCode::ProfileUnavailable))
    }

    fn admit(
        self,
        dir: &Path,
        profile: &str,
        issuer: &str,
        id: Uuid,
        input: u64,
        reply: u64,
    ) -> Result<Result<Reservation, ErrorCode>> {
        self.validate()?;
        name(profile)?;
        let usage = private_dir(&dir.join("usage"))?;
        let root = private_dir(&usage.join(profile))?;
        let seen = private_dir(&usage.join(".seen"))?;
        let request = digest(serde_json::to_vec(&(issuer, id))?);
        let marker = seen.join(&request);
        let path = root.join(format!("{}.jsonl", now() / 86_400_000));
        let file = journal(&path)?;
        if marker.try_exists()? {
            return Ok(Err(ErrorCode::Duplicate));
        }
        let (calls, spent) = totals(&file)?;
        // The gateway asks for the remaining context. Reserve only what
        // this publisher can still fund, under the same journal lock.
        let reply = reply.min(
            self.daily_tokens
                .saturating_sub(spent)
                .saturating_sub(input),
        );
        if calls >= self.daily_calls || reply == 0 {
            return Ok(Err(ErrorCode::QuotaExhausted));
        }
        for i in 0..self.concurrent {
            let slot = open_lock_file(&root.join(format!("slot-{i}")))?;
            match slot.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(e) => return Err(e.into()),
                Ok(()) => {}
            }
            // The marker survives midnight and profile changes. create_new
            // also arbitrates a duplicate racing on a different profile.
            create(&marker, &[])?;
            append(
                &file,
                &Entry::Reserved {
                    request: request.clone(),
                    input,
                    reply,
                },
            )?;
            #[cfg(unix)]
            {
                File::open(&root)?.sync_all()?;
                File::open(&usage)?.sync_all()?;
                File::open(dir)?.sync_all()?;
            }
            return Ok(Ok(Reservation {
                reply,
                _slot: slot,
                path,
                request,
            }));
        }
        Ok(Err(ErrorCode::Busy))
    }
}

impl Reservation {
    pub fn settle(self, usage: Usage, uncertain: bool) -> Result<()> {
        // A crash or write failure leaves the full reservation charged.
        append(
            &journal(&self.path)?,
            &Entry::Settled {
                request: self.request,
                usage,
                uncertain,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::thread;

    #[test]
    fn last_allowance_is_atomic_across_hosts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let quota = Quota {
            daily_calls: 1,
            concurrent: 2,
            ..Quota::default()
        };
        let barrier = Barrier::new(2);
        let race = |issuer| {
            barrier.wait();
            quota.reserve(dir.path(), "team", issuer, Uuid::new_v4(), 100, 50)
        };
        let results = thread::scope(|scope| {
            let a = scope.spawn(|| race("east"));
            let b = scope.spawn(|| race("west"));
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(Result::err),
            Some(ErrorCode::QuotaExhausted)
        );
        Ok(())
    }

    #[test]
    fn successful_settlement_returns_unused_reply_but_keeps_reported_overage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let quota = Quota {
            daily_tokens: 200,
            ..Quota::default()
        };
        let reserve =
            |issuer, id, input, reply| quota.reserve(dir.path(), "team", issuer, id, input, reply);
        let id = Uuid::new_v4();
        let first = reserve("a", id, 80, 70).unwrap();
        assert_eq!(reserve("b", id, 20, 20).err(), Some(ErrorCode::Busy));
        first.settle(
            Usage {
                estimated_input_tokens: 80,
                estimated_output_tokens: 10,
                reported_input_tokens: Some(110),
                reported_output_tokens: Some(4),
                ..Usage::default()
            },
            false,
        )?;
        assert_eq!(reserve("a", id, 1, 1).err(), Some(ErrorCode::Duplicate));
        assert_eq!(
            reserve("b", id, 80, 1).err(),
            Some(ErrorCode::QuotaExhausted)
        );
        // A different verified issuer has a separate ID namespace.
        let second = reserve("b", id, 40, 4096).unwrap();
        assert_eq!(second.reply, 40);
        second.settle(
            Usage {
                estimated_input_tokens: 40,
                ..Usage::default()
            },
            true,
        )?;
        assert_eq!(
            reserve("a", Uuid::new_v4(), 1, 1).err(),
            Some(ErrorCode::QuotaExhausted)
        );
        Ok(())
    }

    #[test]
    fn dropped_reservations_stay_charged_and_corrupt_journals_fail_closed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let quota = Quota {
            daily_tokens: 100,
            ..Quota::default()
        };
        let reserve = |id| quota.reserve(dir.path(), "p", "host", id, 30, 40);
        let id = Uuid::new_v4();
        let path = reserve(id).unwrap().path;
        assert_eq!(reserve(id).err(), Some(ErrorCode::Duplicate));
        assert_eq!(
            reserve(Uuid::new_v4()).err(),
            Some(ErrorCode::QuotaExhausted)
        );
        {
            use std::io::{Seek, SeekFrom};
            let mut torn = journal(&path)?;
            torn.seek(SeekFrom::End(0))?;
            torn.write_all(b"{")?;
        }
        assert_eq!(
            reserve(Uuid::new_v4()).err(),
            Some(ErrorCode::ProfileUnavailable)
        );
        Ok(())
    }
}
