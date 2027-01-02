//! Worker policy and the in-process, single-owner capability. No wire type
//! grants permission. Only the gateway can mint a permit after a decision.
use super::{Tool, ToolRequest};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Write,
    Execute,
    Disclose,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub revision: String,
    pub policy: String,
    pub detail: String,
}

pub enum Decision {
    Allow,
    Deny,
    Approval(Review),
    Independent,
}

pub struct Permit {
    pub(crate) request: ToolRequest,
    pub(crate) review: Review,
    pub(crate) expires: Instant,
}

impl Permit {
    pub fn request(&self) -> &ToolRequest {
        &self.request
    }

    pub fn valid(&self, review: &Review, cancel: &AtomicBool) -> bool {
        !cancel.load(Ordering::Acquire) && self.expires > Instant::now() && &self.review == review
    }
}

impl Tool {
    pub fn effect(&self) -> Effect {
        match self {
            Self::WebSearch { .. } | Self::FetchPage { .. } | Self::Browser { .. } => {
                Effect::Disclose
            }
            Self::EditPrompt { .. }
            | Self::Create { .. }
            | Self::EditLines { .. }
            | Self::Patch { .. } => Effect::Write,
            Self::SpawnAgent { .. }
            | Self::SendAgentMessage { .. }
            | Self::CancelAgent { .. }
            | Self::PowerShell { .. }
            | Self::Shell { .. }
            | Self::Sandbox { .. }
            | Self::Test { .. } => Effect::Execute,
            _ => Effect::Read,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::ListWorkers {} => "list_workers",
            Self::InspectWorker { .. } => "inspect_worker",
            Self::SpawnAgent { .. } => "spawn_agent",
            Self::AgentStatus { .. } => "agent_status",
            Self::SendAgentMessage { .. } => "send_agent_message",
            Self::WaitAgent { .. } => "wait_agent",
            Self::CancelAgent { .. } => "cancel_agent",
            Self::EditPrompt { .. } => "edit_prompt",
            Self::WebSearch { .. } => "web_search",
            Self::FetchPage { .. } => "fetch_page",
            Self::Browser { .. } => "browser",
            Self::List { .. } => "list",
            Self::Grep { .. } => "grep",
            Self::Search { .. } => "search",
            Self::Read { .. } => "read",
            Self::Range { .. } => "range",
            Self::Create { .. } => "create",
            Self::EditLines { .. } => "edit_lines",
            Self::Patch { .. } => "patch",
            Self::Test { .. } => "test",
            Self::PowerShell { .. } => "powershell",
            Self::Shell { .. } => "shell",
            Self::Sandbox { .. } => "sandbox",
        }
    }
}
