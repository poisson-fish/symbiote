#![cfg(feature = "worker")]
use std::io::Write;
use std::process::{Command, Stdio};

fn request(args: &[&str], body: &str) -> anyhow::Result<serde_json::Value> {
    let mut proc = Command::new(env!("CARGO_BIN_EXE_symbioted"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        proc.stdin.take().unwrap(),
        r#"{{"version":1,"body":{body}}}"#
    )?;
    let result = proc.wait_with_output()?;
    assert!(result.status.success());
    let frame: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(frame["version"], 1);
    Ok(frame["body"].clone())
}

#[test]
fn stdio_inspection_requires_explicit_section_grant() -> anyhow::Result<()> {
    let query = r#"{"worker":"local","sections":["software"]}"#;
    assert!(request(&["worker", "."], query)?.is_null());
    assert!(request(&["worker", ".", "--metadata", "network"], query)?.is_null());
    let report = request(&["worker", ".", "--metadata", "software"], query)?;
    assert!(report["software"]["executables"].is_array());
    assert!(report.get("network").is_none());
    #[cfg(feature = "gateway")]
    {
        let command = format!(r#"{{"op":"inspect","query":{query}}}"#);
        let denied = request(&["gateway", ".", "."], &command)?;
        assert_eq!(denied["type"], "metadata_unavailable");
        let allowed = request(&["gateway", ".", ".", "--metadata", "software"], &command)?;
        assert_eq!(allowed["type"], "metadata");
        assert_eq!(allowed["report"]["software"], report["software"]);
    }
    Ok(())
}
