//! Only emit a tool after one complete choice, a matching finish reason
//! and the SSE terminator. Never concatenate two separate calls.
use super::{Chunk, replay::Continuation};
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
    reasoning_content: Option<String>,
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
    extra_content: Option<ExtraContent>,
}
// Only replay explicitly supported vendor keys. Never forward arbitrary
// metadata or the surrounding response object.
#[derive(Deserialize)]
struct ExtraContent {
    google: Option<Google>,
}
#[derive(Deserialize)]
struct Google {
    thought_signature: Option<String>,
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
    pub(super) event_bytes: usize,
    pub ready: VecDeque<Chunk>,
    data: String,
    finish: Option<String>,
    id: Option<String>,
    reasoning: Option<String>,
    signature: Option<String>,
    name: String,
    arguments: String,
    text: bool,
    tool_started: bool,
    usage: bool,
    key: Option<String>,
    tail: String,
}
impl Decoder {
    pub fn new(key: Option<String>, event_bytes: usize) -> Self {
        Self {
            event_bytes,
            key,
            ..Self::default()
        }
    }

    pub(super) fn continuation(&mut self) -> Result<Continuation> {
        let id = self.id.take().context("missing call id")?;
        if let Some(key) = &self.key {
            for part in [Some(&id), self.reasoning.as_ref(), self.signature.as_ref()]
                .into_iter()
                .flatten()
            {
                ensure!(!part.contains(key), "invalid echo");
            }
        }
        Ok(Continuation {
            id,
            arguments: Some(std::mem::take(&mut self.arguments)),
            reasoning: self.reasoning.take(),
            signature: self.signature.take(),
            ..Continuation::default()
        })
    }

    // Responses streams have a typed terminal event. An interrupted stream
    // or a late plan-limit error must never count as a completed answer.
    pub fn response_line(&mut self, line: &str) -> Result<()> {
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push_str(data.trim_start());
            self.data.push('\n');
            ensure!(self.data.len() <= self.event_bytes, "oversize event");
        } else if line.is_empty() && !self.data.is_empty() {
            let data = std::mem::take(&mut self.data);
            let frame: serde_json::Value = serde_json::from_str(&data)?;
            match frame["type"].as_str() {
                Some("response.output_text.delta" | "response.refusal.delta") => {
                    let text = frame["delta"].as_str().context("invalid delta")?;
                    self.text |= !text.is_empty();
                    self.tail.push_str(text);
                    self.flush(false)?;
                }
                Some("response.completed") => {
                    let result = &frame["response"];
                    ensure!(
                        self.text && result["status"] == "completed" && result["error"].is_null(),
                        "invalid completion"
                    );
                    self.flush(true)?;
                    let usage = &result["usage"];
                    if let (Some(input), Some(output)) = (
                        usage["input_tokens"].as_u64(),
                        usage["output_tokens"].as_u64(),
                    ) {
                        self.ready.push_back(Chunk::Usage(Counts {
                            prompt_tokens: input,
                            completion_tokens: output,
                            prompt_tokens_details: Some(Details {
                                cached_tokens: usage["input_tokens_details"]["cached_tokens"]
                                    .as_u64(),
                            }),
                        }));
                    }
                    self.ready.push_back(Chunk::Stop);
                }
                Some(
                    "error" | "response.failed" | "response.incomplete" | "response.cancelled",
                )
                | None => anyhow::bail!("ChatGPT request did not complete"),
                Some(_) => {}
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

    pub fn line(&mut self, line: &str) -> Result<()> {
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push_str(data.trim_start());
            self.data.push('\n');
            ensure!(self.data.len() <= self.event_bytes, "oversize event");
        } else if line.is_empty() && !self.data.is_empty() {
            let data = std::mem::take(&mut self.data);
            if data.trim() == "[DONE]" {
                match self.finish.as_deref() {
                    Some("tool_calls") if self.id.is_some() && !self.name.is_empty() => {
                        let args = self
                            .arguments
                            .trim()
                            .strip_prefix('{')
                            .context("expected arguments object")?;
                        // Preserve duplicate keys for the typed deserializer to reject.
                        let separator = if args.trim() == "}" { "" } else { "," };
                        let raw = format!(
                            "{{\"tool\":{}{separator}{}",
                            serde_json::to_string(&self.name)?,
                            args
                        );
                        if let Some(key) = &self.key {
                            let action: crate::protocol::Tool = serde_json::from_str(&raw)
                                .map_err(|_| anyhow::anyhow!("invalid model tool call"))?;
                            // Compare the serialized forms so quotes and backslashes
                            // in a credential cannot disguise a tool argument echo.
                            let quoted = serde_json::to_string(key)?;
                            ensure!(
                                !serde_json::to_string(&action)?
                                    .contains(&quoted[1..quoted.len() - 1]),
                                "invalid echo"
                            );
                        }
                        // A provider may narrate before its structured call. Finish
                        // the public text (including any held credential prefix)
                        // before handing the call to the completion policy.
                        self.flush(true)?;
                        self.ready.push_back(Chunk::ToolJson(raw));
                    }
                    Some("stop") if self.text && !self.tool_started => {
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
                    if let Some(part) = delta.reasoning_content {
                        let value = self.reasoning.get_or_insert_with(String::new);
                        ensure!(
                            value.len() + part.len() <= self.event_bytes,
                            "oversize continuation"
                        );
                        value.push_str(&part);
                    }
                    if let Some(content) = delta.content.filter(|s| !s.is_empty()) {
                        ensure!(!self.tool_started, "text after tool fragment");
                        self.text = true;
                        self.tail.push_str(&content);
                        self.flush(false)?;
                    }
                    let calls = delta.tool_calls.unwrap_or_default();
                    ensure!(calls.len() <= 1, "parallel calls disabled");
                    for call in calls {
                        ensure!(
                            call.index == 0
                                && call.r#type.as_deref().is_none_or(|v| v == "function"),
                            "invalid call"
                        );
                        self.tool_started = true;
                        if let Some(value) = call
                            .extra_content
                            .and_then(|x| x.google)
                            .and_then(|x| x.thought_signature)
                        {
                            ensure!(
                                self.signature.is_none() && (1..=65536).contains(&value.len()),
                                "invalid signature"
                            );
                            self.signature = Some(value);
                        }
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

#[cfg(test)]
mod responses_tests {
    use super::*;
    use serde_json::{Value, json};

    fn delta(decoder: &mut Decoder, delta: Value, finish: Option<&str>) -> Result<()> {
        let frame = json!({"choices":[{"index":0, "delta":delta, "finish_reason":finish}]});
        decoder.line(&format!("data: {frame}"))?;
        decoder.line("")
    }

    #[test]
    fn preamble_and_tool_stay_separate_until_the_terminator() -> Result<()> {
        let mut d = Decoder::new(Some("secret".into()), 131072);
        delta(
            &mut d,
            json!({"reasoning":"ignored","reasoning_content":"ignored"}),
            None,
        )?;
        assert!(d.ready.is_empty());
        delta(&mut d, json!({"content":"Checking sources"}), None)?;
        assert!(matches!(d.ready.pop_front(), Some(Chunk::Text(t)) if t=="Checking source"));
        let call = json!({"index":0,"id":"abc","type":"function",
            "function":{"name":"list","arguments":r#"{"path":"."}"#}});
        delta(&mut d, json!({"tool_calls":[call]}), Some("tool_calls"))?;
        assert!(d.ready.is_empty());
        d.line("data: [DONE]")?;
        d.line("")?;
        assert!(matches!(d.ready.pop_front(), Some(Chunk::Text(t)) if t=="s"));
        assert!(
            matches!(d.ready.pop_front(), Some(Chunk::ToolJson(t)) if t==r#"{"tool":"list","path":"."}"#)
        );
        assert!(matches!(d.ready.pop_front(), Some(Chunk::Stop)));
        Ok(())
    }

    #[test]
    fn continuation_metadata_never_echoes_credentials_or_unknown_fields() -> Result<()> {
        for (id, reasoning, signature) in [
            ("secret", "private", "signature"),
            ("id", "secret", "signature"),
            ("id", "private", "secret"),
        ] {
            let mut d = Decoder::new(Some("secret".into()), 131072);
            delta(&mut d, json!({"reasoning_content":&reasoning[..3]}), None)?;
            let call = json!({"index":0,"id":id,"type":"function",
                "function":{"name":"list","arguments":r#"{"path":"."}"#},
                "extra_content":{"google":{"thought_signature":signature}}});
            delta(
                &mut d,
                json!({"reasoning_content":&reasoning[3..],"tool_calls":[call]}),
                Some("tool_calls"),
            )?;
            d.line("data: [DONE]")?;
            d.line("")?;
            assert!(d.continuation().is_err());
            assert!(d.ready.iter().all(
                |t| matches!(t, Chunk::ToolJson(raw) if raw==r#"{"tool":"list","path":"."}"#)
                    || matches!(t, Chunk::Stop)
            ));
        }
        let mut d = Decoder::new(None, 131072);
        let fragment = json!({"index":0,"function":{},"extra_content":{"google":{"thought_signature":"signed"}}});
        delta(&mut d, json!({"tool_calls":[fragment]}), None)?;
        assert!(delta(&mut d, json!({"tool_calls":[fragment]}), Some("tool_calls")).is_err());
        assert!(d.ready.is_empty());
        Ok(())
    }

    #[test]
    fn preamble_cannot_authorize_interleaved_parallel_or_unfinished_calls() -> Result<()> {
        let call = json!({"index":0,"id":"abc","type":"function",
            "function":{"name":"list","arguments":r#"{"path":"."}"#}});
        for invalid in [
            json!({"content":"extra"}),
            json!({"tool_calls":[call]}),
            json!({"tool_calls":[call,call]}),
            json!({"tool_calls":[{"index":1,"function":{}}]}),
        ] {
            let mut d = Decoder::new(None, 131072);
            delta(&mut d, json!({"content":"Checking"}), None)?;
            delta(&mut d, json!({"tool_calls":[call]}), None)?;
            assert!(delta(&mut d, invalid, Some("tool_calls")).is_err());
            assert!(d.ready.iter().all(|c| matches!(c, Chunk::Text(_))));
        }
        let mut d = Decoder::new(None, 131072);
        delta(
            &mut d,
            json!({"content":"Checking","tool_calls":[call]}),
            Some("stop"),
        )?;
        d.line("data: [DONE]")?;
        assert!(d.line("").is_err());
        assert!(d.ready.iter().all(|c| matches!(c, Chunk::Text(_))));
        Ok(())
    }

    #[test]
    fn responses_need_completed_and_protect_split_token_echoes() -> Result<()> {
        let mut decoder = Decoder::new(Some("secret".into()), 131072);
        let event = |d: &mut Decoder, json: &str| -> Result<()> {
            d.response_line(&format!("data: {json}"))?;
            d.response_line("")
        };
        event(
            &mut decoder,
            r#"{"type":"response.output_text.delta","delta":"Hello"}"#,
        )?;
        assert!(matches!(decoder.ready.pop_front(),Some(Chunk::Text(t)) if t=="Hello"));
        assert!(decoder.ready.is_empty());
        event(
            &mut decoder,
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":9,"output_tokens":2}}}"#,
        )?;
        assert!(matches!(decoder.ready.pop_front(),Some(Chunk::Usage(c)) if c.prompt_tokens==9));
        assert!(matches!(decoder.ready.pop_front(), Some(Chunk::Stop)));
        for op in ["response.failed", "response.incomplete", "error"] {
            let mut d = Decoder::new(None, 131072);
            assert!(event(&mut d, &format!(r#"{{"type":"{op}"}}"#)).is_err());
            assert!(d.ready.is_empty());
        }
        event(
            &mut decoder,
            r#"{"type":"response.output_text.delta","delta":"sec"}"#,
        )?;
        assert!(decoder.ready.is_empty());
        assert!(
            event(
                &mut decoder,
                r#"{"type":"response.output_text.delta","delta":"ret"}"#
            )
            .is_err()
        );
        Ok(())
    }
}
