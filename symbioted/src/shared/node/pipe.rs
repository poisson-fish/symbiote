//! One short-lived, local, owner-only named pipe per confirmation. The random
//! rendezvous name is published only after the first instance is secured.
use super::*;
use std::os::windows::fs::OpenOptionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn address(id: Uuid) -> String {
    format!(r"\\.\pipe\symbiote-{id}")
}

pub(super) fn client(dir: &Path) -> Result<File> {
    let id = Uuid::parse_str(std::str::from_utf8(&read(&dir.join("consent.pipe"))?)?)?;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(0) // SECURITY_ANONYMOUS
        .open(address(id))?;
    Ok(f)
}

pub(super) fn confirm(
    dir: &Path,
    a: &Action,
    r: &Review,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    let mut frame = Vec::new();
    protocol::send(&mut frame, &(a, r))?;
    let id = Uuid::new_v4();
    let path = dir.join("consent.pipe");
    let mut pipe = symbiote_windows::pipe(&address(id))?;
    let _ = fs::remove_file(&path);
    create(&path, id.to_string().as_bytes())?;
    let result = tokio::runtime::Handle::current().block_on(async {
        tokio::select! {
            result = async {
                pipe.connect().await?;
                pipe.write_all(&frame).await?;
                ensure!(pipe.read_u8().await? == b'Y', "veto");
                Ok(())
            } => result,
            _ = async {
                while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
                    sleep(Duration::from_millis(20)).await;
                }
            } => bail!("expired")
        }
    });
    let _ = fs::remove_file(path);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn private_pipe_requires_an_explicit_local_decision() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = private_dir(&tmp.path().join("state"))?;
        let a = Action {
            no_prompt: false,
            approval: ApprovalMode::Ask,
            worker: "win".into(),
            actor: "ari".into(),
            client: "cli".into(),
            segment: "lab".into(),
            session: Uuid::new_v4(),
            run: Uuid::new_v4(),
            call: Uuid::new_v4(),
            tool: Tool::List { path: ".".into() },
            policy: "policy".into(),
            expires: now() + 10_000,
        };
        let review = Review {
            detail: "read".into(),
            policy: "policy".into(),
            revision: "root".into(),
        };
        for answer in *b"NY" {
            let (dir1, req, r) = (dir.clone(), a.clone(), review.clone());
            let task = tokio::task::spawn_blocking(move || {
                confirm(
                    &dir1,
                    &req,
                    &r,
                    &AtomicBool::default(),
                    Instant::now() + Duration::from_secs(4),
                )
            });
            let dir2 = dir.clone();
            let call = tokio::task::spawn_blocking(move || -> Result<_> {
                let start = Instant::now();
                let mut f = loop {
                    if let Ok(file) = client(&dir2) {
                        break file;
                    }
                    ensure!(start.elapsed() < Duration::from_secs(3), "no pipe");
                    std::thread::sleep(Duration::from_millis(20));
                };
                let (request, _): (Action, Review) =
                    protocol::receive(&mut BufReader::new(&f))?.context("missing request")?;
                f.write_all(&[answer])?;
                Ok(request.call)
            })
            .await??;
            assert_eq!(call, a.call);
            assert_eq!(task.await?.is_ok(), answer == b'Y');
            assert!(client(&dir).is_err());
        }
        Ok(())
    }
}
