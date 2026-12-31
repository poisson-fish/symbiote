//! Native Messages adapter. The same validated schema, tool and credential
//! checks apply on both endpoints. A block stop alone never dispatches a tool.
use super::{Chunk, replay::Continuation, sse};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

pub(super) fn render(body: Value) -> Result<Value> {
    let input = body["messages"].as_array().context("missing messages")?;
    let mut messages = Vec::new();
    for m in input.iter().skip(1) {
        messages.push(match m["role"].as_str() {
            Some("assistant") => {
                let mut blocks = Vec::new();
                if let Some(text) = m["content"].as_str() {
                    blocks.push(json!({"type":"text","text":text}));
                }
                let call = &m["tool_calls"][0];
                let function = &call["function"];
                let args: Value = serde_json::from_str(
                    function["arguments"]
                        .as_str()
                        .context("missing arguments")?,
                )?;
                blocks.push(
                    json!({"type":"tool_use","id":call["id"],"name":function["name"],"input":args}),
                );
                json!({"role":"assistant","content":blocks})
            }
            Some("tool") => json!({"role":"user","content":[{"type":"tool_result",
                "tool_use_id":m["tool_call_id"],"content":m["content"]}]}),
            Some("user") if m["content"].is_array() => {
                let data = m["content"][1]["image_url"]["url"]
                    .as_str()
                    .and_then(|v| v.strip_prefix("data:image/png;base64,"))
                    .context("invalid image")?;
                json!({"role":"user","content":[m["content"][0],{"type":"image",
                    "source":{"type":"base64","media_type":"image/png","data":data}}]})
            }
            Some("user") => m.clone(),
            _ => bail!("unsupported role"),
        });
    }
    let mut result = json!({"system":input.first().context("missing system")?["content"],
        "model":body["model"], "messages":messages, "stream":true,
        "max_tokens":body.get("max_tokens").unwrap_or(&body["max_completion_tokens"])});
    if let Some(tools) = body["tools"].as_array() {
        result["tools"] = Value::Array(tools.iter().map(|t|{
            let f=&t["function"];
            json!({"name":f["name"],"description":f["description"],"input_schema":f["parameters"]})
        }).collect());
        result["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
    }
    Ok(result)
}

#[derive(Default)]
pub(super) struct Decoder {
    inner: sse::Decoder,
    data: String,
    index: u64,
    block: Option<&'static str>,
    tool: bool,
    started: bool,
    finish: Option<&'static str>,
    done: bool,
    input: Option<u64>,
    cached: u64,
    output: Option<u64>,
}

impl Decoder {
    pub(super) fn new(key: Option<String>, event_bytes: usize) -> Self {
        Self {
            inner: sse::Decoder::new(key, event_bytes),
            ..Self::default()
        }
    }
    pub(super) fn continuation(&mut self) -> Result<Continuation> {
        self.inner.continuation()
    }
    pub(super) fn next(&mut self) -> Option<Chunk> {
        self.inner.ready.pop_front()
    }
    fn send(&mut self, frame: Value) -> Result<()> {
        self.inner.line(&format!("data: {frame}"))?;
        self.inner.line("")
    }
    fn delta(&mut self, delta: Value) -> Result<()> {
        self.send(json!({"choices":[{"index":0,"delta":delta}]}))
    }
    pub(super) fn line(&mut self, line: &str) -> Result<()> {
        if let Some(data) = line.strip_prefix("data:") {
            self.data.push_str(data.trim_start());
            self.data.push('\n');
            ensure!(self.data.len() <= self.inner.event_bytes, "oversize event");
        } else if line.is_empty() && !self.data.is_empty() {
            let f: Value = serde_json::from_str(&std::mem::take(&mut self.data))
                .map_err(|_| anyhow::anyhow!("invalid Messages event"))?;
            let kind = f["type"].as_str().context("missing event type")?;
            ensure!(
                !self.done && f["error"].is_null(),
                "invalid Messages response"
            );
            if kind == "ping" {
                return Ok(());
            }
            if kind == "message_start" {
                ensure!(
                    !self.started && f["message"]["role"] == "assistant",
                    "invalid message start"
                );
                self.started = true;
                let usage = &f["message"]["usage"];
                self.cached = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                let created = usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                self.input = usage["input_tokens"]
                    .as_u64()
                    .map(|n| n.saturating_add(self.cached).saturating_add(created));
                return Ok(());
            }
            ensure!(
                self.started && (self.finish.is_none() || kind == "message_stop"),
                "invalid Messages sequence"
            );
            if kind.starts_with("content_block_") {
                ensure!(
                    f["index"].as_u64() == Some(self.index),
                    "invalid block index"
                );
            }
            match kind {
                "content_block_start" => {
                    ensure!(
                        self.block.is_none() && !self.tool,
                        "parallel blocks disabled"
                    );
                    let b = &f["content_block"];
                    match b["type"].as_str() {
                        Some("text") => {
                            self.block = Some("text_delta");
                            self.delta(
                                json!({"content":b["text"].as_str().context("missing text")?}),
                            )?;
                        }
                        Some("tool_use") => {
                            ensure!(
                                b["input"] == json!({}) && b["name"].is_string(),
                                "invalid tool start"
                            );
                            self.block = Some("input_json_delta");
                            self.tool = true;
                            self.delta(json!({"tool_calls":[{"index":0,"id":b["id"],"function":{"name":b["name"]}}]}))?;
                        }
                        _ => bail!("unsupported Messages block"),
                    }
                }
                "content_block_delta" => {
                    let d = &f["delta"];
                    ensure!(
                        self.block.is_some() && d["type"].as_str() == self.block,
                        "wrong block delta"
                    );
                    if self.tool {
                        let args = d["partial_json"].as_str().context("invalid input")?;
                        self.delta(
                            json!({"tool_calls":[{"index":0,"function":{"arguments":args}}]}),
                        )?;
                    } else {
                        self.delta(json!({"content":d["text"].as_str().context("invalid text")?}))?;
                    }
                }
                "content_block_stop" => {
                    ensure!(self.block.take().is_some(), "unexpected block stop");
                    self.index += 1;
                }
                "message_delta" => {
                    ensure!(self.block.is_none(), "unfinished block");
                    self.finish = Some(match f["delta"]["stop_reason"].as_str() {
                        Some("tool_use") if self.tool => "tool_calls",
                        Some("end_turn" | "stop_sequence") if !self.tool => "stop",
                        Some("max_tokens") => "length",
                        _ => bail!("invalid Messages finish"),
                    });
                    self.output = f["usage"]["output_tokens"].as_u64();
                }
                "message_stop" => {
                    let reason = self.finish.context("missing Messages finish")?;
                    self.done = true;
                    self.send(json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}))?;
                    if let (Some(input), Some(output)) = (self.input, self.output) {
                        self.send(json!({"choices":[],"usage":{"prompt_tokens":input,"completion_tokens":output,
                            "prompt_tokens_details":{"cached_tokens":self.cached}}}))?;
                    }
                    self.inner.line("data: [DONE]")?;
                    self.inner.line("")?;
                }
                _ => bail!("unsupported Messages event"),
            }
        } else {
            ensure!(
                line.is_empty() || line.starts_with("event:") || line.starts_with(':'),
                "invalid SSE field"
            );
        }
        Ok(())
    }
}
