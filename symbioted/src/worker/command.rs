//! Agent commands run only on an enrolled, explicitly enabled shared worker.
//! The host receives the account environment. The sandbox receives a tar
//! stream built from pinned files, never a workspace path or Docker socket.
use super::*;
use anyhow::{Context, bail};
use std::{
    io::Write,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use uuid::Uuid;

const OUTPUT: usize = 64 * 1024;
const IMAGE: &str = "debian:bookworm-slim";

struct Archive {
    tar: tar::Builder<Vec<u8>>,
    bytes: u64,
    entries: usize,
}
impl Archive {
    fn add(&mut self, path: &Path, data: &[u8], dir: bool, executable: bool) -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_mode(if dir || executable { 0o700 } else { 0o600 });
        h.set_entry_type(if dir {
            tar::EntryType::Directory
        } else {
            tar::EntryType::Regular
        });
        h.set_size(data.len() as u64);
        self.tar.append_data(&mut h, path, data)?;
        Ok(())
    }
    fn copy(&mut self, worker: &Worker, dir: &File, parent: &Path, depth: u8) -> Result<()> {
        ensure!(depth < 24, "too deep");
        let mut names = Vec::new();
        for entry in Worker::names(dir)? {
            self.entries += 1;
            ensure!(self.entries <= 4096, "too many entries");
            if let Some(name) = entry?
                && permitted(&name)
            {
                names.push(name);
            }
        }
        names.sort();
        for name in names {
            let entry = worker.child(dir, &name);
            let Ok(file) = entry else { continue };
            let path = parent.join(name);
            let meta = file.metadata()?;
            if meta.is_dir() {
                self.add(&path, &[], true, false)?;
                self.copy(worker, &file, &path, depth + 1)?;
            } else {
                ensure!(
                    meta.is_file() && meta.len() <= self.bytes,
                    "snapshot too large"
                );
                let mut data = Vec::new();
                file.take(meta.len() + 1).read_to_end(&mut data)?;
                ensure!(data.len() as u64 == meta.len(), "file changed");
                self.bytes -= meta.len();
                #[cfg(unix)]
                let executable = meta.mode() & 0o111 != 0;
                #[cfg(windows)]
                let executable = false;
                self.add(&path, &data, false, executable)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum CommandInput {
    Host(Vec<u8>),
    Sandbox(Vec<u8>, String),
}

impl CommandInput {
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            Self::Host(bytes) | Self::Sandbox(bytes, _) => bytes,
        }
    }
}

impl Worker {
    pub(crate) fn command_input(&self, action: &Tool) -> Result<CommandInput> {
        action.validate()?;
        #[cfg(unix)]
        self.check_root()?;
        let script = match action {
            Tool::Sandbox { script } => script,
            #[cfg(windows)]
            Tool::PowerShell { script } => {
                return Ok(CommandInput::Host(script.as_bytes().to_vec()));
            }
            #[cfg(unix)]
            Tool::Shell { script } => return Ok(CommandInput::Host(script.as_bytes().to_vec())),
            _ => bail!("unsupported command"),
        };
        self.sandbox_input(script, IMAGE)
    }

    pub(crate) fn sandbox_input(&self, script: &str, image: &str) -> Result<CommandInput> {
        #[cfg(unix)]
        self.check_root()?;
        let mut archive = Archive {
            tar: tar::Builder::new(Vec::new()),
            bytes: 16 * 1024 * 1024,
            entries: 0,
        };
        archive.add(
            Path::new(".symbiote-command"),
            script.as_bytes(),
            false,
            false,
        )?;
        archive.copy(self, &self.root, Path::new(""), 0)?;
        Ok(CommandInput::Sandbox(
            archive.tar.into_inner()?,
            image.to_owned(),
        ))
    }

    pub(crate) fn run_command(
        &self,
        workspace: &Path,
        input: CommandInput,
        deadline: Instant,
        live: impl Fn() -> bool,
    ) -> Result<ToolResult> {
        let (cmd, data, sandbox) = match input {
            CommandInput::Sandbox(data, image) => {
                let container = Container::new()?;
                (container.run(&image), data, Some(container))
            }
            CommandInput::Host(data) => {
                #[cfg(unix)]
                {
                    self.check_root()?;
                    ensure!(
                        self.location == workspace.canonicalize()?,
                        "workspace moved"
                    );
                }
                (host(workspace)?, data, None)
            }
        };
        let (status, text) = bounded(cmd, data, deadline, live)?;
        if let Some(sandbox) = sandbox
            && matches!(
                status.as_str(),
                "cancelled" | "timeout" | "output limit" | "unknown"
            )
        {
            sandbox.stop();
        }
        let id = Uuid::new_v4().to_string();
        let page = output_page(
            &text,
            0,
            crate::protocol::OUTPUT_BYTES as usize,
            &status,
            &id,
        );
        *self.output.lock().unwrap() = Some((id, Instant::now() + Duration::from_secs(60), text));
        Ok(page)
    }
}

#[cfg(unix)]
fn host(workspace: &Path) -> Result<Command> {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-s").current_dir(workspace.canonicalize()?);
    Ok(cmd)
}

#[cfg(windows)]
fn host(workspace: &Path) -> Result<Command> {
    let system = std::env::var_os("SystemRoot").context("missing SystemRoot")?;
    let mut cmd =
        Command::new(Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    // A fixed bootstrap avoids Windows command-line quoting and code page
    // conversion. The script only crosses the pipe after job assignment.
    cmd.current_dir(workspace).args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $reader = [IO.StreamReader]::new([Console]::OpenStandardInput(), [Text.Encoding]::UTF8)
        $script = $reader.ReadToEnd()
        & ([scriptblock]::Create($script))
        if (!$?) {
            if ($LASTEXITCODE) { exit $LASTEXITCODE }
            exit 1
        }
        "#,
    ]);
    Ok(cmd)
}

struct Container {
    name: String,
    config: tempfile::TempDir,
}
impl Container {
    fn new() -> Result<Self> {
        Ok(Self {
            name: format!("symbiote-{}", Uuid::new_v4()),
            config: tempfile::tempdir()?,
        })
    }

    fn docker(&self) -> Command {
        // Keep user contexts, credentials and automatic proxy settings out
        // of the guest. Never forward a snapshot to a remote Docker host.
        #[cfg(windows)]
        let (bin, endpoint) = (
            r"C:\Program Files\Docker\Docker\resources\bin\docker.exe",
            "npipe:////./pipe/docker_engine",
        );
        #[cfg(unix)]
        let (bin, endpoint) = (
            if Path::new("/usr/bin/docker").exists() {
                "/usr/bin/docker"
            } else {
                "/usr/local/bin/docker"
            },
            "unix:///var/run/docker.sock",
        );
        let mut cmd = Command::new(bin);
        cmd.env_clear()
            .args(["--host", endpoint, "--config"])
            .arg(self.config.path());
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd
    }

    fn run(&self, image: &str) -> Command {
        let mut cmd = self.docker();
        cmd.args([
            "run",
            "--rm",
            "--name",
            &self.name,
            "--pull=never",
            "-i",
            "--network=none",
            "--read-only",
            "--user=65534:65534",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=64",
            "--memory=256m",
            "--cpus=1",
            "--log-driver=none",
            "--tmpfs=/work:rw,nosuid,nodev,size=64m,mode=1777",
            "--tmpfs=/tmp:rw,nosuid,nodev,size=16m,mode=1777",
            "-w",
            "/work",
            "--env=HOME=/work",
            "--entrypoint=/usr/bin/timeout",
            image,
            "-s",
            "KILL",
            "60",
            "/bin/sh",
            "-c",
            "tar -xf - && exec /bin/sh .symbiote-command",
        ]);
        cmd
    }

    fn stop(&self) {
        // Docker's daemon owns the container, independently of the CLI.
        let mut cmd = self.docker();
        cmd.args(["rm", "-f", &self.name]);
        let _ = bounded(
            cmd,
            Vec::new(),
            Instant::now() + Duration::from_secs(2),
            || true,
        );
    }
}

struct Process {
    child: Child,
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
}
impl Drop for Process {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = rustix::process::Pid::from_raw(self.child.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // On Windows, dropping the job also terminates remaining descendants.
    }
}

fn bounded(
    mut cmd: Command,
    input: Vec<u8>,
    deadline: Instant,
    live: impl Fn() -> bool,
) -> Result<(String, String)> {
    let (reader, writer) = std::io::pipe()?;
    cmd.stdin(Stdio::piped())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    ensure!(Instant::now() < deadline && live(), "stopped");
    let mut child = cmd.spawn()?;
    drop(cmd);
    let mut stdin = child.stdin.take().context("missing input pipe")?;
    #[cfg(windows)]
    let job = match symbiote_windows::command_job(&child) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    let mut process = Process {
        child,
        #[cfg(windows)]
        _job: job,
    };
    let (send, recv) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = reader.take((OUTPUT + 1) as u64).read_to_end(&mut bytes);
        let _ = send.send((result, bytes));
    });
    ensure!(Instant::now() < deadline && live(), "stopped");
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut data = None;
    let mut status = loop {
        if !live() {
            break "cancelled".to_owned();
        }
        if Instant::now() >= deadline {
            break "timeout".to_owned();
        }
        if data.is_none()
            && let Ok(result) = recv.try_recv()
        {
            let overflow = result.1.len() > OUTPUT;
            data = Some(result);
            if overflow {
                break "output limit".to_owned();
            }
        }
        match process.child.try_wait() {
            Ok(Some(exit)) => {
                break exit
                    .code()
                    .map(|code| format!("exit {code}"))
                    .unwrap_or_else(|| "terminated".into());
            }
            Err(_) => break "unknown".into(),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
        }
    };
    drop(process);
    // An unrestricted host command may detach with an inherited pipe.
    // Never let it keep the worker's command loop waiting indefinitely.
    let Some((result, mut bytes)) =
        data.or_else(|| recv.recv_timeout(Duration::from_millis(300)).ok())
    else {
        return Ok((status, "Output pipe did not close".into()));
    };
    if result.is_err() {
        status = "unknown".into()
    }
    if bytes.len() > OUTPUT {
        bytes.truncate(OUTPUT);
        status = "output limit".into();
    }
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_timeout_and_output_are_bounded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let script = if cfg!(windows) {
            "Start-Sleep 30"
        } else {
            "sleep 30"
        };
        let start = Instant::now();
        let (status, _) = bounded(
            host(dir.path())?,
            script.as_bytes().to_vec(),
            start + Duration::from_millis(400),
            || true,
        )?;
        assert_eq!(status, "timeout");
        assert!(start.elapsed() < Duration::from_secs(4));
        let script = if cfg!(windows) {
            "'A' * 80000"
        } else {
            "yes A"
        };
        // Allow a cold PowerShell process to start on a busy Windows
        // runner. The separate timeout assertion above stays strict.
        let output_wait = if cfg!(windows) { 30 } else { 10 };
        let (status, data) = bounded(
            host(dir.path())?,
            script.as_bytes().to_vec(),
            Instant::now() + Duration::from_secs(output_wait),
            || true,
        )?;
        assert_eq!(status, "output limit");
        assert_eq!(data.len(), OUTPUT);
        Ok(())
    }

    #[test]
    #[ignore = "requires local Docker and debian:bookworm-slim"]
    fn disposable_container_does_not_write_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("example"), "original")?;
        std::fs::write(dir.path().join(".secret"), "excluded")?;
        let worker = Worker::open(dir.path())?;
        let action = Tool::Sandbox {
            script: r#"set -e
test "$(id -u)" = 65534
test ! -e .secret
test ! -e /var/run/docker.sock
test ! -e /sys/class/net/eth0
cat example
echo changed > example
echo discarded > extra"#
                .into(),
        };
        let data = worker.command_input(&action)?;
        let result = worker.run_command(
            dir.path(),
            data,
            Instant::now() + Duration::from_secs(15),
            || true,
        )?;
        let ToolResult::Output { text, status, .. } = result else {
            panic!()
        };
        assert_eq!(status, "exit 0", "{text}");
        assert_eq!(text.lines().last(), Some("original"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("example"))?,
            "original"
        );
        assert!(!dir.path().join("extra").exists());
        Ok(())
    }
}
