//! Only emit a tool after one complete choice, a matching finish reason
//! and the SSE terminator. Never concatenate two separate calls.
use super::Chunk;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Deserialize)]
struct Frame {
    choices: Vec<Choice>,
    usage: Option<Counts>,
    error: Option<serde_json::Value>,
}
#[derive(Deserialize)]
struct Choice {
    index: u32,
    delta: Delta,
    finish_reason: Option<String>,
}
#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    role: Option<String>,
    tool_calls: Option<Vec<Fragment>>,
    function_call: Option<serde_json::Value>,
    refusal: Option<String>,
}
#[derive(Deserialize)]
struct Fragment {
    index: u32,
    id: Option<String>,
    r#type: Option<String>,
    function: Function,
}
#[derive(Deserialize)]
struct Function {
    name: Option<String>,
    arguments: Option<String>,
}
#[derive(Deserialize, serde::Serialize)]
pub struct Counts {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub prompt_tokens_details: Option<Details>,
}
#[derive(Deserialize, serde::Serialize)]
pub struct Details {
    pub cached_tokens: Option<u64>,
}

#[derive(Default)]
pub struct Decoder {
    pub ready: VecDeque<Chunk>,
    data: String,
    finish: Option<String>,
    id: Option<String>,
    name: String,
    arguments: String,
    text: bool,
    usage: bool,
    key: Option<String>,
    tail: String,
}
impl Decoder {
    pub fn new(key: Option<String>) -> Self {
        Self {
            key,
            ..Self::default()
        }
    }

    pub fn line(&mut self, line: &str) -> Result<()> {
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push_str(data.trim_start());
            self.data.push('\n');
            ensure!(self.data.len() <= 65536, "oversize event");
        } else if line.is_empty() && !self.data.is_empty() {
            let data = std::mem::take(&mut self.data);
            if data.trim() == "[DONE]" {
                match self.finish.as_deref() {
                    Some("tool_calls")
                        if !self.text && self.id.is_some() && !self.name.is_empty() =>
                    {
                        let args = self
                            .arguments
                            .trim()
                            .strip_prefix('{')
                            .context("expected arguments object")?;
                        // Preserve duplicate keys for the typed deserializer to reject.
                        let raw =
                            format!("{{\"tool\":{},{}", serde_json::to_string(&self.name)?, args);
                        if let Some(key) = &self.key {
                            let action: crate::protocol::Tool = serde_json::from_str(&raw)?;
                            // Compare the serialized forms so quotes and backslashes
                            // in a credential cannot disguise a tool argument echo.
                            let quoted = serde_json::to_string(key)?;
                            ensure!(
                                !serde_json::to_string(&action)?
                                    .contains(&quoted[1..quoted.len() - 1]),
                                "invalid echo"
                            );
                        }
                        self.ready.push_back(Chunk::ToolJson(raw));
                    }
                    Some("stop")
                        if self.text
                            && self.name.is_empty()
                            && self.id.is_none()
                            && self.arguments.is_empty() =>
                    {
                        self.flush(true)?;
                    }
                    Some("length") => self.ready.push_back(Chunk::Length),
                    _ => anyhow::bail!("invalid finish reason"),
                }
                self.ready.push_back(Chunk::Stop);
            } else {
                let frame: Frame = serde_json::from_str(&data)
                    .map_err(|_| anyhow::anyhow!("invalid model event"))?;
                ensure!(
                    frame.error.is_none() && frame.choices.len() <= 1,
                    "invalid model response"
                );
                if let Some(choice) = frame.choices.into_iter().next() {
                    let delta = choice.delta;
                    ensure!(
                        self.finish.is_none()
                            && choice.index == 0
                            && delta.role.as_deref().is_none_or(|r| r == "assistant")
                            && delta.function_call.is_none()
                            && delta.refusal.is_none(),
                        "unsupported choice"
                    );
                    if let Some(content) = delta.content.filter(|s| !s.is_empty()) {
                        ensure!(
                            self.id.is_none() && self.name.is_empty() && self.arguments.is_empty(),
                            "mixed stream"
                        );
                        self.text = true;
                        self.tail.push_str(&content);
                        self.flush(false)?;
                    }
                    let calls = delta.tool_calls.unwrap_or_default();
                    ensure!(calls.len() <= 1, "parallel calls disabled");
                    for call in calls {
                        ensure!(
                            !self.text
                                && call.index == 0
                                && call.r#type.as_deref().is_none_or(|v| v == "function"),
                            "invalid call"
                        );
                        if let Some(id) = call.id.filter(|v| !v.is_empty()) {
                            ensure!(self.id.is_none() && id.len() <= 256, "duplicate call");
                            self.id = Some(id);
                        }
                        self.name.push_str(&call.function.name.unwrap_or_default());
                        self.arguments
                            .push_str(&call.function.arguments.unwrap_or_default());
                        ensure!(
                            self.name.len() <= 32 && self.arguments.len() <= 4096,
                            "oversize tool"
                        );
                    }
                    self.finish = choice.finish_reason;
                } else {
                    ensure!(frame.usage.is_some(), "missing choice");
                }
                if let Some(usage) = frame.usage {
                    ensure!(self.finish.is_some() && !self.usage, "unexpected usage");
                    self.usage = true;
                    self.ready.push_back(Chunk::Usage(usage));
                }
            }
        } else {
            ensure!(
                line.is_empty()
                    || line.starts_with(':')
                    || line.starts_with("event:")
                    || line.starts_with("id:"),
                "invalid SSE field"
            );
        }
        Ok(())
    }

    fn flush(&mut self, last: bool) -> Result<()> {
        // Hold back possible credential prefixes even across delta boundaries.
        let mut keep = 0;
        if let Some(key) = &self.key {
            ensure!(!self.tail.contains(key), "invalid echo");
            if !last {
                keep = (1..=key.len().min(self.tail.len()))
                    .rev()
                    .find(|&n| self.tail.ends_with(&key[..n]))
                    .unwrap_or(0);
            }
        }
        if self.tail.len() > keep {
            self.ready.push_back(Chunk::Text(
                self.tail.drain(..self.tail.len() - keep).collect(),
            ));
        }
        Ok(())
    }
}
