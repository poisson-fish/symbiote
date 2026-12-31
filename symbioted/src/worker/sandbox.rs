//! A deliberately small runner for Debian-layout Linux hosts. Probe the
//! actual namespace setup. Never fall back to executing in the workspace.
use super::*;
use crate::protocol::Review;
use anyhow::Context;
use rustix::process::{Pid, Signal, kill_process_group};
use sha2::{Digest, Sha256};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{fs, thread};
use tempfile::TempDir;

const PYTHON: &str = "/usr/bin/python3";
const OUTPUT: u64 = 64 * 1024;

// A WSL workspace must live on the distro filesystem. A clean PATH and
// mount namespace alone cannot disable a kernel-registered PE interpreter.
pub(super) fn check_filesystem(root: &File) -> Result<bool> {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?.to_ascii_lowercase();
    if kernel.contains("microsoft")
        || kernel.contains("wsl")
        || std::env::var_os("WSL_INTEROP").is_some()
    {
        ensure!(kernel.contains("wsl2"), "WSL 2 required");
        ensure!(
            rustix::fs::fstatfs(root)?.f_type == 0xef53,
            "WSL worker state and workspace must be on ext4"
        );
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn check_host(root: &File) -> Result<()> {
    if check_filesystem(root)? {
        check_handlers(Path::new("/proc/sys/fs/binfmt_misc"))?;
    }
    Ok(())
}

fn check_handlers(dir: &Path) -> Result<()> {
    match fs::read_to_string(dir.join("status"))?.trim() {
        "disabled" => return Ok(()),
        "enabled" => (),
        _ => anyhow::bail!("cannot verify binfmt status"),
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() != "register" && entry.file_name() != "status" {
            ensure!(
                fs::read_to_string(entry.path())?.lines().next() == Some("disabled"),
                "disable executable interop before running tests"
            );
        }
    }
    Ok(())
}

fn command(src: &Path) -> Result<Command> {
    isolated(src, false)
}

fn isolated(src: &Path, terminal: bool) -> Result<Command> {
    let (libs, loader) = match std::env::consts::ARCH {
        "aarch64" => ("/lib/aarch64-linux-gnu", "/lib/ld-linux-aarch64.so.1"),
        "x86_64" => ("/lib/x86_64-linux-gnu", "/lib64/ld-linux-x86-64.so.2"),
        _ => anyhow::bail!("unsupported runtime"),
    };
    let python = fs::canonicalize(PYTHON)?;
    let version = python
        .file_name()
        .and_then(|v| v.to_str())
        .context("missing Python")?;
    ensure!(version.starts_with("python3."), "unknown Python runtime");
    let stdlib = format!("/usr/lib/{version}");
    let mut cmd = Command::new("/usr/bin/prlimit");
    cmd.env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .process_group(0)
        .args([
            "--as=536870912",
            "--cpu=15",
            "--fsize=16777216",
            "--nproc=128",
            "--nofile=128",
            "--core=0",
            "--",
            "/usr/bin/bwrap",
            "--unshare-user",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-ipc",
            "--unshare-uts",
            "--new-session",
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--hostname",
            "test",
            "--clearenv",
            "--setenv",
            "HOME",
            "/build",
            "--setenv",
            "TMPDIR",
            "/build",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--ro-bind",
            PYTHON,
            PYTHON,
            "--ro-bind",
            &stdlib,
            &stdlib,
            "--ro-bind",
            libs,
            libs,
            "--ro-bind",
            loader,
            loader,
            "--dev",
            "/dev",
            "--size",
            "67108864",
            "--tmpfs",
            "/build",
        ]);
    if terminal {
        for name in ["dash", "ls", "cat", "head", "wc", "grep", "sleep"] {
            let tool = format!("/usr/bin/{name}");
            cmd.args(["--ro-bind", &tool, &tool]);
        }
        cmd.args(["--setenv", "PS1", "sym$ "]);
    }
    cmd.arg("--ro-bind")
        .arg(src)
        .args(["/src", "--chdir", "/src", "--remount-ro", "/", "--"]);
    Ok(cmd)
}

fn bounded(
    mut command: Command,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(String, String)> {
    let (reader, writer) = std::io::pipe()?;
    command.stdout(writer.try_clone()?).stderr(writer);
    let mut child = command.spawn()?;
    drop(command);
    let overflow = std::sync::Arc::new(AtomicBool::new(false));
    let mark = overflow.clone();
    let drain = thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.take(OUTPUT + 1).read_to_end(&mut bytes)?;
        mark.store(bytes.len() > OUTPUT as usize, Ordering::Release);
        bytes.truncate(OUTPUT as usize);
        std::io::Result::Ok(bytes)
    });
    let mut status = loop {
        let stop = if cancel.load(Ordering::Acquire) {
            Some("cancelled")
        } else if Instant::now() >= deadline {
            Some("timeout")
        } else if overflow.load(Ordering::Acquire) {
            Some("output limit")
        } else {
            None
        };
        if let Some(reason) = stop {
            // Kill the namespace supervisor as well as its parent. The kernel
            // tears down every process in the PID namespace on init exit.
            if let Some(pid) = Pid::from_raw(child.id() as i32) {
                let _ = kill_process_group(pid, Signal::KILL);
            }
            let _ = child.kill();
            child.wait()?;
            break reason.to_owned();
        }
        if let Some(exit) = child.try_wait()? {
            break exit.to_string();
        }
        thread::sleep(Duration::from_millis(10));
    };
    let bytes = drain
        .join()
        .map_err(|_| anyhow::anyhow!("output reader failed"))??;
    if overflow.load(Ordering::Acquire) {
        status = "output limit".into();
    }
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

// This probe runs a fixed command with an empty source directory. Keep
// diagnostics local to the worker and never log a user's test command or output.
fn probe() -> Result<()> {
    let src = TempDir::new_in("/tmp").context("create sandbox probe directory")?;
    let mut cmd = command(src.path()).context("prepare sandbox probe")?;
    cmd.args([PYTHON, "-BS", "-c", "import unittest, socket; print('ok')"]);
    let (status, text) = bounded(
        cmd,
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(3),
    )
    .context("run sandbox probe")?;
    ensure!(
        status == "exit status: 0" && text == "ok\n",
        "{status}, output {:?}",
        text.chars().take(512).collect::<String>()
    );
    Ok(())
}

pub(super) fn available() -> bool {
    let result = probe();
    if let Err(error) = &result
        && std::env::var("SYMBIOTE_SANDBOX_DIAGNOSTICS").as_deref() == Ok("1")
    {
        eprintln!("sandbox probe failed: {error:#}");
    }
    result.is_ok()
}

struct Snapshot {
    temp: TempDir,
    hash: Sha256,
    remaining: u64,
    entries: usize,
}

impl Snapshot {
    fn copy(&mut self, worker: &Worker, dir: &File, relative: &Path, depth: u8) -> Result<()> {
        ensure!(depth < 24, "too deep");
        let mut names = Vec::new();
        for entry in Dir::read_from(dir)? {
            self.entries += 1;
            ensure!(self.entries <= 4096, "too many entries");
            if let Ok(name) = entry?.file_name().to_str()
                && permitted(name)
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        for name in names {
            // Links, protected entries, devices and sockets are never copied.
            let Ok(file) = worker.child(dir, &name) else {
                continue;
            };
            let meta = file.metadata()?;
            let path = relative.join(name);
            let dest = self.temp.path().join(&path);
            self.hash.update(serde_json::to_vec(&(
                &path,
                meta.is_dir(),
                meta.dev(),
                meta.ino(),
            ))?);
            if meta.is_dir() {
                fs::create_dir(dest)?;
                self.copy(worker, &file, &path, depth + 1)?;
            } else {
                ensure!(meta.len() <= self.remaining, "snapshot too large");
                let mut data = Vec::new();
                file.take(meta.len() + 1).read_to_end(&mut data)?;
                ensure!(data.len() as u64 == meta.len(), "file changed");
                self.remaining -= meta.len();
                self.hash.update(Sha256::digest(&data));
                fs::write(dest, data)?;
            }
        }
        Ok(())
    }
}

impl Worker {
    fn snapshot(&self, action: &Tool) -> Result<(TempDir, Review)> {
        let Tool::Test { argv } = action else {
            anyhow::bail!("expected test")
        };
        ensure!(
            argv.starts_with(&[PYTHON.into(), "-BS".into(), "-m".into(), "unittest".into()])
                && argv[4..].iter().all(|s| s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b))),
            "unsupported arguments"
        );
        let snapshot = self.copy_source()?;
        let review = Review {
            policy: "linux-unittest-v1".into(),
            revision: format!("{:x}", snapshot.hash.finalize()),
            detail: format!(
                "Run in /src (read only), private /build, no host network. 20 s, 64 KiB output.\n{}",
                serde_json::to_string(argv)?
            ),
        };
        Ok((snapshot.temp, review))
    }

    fn copy_source(&self) -> Result<Snapshot> {
        self.check_root()?;
        check_host(&self.root)?;
        let mut snapshot = Snapshot {
            temp: TempDir::new_in("/tmp")?,
            hash: Sha256::new(),
            remaining: 16 * 1024 * 1024,
            entries: 0,
        };
        snapshot.copy(self, &self.root, Path::new(""), 0)?;
        Ok(snapshot)
    }

    pub(super) fn review_test(&self, action: &Tool) -> Result<Review> {
        Ok(self.snapshot(action)?.1)
    }

    pub(super) fn run_test(
        &self,
        permit: &Permit,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<ToolResult> {
        let action = &permit.request().action;
        let (src, review) = self.snapshot(action)?;
        let Tool::Test { argv } = action else {
            anyhow::bail!("expected test")
        };
        let mut cmd = command(src.path())?;
        cmd.args(argv);
        ensure!(
            permit.valid(&review, cancel) && Instant::now() < deadline,
            "stale test"
        );
        check_host(&self.root)?;
        let (status, data) = bounded(
            cmd,
            cancel,
            deadline.min(Instant::now() + Duration::from_secs(20)),
        )?;
        let id = uuid::Uuid::new_v4().to_string();
        let page = output_page(
            &data,
            0,
            crate::protocol::OUTPUT_BYTES as usize,
            &status,
            &id,
        );
        *self.output.lock().unwrap() = Some((id, Instant::now() + Duration::from_secs(60), data));
        Ok(page)
    }
}

#[cfg(feature = "remote-worker")]
impl Worker {
    pub(crate) fn terminal_available(&self) -> bool {
        (|| -> Result<bool> {
            let src = TempDir::new_in("/tmp")?;
            let mut cmd = isolated(src.path(), true)?;
            cmd.args(["/usr/bin/dash", "-c", "echo ok"]);
            let (status, text) = bounded(
                cmd,
                &AtomicBool::default(),
                Instant::now() + Duration::from_secs(3),
            )?;
            Ok(status == "exit status: 0" && text == "ok\n")
        })()
        .unwrap_or(false)
    }
    pub(crate) fn terminal(
        &self,
        live: impl Fn() -> bool,
        mut input: impl FnMut() -> String,
        mut output: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        use std::io::{ErrorKind, Write};
        let src = self.copy_source()?;
        let (mut reader, writer) = std::io::pipe()?;
        let (stdin, mut keyboard) = std::io::pipe()?;
        rustix::fs::fcntl_setfl(&reader, OFlags::NONBLOCK)?;
        rustix::fs::fcntl_setfl(&keyboard, OFlags::NONBLOCK)?;
        let mut cmd = isolated(src.temp.path(), true)?;
        cmd.args(["/usr/bin/dash", "-i"])
            .stdin(stdin)
            .stdout(writer.try_clone()?)
            .stderr(writer);
        ensure!(live(), "expired");
        let mut child = cmd.spawn()?;
        drop(cmd);
        let result = (|| -> Result<()> {
            let mut bytes = [0; 4096];
            let mut pending = Vec::new();
            let mut total = 0;
            while live() {
                if pending.is_empty() {
                    pending = input().into_bytes()
                }
                if !pending.is_empty() {
                    match keyboard.write(&pending) {
                        Ok(n) => {
                            pending.drain(..n);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(e) => return Err(e.into()),
                    }
                }
                match reader.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => {
                        total += n;
                        ensure!(total <= OUTPUT as usize, "output limit");
                        output(&String::from_utf8_lossy(&bytes[..n]))?;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(15))
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(())
        })();
        // Do not reap the supervisor before killing its process group. The
        // PID namespace also covers detached children and new process groups.
        if let Some(pid) = Pid::from_raw(child.id() as i32) {
            let _ = kill_process_group(pid, Signal::KILL);
        }
        let _ = child.kill();
        child.wait()?;
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interop_must_be_verifiably_off() -> Result<()> {
        let tmp = TempDir::new()?;
        let dir = tmp.path();
        assert!(check_handlers(dir).is_err());
        fs::write(dir.join("status"), "enabled\n")?;
        fs::write(dir.join("WSLInterop"), "enabled\ninterpreter /init\n")?;
        assert!(check_handlers(dir).is_err());
        fs::write(dir.join("WSLInterop"), "disabled\n")?;
        check_handlers(dir)?;
        fs::write(dir.join("other-handler"), "unexpected")?;
        assert!(check_handlers(dir).is_err());
        fs::write(dir.join("status"), "disabled\n")?;
        check_handlers(dir)
    }
}
