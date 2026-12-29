//! The signed-in Mac user must grant each operation in the local helper.
use super::*;
use std::process::{Command, Stdio};

fn helper() -> Result<Command> {
    let path = std::env::current_exe()?.with_file_name("symbiote-attended");
    let mut cmd = Command::new(path);
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    Ok(cmd)
}

pub(super) fn available() -> bool {
    helper()
        .and_then(|mut cmd| {
            Ok(cmd
                .arg("--available")
                .stdout(Stdio::null())
                .status()?
                .success())
        })
        .unwrap_or(false)
}

pub(super) fn attend(
    actor: &str,
    worker: &str,
    request: &protocol::device::Desktop,
    live: impl Fn() -> bool,
) -> Result<Answer> {
    use protocol::device::Desktop;
    let mut cmd = helper()?;
    cmd.arg(actor).arg(worker);
    match request {
        Desktop::Capture => {
            cmd.arg("capture");
        }
        Desktop::Click { x, y } => {
            cmd.arg("click").arg(x.to_string()).arg(y.to_string());
        }
    }
    ensure!(live(), "stopped");
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut heartbeat = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let drain = std::thread::spawn(move || {
        let mut s = String::new();
        output.take(48001).read_to_string(&mut s)?;
        std::io::Result::Ok(s)
    });
    loop {
        if !live() {
            let _ = child.kill();
            child.wait()?;
            bail!("desktop stopped");
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success() && live(), "desktop denied");
            break;
        }
        // A stalled worker must not leave the local helper authorized.
        // A broken pipe after completion is handled by try_wait above.
        let _ = heartbeat.write_all(b".");
        std::thread::sleep(Duration::from_millis(100));
    }
    let text = drain.join().ok().context("helper closed")??;
    ensure!(text.len() <= 48000, "oversize capture");
    Ok(Answer::Desktop {
        jpeg: (!text.is_empty()).then_some(text),
    })
}
