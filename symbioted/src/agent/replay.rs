//! Private, in-memory continuation material for one model run. Only the
//! inference host can populate these fields. They are never protocol types.
use super::ModelRequest;
use crate::protocol::Tool;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Continuation {
    pub id: String,
    pub arguments: Option<String>,
    pub reasoning: Option<String>,
    pub signature: Option<String>,
    pub preamble: String,
}

impl Continuation {
    fn needs_full_history(&self) -> bool {
        self.signature.is_some() || self.reasoning.is_some()
    }
}

struct Entry {
    action: Tool,
    metadata: Continuation,
}

#[derive(Default)]
struct State {
    target: Option<[u8; 32]>,
    entries: Vec<Entry>,
    bytes: usize,
}

/// Instantiate per turn. A paired publisher may lend this to newly loaded
/// adapters for the same authenticated run, never to a different destination.
#[derive(Clone, Default)]
pub(crate) struct ReplayStore(Arc<Mutex<State>>);

pub(super) fn target(scope: &str, request: &ModelRequest) -> [u8; 32] {
    Sha256::new()
        .chain_update(scope)
        .chain_update([0])
        .chain_update(&request.user)
        .finalize()
        .into()
}

impl ReplayStore {
    #[cfg(any(feature = "gateway", feature = "remote-provider"))]
    pub(crate) fn overhead_bytes(&self) -> usize {
        self.0.lock().unwrap().bytes
    }

    #[cfg(feature = "gateway")]
    pub(super) fn can_trim(&self) -> bool {
        !self
            .0
            .lock()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.metadata.needs_full_history())
    }

    pub(super) fn record(
        &self,
        scope: [u8; 32],
        step: usize,
        raw: &str,
        metadata: Continuation,
        messages: bool,
    ) -> Result<()> {
        let action: Tool =
            serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("invalid model tool call"))?;
        // A locally rejected argument set never becomes replay history.
        if action.validate().is_err() {
            return Ok(());
        }
        let mut state = self.0.lock().unwrap();
        ensure!(
            step == state.entries.len() && step < 32 && state.target.is_none_or(|v| v == scope),
            "unexpected continuation"
        );
        ensure!(
            !metadata.id.is_empty()
                && metadata.id.len() <= 256
                && !metadata.id.chars().any(char::is_control),
            "invalid vendor id"
        );
        let size = |metadata: Option<&Continuation>| -> Result<usize> {
            let (message, id) = assistant(&action, step, metadata)?;
            // The native Messages protocol represents the preamble as a
            // separate text block and arguments as an object. Compare
            // equivalent assistant/result pairs in the actual dialect.
            if messages {
                let body = super::anthropic::render(json!({"messages":[
                    {"role":"system","content":""},
                    message,
                    {"role":"tool","tool_call_id":id,"content":""}
                ]}))?;
                Ok(serde_json::to_vec(&body)?.len())
            } else {
                Ok(serde_json::to_vec(&message)?.len() + serde_json::to_vec(&id)?.len())
            }
        };
        let extra = size(Some(&metadata))?.saturating_sub(size(None)?);
        ensure!(
            state.bytes + extra <= 256 * 1024,
            "continuation limit reached"
        );
        state.bytes += extra;
        state.target = Some(scope);
        state.entries.push(Entry { action, metadata });
        Ok(())
    }

    // A terminal answer may have dropped old file reads to fit the budget.
    // Match backward so the last matching call always keeps its own ID.
    pub(super) fn messages(
        &self,
        scope: [u8; 32],
        request: &ModelRequest,
    ) -> Result<Vec<(Value, String)>> {
        let state = self.0.lock().unwrap();
        ensure!(
            state.target.is_none_or(|v| v == scope),
            "different continuation target"
        );
        let compact = request.tools.is_empty()
            && !state
                .entries
                .iter()
                .any(|e| e.metadata.needs_full_history());
        let mut entries = state.entries.iter().enumerate().rev();
        let mut messages = Vec::with_capacity(request.observations.len());
        for observation in request.observations.iter().rev() {
            loop {
                let (index, entry) = entries.next().context("missing continuation")?;
                if entry.action == observation.action {
                    messages.push(assistant(&entry.action, index, Some(&entry.metadata))?);
                    break;
                }
                ensure!(
                    compact && can_omit(&entry.action),
                    "mismatched continuation"
                );
            }
        }
        ensure!(
            entries.all(|(_, e)| compact && can_omit(&e.action)),
            "incomplete continuation"
        );
        messages.reverse();
        Ok(messages)
    }
}

fn can_omit(action: &Tool) -> bool {
    matches!(
        action,
        Tool::List { .. } | Tool::Grep { .. } | Tool::Search { .. } | Tool::Read { .. }
    )
}

pub(super) fn assistant(
    action: &Tool,
    step: usize,
    metadata: Option<&Continuation>,
) -> Result<(Value, String)> {
    let mut args = serde_json::to_value(action)?;
    let name = args.as_object_mut().unwrap().remove("tool").unwrap();
    let id = metadata.map_or_else(|| format!("step_{step}"), |m| m.id.clone());
    let arguments = metadata
        .and_then(|m| m.arguments.clone())
        .unwrap_or_else(|| args.to_string());
    let mut message = json!({"role":"assistant","tool_calls":[{"id":id,"type":"function",
        "function":{"name":name,"arguments":arguments}}]});
    if let Some(m) = metadata {
        if !m.preamble.is_empty() {
            message["content"] = json!(m.preamble);
        }
        if let Some(value) = &m.reasoning {
            message["reasoning_content"] = json!(value);
        }
        if let Some(signature) = &m.signature {
            message["tool_calls"][0]["extra_content"] =
                json!({"google":{"thought_signature":signature}});
        }
    }
    Ok((message, id))
}
