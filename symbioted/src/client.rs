//! Web and native session state. The DOM adapter deals only in text and explicit
//! controls. Neither transcript content nor a replayed action grants consent.
use crate::{
    metadata::WorkerQuery,
    protocol::{self, *},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

#[derive(Default)]
pub struct Session {
    id: Option<SessionId>,
    after: u64,
    run: Option<RunId>,
    ready: bool,
    pending: Option<CallId>,
    reviewed: Option<String>,
}

fn frame(raw: &str) -> Result<Reply> {
    let mut input = raw.as_bytes();
    let reply = protocol::receive(&mut input)?.context("empty")?;
    ensure!(input.is_empty(), "trailing bytes");
    Ok(reply)
}

fn command(cmd: Command) -> Result<Value> {
    let mut bytes = vec![];
    protocol::send(&mut bytes, &cmd)?;
    Ok(json!({"command":String::from_utf8(bytes)?}))
}

// Keep layout newlines, escape other terminal and bidirectional controls.
fn plain(s: &str) -> String {
    let mut text = String::new();
    for c in s.chars() {
        if (c.is_control() && c != '\n')
            || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            text.extend(c.escape_unicode());
        } else {
            text.push(c);
        }
    }
    text
}

impl Session {
    pub fn handle(&mut self, input: Value) -> Result<Value> {
        let field = |key: &str| input[key].as_str().context("missing field");
        match field("op")? {
            "open" => {
                *self = Self {
                    id: Some(field("id")?.parse()?),
                    ..Self::default()
                };
                Ok(json!({}))
            }
            "disconnect" => {
                self.ready = false;
                self.clear();
                Ok(json!({"after":self.after}))
            }
            "event" => self.receive(frame(field("data")?)?),
            "cancel" if self.ready => command(Command::Cancel {
                session: self.id.context("missing session")?,
                run: self.run.context("inactive")?,
            }),
            "agents" if self.ready => {
                if let Some(data) = input["data"].as_str() {
                    let Reply::Agents { mut agents } = frame(data)? else {
                        bail!("invalid agent list")
                    };
                    for item in &mut agents {
                        item.summary = plain(&item.summary);
                    }
                    Ok(json!({"agents":agents}))
                } else {
                    command(Command::Agents {
                        session: self.id.context("missing session")?,
                    })
                }
            }
            "inspect" if self.ready => {
                let query = WorkerQuery {
                    worker: field("worker")?.into(),
                    sections: [field("section")?.parse().map_err(anyhow::Error::msg)?].into(),
                };
                if let Some(data) = input["data"].as_str() {
                    let Reply::Metadata { report } = frame(data)? else {
                        bail!("not shared")
                    };
                    ensure!(report.matches(&query), "wrong report");
                    Ok(json!({"timestamp": report.sampled_at_unix_ms,
                        "text":plain(&serde_json::to_string_pretty(&serde_json::to_value(report)?[field("section")?])?)}))
                } else {
                    command(Command::Inspect { query })
                }
            }
            "review" | "decide" if self.ready => {
                let raw = field("data")?;
                let Reply::Approval {
                    session,
                    run,
                    call,
                    action,
                    review,
                    handoff,
                    expires_ms,
                } = frame(raw)?
                else {
                    bail!("no proposal")
                };
                ensure!(
                    self.id == Some(session)
                        && self.run == Some(run)
                        && self.pending == Some(call)
                        && input["now"].as_u64().context("missing time")? < expires_ms,
                    "stale"
                );
                action.validate()?;
                ensure!(
                    matches!(action, Tool::SpawnAgent { .. }) == handoff.is_some(),
                    "unexpected handoff"
                );
                if input["op"] == "review" {
                    if let Some(h) = handoff.as_ref() {
                        ensure!(
                            HandoffReview::propose(
                                &action,
                                h.machine,
                                h.machine_label.clone(),
                                h.provider.clone(),
                                h.workspaces.clone(),
                                h.new_folder
                            )? == **h,
                            "invalid suggestion"
                        );
                    }
                    // Show the actual typed vector, separate from the
                    // worker-supplied description of its execution limits.
                    let (limits, detail) = match &action {
                        Tool::PowerShell { script }
                        | Tool::Shell { script }
                        | Tool::Sandbox { script } => (plain(&review.detail), plain(script)),
                        Tool::Test { argv } => {
                            let compact = serde_json::to_string(argv)?;
                            let limits = review
                                .detail
                                .strip_suffix(&compact)
                                .unwrap_or(&review.detail);
                            let args = argv
                                .iter()
                                .map(serde_json::to_string)
                                .collect::<Result<Vec<_>, _>>()?;
                            (
                                plain(limits.trim_end()),
                                plain(&format!("[{}]", args.join(", "))),
                            )
                        }
                        Tool::Create { path, .. }
                        | Tool::EditLines { path, .. }
                        | Tool::Patch { path, .. } => (plain(path), plain(&review.detail)),
                        Tool::SpawnAgent { task, .. } => (plain(&review.detail), plain(task)),
                        Tool::WebSearch { .. }
                        | Tool::FetchPage { .. }
                        | Tool::Browser { .. }
                        | Tool::EditPrompt { .. } => (
                            plain(&review.detail),
                            plain(&serde_json::to_string_pretty(&action)?),
                        ),
                        _ => bail!("not reviewable"),
                    };
                    self.reviewed = Some(raw.into());
                    let mut out = json!({"tool":action.name(),"call":call,"expires":expires_ms,
                        "revision":plain(&review.revision),"policy":plain(&review.policy),
                        "detail":detail,"limits":limits,"arguments":plain(&serde_json::to_string_pretty(&action)?)});
                    if handoff.is_some() {
                        out["handoff"] = json!(handoff);
                    }
                    return Ok(out);
                }
                ensure!(self.reviewed.as_deref() == Some(raw), "review changed");
                let approve = input["approve"].as_bool().context("missing decision")?;
                let chosen = if let (true, Some(review)) = (approve, handoff) {
                    let config: HandoffConfig = serde_json::from_value(input["handoff"].clone())?;
                    review.validate(&config)?;
                    Some(Box::new(config))
                } else {
                    ensure!(input["handoff"].is_null(), "unexpected handoff");
                    None
                };
                self.clear();
                let mut out = command(Command::Decide {
                    session,
                    run,
                    call,
                    approve,
                    handoff: chosen,
                })?;
                out["revision"] = json!(review.revision);
                Ok(out)
            }
            _ => bail!("unavailable"),
        }
    }

    fn clear(&mut self) {
        self.pending = None;
        self.reviewed = None;
    }

    fn receive(&mut self, reply: Reply) -> Result<Value> {
        match reply {
            Reply::Ready => {
                self.ready = true;
                Ok(json!({"ready":true,"active":self.run.is_some()}))
            }
            Reply::MetadataUnavailable => Ok(json!({"clearReport":true})),
            Reply::Approval {
                session, run, call, ..
            } if self.ready && self.id == Some(session) && self.run == Some(run) => {
                self.clear();
                self.pending = Some(call);
                Ok(json!({"refresh":true}))
            }
            Reply::Event(event) => {
                ensure!(self.id == Some(event.session), "wrong session");
                if event.sequence <= self.after {
                    return Ok(json!({}));
                }
                ensure!(event.sequence == self.after + 1, "gap");
                let call = match &event.kind {
                    EventKind::Action { call, .. }
                    | EventKind::ToolStarted { call, .. }
                    | EventKind::ToolFinished { call, .. } => Some(*call),
                    _ => None,
                };
                let mut metrics = None;
                let mut file_title = None;
                let (label, text) = match event.kind {
                    EventKind::User { text, .. } => {
                        self.clear();
                        self.run = Some(event.run);
                        ("Request", text)
                    }
                    EventKind::Delta { text } => ("Assistant", text),
                    EventKind::Notice { message } => ("Notice", message),
                    EventKind::Action { effect, .. } => ("Action", format!("{effect:?} requested")),
                    EventKind::ToolStarted { action, .. } => {
                        ("Tool", serde_json::to_string(&action)?)
                    }
                    EventKind::ToolFinished {
                        result,
                        file: Some(file),
                        ..
                    } => {
                        self.clear();
                        file_title = Some(plain(&file.summary));
                        ("Result", file.detail(&result))
                    }
                    EventKind::ToolFinished { result, .. } => {
                        self.clear();
                        let text = match result {
                            ToolResult::Output {
                                status,
                                text,
                                omitted_bytes,
                                ..
                            } => format!("{status} · {omitted_bytes} bytes omitted\n{text}"),
                            _ => serde_json::to_string_pretty(&result)?,
                        };
                        ("Result", text)
                    }
                    EventKind::Finished { reason, usage } => {
                        metrics = Some(usage);
                        self.clear();
                        self.run = None;
                        (
                            "Run",
                            format!(
                                "{reason:?} · {} model calls · {} ms",
                                usage.model_calls, usage.elapsed_ms
                            ),
                        )
                    }
                };
                self.after = event.sequence;
                let mut row = json!({"sequence":self.after,"run":event.run,"call":call,"label":label,"text":plain(&text),
                    "active":self.run.is_some(),"clearReview":self.pending.is_none()});
                if let Some(summary) = file_title {
                    row["fileTitle"] = json!(summary);
                }
                if let Some(usage) = metrics {
                    row["usage"] = json!(usage);
                }
                Ok(row)
            }
            _ => bail!("unexpected reply"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-0000-0000-000000000001";
    const RUN: &str = "00000000-0000-0000-0000-000000000002";
    const CALL: &str = "00000000-0000-0000-0000-000000000003";

    fn wire(body: Value) -> String {
        json!({"version":1,"body":body}).to_string() + "\n"
    }

    fn active() -> Result<Session> {
        let mut session = Session::default();
        session.handle(json!({"op":"open","id":ID}))?;
        session.receive(frame(&wire(
            json!({"type":"event","session":ID,"run":RUN,"sequence":1,
            "kind":{"type":"user","request":ID,"text":"run"}}),
        ))?)?;
        session.receive(Reply::Ready)?;
        Ok(session)
    }

    #[test]
    fn replay_and_untrusted_text_cannot_make_controls() -> Result<()> {
        let mut s = active()?;
        let delta = |seq| {
            json!({"op":"event","data":wire(json!({"type":"event","session":ID,"run":RUN,
            "sequence":seq,"kind":{"type":"delta","text":"<button>Allow</button>\u{1b}\u{202e}"}}))})
        };
        assert!(s.handle(delta(3)).is_err());
        let row = s.handle(delta(2))?;
        assert_eq!(row["label"], "Assistant");
        assert_eq!(row["text"], "<button>Allow</button>\\u{1b}\\u{202e}");
        assert!(row.get("refresh").is_none());
        assert_eq!(s.handle(delta(2))?, json!({}));
        assert_eq!(s.handle(json!({"op":"disconnect"}))?["after"], 2);
        assert!(s.handle(json!({"op":"cancel"})).is_err());
        Ok(())
    }

    #[test]
    fn handoff_requires_explicit_parameters_and_preserves_reviewed_edits() -> Result<()> {
        let mut session = active()?;
        let task = "Review the server";
        let worker = format!("nexus/{ID}");
        let read = json!({"patch":false,"test":false,"host":false});
        let all = json!({"patch":true,"test":true,"host":true});
        let binding = "b".repeat(32);
        let body = json!({"type":"approval","session":ID,"run":RUN,"call":CALL,
            "action":{"tool":"spawn_agent","worker":worker,"task":task,"new_folder":{"name":"work"}},
            "expires_ms":1000,"review":{"revision":"abc","policy":"handoff","detail":"review"},
            "handoff":{"machine":ID,"machine_label":"Laptop",
                "provider":{"publisher":RUN,"profile":"web-shared","revision":"a".repeat(64)},
                "workspaces":[{"binding":binding,"label":"Server","permissions":all}],
                "new_folder":read,
                "suggested":{"task":task,"workspace":{"kind":"new_folder","parent":"","name":"work"},"permissions":read}}});
        let data = wire(body.clone());
        session.receive(frame(&data)?)?;
        let review = |body| json!({"op":"review","data":wire(body),"now":1});
        let mut forged = body.clone();
        forged["handoff"]["suggested"]["permissions"]["host"] = json!(true);
        assert!(session.handle(review(forged)).is_err());
        let ui = session.handle(review(body.clone()))?;
        assert_eq!(ui["handoff"], body["handoff"]);
        let decide = |config: Value| json!({"op":"decide","approve":true,"data":data,"now":2,"handoff":config});
        assert!(session.handle(decide(Value::Null)).is_err());
        let mut config = ui["handoff"]["suggested"].clone();
        config["permissions"] = all;
        assert!(session.handle(decide(config.clone())).is_err());
        config["workspace"] = json!({"kind":"existing","binding":binding});
        config["task"] = json!("Implement the server");
        config["machine"] = json!(RUN);
        assert!(session.handle(decide(config.clone())).is_err());
        config.as_object_mut().unwrap().remove("machine");
        let output = session.handle(decide(config.clone()))?;
        assert_eq!(output["revision"], "abc");
        let input = output["command"].as_str().unwrap();
        let cmd: Command = protocol::receive(&mut input.as_bytes())?.unwrap();
        assert!(
            matches!(cmd,Command::Decide{approve:true, handoff:Some(choice),..} if json!(choice)==config)
        );
        assert!(session.handle(decide(config)).is_err());
        Ok(())
    }

    #[test]
    fn decisions_require_a_fresh_exact_review_once() -> Result<()> {
        let mut s = active()?;
        let proposal = wire(json!({"type":"approval","session":ID,"run":RUN,"call":CALL,
            "action":{"tool":"test","argv":["python3"]},"expires_ms":1000,
            "review":{"revision":"abc","policy":"test","detail":"review"}}));
        let decision =
            |data: &str, now| json!({"op":"decide","data":data,"now":now,"approve":true});
        let review = json!({"op":"review","data":proposal,"now":1});
        assert!(s.handle(review.clone()).is_err());
        s.receive(frame(&proposal)?)?;
        assert!(s.handle(decision(&proposal, 1)).is_err());
        s.handle(review.clone())?;
        assert!(
            s.handle(decision(&proposal.replace("abc", "def"), 2))
                .is_err()
        );
        assert!(s.handle(decision(&proposal, 1000)).is_err());
        s.handle(json!({"op":"disconnect"}))?;
        s.receive(Reply::Ready)?;
        assert!(s.handle(decision(&proposal, 3)).is_err());
        s.receive(frame(&proposal)?)?;
        s.handle(review)?;
        let result = s.handle(decision(&proposal, 4))?;
        let cmd: Command =
            protocol::receive(&mut result["command"].as_str().unwrap().as_bytes())?.unwrap();
        assert!(matches!(cmd,Command::Decide{approve:true,call,..} if call.to_string()==CALL));
        assert!(s.handle(decision(&proposal, 5)).is_err());
        Ok(())
    }
}
