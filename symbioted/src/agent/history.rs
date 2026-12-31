//! Extractive checkpoints cost no provider call. Source numbers refer to the
//! original events in this session. Never use this text for authorization.
use crate::protocol::{Event, EventKind};
use std::collections::VecDeque;
use std::fmt::Write;

#[derive(Default, Clone)]
struct Turn {
    sequence: u64,
    user: String,
    answer: String,
}

#[derive(Default, Clone)]
pub struct History {
    recent: VecDeque<Turn>,
    checkpoint: String,
    overflow: bool,
}

fn extract(out: &mut String, turn: &Turn) {
    let _ = write!(out, "\n#{} ", turn.sequence);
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
            }
            _ => {}
        }
    }
    pub(super) fn render(&self, compact: bool) -> Option<String> {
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
                let _ = write!(
                    out,
                    "\n#{} User: {}\nAssistant: {}",
                    turn.sequence, turn.user, turn.answer
                );
            }
        }
        Some(out)
    }
}
