#![cfg(all(feature = "gateway", feature = "worker"))]

use std::fs;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use symbioted::agent::{self, Chunk, Mock, ModelRequest, Provider, Stream};
use symbioted::protocol::{EventKind, Finish, MAX_PREVIEW, ToolRequest, ToolResult, Tools};
use symbioted::worker::Worker;

#[derive(Default)]
struct RecordingMock(Mutex<Vec<Vec<u8>>>);

impl Provider for RecordingMock {
    fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
        Mock::default().tools(worker)
    }
    fn stream(&self, request: &ModelRequest) -> anyhow::Result<Stream> {
        self.0.lock().unwrap().push(serde_json::to_vec(request)?);
        Mock::default().stream(request)
    }
}

#[test]
fn scripted_search_reads_only_matching_range() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut log = String::from("PRIVATE-HEAD\n");
    log.push_str(&"test inventory::add ... ok\n".repeat(20_000));
    log.push_str(include_str!("../../demo/build.log"));
    log.push_str("PRIVATE-TAIL\n");
    log.push_str(&"x".repeat(1024 * 1024 - log.len()));
    assert_eq!(log.len(), 1024 * 1024);
    fs::write(dir.path().join("build.log"), &log)?;
    let worker = Worker::open(dir.path())?;
    let mock = RecordingMock::default();
    let mut events = vec![];
    let (finish, usage) = agent::run(
        "Find the failing test".into(),
        &mock,
        &worker,
        &AtomicBool::new(false),
        |e| {
            events.push(e);
            Ok(())
        },
    )?;
    assert_eq!(finish, Finish::Complete);
    let requests = mock.0.into_inner().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(usage.model_calls, 3);
    assert_eq!(
        usage.estimated_input_tokens,
        requests
            .iter()
            .map(|b| b.len().div_ceil(4) as u64)
            .sum::<u64>()
    );
    assert!(usage.estimated_output_tokens > 0);
    let mut result_bytes = 0;
    for bytes in &requests {
        let body = std::str::from_utf8(bytes)?;
        println!("model request: {body}");
        assert!(body.len() <= 2 * MAX_PREVIEW + 1024);
        assert!(!body.contains("PRIVATE-") && !body.contains("edit_prompt"));
    }
    assert!(std::str::from_utf8(&requests[2])?.contains("NegativeQuantity"));
    let mut answer = String::new();
    let mut chunks = 0;
    for event in events {
        match event {
            EventKind::Delta { text } => {
                chunks += 1;
                answer.push_str(&text);
            }
            EventKind::ToolFinished { result, .. } => {
                let size = serde_json::to_vec(&result)?.len();
                assert!(size <= MAX_PREVIEW);
                result_bytes += size;
            }
            _ => {}
        }
    }
    assert!(chunks > 1);
    assert!(answer.contains("20008  test cart::reject_negative_quantity ... FAILED"));
    assert!(answer.contains("expected Err(NegativeQuantity)"));
    assert_eq!(usage.tool_bytes, result_bytes as u64);
    println!(
        "model request bytes {:?}, usage {usage:?}",
        requests.iter().map(Vec::len).collect::<Vec<_>>()
    );
    Ok(())
}

struct Invalid(&'static str, bool);
impl Provider for Invalid {
    fn stream(&self, _: &ModelRequest) -> anyhow::Result<Stream> {
        let mut parts = vec![Ok(Chunk::ToolJson(self.0.into()))];
        if self.1 {
            parts.push(Ok(Chunk::Stop));
        }
        Ok(Box::new(parts.into_iter()))
    }
}

struct Never;
impl Tools for Never {
    fn execute(&self, _: &ToolRequest) -> ToolResult {
        panic!("dispatched an invalid tool")
    }
}

#[test]
fn worker_limits_override_provider_schemas_and_unsolicited_calls() {
    struct Restricted;
    impl Tools for Restricted {
        fn allows_tool(&self, name: &str) -> bool {
            name == "list"
        }
        fn execute(&self, _: &ToolRequest) -> ToolResult {
            panic!("disabled tool reached the worker")
        }
    }
    struct Model;
    impl Provider for Model {
        fn tools(&self, _: &dyn Tools) -> Vec<&'static str> {
            vec!["search", "list", "edit_prompt", "shell", "web_search"]
        }
        fn stream(&self, request: &ModelRequest) -> anyhow::Result<Stream> {
            assert_eq!(request.tools, ["list"]);
            Invalid(r#"{"tool":"search","path":"x","query":"y"}"#, true).stream(request)
        }
    }
    let err = agent::run(
        "test".into(),
        &Model,
        &Restricted,
        &AtomicBool::new(false),
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("tool unavailable"));
}

#[test]
fn progress_and_call_share_a_budget_and_cannot_trigger_two_dispatches() -> anyhow::Result<()> {
    const CALL: &str = r#"{"tool":"search","path":"x","query":"y"}"#;
    struct Narrated(bool);
    impl Provider for Narrated {
        fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
            Mock::default().tools(worker)
        }
        fn allows_tool_preamble(&self) -> bool {
            true
        }
        fn stream(&self, request: &ModelRequest) -> anyhow::Result<Stream> {
            let progress = if self.0 {
                "Looking".into()
            } else {
                "x".repeat(request.reply_tokens as usize * 4 - 1)
            };
            let mut items = vec![Chunk::Text(progress), Chunk::ToolJson(CALL.into())];
            if self.0 {
                items.push(Chunk::ToolJson(CALL.into()));
            }
            items.push(Chunk::Stop);
            Ok(Box::new(items.into_iter().map(Ok)))
        }
    }
    let run = |double| {
        agent::run(
            "test".into(),
            &Narrated(double),
            &Never,
            &AtomicBool::new(false),
            |_| Ok(()),
        )
    };
    let (finish, usage) = run(false)?;
    assert_eq!(finish, Finish::Paused);
    assert_eq!(
        usage.estimated_input_tokens + usage.estimated_output_tokens,
        agent::Limits::default().context_tokens + (CALL.len() - 1).div_ceil(4) as u64
    );
    assert!(run(true).is_err());
    Ok(())
}

#[test]
fn invalid_or_incomplete_calls_never_dispatch() {
    for provider in [
        Invalid(r#"{"tool":"edit_prompt","path":"x"}"#, true),
        Invalid(r#"{"tool":"read","path":"x","start":1,"count":33}"#, true),
        Invalid(
            r#"{"tool":"search","path":"x","query":"y","approve":true}"#,
            true,
        ),
        Invalid(r#"{"tool":"search","path":"x","query":"y"}"#, false),
        Invalid("not JSON", true),
    ] {
        assert!(
            agent::run(
                "test".into(),
                &provider,
                &Never,
                &AtomicBool::new(false),
                |_| Ok(())
            )
            .is_err()
        );
    }
}
