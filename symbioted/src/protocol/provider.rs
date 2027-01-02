//! One operation per private connection, framed by protocol::send/receive.
//! The operator selects the profile before the caller supplies any input.
use super::Usage;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Describe {},
    Prompt { text: String },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Profile { profile: PublicProfile },
    Queued,
    Started,
    Delta { text: String },
    Finished { usage: Usage },
    Error { code: ErrorCode },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    ProfileUnavailable,
    LimitReached,
    InferenceFailed,
    QuotaExhausted,
    Busy,
    Duplicate,
    Revoked,
    SignInRequired,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Subscription {
    OllamaCloud,
    #[serde(rename = "chatgpt")]
    ChatGpt,
}

/// Only these fields may leave the provider. The origin omits the endpoint path.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<Subscription>,
    pub name: String,
    pub model: String,
    pub destination: Destination,
    pub origin: String,
    pub outbound: Outbound,
    pub features: Vec<Feature>,
    pub context_tokens: u64,
    #[serde(default, skip_serializing_if = "zero")]
    pub max_concurrent_requests: u8,
}

fn zero(value: &u8) -> bool {
    *value == 0
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    Local,
    Hosted,
    Tailnet,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Outbound {
    PromptOnly,
    Workspace,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    Read,
    Grep,
    Patch,
    Create,
    Test,
    Host,
    Sandbox,
    WorkerSystem,
    WorkerGpus,
    WorkerNetwork,
    Usage,
    WebSearch,
    FetchPage,
    Browser,
    Images,
    Compact,
    // Native Messages request/stream formatting. Derived from /messages.
    Anthropic,
    // Host-local continuation state across paired inference calls.
    Replay,
}
