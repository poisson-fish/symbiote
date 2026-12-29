use super::*;
use std::{
    process::{Command, Stdio},
    time::Instant,
};

pub(super) fn available() -> bool {
    let start = Instant::now();
    run(b"{}".to_vec(), &|| start.elapsed() < Duration::from_secs(8))
        .as_deref()
        .is_ok_and(|s| s == "ready")
}

pub(super) fn inspect(html: &str, tool: &Tool, live: &impl Fn() -> bool) -> Result<String> {
    run(
        serde_json::to_vec(&serde_json::json!({"html":html,"request":tool}))?,
        live,
    )
}

// Browser has no network interface to the host. Its only input is the
// reviewed document and typed fields. Only the gateway can make a POST.
fn run(input: Vec<u8>, live: &impl Fn() -> bool) -> Result<String> {
    ensure!(cfg!(target_os = "linux") && live(), "unavailable");
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear().current_dir("/").args([
        "--die-with-parent",
        "--unshare-all",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "PATH",
        "/usr/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        "268435456",
        "--tmpfs",
        "/tmp",
        "--ro-bind",
        "/usr/bin",
        "/usr/bin",
        "--ro-bind",
        "/usr/lib",
        "/usr/lib",
        "--symlink",
        "usr/lib",
        "/lib",
        "--ro-bind",
        "/usr/share",
        "/usr/share",
        "--ro-bind",
        "/etc/fonts",
        "/etc/fonts",
        "--ro-bind",
        "/opt/symbiote-browser",
        "/opt/symbiote-browser",
    ]);
    if cfg!(target_arch = "x86_64") {
        cmd.args([
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--ro-bind",
            "/usr/lib64",
            "/usr/lib64",
        ]);
    }
    let mut child = cmd
        .args([
            "--chdir",
            "/tmp",
            "--remount-ro",
            "/",
            "--",
            "/usr/bin/prlimit",
            "--cpu=8",
            "--nproc=256",
            "--fsize=8388608",
            "--core=0",
            "--",
            "/opt/symbiote-browser/bin/python",
            "-I",
            "-c",
            include_str!("browser.py"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.take(8193).read_to_string(&mut text)?;
        std::io::Result::Ok(text)
    });
    let status = loop {
        if !live() {
            let _ = child.kill();
            child.wait()?;
            bail!("browser stopped")
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    ensure!(status.success(), "browser unavailable");
    writer.join().ok().context("browser input")??;
    let output = reader.join().ok().context("browser output")??;
    ensure!(output.len() <= 8192 && live(), "browser limit");
    Ok(output)
}
