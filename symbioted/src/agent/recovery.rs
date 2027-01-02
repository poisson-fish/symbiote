//! Recovery decisions use only typed calls and outcomes. Never forward raw
//! validation errors, model arguments or worker output as instructions.
use super::*;

pub(super) fn correction(tool: &Tool) -> Option<&'static str> {
    if tool.validate().is_ok() {
        return None;
    }
    if !(1..=512).contains(&tool.path().len()) {
        return Some("Use a relative path of 1–512 bytes.");
    }
    Some(match tool {
        Tool::Read { .. } => "Use start >= 1 and count between 1 and 32.",
        Tool::Search { .. } | Tool::Grep { .. } => "Use a single-line query of 1–128 bytes.",
        Tool::WebSearch { .. } => {
            "Use 1–384 UTF-8 bytes and at most 75 words, with no controls or surrounding whitespace."
        }
        Tool::FetchPage { .. } => "Use a public HTTPS URL of 1–1536 ASCII bytes without spaces.",
        Tool::Range { .. } => "Use the returned handle and request 1–1536 bytes.",
        Tool::EditLines { .. } => {
            "Use a read revision and 1–32 non-overlapping original ranges. Each replacement line must omit its terminator."
        }
        Tool::Patch { .. } => {
            "Use distinct before and after strings, nonempty before, at most 3072 bytes combined and no NUL."
        }
        Tool::Create { .. } => "Limit the file to 3072 bytes without NUL.",
        _ => return None,
    })
}

// A short repeated cycle with identical observations suggests no progress.
// Any intervening effect or change in the evidence breaks the cycle.
#[cfg(feature = "gateway")]
pub(super) fn repeated_reads(observations: &[Observation]) -> bool {
    (1..=3.min(observations.len() / 2)).any(|width| {
        let (before, after) = observations[observations.len() - 2 * width..].split_at(width);
        before.iter().zip(after).all(|(a, b)| {
            // Continued page sections can contain identical prose. Only a
            // repeated terminal observation indicates no further progress.
            let read = a.action.effect() == Effect::Read
                || matches!(a.action, Tool::FetchPage { .. } | Tool::WebSearch { .. })
                    && !matches!(
                        a.result,
                        ToolResult::UntrustedPage {
                            truncated: true,
                            ..
                        }
                    );
            read && a.action == b.action && a.result == b.result
        })
    })
}

#[cfg(all(test, feature = "gateway"))]
mod tests {
    use super::*;
    use crate::protocol::{Event, RequestId, RunId, SessionId};

    #[test]
    fn unknown_execution_pauses_then_removes_effects_on_resume() -> Result<()> {
        struct Model;
        impl Provider for Model {
            fn tools(&self, _: &dyn Tools) -> Vec<&'static str> {
                vec![
                    "read",
                    "test",
                    "patch",
                    "web_search",
                    "shell",
                    "edit_prompt",
                ]
            }
            fn stream(&self, r: &ModelRequest) -> Result<Stream> {
                let output = if r.user == "first" {
                    assert!(r.tools.iter().any(|s| s == "test"));
                    Chunk::ToolJson(r#"{"tool":"test","argv":["ci"]}"#.into())
                } else {
                    assert_eq!(r.tools, ["read"]);
                    assert!(r.history.contains("unknown"));
                    assert!(!r.history.contains("private"));
                    Chunk::Text("Check the previous call.".into())
                };
                Ok(Box::new([Ok(output), Ok(Chunk::Stop)].into_iter()))
            }
        }
        struct Worker;
        impl Tools for Worker {
            fn execute(&self, _: &ToolRequest) -> ToolResult {
                panic!("unexpected dispatch")
            }
        }
        let mut history = History::default();
        let mut events = vec![EventKind::User {
            request: RequestId::random(),
            text: "first".into(),
        }];
        let mut usage = Usage::default();
        let mut executions = 0;
        let mut dispatch = |_: CallId, _: ToolRequest, _: &mut Budget, _: &mut Option<String>| {
            executions += 1;
            Ok(ToolResult::Output {
                status: "unknown".into(),
                text: "private".into(),
                omitted_bytes: 0,
                handle: None,
            })
        };
        let cancel = AtomicBool::new(false);
        let reason = Run {
            tool_call_limit: 32,
            provider: &Model,
            worker: &Worker,
            cancel: &cancel,
            history: &history,
            usage: &mut usage,
        }
        .execute_with(
            &mut Budget::new(Model.limits(), 32),
            "first".into(),
            |kind| {
                events.push(kind);
                Ok(())
            },
            |_, _| None,
            |_| Ok(()),
            &mut dispatch,
        )?;
        assert_eq!(reason, Finish::Paused);
        assert_eq!(usage.model_calls, 1);
        events.push(EventKind::Finished { reason, usage });
        let session = SessionId::random();
        let run = RunId::random();
        for (i, kind) in events.into_iter().enumerate() {
            history.observe(&Event {
                session,
                run,
                sequence: i as u64 + 1,
                kind,
            });
        }
        let reason = Run {
            tool_call_limit: 32,
            provider: &Model,
            worker: &Worker,
            cancel: &cancel,
            history: &history,
            usage: &mut Usage::default(),
        }
        .execute_with(
            &mut Budget::new(Model.limits(), 32),
            "verify".into(),
            |_| Ok(()),
            |_, _| None,
            |_| Ok(()),
            &mut dispatch,
        )?;
        assert_eq!(reason, Finish::Complete);
        assert_eq!(executions, 1);
        Ok(())
    }

    #[test]
    fn identical_partial_page_sections_can_still_make_progress() {
        let mut page = Observation {
            action: Tool::FetchPage {
                url: "https://site.example".into(),
            },
            result: ToolResult::UntrustedPage {
                text: "same".into(),
                truncated: true,
            },
        };
        assert!(!repeated_reads(&[page.clone(), page.clone()]));
        page.result = ToolResult::UntrustedPage {
            text: "done".into(),
            truncated: false,
        };
        assert!(repeated_reads(&[page.clone(), page]));
    }

    #[test]
    fn changed_results_and_intervening_writes_are_progress() {
        let read = Observation {
            action: Tool::List { path: ".".into() },
            result: ToolResult::List {
                entries: vec![],
                truncated: false,
            },
        };
        let mut changed = read.clone();
        changed.result = ToolResult::List {
            entries: vec!["new".into()],
            truncated: false,
        };
        let write = Observation {
            action: Tool::Create {
                path: "new".into(),
                content: String::new(),
            },
            result: ToolResult::Applied,
        };
        assert!(!repeated_reads(&[read.clone(), changed]));
        assert!(!repeated_reads(&[read.clone(), write, read.clone()]));
        assert!(repeated_reads(&[read.clone(), read]));
    }
}
