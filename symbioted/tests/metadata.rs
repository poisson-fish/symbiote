#![cfg(feature = "worker")]

use symbioted::metadata::{Access, Endpoint, Section, WorkerQuery};
use symbioted::protocol::{Tool, ToolRequest, Tools, receive};
use symbioted::worker::Worker;

#[test]
fn default_deny_and_worker_counters() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let worker = Worker::open(root.path())?;
    let mut query = WorkerQuery::local();
    assert!(worker.inspect(&query).is_none());
    let worker = worker.with_metadata(Access::new("local", [Section::System]));
    assert!(worker.inspect(&query).is_none());
    let _ = worker.execute(&ToolRequest {
        workspace: "local".into(),
        action: Tool::List { path: "../".into() },
    });
    query.sections = [Section::System].into();
    let report = worker.inspect(&query).unwrap();
    assert!(report.matches(&query));
    let system = report.system.unwrap();
    assert_eq!(system.tool_calls, 1);
    assert_eq!(system.denied_calls, 1);
    assert!(system.shell.is_none_or(|s| !s.contains('/')));
    Ok(())
}

#[test]
fn request_cannot_set_grants_or_be_used_as_a_model_tool() {
    for input in [
        r#"{"version":1,"body":{"worker":"local","sections":["tasks"],"owner":true}}"#,
        r#"{"version":1,"body":{"worker":"local","sections":["environment"]}}"#,
    ] {
        assert!(receive::<WorkerQuery>(&mut format!("{input}\n").as_bytes()).is_err());
    }
    assert!(
        serde_json::from_str::<Tool>(
            r#"{"tool":"inspect","worker":"local","sections":["network"]}"#
        )
        .is_err()
    );
}
