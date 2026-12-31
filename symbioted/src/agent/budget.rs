//! Admission is based on rendered input, independently of transport framing.
//! New actions must leave space to report their results.
use super::*;

const ANSWER: &str = "\nNo more tools. Answer the user now using only the available evidence. \
    Summarize findings and unfinished work. Do not request or simulate calls, print tool markup \
    or promise further actions.";
const MIN_REPLY: u64 = 128;
const MIN_OUTPUT: usize = 128;

pub(super) fn input(
    provider: &dyn Provider,
    request: &ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let tokens = estimate(provider.input_bytes(request)?);
    Ok(
        (tokens + request.reply_tokens <= available && provider.fits_transport(request))
            .then_some(tokens),
    )
}

// Keep the full reply allowance when possible. A short final report is still
// useful when the original allowance no longer fits the cumulative budget.
pub(super) fn answer(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let mut final_request = request.clone();
    let cost = fit_answer(provider, &mut final_request, available)?;
    if cost.is_none() && request.observations.len() > 1 && provider.can_trim_observations() {
        // Drop only complete, older file-read pairs from this model view.
        // Keep the latest evidence, all effects, and any source of a handle.
        let latest = request.observations.pop().unwrap();
        let mut omitted = 0;
        request.observations.retain(|o| {
            if matches!(
                o.action,
                Tool::List { .. } | Tool::Read { .. } | Tool::Grep { .. } | Tool::Search { .. }
            ) {
                omitted += 1;
                return false;
            }
            true
        });
        request.observations.push(latest);
        if omitted > 0 {
            request
                .history
                .push_str(&format!("\n{omitted} older file results omitted."));
            return fit_answer(provider, request, available);
        }
    }
    *request = final_request;
    Ok(cost)
}

fn fit_answer(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    provider.prepare_answer(request)?;
    request.tools.clear();
    request.instruction.push_str(ANSWER);
    let tokens = estimate(provider.input_bytes(request)?);
    let room = available.saturating_sub(tokens);
    if room < MIN_REPLY.min(request.reply_tokens) {
        return Ok(None);
    }
    if room < request.reply_tokens {
        request.reply_tokens = room;
        return input(provider, request, available);
    }
    Ok(provider.fits_transport(request).then_some(tokens))
}

// Guard against a model consuming more of the remaining budget than expected
// before requesting a consequential action. Size the exact proposed arguments
// and a worst-case escaped result. This projection is never sent or journaled.
pub(super) fn can_report(
    provider: &dyn Provider,
    request: &ModelRequest,
    action: &Tool,
    available: u64,
    output_left: usize,
) -> Result<bool> {
    if output_left < MIN_OUTPUT.min(provider.limits().available_bytes(0)) {
        return Ok(false);
    }
    let mut projected = request.clone();
    let result = match action {
        Tool::Create { .. } | Tool::Patch { .. } => ToolResult::Applied,
        Tool::EditPrompt { .. } => ToolResult::PromptEdit { pending: false },
        // Reads have no side effects. Forecast the envelope itself and
        // measure the actual preview on return, even on small local models.
        _ if action.effect() == Effect::Read => ToolResult::Denied,
        _ => {
            // Tool content is JSON inside a message string. Each serialized
            // byte can be escaped once more. Include this in both limits.
            projected.history.push_str(&" ".repeat(2 * MAX_PREVIEW));
            ToolResult::Denied
        }
    };
    projected.observations.push(Observation {
        action: action.clone(),
        result,
    });
    Ok(answer(provider, &mut projected, available)?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SourceLine;
    use serde_json::json;

    fn example() -> Result<ModelRequest> {
        Ok(serde_json::from_value(json!({
            "instruction":"Help", "user":"Inspect", "tools":["read","patch"],
            "observations":[], "reply_tokens":512
        }))?)
    }

    fn read(number: u32, text: &str) -> Observation {
        Observation {
            action: Tool::Read {
                path: "file".into(),
                start: number,
                count: 1,
            },
            result: ToolResult::Read {
                lines: vec![SourceLine {
                    number,
                    text: text.to_owned(),
                }],
                truncated: false,
            },
        }
    }

    #[test]
    fn a_tight_answer_keeps_the_latest_read_and_consequential_receipts() -> Result<()> {
        let model = Mock::default();
        let mut request = example()?;
        let patch = Tool::Patch {
            path: "file".into(),
            before: "old".into(),
            after: "new".into(),
        };
        assert!(!can_report(&model, &request, &patch, 1024, 1)?);
        assert!(!can_report(&model, &request, &patch, 1, 1024)?);
        assert!(can_report(&model, &request, &patch, 1024, 1024)?);
        request.observations = vec![
            read(1, &"x".repeat(1800)),
            Observation {
                action: patch,
                result: ToolResult::Applied,
            },
            read(2, "verified"),
        ];
        let input = answer(&model, &mut request, 400)?.unwrap();
        assert!(request.tools.is_empty());
        assert!(request.history.contains("1 older file results omitted"));
        assert_eq!(request.observations.len(), 2);
        assert_eq!(request.observations[0].result, ToolResult::Applied);
        assert_eq!(request.observations[1].result, read(2, "verified").result);
        assert!(input + request.reply_tokens <= 400 && request.reply_tokens >= MIN_REPLY);
        Ok(())
    }

    #[test]
    fn one_remaining_inference_cannot_dispatch_a_new_action() -> Result<()> {
        struct Last(Limits);
        impl Provider for Last {
            fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
                Mock::default().tools(worker)
            }
            fn limits(&self) -> Limits {
                self.0
            }
            fn stream(&self, request: &ModelRequest) -> Result<Stream> {
                assert!(request.tools.is_empty());
                assert!(request.instruction.ends_with(ANSWER));
                let raw = r#"{"tool":"read","path":"x","start":1,"count":1}"#;
                Ok(Box::new(
                    [Ok(Chunk::ToolJson(raw.into())), Ok(Chunk::Stop)].into_iter(),
                ))
            }
        }
        struct Never;
        impl Tools for Never {
            fn execute(&self, _: &ToolRequest) -> ToolResult {
                panic!("final step executed a tool")
            }
        }
        for limits in [
            Limits {
                steps: std::num::NonZeroU32::new(1),
                ..Limits::default()
            },
            Limits {
                run_tokens: 1500,
                ..Limits::default()
            },
        ] {
            let (reason, usage) = run(
                "Help".into(),
                &Last(limits),
                &Never,
                &AtomicBool::new(false),
                |e| {
                    assert!(matches!(e, EventKind::Notice { .. }));
                    Ok(())
                },
            )?;
            assert_eq!(reason, Finish::Paused);
            assert_eq!(usage.model_calls, 1);
        }
        Ok(())
    }
}
