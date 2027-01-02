use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Effect, Review, Tool, ToolResult, Usage};
use crate::metadata::{Report, WorkerQuery};

/// v1 uses a numeric timestamp. Keep unlimited reviews comparable on older
/// clients and exactly representable by SQLite and JavaScript.
pub const NO_APPROVAL_DEADLINE: u64 = (1 << 53) - 1;

macro_rules! id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub struct $name(Uuid);

        #[cfg(feature = "gateway")]
        impl $name {
            pub fn random() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl From<$name> for Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;
            fn from_str(raw: &str) -> Result<Self, Self::Err> {
                raw.parse().map(Self)
            }
        }
    };
}

id!(SessionId);
id!(RunId);
id!(RequestId);
id!(CallId);

impl From<Uuid> for RequestId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Selection {
    Latest,
    New,
    Id(SessionId),
}

/// Both ends of the range the user saw. An omitted edit reuses the exact
/// saved prompt, including any text escaped for display by the client.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnRevision {
    pub sequence: u64,
    pub run: RunId,
    pub latest: RunId,
    pub text: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Inspect {
        query: WorkerQuery,
    },
    Open {
        session: Selection,
        after: u64,
    },
    Agents {
        session: SessionId,
    },
    Submit {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_delegation: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_version: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_timeout_seconds: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_limit: Option<u32>,
        session: SessionId,
        request: RequestId,
        text: String,
    },
    Revise {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_delegation: bool,
        session: SessionId,
        request: RequestId,
        revision: TurnRevision,
        approval_version: Option<i64>,
        approval_timeout_seconds: Option<u32>,
        tool_call_limit: Option<u32>,
    },
    Decide {
        session: SessionId,
        run: RunId,
        call: CallId,
        approve: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff: Option<Box<super::HandoffConfig>>,
    },
    Cancel {
        session: SessionId,
        run: RunId,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Agents {
        agents: Vec<super::AgentInfo>,
    },
    Destination {
        label: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        history_only: bool,
    },
    Approval {
        session: SessionId,
        run: RunId,
        call: CallId,
        action: Tool,
        review: Review,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff: Option<Box<super::HandoffReview>>,
        expires_ms: u64,
    },
    Metadata {
        report: Box<Report>,
    },
    MetadataUnavailable,
    Opened {
        session: SessionId,
    },
    Event(Event),
    Ready,
    Duplicate {
        run: RunId,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    pub session: SessionId,
    pub sequence: u64,
    pub run: RunId,
    pub kind: EventKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventKind {
    User {
        request: RequestId,
        text: String,
    },
    Action {
        call: CallId,
        effect: Effect,
    },
    Notice {
        message: String,
    },
    ToolStarted {
        call: CallId,
        action: Tool,
    },
    ToolFinished {
        call: CallId,
        result: ToolResult,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<FileActivity>,
    },
    Delta {
        text: String,
    },
    Finished {
        reason: Finish,
        usage: Usage,
    },
}

// Display-only evidence. Never include reviewed diffs in model observations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileActivity {
    pub summary: String,
    pub diff: Option<String>,
}

impl FileActivity {
    #[cfg(feature = "gateway")]
    pub(crate) fn new(action: &Tool, result: &ToolResult, diff: Option<String>) -> Option<Self> {
        let path = action.path();
        let range = |start: u32, end: u32| {
            if start == end {
                format!("L{start}")
            } else {
                format!("L{start}–{end}")
            }
        };
        let summary = match (action, result) {
            (
                Tool::Read { .. },
                ToolResult::Read {
                    lines, truncated, ..
                },
            ) => {
                let span = match (lines.first(), lines.last()) {
                    (Some(first), Some(last)) => range(first.number, last.number),
                    _ => "0 lines".into(),
                };
                format!(
                    "✓ Read  {path}  {span}{}",
                    if *truncated { " (partial)" } else { "" }
                )
            }
            (Tool::Create { content, .. }, ToolResult::Applied) => {
                let count = content.lines().count();
                format!(
                    "✓ Created  {path}  {count} {}",
                    if count == 1 { "line" } else { "lines" }
                )
            }
            (Tool::EditLines { .. } | Tool::Patch { .. }, ToolResult::Applied) => {
                let mut label = format!("✓ Edited  {path}");
                if let Tool::EditLines { edits, .. } = action {
                    let ranges = edits
                        .iter()
                        .map(|e| range(e.start, e.start + e.count.saturating_sub(1)))
                        .collect::<Vec<_>>();
                    label.push_str(&format!("  {}", ranges.join(", ")));
                }
                if let Some(diff) = &diff {
                    let count = |prefix| {
                        diff.lines()
                            .skip(2)
                            .filter(|line| line.starts_with(prefix))
                            .count()
                    };
                    label.push_str(&format!("  +{} −{}", count('+'), count('-')));
                }
                label
            }
            (
                Tool::Read { .. }
                | Tool::EditLines { .. }
                | Tool::Patch { .. }
                | Tool::Create { .. },
                ToolResult::Denied,
            ) => format!("× {}  {path}  denied or unavailable", action.name()),
            _ => return None,
        };
        Some(Self { summary, diff })
    }

    pub fn detail(&self, result: &ToolResult) -> String {
        if let ToolResult::Read {
            lines,
            revision,
            next_start,
            ..
        } = result
        {
            let mut text = lines
                .iter()
                .map(|row| format!("{:>5}  {}", row.number, row.text))
                .collect::<Vec<_>>()
                .join("\n");
            if let Some(n) = next_start {
                text.push_str(&format!("\nContinue at L{n}"));
            }
            if let Some(rev) = revision {
                text.push_str(&format!("\nRevision  {rev}"));
            }
            text
        } else {
            self.diff.clone().unwrap_or_default()
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    Complete,
    Cancelled,
    Interrupted,
    Failed,
    Paused,
}
