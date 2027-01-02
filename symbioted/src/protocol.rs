//! One versioned JSON value per line on the private local transport.
use std::io::{BufRead, Read, Write};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

mod handoff;
pub use handoff::*;
mod effects;
pub use effects::*;

pub const VERSION: u16 = 1;
pub const MAX_FRAME: usize = 64 * 1024;
pub const MAX_PROMPT: usize = 4096;
pub const MAX_PREVIEW: usize = 2048;
pub const OUTPUT_BYTES: u32 = 1536;
pub const MAX_LINES: u32 = 32;
pub const WORKSPACE: &str = "local";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    version: u16,
    body: T,
}

pub fn send<T: Serialize>(mut out: impl Write, body: &T) -> Result<()> {
    let mut bytes = serde_json::to_vec(&Frame {
        version: VERSION,
        body,
    })?;
    ensure!(bytes.len() < MAX_FRAME, "frame too large");
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

pub fn receive<T: DeserializeOwned>(input: &mut impl BufRead) -> Result<Option<T>> {
    let mut bytes = Vec::new();
    if input.take(MAX_FRAME as u64).read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    ensure!(bytes.last() == Some(&b'\n'), "oversize or truncated frame");
    let frame: Frame<T> = serde_json::from_slice(&bytes)?;
    ensure!(frame.version == VERSION, "unsupported protocol version");
    Ok(Some(frame.body))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum Tool {
    ListWorkers {},
    InspectWorker {
        worker: String,
    },
    SpawnAgent {
        task: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_folder: Option<Box<FolderProposal>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permissions: Option<SuggestPermissions>,
    },
    AgentStatus {
        session: String,
    },
    SendAgentMessage {
        session: String,
        message: String,
    },
    WaitAgent {
        sessions: Vec<String>,
    },
    CancelAgent {
        session: String,
    },
    EditPrompt {
        preferences: Vec<String>,
        reason: String,
    },
    WebSearch {
        query: String,
    },
    FetchPage {
        url: String,
    },
    Browser {
        url: String,
        fields: Vec<FormField>,
        submit: bool,
    },
    Create {
        path: String,
        content: String,
    },
    EditLines {
        path: String,
        revision: String,
        edits: Vec<LineEdit>,
    },
    Patch {
        path: String,
        before: String,
        after: String,
    },
    #[serde(rename = "powershell")]
    PowerShell {
        script: String,
    },
    Shell {
        script: String,
    },
    Sandbox {
        script: String,
    },
    Test {
        argv: Vec<String>,
    },
    Range {
        handle: String,
        offset: u32,
        bytes: u32,
    },
    List {
        path: String,
    },
    Grep {
        path: String,
        query: String,
    },
    Search {
        path: String,
        query: String,
    },
    Read {
        path: String,
        start: u32,
        count: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LineEdit {
    /// One-based original line. A zero count inserts before this line.
    pub start: u32,
    pub count: u32,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FormField {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrepHit {
    pub path: String,
    pub number: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub excerpt: String,
}

// Only these sentences can enter a prompt through the model's edit interface.
// Reasons are review metadata and are never interpolated into instructions.
pub const PREFERENCES: &[&str] = &[
    "Use concise replies.",
    "Explain each step.",
    "Lead with the conclusion.",
    "Prefer bullet points.",
    "Use plain language.",
    "Include short examples.",
    "Summarize test results.",
    "Include file and line references.",
    "Explain trade-offs.",
    "Use metric units.",
    "Use Markdown tables for comparisons.",
];

pub const AGENT_TOOLS: &[&str] = &[
    "list_workers",
    "inspect_worker",
    "spawn_agent",
    "agent_status",
    "send_agent_message",
    "wait_agent",
    "cancel_agent",
];

impl Tool {
    pub fn starts_agent(&self) -> bool {
        matches!(
            self,
            Self::SpawnAgent { .. } | Self::SendAgentMessage { .. }
        )
    }

    pub fn path(&self) -> &str {
        match self {
            Self::ListWorkers {}
            | Self::InspectWorker { .. }
            | Self::SpawnAgent { .. }
            | Self::AgentStatus { .. }
            | Self::SendAgentMessage { .. }
            | Self::WaitAgent { .. }
            | Self::CancelAgent { .. }
            | Self::EditPrompt { .. }
            | Self::PowerShell { .. }
            | Self::Shell { .. }
            | Self::Sandbox { .. }
            | Self::Test { .. }
            | Self::Range { .. }
            | Self::WebSearch { .. }
            | Self::FetchPage { .. }
            | Self::Browser { .. } => ".",
            Self::Create { path, .. }
            | Self::Grep { path, .. }
            | Self::EditLines { path, .. }
            | Self::Patch { path, .. }
            | Self::List { path }
            | Self::Search { path, .. }
            | Self::Read { path, .. } => path,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=512).contains(&self.path().len()),
            "invalid path length"
        );
        let valid_worker =
            |name: &str| (1..=128).contains(&name.len()) && !name.chars().any(char::is_control);
        let valid_id =
            |id: &str| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        match self {
            Self::ListWorkers {} => {}
            Self::InspectWorker { worker } => ensure!(valid_worker(worker), "invalid worker"),
            Self::SpawnAgent {
                task,
                worker,
                new_folder,
                permissions,
            } => {
                ensure!(
                    valid_task(task) && worker.as_deref().is_none_or(valid_worker),
                    "invalid task"
                );
                if let Some(selector) = worker.as_deref().filter(|s| s.starts_with("nexus/")) {
                    let (_, binding) = remote_selector(selector)?;
                    ensure!(
                        binding.is_some() != new_folder.is_some(),
                        "choose an existing workspace or propose a folder"
                    );
                    if let Some(folder) = new_folder {
                        folder.validate()?;
                    }
                } else {
                    ensure!(
                        new_folder.is_none() && permissions.is_none(),
                        "remote worker required"
                    );
                }
            }
            Self::AgentStatus { session } | Self::CancelAgent { session } => {
                ensure!(valid_id(session), "invalid session")
            }
            Self::SendAgentMessage { session, message } => {
                ensure!(valid_id(session) && valid_task(message), "invalid message")
            }
            Self::WaitAgent { sessions } => ensure!(
                (1..=8).contains(&sessions.len())
                    && sessions
                        .iter()
                        .enumerate()
                        .all(|(i, id)| valid_id(id) && !sessions[..i].contains(id)),
                "invalid sessions"
            ),
            Self::EditPrompt {
                preferences,
                reason,
            } => ensure!(
                (1..=6).contains(&preferences.len())
                    && preferences
                        .iter()
                        .enumerate()
                        .all(|(i, p)| PREFERENCES.contains(&p.as_str())
                            && !preferences[..i].contains(p))
                    && !reason.trim().is_empty()
                    && reason.len() <= 256
                    && !reason.chars().any(char::is_control),
                "invalid prompt preferences"
            ),
            Self::WebSearch { query } => ensure!(
                (1..=384).contains(&query.len())
                    && query.split_whitespace().count() <= 75
                    && query.trim() == query
                    && !query.chars().any(char::is_control),
                "invalid query"
            ),
            Self::FetchPage { url } | Self::Browser { url, .. } => {
                ensure!(
                    (1..=1536).contains(&url.len()) && url.bytes().all(|b| b.is_ascii_graphic()),
                    "invalid URL"
                );
                if let Self::Browser { fields, submit, .. } = self {
                    ensure!(
                        fields.len() <= 8 && (!submit || !fields.is_empty()),
                        "invalid form"
                    );
                    for (i, field) in fields.iter().enumerate() {
                        ensure!(
                            (1..=64).contains(&field.name.len())
                                && field
                                    .name
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
                                && field.value.len() <= 256
                                && !field.value.chars().any(char::is_control)
                                && !fields[..i].iter().any(|f| f.name == field.name),
                            "invalid field"
                        );
                    }
                }
            }
            Self::Grep { query, .. } | Self::Search { query, .. } => ensure!(
                (1..=128).contains(&query.len()) && !query.contains(['\r', '\n']),
                "invalid query"
            ),
            Self::Read { start, count, .. } => ensure!(
                *start > 0
                    && (1..=MAX_LINES).contains(count)
                    && start.checked_add(*count).is_some(),
                "invalid range"
            ),
            Self::Create { content, .. } => ensure!(
                content.len() <= 3072 && !content.contains('\0'),
                "invalid file content"
            ),
            Self::EditLines {
                revision, edits, ..
            } => {
                ensure!(
                    revision.len() == 64
                        && revision.bytes().all(|b| b.is_ascii_hexdigit())
                        && (1..=32).contains(&edits.len()),
                    "invalid revision or edit count"
                );
                let mut size = 0;
                for (i, edit) in edits.iter().enumerate() {
                    ensure!(
                        edit.start > 0
                            && edit.start.checked_add(edit.count).is_some()
                            && (edit.count > 0 || !edit.lines.is_empty())
                            && edits[..i].iter().all(|prior| {
                                prior.start != edit.start
                                    && (prior.start + prior.count <= edit.start
                                        || edit.start + edit.count <= prior.start)
                            }),
                        "invalid or overlapping ranges"
                    );
                    for line in &edit.lines {
                        size += line.len() + 1;
                        ensure!(
                            size <= 3072 && !line.contains(['\0', '\r', '\n']),
                            "invalid line"
                        );
                    }
                }
            }
            Self::Patch { before, after, .. } => ensure!(
                !before.is_empty()
                    && before != after
                    && before.len() + after.len() <= 3072
                    && !before.contains('\0')
                    && !after.contains('\0'),
                "invalid replacement"
            ),
            Self::PowerShell { script } | Self::Shell { script } | Self::Sandbox { script } => {
                ensure!(
                !script.trim().is_empty()
                    && script.len() <= 4096
                    && script.chars().all(|c| matches!(c, '\n' | '\t')
                        || (!c.is_control()
                            && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))),
                "invalid command"
            )
            }
            Self::Test { argv } => {
                ensure!(
                    (1..=16).contains(&argv.len())
                        && argv.iter().all(|arg| (1..=128).contains(&arg.len())
                            && !arg.chars().any(char::is_control)),
                    "invalid arguments"
                )
            }
            Self::Range { handle, bytes, .. } => ensure!(
                handle.len() == 36 && (1..=OUTPUT_BYTES).contains(bytes),
                "invalid range"
            ),
            Self::List { .. } => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolRequest {
    pub workspace: String,
    pub action: Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceLine {
    pub number: u32,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub session: String,
    pub run: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentWorker {
    pub worker: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolResult {
    Agents {
        agents: Vec<AgentInfo>,
    },
    Workers {
        workers: Vec<AgentWorker>,
    },
    PromptEdit {
        pending: bool,
    },
    List {
        entries: Vec<String>,
        truncated: bool,
    },
    Grep {
        hits: Vec<GrepHit>,
        truncated: bool,
    },
    Search {
        hit: Option<SourceLine>,
        truncated: bool,
    },
    Read {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_start: Option<u32>,
        lines: Vec<SourceLine>,
        truncated: bool,
    },
    UntrustedSearch {
        hits: Vec<SearchHit>,
    },
    UntrustedPage {
        text: String,
        truncated: bool,
    },
    Applied,
    Output {
        status: String,
        text: String,
        omitted_bytes: usize,
        handle: Option<String>,
    },
    Denied,
}

#[cfg(any(feature = "gateway", feature = "provider"))]
impl ToolResult {
    pub(crate) fn matches(&self, tool: &Tool) -> bool {
        matches!(
            (tool, self),
            (_, Self::Denied)
                | (
                    Tool::ListWorkers {} | Tool::InspectWorker { .. },
                    Self::Workers { .. }
                )
                | (
                    Tool::SpawnAgent { .. }
                        | Tool::SendAgentMessage { .. }
                        | Tool::AgentStatus { .. }
                        | Tool::WaitAgent { .. }
                        | Tool::CancelAgent { .. },
                    Self::Agents { .. }
                )
                | (Tool::List { .. }, Self::List { .. })
                | (Tool::Grep { .. }, Self::Grep { .. })
                | (Tool::Search { .. }, Self::Search { .. })
                | (Tool::Read { .. }, Self::Read { .. })
                | (
                    Tool::Create { .. } | Tool::Patch { .. } | Tool::EditLines { .. },
                    Self::Applied
                )
                | (
                    Tool::Test { .. }
                        | Tool::PowerShell { .. }
                        | Tool::Shell { .. }
                        | Tool::Sandbox { .. }
                        | Tool::Range { .. },
                    Self::Output { .. }
                )
                | (Tool::EditPrompt { .. }, Self::PromptEdit { .. })
                | (Tool::WebSearch { .. }, Self::UntrustedSearch { .. })
                | (
                    Tool::FetchPage { .. } | Tool::Browser { .. },
                    Self::UntrustedPage { .. }
                )
        )
    }
}

pub trait Tools: Send + Sync {
    fn execute(&self, request: &ToolRequest) -> ToolResult;

    // Apply the workspace ceiling even to providers with their own tool list.
    fn allows_tool(&self, _name: &str) -> bool {
        true
    }

    fn test_runners(&self) -> Vec<&str> {
        Vec::new()
    }

    fn prompt_layers(&self) -> String {
        String::new()
    }

    fn command_tool(&self, _name: &str) -> bool {
        false
    }

    // Optional file capabilities must also be present on the selected worker.
    fn file_tool(&self, _name: &str) -> bool {
        false
    }

    fn gateway_tool(&self, _name: &str) -> bool {
        false
    }

    fn supports(&self, effect: Effect) -> bool {
        effect == Effect::Read
    }

    fn decide(&self, request: &ToolRequest) -> Decision {
        if request.action.effect() == Effect::Read {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }

    fn approved(
        &self,
        _: Permit,
        _: &std::sync::atomic::AtomicBool,
        _: std::time::Instant,
    ) -> ToolResult {
        ToolResult::Denied
    }
}

#[cfg(any(feature = "gateway", feature = "provider"))]
pub mod provider;

#[cfg(any(feature = "gateway", feature = "provider", feature = "client"))]
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Usage {
    pub reported_input_tokens: Option<u64>,
    pub reported_output_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub elapsed_ms: u64,
    pub model_calls: u32,
    pub estimated_input_tokens: u64,
    pub estimated_output_tokens: u64,
    pub tool_bytes: u64,
}

#[cfg(any(feature = "gateway", feature = "client"))]
mod chat;
#[cfg(any(feature = "gateway", feature = "client"))]
pub use chat::*;

#[cfg(any(feature = "client", feature = "transport"))]
pub mod device;
