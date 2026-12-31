//! Admission is based on rendered input, independently of transport framing.
//! New actions must leave space to report their results.
use super::*;
use std::borrow::Cow;

const ANSWER: &str = "\nNo more tools. Answer the user now using only the available evidence. \
    Summarize findings and unfinished work. Do not request or simulate calls, print tool markup \
    or promise further actions.";
const MIN_REPLY: u64 = 128;

// Use the worker's existing partial-preview representation. Keep every
// action, vendor continuation, result type and first row. In particular,
// never turn a match into an empty result or shorten an effect receipt.
fn shorten(result: &mut ToolResult) {
    fn first<T>(rows: &mut Vec<T>, truncated: &mut bool) {
        if rows.len() > 1 {
            rows.truncate(1);
            *truncated = true;
        }
    }
    match result {
        ToolResult::Read { lines, truncated } => first(lines, truncated),
        ToolResult::Grep { hits, truncated } => first(hits, truncated),
        ToolResult::List { entries, truncated } => first(entries, truncated),
        _ => (),
    }
}

// Try the smallest view first, then binary-search for the longest recent
// suffix that fits. Only shorten previous file previews in the model view.
// Keep the latest evidence and the original observations for cycle checks.
fn compact(
    request: &ModelRequest,
    fit: impl Fn(&mut ModelRequest) -> Result<Option<u64>>,
) -> Result<Option<(ModelRequest, u64)>> {
    let mut best = None;
    let mut low = 1;
    let mut high = request.observations.len().saturating_sub(1);
    while low <= high {
        let count = if best.is_none() {
            high
        } else {
            low.midpoint(high)
        };
        let mut view = request.clone();
        for observation in &mut view.observations[..count] {
            shorten(&mut observation.result);
        }
        if let Some(tokens) = fit(&mut view)? {
            best = Some((view, tokens));
            high = count - 1;
        } else {
            low = count + 1;
        }
    }
    Ok(best)
}

// Plan for a tool and its follow-up using a modest reserve. Never divide
// the actual generation allowance in half or carry it across requests.
pub(super) fn input(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    remaining: u64,
) -> Result<Option<u64>> {
    let context = provider.limits().context_tokens;
    let cost = request.fit(provider, context.min(remaining))?;
    if request.tools.is_empty() {
        return Ok(cost);
    }
    let reserve = 1024.min(context / 4);
    Ok(cost.filter(|&tokens| tokens + reserve <= context.min(remaining / 2)))
}

pub(super) struct Step<'a> {
    pub request: Cow<'a, ModelRequest>,
    pub input: u64,
    pub closing: Option<&'static str>,
}

// The run budget covers both the tool request and its follow-up. Context
// and transport limits apply to each request separately.
pub(super) fn next<'a>(
    provider: &dyn Provider,
    request: &'a mut ModelRequest,
    remaining: u64,
    mut closing: Option<&'static str>,
    compact_history: impl FnOnce() -> Option<String>,
    finish_prompt: impl FnOnce(&mut String),
) -> Result<Option<Step<'a>>> {
    let context = provider.limits().context_tokens;
    let available = context.min(remaining);
    let mut cost = input(provider, request, remaining)?;
    if cost.is_none()
        && !request.history.is_empty()
        && let Some(history) = compact_history()
    {
        request.history = history;
        cost = input(provider, request, remaining)?;
    }
    if !request.tools.is_empty() && closing.is_none() && cost.is_none() {
        if let Some((shorter, input)) = compact(request, |view| input(provider, view, remaining))? {
            return Ok(Some(Step {
                request: Cow::Owned(shorter),
                input,
                closing: None,
            }));
        }
        closing = Some(if !provider.fits_transport(request) {
            "The provider request reached the transport size limit."
        } else if remaining / 2 < context {
            "Run token budget too low for another tool and an answer."
        } else {
            "Context window too small for another tool request."
        });
    }
    if closing.is_some() && !request.tools.is_empty() {
        finish_prompt(&mut request.instruction);
        cost = answer(provider, request, available)?;
    }
    Ok(cost.map(|input| Step {
        request: Cow::Borrowed(request),
        input,
        closing,
    }))
}

// A completed, entirely hidden final reply can be replaced once with a
// standalone text report. No tool schemas, tool turns, private continuation
// or failed response text are part of this request.
pub(super) fn report(
    provider: &dyn Provider,
    previous: &ModelRequest,
    available: u64,
) -> Result<Option<ModelRequest>> {
    if !previous.tools.is_empty() || previous.observations.is_empty() {
        return Ok(None);
    }
    let prepare = |request: &mut ModelRequest| {
        profile::text_evidence(request)?;
        request.instruction.push_str(" Write a plain-language report from the recorded results. If the evidence is incomplete, explain what is still unknown.");
        fit_reply(provider, request, available)
    };
    let mut request = previous.clone();
    if prepare(&mut request)?.is_some() {
        return Ok(Some(request));
    }
    Ok(compact(previous, prepare)?.map(|(report, _)| report))
}

// If there is too little room for a report, compact older evidence first.
pub(super) fn answer(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let mut final_request = request.clone();
    let cost = fit_answer(provider, &mut final_request, available)?;
    if cost.is_none()
        && let Some((shorter, tokens)) =
            compact(request, |view| fit_answer(provider, view, available))?
    {
        *request = shorter;
        return Ok(Some(tokens));
    }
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
    fit_reply(provider, request, available)
}

fn fit_reply(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let cost = request.fit(provider, available)?;
    Ok(cost.filter(|_| request.reply_tokens >= MIN_REPLY.min(available / 4)))
}

// Guard against a model consuming more of the remaining budget than expected
// before requesting a consequential action. Size the exact proposed arguments
// and a worst-case escaped result. This projection is never sent or journaled.
pub(super) fn can_report(
    provider: &dyn Provider,
    request: &ModelRequest,
    action: &Tool,
    available: u64,
) -> Result<bool> {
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

    #[test]
    fn reply_fills_each_rendered_window_without_crossing_decimal_boundaries() -> Result<()> {
        let model = Mock::default();
        let mut request = example()?;
        for available in [30, 48, 129, 134, 1024, 1033, 4096, 10000, 65536, 1_000_000] {
            for len in 0..8 {
                request.user = "x".repeat(len);
                let cost = request.fit(&model, available)?;
                let input = estimate(model.input_bytes(&request)?);
                if input >= available {
                    assert_eq!(cost, None);
                    continue;
                }
                assert_eq!(cost, Some(input));
                assert!(request.reply_tokens > 0 && input + request.reply_tokens <= available);
                request.reply_tokens += 1;
                assert!(estimate(model.input_bytes(&request)?) + request.reply_tokens > available);
            }
        }
        Ok(())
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
    fn frame_pressure_shortens_only_the_oldest_needed_preview() -> Result<()> {
        struct Framed(usize);
        impl Provider for Framed {
            fn fits_transport(&self, request: &ModelRequest) -> bool {
                serde_json::to_vec(request).unwrap().len() <= self.0
            }
            fn can_trim_observations(&self) -> bool {
                false // All call/result pairs must survive.
            }
            fn stream(&self, _: &ModelRequest) -> Result<Stream> {
                panic!("sizing must not call the provider")
            }
        }
        let mut request = example()?;
        request.tools.push("list".into());
        let list = |name: &str| Observation {
            action: Tool::List { path: name.into() },
            result: ToolResult::List {
                entries: vec!["first".into(), "second".into()],
                truncated: false,
            },
        };
        request.observations = vec![list("a"), list("b"), list("c")];
        let original = serde_json::to_vec(&request)?;
        let frame = Framed(original.len() - 1);
        let step = next(&frame, &mut request, 16384, None, || None, |_| panic!())?.unwrap();
        assert!(step.closing.is_none());
        assert!(frame.fits_transport(&step.request));
        assert_eq!(step.request.observations.len(), 3);
        assert!(matches!(&step.request.observations[0].result,
            ToolResult::List {entries, truncated:true} if entries == &["first"]));
        assert_eq!(step.request.observations[1].result, list("b").result);
        assert_eq!(step.request.observations[2].result, list("c").result);
        assert_eq!(request.observations[0].result, list("a").result);
        Ok(())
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
        assert!(!can_report(&model, &request, &patch, 1)?);
        assert!(can_report(&model, &request, &patch, 1024)?);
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
                run_tokens: Some(1500),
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
