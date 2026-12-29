#[cfg(not(feature = "provider"))]
#[test]
fn provider_command_requires_opt_in() -> anyhow::Result<()> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_symbioted"))
        .args(["provider", "--profile", "chat", "--profiles", "missing"])
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    Ok(())
}

#[cfg(feature = "provider")]
#[test]
fn reject_invalid_frames_before_loading_a_profile() -> anyhow::Result<()> {
    use symbioted::agent::provider::serve;
    use symbioted::protocol::{
        self, MAX_FRAME,
        provider::{ErrorCode, Reply, Request},
    };

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("missing");
    let mut valid = Vec::new();
    protocol::send(&mut valid, &Request::Describe {})?;
    let mut truncated = valid.clone();
    truncated.pop();
    let mut oversized = vec![b' '; MAX_FRAME];
    oversized.extend_from_slice(&valid);

    let frame = |body: &str| format!("{{\"version\":1,\"body\":{body}}}\n").into_bytes();
    for frame in [
        truncated,
        oversized,
        frame(r#"{"op":"prompt","text":"a","text":"b"}"#),
        frame(r#"{"op":"describe","secret_file":"private"}"#),
    ] {
        let mut output = Vec::new();
        serve(&path, "chat", &frame[..], &mut output)?;
        let mut reader = &output[..];
        assert!(matches!(
            protocol::receive(&mut reader)?,
            Some(Reply::Error {
                code: ErrorCode::InvalidRequest
            })
        ));
        assert!(reader.is_empty());
    }
    Ok(())
}
