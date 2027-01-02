//! Per-profile FIFO on the publishing machine. A profile file can be used by
//! multiple CLI processes and by independent enrolled links. The same queue
//! must work across those processes as well as between local and fleet calls.
//! Tickets contain no request data. An OS lock is their entire lifetime, so
//! crashes release both queued and running requests without a lease timeout.
use super::Control;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, TryLockError},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(crate) struct Queue {
    path: PathBuf,
    limit: Arc<dyn Fn() -> Result<u8> + Send + Sync>,
}

pub struct Permit {
    _ticket: File,
}

#[cfg(unix)]
fn ticket(path: &Path) -> Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.mode() & 0o077 == 0
            && m.uid() == rustix::process::geteuid().as_raw(),
        "unsafe scheduler file"
    );
    Ok(file)
}

#[cfg(windows)]
fn ticket(path: &Path) -> Result<File> {
    symbiote_windows::write_private(path, false)
}

fn try_lock(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl Queue {
    pub fn new(
        source: &Path,
        name: &str,
        limit: impl Fn() -> Result<u8> + Send + Sync + 'static,
    ) -> Self {
        let key = Sha256::digest(
            [
                source.as_os_str().as_encoded_bytes(),
                b"\0",
                name.as_bytes(),
            ]
            .concat(),
        );
        // Keep read-only profile locations usable, including the standalone CLI.
        #[cfg(unix)]
        let user = rustix::process::geteuid().as_raw();
        #[cfg(windows)]
        let user = "user";
        let path = std::env::temp_dir().join(format!("symbiote-inference-{user}-{key:x}"));
        Self {
            path,
            limit: Arc::new(limit),
        }
    }

    pub fn setting(&self) -> Result<u8> {
        let n = (self.limit)()?;
        ensure!(n <= 32, "maximum concurrent requests must be 0–32");
        Ok(n)
    }

    pub fn acquire(
        &self,
        control: Control<'_>,
        queued: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Permit> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, MetadataExt};
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.path)?;
            let m = fs::symlink_metadata(&self.path)?;
            ensure!(
                m.is_dir()
                    && m.mode() & 0o077 == 0
                    && m.uid() == rustix::process::geteuid().as_raw(),
                "unsafe scheduler directory"
            );
        }
        #[cfg(windows)]
        symbiote_windows::private_dir(&self.path)?;
        let gate = ticket(&self.path.join("gate"))?;
        let mut waiting = None;
        let mut announced = false;
        loop {
            ensure!(!control.stopped(), "inference queue stopped");
            if try_lock(&gate)? {
                let mut active = 0usize;
                let mut first = u64::MAX;
                let mut last = 0;
                for entry in fs::read_dir(&self.path)? {
                    let entry = entry?;
                    if entry.file_name() == "gate" {
                        continue;
                    }
                    let n = entry
                        .file_name()
                        .to_str()
                        .context("invalid ticket")?
                        .parse::<u64>()?;
                    let lock = ticket(&entry.path())?;
                    if try_lock(&lock)? {
                        // Abandoned, cancelled or completed. All creators hold
                        // the gate, so nobody can race this removal.
                        drop(lock);
                        fs::remove_file(entry.path())?;
                        continue;
                    }
                    last = last.max(n);
                    if lock.metadata()?.len() == 0 {
                        first = first.min(n);
                    } else {
                        active += 1;
                    }
                }
                if waiting.is_none() {
                    let n = last.checked_add(1).context("ticket overflow")?;
                    let file = ticket(&self.path.join(n.to_string()))?;
                    ensure!(try_lock(&file)?, "ticket already assigned");
                    waiting = Some((n, file));
                }
                let (n, file) = waiting.as_ref().unwrap();
                // Re-read only for the oldest waiter. Shrinking below the
                // live count drains all the excess before admitting anyone.
                if *n <= first && active < usize::from(self.setting()?.max(1)) {
                    ensure!(!control.stopped(), "inference queue stopped");
                    file.set_len(1)?;
                    return Ok(Permit {
                        _ticket: waiting.unwrap().1,
                    });
                }
                gate.unlock()?;
                if !announced {
                    queued()?;
                    announced = true;
                }
            }
            std::thread::sleep(
                Duration::from_millis(25)
                    .min(control.deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    };

    #[test]
    fn independent_handles_queue_in_order_and_recover_after_cancellation() -> Result<()> {
        let source = tempfile::tempdir()?;
        let queue = || Queue::new(source.path(), "chat", || Ok(0));
        let running = AtomicBool::new(false);
        let control = Control {
            cancel: &running,
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let first = queue().acquire(control, &mut || panic!("unexpected queue"))?;
        let (send, recv) = mpsc::channel();
        let cancelled = &AtomicBool::new(false);
        std::thread::scope(|scope| -> Result<()> {
            let mut waiting = vec![];
            for n in 0..3 {
                let q = queue();
                let send = send.clone();
                let control = Control {
                    cancel: if n == 1 { cancelled } else { &running },
                    ..control
                };
                waiting.push(scope.spawn(move || -> Result<()> {
                    let permit = q.acquire(control, &mut || {
                        send.send((n, "queued"))?;
                        Ok(())
                    });
                    if n == 1 {
                        assert!(permit.is_err());
                    } else {
                        let _permit = permit?;
                        send.send((n, "admitted"))?;
                    }
                    Ok(())
                }));
                assert_eq!(recv.recv_timeout(Duration::from_secs(1))?, (n, "queued"));
            }
            cancelled.store(true, Ordering::Release);
            drop(first);
            for n in [0, 2] {
                assert_eq!(recv.recv_timeout(Duration::from_secs(1))?, (n, "admitted"));
            }
            for task in waiting {
                task.join().unwrap()?;
            }
            Ok(())
        })?;
        fs::remove_dir_all(queue().path)?;
        Ok(())
    }

    #[test]
    fn expired_waiters_never_reserve_and_shrink_drains_higher_slots() -> Result<()> {
        let source = tempfile::tempdir()?;
        let n = Arc::new(AtomicU8::new(2));
        let change = n.clone();
        let queue = Queue::new(source.path(), "chat", move || Ok(n.load(Ordering::Acquire)));
        let control = Control {
            cancel: &AtomicBool::new(false),
            deadline: Instant::now() + Duration::from_secs(5),
        };
        let first = queue.acquire(control, &mut || unreachable!())?;
        let second = queue.acquire(control, &mut || unreachable!())?;
        change.store(1, Ordering::Release);
        drop(first);
        let mut queued = 0;
        assert!(
            queue
                .acquire(
                    Control {
                        deadline: Instant::now() + Duration::from_millis(50),
                        ..control
                    },
                    &mut || {
                        queued += 1;
                        Ok(())
                    }
                )
                .is_err()
        );
        assert_eq!(queued, 1);
        drop(second);
        drop(queue.acquire(control, &mut || unreachable!())?);
        change.store(33, Ordering::Release);
        assert!(queue.acquire(control, &mut || unreachable!()).is_err());
        fs::remove_dir_all(queue.path)?;
        Ok(())
    }
}
