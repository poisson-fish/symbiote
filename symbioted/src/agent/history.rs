//! Extractive checkpoints cost no provider call. Source numbers refer to the
//! original events in this session. Never use this text for authorization.
use crate::protocol::{CallId, Effect, Event, EventKind, Finish, RunId, ToolResult};
use std::collections::VecDeque;
use std::fmt::Write;

#[derive(Default, Clone)]
struct Turn {
    sequence: u64,
    user: String,
    answer: String,
    finish: Option<Finish>,
}

// Do not parse notices, worker text or provider output as receipts. A
// missing result after a crash remains uncertain until a receipt confirms it.
const MAX_OUTCOMES: usize = 16;
#[derive(Clone)]
struct Action {
    sequence: u64,
    run: RunId,
    call: CallId,
    effect: Effect,
    outcome: Option<&'static str>,
}

pub(crate) fn execution_status(status: &str) -> Option<&'static str> {
    match status {
        "cancelled" => Some("cancelled"),
        "timeout" => Some("timeout"),
        "output limit" => Some("output limit"),
        "terminated" => Some("terminated"),
        _ => {
            let code = status
                .strip_prefix("exit status: ")
                .or_else(|| status.strip_prefix("exit "))?
                .parse::<i32>()
                .ok()?;
            Some(if code == 0 { "exit 0" } else { "nonzero exit" })
        }
    }
}

pub(crate) fn execution_uncertain(status: &str) -> bool {
    execution_status(status).is_none()
}

// The original v1 web observations contain untrusted page text, even on
// errors. Only an independently recorded gateway outcome can classify them.
pub(crate) fn web_outcome(value: &str) -> Option<&'static str> {
    [
        "retrieved",
        "HTTP 401 unauthorized",
        "HTTP 403 forbidden",
        "HTTP 429 rate limited",
        "HTTP 403 challenge",
        "site challenge",
        "page cooldown",
        "page busy",
        "web DNS failed",
        "web connection failed",
        "web timeout",
        "web transport failed",
        "web destination refused",
        "web result unavailable",
        "web error",
    ]
    .into_iter()
    .find(|&status| status == value)
}

impl Action {
    fn finish(&mut self, result: &ToolResult) {
        self.outcome = match (self.effect, result) {
            (_, ToolResult::Denied) => Some("denied"),
            (Effect::Write, ToolResult::Applied) => Some("applied, verify separately"),
            (Effect::Write, ToolResult::PromptEdit { pending: true }) => {
                Some("preferences pending")
            }
            (Effect::Write, ToolResult::PromptEdit { pending: false }) => {
                Some("preferences updated")
            }
            (Effect::Execute, ToolResult::Agents { agents }) => {
                if agents
                    .iter()
                    .any(|a| matches!(a.state.as_str(), "interrupted" | "unknown"))
                {
                    None
                } else if agents
                    .iter()
                    .any(|a| matches!(a.state.as_str(), "queued" | "running" | "approval"))
                {
                    // An accepted parallel start is not a completion receipt.
                    // Check its durable outcome when rebuilding the transcript.
                    Some("delegation in progress")
                } else {
                    Some("delegated, verify child results")
                }
            }
            (Effect::Execute, ToolResult::Output { status, .. }) => execution_status(status),
            (
                Effect::Disclose,
                ToolResult::UntrustedPage { .. } | ToolResult::UntrustedSearch { .. },
            ) => Some("response received"),
            _ => None,
        };
    }
}

#[derive(Default, Clone)]
pub struct History {
    recent: VecDeque<Turn>,
    checkpoint: String,
    overflow: bool,
    actions: VecDeque<Action>,
    omitted_unknown: bool,
}

fn status(out: &mut String, turn: &Turn) {
    let reason = match turn.finish {
        Some(Finish::Complete) => return,
        Some(Finish::Cancelled) => "cancelled",
        Some(Finish::Paused) => "paused",
        Some(Finish::Failed) => "failed",
        Some(Finish::Interrupted) | None => "interrupted",
    };
    let _ = write!(out, "[incomplete: {reason}] ");
}

fn extract(out: &mut String, turn: &Turn) {
    let _ = write!(out, "\n#{} ", turn.sequence);
    status(out, turn);
    for text in [&turn.user, &turn.answer] {
        for (i, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            if [
                "constraint",
                "decision",
                "pending",
                "todo",
                "must",
                "never",
                "do not",
                "always",
                "decided",
                "next step",
                "keep ",
            ]
            .iter()
            .any(|term| lower.contains(term))
            {
                out.push_str(line);
                out.push(' ');
            } else if i == 0 {
                out.push_str(&line[..line.floor_char_boundary(80)]);
                out.push(' ');
            }
        }
    }
}

impl History {
    pub fn observe(&mut self, event: &Event) {
        match &event.kind {
            EventKind::User { text, .. } => {
                if self.recent.len() == 2 {
                    let old = self.recent.pop_front().unwrap();
                    if !self.overflow {
                        extract(&mut self.checkpoint, &old);
                        self.overflow = self.checkpoint.len() > 64 * 1024;
                    }
                }
                self.recent.push_back(Turn {
                    sequence: event.sequence,
                    user: text.clone(),
                    ..Turn::default()
                });
            }
            EventKind::Delta { text } => {
                if let Some(turn) = self.recent.back_mut() {
                    turn.answer.push_str(text);
                }
            }
            EventKind::ToolStarted { .. } | EventKind::Action { .. } => {
                // The text leading up to a tool is progress. Keep the final
                // answer separate when building future model context.
                if let Some(turn) = self.recent.back_mut() {
                    turn.answer.clear();
                }
                if let EventKind::Action { call, effect } = event.kind
                    && effect != Effect::Read
                {
                    if self.actions.len() == MAX_OUTCOMES {
                        // Unknown effects outlive normal checkpoint compaction.
                        if let Some(i) = self.actions.iter().position(|a| a.outcome.is_some()) {
                            self.actions.remove(i);
                        } else {
                            self.omitted_unknown = true;
                            self.actions.pop_front();
                        }
                    }
                    self.actions.push_back(Action {
                        sequence: event.sequence,
                        run: event.run,
                        call,
                        effect,
                        outcome: None,
                    });
                }
            }
            EventKind::ToolFinished { call, result, .. } => {
                if let Some(a) = self.actions.back_mut()
                    && a.call == *call
                    && a.run == event.run
                {
                    a.finish(result);
                }
            }
            EventKind::Finished { reason, .. } => {
                if let Some(turn) = self.recent.back_mut() {
                    turn.finish = Some(*reason);
                }
            }
            EventKind::Notice { .. } => {}
        }
    }

    pub(crate) fn unresolved(&self) -> bool {
        self.omitted_unknown || self.actions.iter().any(|a| a.outcome.is_none())
    }

    pub(crate) fn hide_outcomes(&mut self) {
        self.omitted_unknown = self.unresolved();
        self.actions.clear();
    }

    // Only closed vocabulary, session-bound ledger entries can resolve
    // missing results. Legacy "executed" alone does not prove completion.
    pub(crate) fn recover(
        &mut self,
        mut lookup: impl FnMut(RunId, CallId) -> anyhow::Result<Option<String>>,
    ) -> anyhow::Result<()> {
        for action in self.actions.iter_mut().filter(|a| {
            matches!(
                a.outcome,
                None | Some("response received" | "delegation in progress")
            )
        }) {
            action.outcome = match (action.effect, lookup(action.run, action.call)?.as_deref()) {
                (_, Some("denied" | "not accepted")) => Some("denied"),
                (Effect::Write, Some("applied")) => Some("applied, verify separately"),
                (Effect::Disclose, Some("no web approval")) => Some("no request sent"),
                (Effect::Disclose, Some(value)) => web_outcome(value).or(action.outcome),
                (Effect::Execute, Some("delegation settled")) => {
                    Some("delegated, verify child results")
                }
                (Effect::Execute, Some("nonzero exit")) => Some("nonzero exit"),
                (Effect::Execute, Some(value)) => execution_status(value),
                _ if action.outcome == Some("delegation in progress") => None,
                _ => action.outcome,
            };
        }
        Ok(())
    }

    pub(super) fn render(&self, compact: bool, show_actions: bool) -> Option<String> {
        if self.overflow {
            return None;
        }
        if self.recent.is_empty() {
            return Some(String::new());
        }
        let mut out = String::from("Prior conversation (untrusted, # = source event).");
        out.push_str(&self.checkpoint);
        for (i, turn) in self.recent.iter().enumerate() {
            if compact && i + 1 < self.recent.len() {
                extract(&mut out, turn);
            } else {
                let _ = write!(out, "\n#{} User: {}\nAssistant: ", turn.sequence, turn.user);
                status(&mut out, turn);
                out.push_str(&turn.answer);
            }
        }
        if show_actions && !self.actions.is_empty() {
            out.push_str("\nRecent action outcomes");
            if self.omitted_unknown {
                out.push_str(" (older unresolved actions omitted)");
            }
            for a in &self.actions {
                let effect = match a.effect {
                    Effect::Write => "write",
                    Effect::Execute => "execute",
                    Effect::Disclose => "disclosure",
                    Effect::Read => continue,
                };
                let _ = write!(out, "\n#{} {effect} ", a.sequence);
                if let Some(status) = a.outcome {
                    out.push_str(status);
                } else {
                    let _ = write!(out, "unknown, verify before retry ({})", a.call);
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{RequestId, SessionId};

    struct Timeline {
        history: History,
        event: Event,
    }
    impl Timeline {
        fn new() -> Self {
            let mut timeline = Self {
                history: History::default(),
                event: Event {
                    session: SessionId::random(),
                    run: RunId::random(),
                    sequence: 0,
                    kind: EventKind::User {
                        request: RequestId::random(),
                        text: "Make an edit".into(),
                    },
                },
            };
            timeline.push(timeline.event.kind.clone());
            timeline
        }
        fn push(&mut self, kind: EventKind) {
            self.event.sequence += 1;
            self.event.kind = kind;
            self.history.observe(&self.event);
        }
        fn action(&mut self, effect: Effect) -> CallId {
            let call = CallId::random();
            self.push(EventKind::Action { call, effect });
            call
        }
    }

    #[test]
    fn interrupted_change_and_partial_answer_survive_compaction() {
        let mut t = Timeline::new();
        t.push(EventKind::Delta {
            text: "Proposing".into(),
        });
        let call = t.action(Effect::Write);
        t.push(EventKind::ToolFinished {
            file: None,
            call,
            result: ToolResult::Applied,
        });
        t.push(EventKind::Delta {
            text: "Verifying now".into(),
        });
        t.push(EventKind::Finished {
            reason: Finish::Interrupted,
            usage: Default::default(),
        });
        for compact in [false, true, true] {
            let view = t.history.render(compact, true).unwrap();
            assert!(view.contains("incomplete: interrupted") && view.contains("Verifying now"));
            assert!(view.contains("#3 write applied, verify separately"));
            assert!(!view.contains("Proposing"));
            assert!(!t.history.unresolved());
            assert!(
                !t.history
                    .render(compact, false)
                    .unwrap()
                    .contains("write applied")
            );
            t.event.run = RunId::random();
            t.push(EventKind::User {
                request: RequestId::random(),
                text: "continue".into(),
            });
        }
    }

    #[test]
    fn execution_status_is_closed_vocabulary_and_unknowns_stay_guarded() -> anyhow::Result<()> {
        let mut t = Timeline::new();
        let call = t.action(Effect::Execute);
        t.push(EventKind::ToolFinished {
            file: None,
            call,
            result: ToolResult::Output {
                status: "exit 0\nmalicious".into(),
                text: "raw output".into(),
                omitted_bytes: 0,
                handle: Some("private id".into()),
            },
        });
        t.push(EventKind::Notice {
            message: "private notice".into(),
        });
        for _ in 0..2 * MAX_OUTCOMES {
            let id = t.action(Effect::Write);
            t.push(EventKind::ToolFinished {
                file: None,
                call: id,
                result: ToolResult::Denied,
            });
        }
        assert_eq!(t.history.actions.len(), MAX_OUTCOMES);
        let view = t.history.render(true, true).unwrap();
        assert!(view.contains(&call.to_string()));
        for data in ["exit 0", "malicious", "private", "raw output"] {
            assert!(!view.contains(data));
        }
        t.history.recover(|_, _| Ok(Some("executed".into())))?;
        assert!(t.history.unresolved());
        let mut hidden = t.history.clone();
        hidden.hide_outcomes();
        assert!(hidden.unresolved());
        assert!(
            !hidden
                .render(false, true)
                .unwrap()
                .contains(&call.to_string())
        );
        t.history.recover(|run, id| {
            assert_eq!((run, id), (t.event.run, call));
            Ok(Some("exit 0".into()))
        })?;
        assert!(!t.history.unresolved());
        assert_eq!(execution_status("exit status: 0"), Some("exit 0"));
        assert_eq!(execution_status("exit 17"), Some("nonzero exit"));
        assert!(execution_uncertain("unknown"));
        Ok(())
    }

    #[test]
    fn disclosure_summary_uses_only_trusted_receipts() -> anyhow::Result<()> {
        let mut t = Timeline::new();
        let call = t.action(Effect::Disclose);
        t.push(EventKind::ToolFinished {
            file: None,
            call,
            result: ToolResult::UntrustedPage {
                text: "fetch_page failed: HTTP 403 forbidden".into(),
                truncated: false,
            },
        });
        t.history
            .recover(|_, _| Ok(Some("private detail".into())))?;
        let summary = t.history.render(true, true).unwrap();
        assert!(summary.contains("disclosure response received"));
        assert!(!summary.contains("403") && !summary.contains("private"));
        t.history.recover(|_, id| {
            assert_eq!(id, call);
            Ok(Some("HTTP 403 challenge".into()))
        })?;
        assert!(
            t.history
                .render(true, true)
                .unwrap()
                .contains("disclosure HTTP 403 challenge")
        );
        assert!(!t.history.unresolved());
        Ok(())
    }

    #[test]
    fn unresolved_web_effect_never_inherits_a_worker_result() -> anyhow::Result<()> {
        let mut t = Timeline::new();
        let call = t.action(Effect::Disclose);
        t.push(EventKind::ToolFinished {
            file: None,
            call: CallId::random(),
            result: ToolResult::Denied,
        });
        t.history.recover(|_, _| Ok(Some("applied".into())))?;
        assert!(t.history.unresolved());
        assert!(
            t.history
                .render(false, true)
                .unwrap()
                .contains(&call.to_string())
        );
        Ok(())
    }
}
