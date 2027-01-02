//! Shared foreground state machine. Platform code supplies HTTPS, secure storage,
//! document pickers and views. Only the foreground instance can consume a reply.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use symbioted::client::Session;
use symbioted::protocol::*;
use uuid::Uuid;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().context("missing field")
}
#[derive(Default)]
pub struct Mobile {
    origin: String,
    secret: String,
    code: String,
    credential: Value,
    session: Session,
    id: Option<SessionId>,
    after: u64,
    generation: u64,
    active: bool,
    transcript: String,
    assistant: bool,
    target: String,
    sessions: Vec<Value>,
    proposal: Option<(String, Value)>,
    file: Option<String>,
    lease: Option<Uuid>,
    chat_request: Option<Uuid>,
    file_request: Option<Uuid>,
}

impl Mobile {
    fn request(&mut self, kind: &str, path: &str, body: Value) -> Value {
        let id = Uuid::new_v4();
        if path == "/v1/phone" {
            self.file_request = Some(id)
        } else {
            self.chat_request = Some(id)
        }
        json!({"kind":kind,"id":id,"url":format!("{}{path}",self.origin),
            "body":body,"token":self.credential["token"]})
    }
    fn phone(&mut self, kind: &str, body: Value) -> Value {
        self.request(kind, "/v1/phone", body)
    }
    fn command(&mut self, cmd: Command) -> Result<Value> {
        let mut bytes = vec![];
        send(&mut bytes, &cmd)?;
        Ok(self.request("command", "/v1/command", json!(String::from_utf8(bytes)?)))
    }
    fn poll(&mut self) -> Result<Value> {
        if !self.code.is_empty() {
            return Ok(self.request(
                "claim",
                "/auth",
                json!({"op":"claim","secret":self.secret,"code":self.code}),
            ));
        }
        if self.credential.is_null() {
            return Ok(Value::Null);
        }
        if let Some(id) = self.id {
            return Ok(self.request(
                "sync",
                &format!(
                    "/v1/sync?session={id}&after={}&generation={}",
                    self.after, self.generation
                ),
                Value::Null,
            ));
        }
        Ok(self.request("list", "/v1/sessions", Value::Null))
    }
    fn sync(&mut self, body: &Value) -> Result<Value> {
        if body["reset"] == true {
            self.open(self.id)?;
            return self.poll();
        }
        self.generation = body["generation"].as_u64().unwrap_or(0);
        if let Some(label) = body["target"].as_str() {
            self.target = label.into()
        }
        for data in body["frames"].as_array().context("frames")? {
            let row = self.session.handle(json!({"op":"event","data":data}))?;
            if let Some(seq) = row["sequence"].as_u64() {
                self.after = seq;
                let label = field(&row, "label")?;
                if label != "Assistant" || !self.assistant {
                    self.transcript.push_str(&format!("\n{label} · "))
                }
                self.assistant = label == "Assistant";
                self.transcript.push_str(field(&row, "text")?);
                if self.transcript.len() > 32768 {
                    self.transcript.drain(
                        ..self
                            .transcript
                            .ceil_char_boundary(self.transcript.len() - 30000),
                    );
                }
                if row["clearReview"] == true {
                    self.proposal = None
                }
            }
            if let Some(active) = row["active"].as_bool() {
                self.active = active
            }
        }
        if body["pending"].is_null() {
            self.proposal = None
        } else if !self
            .proposal
            .as_ref()
            .is_some_and(|(_, p)| p["call"] == body["pending"])
        {
            self.proposal = None;
            return Ok(self.request(
                "review",
                &format!("/v1/pending?session={}", self.id.context("session")?),
                Value::Null,
            ));
        }
        Ok(Value::Null)
    }
    fn reply(&mut self, v: &Value) -> Result<Value> {
        let id = field(v, "id")?.parse()?;
        let is_file = self.file_request == Some(id);
        if is_file {
            self.file_request = None
        } else if self.chat_request == Some(id) {
            self.chat_request = None
        } else {
            return Ok(Value::Null);
        }
        let status = v["status"].as_u64().unwrap_or(0);
        if status == 401 && !self.credential.is_null() {
            *self = Self::default();
            return Ok(json!({"forget":true}));
        }
        if status != 200 {
            if is_file {
                self.file = None;
                self.lease = None
            } else if status == 403 && v["kind"] == "sync" {
                self.sessions.clear();
                self.open(None)?;
            } else {
                self.proposal = None;
                self.session.handle(json!({"op":"disconnect"}))?;
                if v["kind"] == "claim" && status == 401 {
                    self.secret.clear();
                    self.code.clear();
                }
            }
            bail!("unavailable")
        }
        let raw = field(v, "data")?;
        let body: Value = serde_json::from_str(raw)?;
        match field(v, "kind")? {
            "pair" => self.code = field(&body, "code")?.to_owned(),
            "claim" if body["pending"] != true => {
                self.code.clear();
                self.secret.clear();
                self.credential = json!({"origin":self.origin,"token":field(&body,"token")?,"client":field(&body,"client")?,"actor":field(&body,"actor")?});
                return Ok(json!({"save":self.credential}));
            }
            "claim" => {}
            "list" => self.sessions = body["sessions"].as_array().context("sessions")?.clone(),
            "sync" => return self.sync(&body),
            "review" => {
                let row = self.session.handle(json!({"op":"event","data":raw}))?;
                ensure!(row["refresh"] == true, "unexpected review");
                let view = self
                    .session
                    .handle(json!({"op":"review","data":raw,"now":now()}))?;
                self.proposal = Some((raw.into(), view));
            }
            "command" => ensure!(body["body"]["type"] == "ready", "command failed"),
            "enroll" => self.lease = Some(field(&body, "lease")?.parse()?),
            "poll" => {
                if let Some(call) = body["call"].as_str() {
                    let text = self.file.take().context("disabled")?;
                    return Ok(self.phone(
                        "complete",
                        json!({"op":"complete","lease":self.lease,"call":call,"text":text}),
                    ));
                }
            }
            "complete" | "disable" => {
                self.lease = None;
                self.file = None
            }
            _ => bail!("unknown reply"),
        }
        Ok(Value::Null)
    }
    fn handle(&mut self, v: &Value) -> Result<Value> {
        match field(v, "op")? {
            "pair" if self.credential.is_null() => {
                let origin = field(v, "origin")?;
                let url = url::Url::parse(origin)?;
                ensure!(
                    url.scheme() == "https"
                        && url.domain().is_some()
                        && url.origin().ascii_serialization() == origin,
                    "HTTPS origin required"
                );
                self.origin = origin.into();
                self.code.clear();
                self.secret = format!("{}{}", Uuid::new_v4(), Uuid::new_v4());
                Ok(self.request(
                    "pair",
                    "/auth",
                    json!({"op":"pair","proof":format!("{:x}",Sha256::digest(&self.secret)),
                    "label":field(v,"label")?,"segment":field(v,"segment")?}),
                ))
            }
            "resume" => {
                if !self.code.is_empty() && v["credential"]["origin"].is_null() {
                    return self.poll();
                }
                *self = Self::default();
                if let Some(origin) = v["credential"]["origin"].as_str() {
                    self.origin = origin.into();
                    self.credential = v["credential"].clone();
                    if let Some(id) = v["session"].as_str().filter(|s| !s.is_empty()) {
                        self.open(Some(id.parse()?))?;
                    }
                }
                self.poll()
            }
            "open" => {
                self.open(Some(field(v, "session")?.parse()?))?;
                self.poll()
            }
            "back" => {
                self.open(None)?;
                self.poll()
            }
            "tick" if self.chat_request.is_none() => self.poll(),
            "file_tick" if self.file_request.is_none() && self.lease.is_some() => {
                Ok(self.phone("poll", json!({"op":"poll","lease":self.lease})))
            }
            "tick" | "file_tick" => Ok(Value::Null),
            "send" if !self.active && !self.target.is_empty() => {
                let text = field(v, "text")?;
                ensure!(
                    !text.trim().is_empty() && text.len() <= MAX_PROMPT,
                    "invalid message"
                );
                self.command(Command::Submit {
                    allow_delegation: false,
                    approval_version: None,
                    tool_call_limit: None,
                    approval_timeout_seconds: None,
                    session: self.id.context("session")?,
                    request: Uuid::new_v4().into(),
                    text: text.into(),
                })
            }
            "cancel" | "decide" => {
                let command = if v["op"] == "cancel" {
                    self.session.handle(json!({"op":"cancel"}))?
                } else {
                    let (raw, p) = self.proposal.take().context("no review")?;
                    ensure!(v["call"] == p["call"], "changed proposal");
                    self.session.handle(
                        json!({"op":"decide","data":raw,"approve":v["approve"],"now":now()}),
                    )?
                };
                let mut req = self.request("command", "/v1/command", command["command"].clone());
                req["revision"] = command["revision"].clone();
                Ok(req)
            }
            "file"
                if !self.credential.is_null()
                    && self.file_request.is_none()
                    && self.lease.is_none() =>
            {
                let text = field(v, "text")?;
                ensure!(
                    text.len() <= 8192 && !text.contains('\0'),
                    "invalid document"
                );
                self.file = Some(text.into());
                Ok(self.phone("enroll", json!({"op":"enroll","consent":true})))
            }
            "disable" | "suspend" => {
                self.file = None;
                self.file_request = None;
                let req = if let Some(lease) = self.lease.take() {
                    self.phone("disable", json!({"op":"disable","lease":lease}))
                } else {
                    Value::Null
                };
                if v["op"] == "suspend" {
                    // Browser pairing can temporarily take the app out of the foreground.
                    // Preserve only the unclaimed proof. Never carry a pending action.
                    if !self.code.is_empty() && self.credential.is_null() {
                        self.chat_request = None;
                    } else {
                        *self = Self::default();
                    }
                }
                Ok(req)
            }
            "reply" => self.reply(v),
            _ => bail!("unavailable"),
        }
    }
    fn open(&mut self, id: Option<SessionId>) -> Result<()> {
        self.id = id;
        self.after = 0;
        self.generation = 0;
        self.proposal = None;
        self.transcript.clear();
        self.assistant = false;
        self.target.clear();
        self.active = false;
        self.session = Session::default();
        if let Some(id) = id {
            self.session.handle(json!({"op":"open","id":id}))?;
        }
        Ok(())
    }
    pub fn step(&mut self, v: Value) -> Value {
        let result = self.handle(&v);
        let error = result.is_err();
        let mut req = result.unwrap_or(Value::Null);
        let save = req["save"].clone();
        let forget = req["forget"] == true;
        if forget || !save.is_null() {
            req = Value::Null
        }
        let review = self.proposal.as_ref().map(|(_, p)| p);
        json!({"request":req,"error":error,"forget":forget,"save":save,"code":self.code,
            "client":self.credential["client"],"actor":self.credential["actor"],"session":self.id,
            "sessions":self.sessions,"active":self.active,"target":self.target,"transcript":self.transcript,
            "review":review,"sharing":self.file.is_some()||self.lease.is_some()})
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod bridge {
    use super::*;
    use std::{
        ffi::{CStr, CString, c_char},
        sync::{LazyLock, Mutex},
    };
    static APP: LazyLock<Mutex<Mobile>> = LazyLock::new(Default::default);

    // SAFETY: platform bindings pass a valid NUL-terminated UTF-8 string for
    // this call. The caller releases each returned buffer exactly once.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sym_step(raw: *const c_char) -> *mut c_char {
        let bytes = unsafe { CStr::from_ptr(raw) }.to_bytes();
        let response = if bytes.len() <= 1024 * 1024
            && let Ok(v) = serde_json::from_slice(bytes)
        {
            APP.lock().unwrap().step(v)
        } else {
            json!({"error":true})
        };
        CString::new(response.to_string()).unwrap().into_raw()
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sym_free(raw: *mut c_char) {
        drop(unsafe { CString::from_raw(raw) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-0000-0000-000000000001";
    const RUN: &str = "00000000-0000-0000-0000-000000000002";
    const CALL: &str = "00000000-0000-0000-0000-000000000003";

    fn resume() -> Value {
        json!({"op":"resume","session":ID,"credential":{"actor":"a","client":"c","token":"test","origin":"https://test.example"}})
    }
    fn reply(view: &Value, body: Value) -> Value {
        let request = &view["request"];
        json!({"op":"reply","id":request["id"],"kind":request["kind"],"status":200,"data":body.to_string()+"\n"})
    }
    fn wire(body: Value) -> Value {
        json!({"version":1,"body":body})
    }
    fn active(app: &mut Mobile) -> Value {
        let start = app.step(resume());
        let user = wire(json!({"type":"event","session":ID,"sequence":1,"run":RUN,
            "kind":{"type":"user","text":"check","request":ID}}));
        let page = json!({"target":"a / lab / worker / model","pending":CALL,"frames":[
            user.to_string()+"\n", wire(json!({"type":"ready"})).to_string()+"\n"]});
        let refresh = app.step(reply(&start, page));
        assert_eq!(refresh["request"]["kind"], "review");
        assert!(refresh["review"].is_null());
        reply(
            &refresh,
            wire(json!({"type":"approval","session":ID,"run":RUN,"call":CALL,
            "expires_ms":now()+10000,"action":{"tool":"test","argv":["python3"]},
            "review":{"revision":"rev","policy":"fixture","detail":"review"}})),
        )
    }

    #[test]
    fn changed_transcript_drops_old_cursor_and_review() {
        let mut app = Mobile::default();
        let review = active(&mut app);
        assert_eq!(app.step(review)["review"]["call"], CALL);
        let sync = app.step(json!({"op":"tick"}));
        let reset = app.step(reply(&sync, json!({"reset":true})));
        assert_eq!(reset["transcript"], "");
        assert!(reset["review"].is_null());
        assert!(
            reset["request"]["url"]
                .as_str()
                .unwrap()
                .contains("after=0")
        );
        app.step(reply(&reset, json!({"frames":[],"generation":3})));
        let next = app.step(json!({"op":"tick"}));
        assert!(
            next["request"]["url"]
                .as_str()
                .unwrap()
                .contains("generation=3")
        );
    }

    #[test]
    fn suspend_drops_decisions_and_requires_a_new_review() {
        let mut app = Mobile::default();
        let old = active(&mut app);
        assert_eq!(app.step(old.clone())["review"]["call"], CALL);
        assert_eq!(app.step(json!({"op":"suspend"}))["transcript"], "");
        let fresh = active(&mut app);
        assert!(app.step(old)["review"].is_null());
        let decline = json!({"op":"decide","call":CALL,"approve":false});
        assert_eq!(app.step(decline.clone())["error"], true);
        assert_eq!(app.step(fresh)["review"]["call"], CALL);
        let decision = app.step(decline.clone());
        assert_eq!(decision["request"]["revision"], "rev");
        let mut bytes = decision["request"]["body"].as_str().unwrap().as_bytes();
        assert!(matches!(
            receive::<Command>(&mut bytes).unwrap(),
            Some(Command::Decide { approve: false, .. })
        ));
        assert_eq!(app.step(decline)["error"], true);
        let cancel = app.step(json!({"op":"cancel"}));
        assert!(
            cancel["request"]["body"]
                .as_str()
                .unwrap()
                .contains("cancel")
        );
        let mut revoked = reply(&cancel, json!({}));
        revoked["status"] = json!(401);
        let empty = app.step(revoked);
        assert!(empty["client"].is_null() && empty["forget"] == true && empty["transcript"] == "");
    }

    #[test]
    fn foreground_file_is_one_shot_and_never_queued() {
        let mut app = Mobile::default();
        app.step(resume());
        let offer = json!({"op":"file","text":"selected"});
        let enroll = app.step(offer.clone());
        assert!(!enroll["request"].to_string().contains("selected"));
        app.step(reply(&enroll, json!({"lease":ID})));
        let stale = app.step(json!({"op":"file_tick"}));
        let disable = app.step(json!({"op":"suspend"}));
        assert_eq!(disable["request"]["body"]["op"], "disable");
        app.step(resume());
        assert!(app.step(reply(&stale, json!({"call":CALL})))["request"].is_null());
        assert!(app.step(json!({"op":"file_tick"}))["request"].is_null());
        let enroll = app.step(offer);
        app.step(reply(&enroll, json!({"lease":RUN})));
        let poll = app.step(json!({"op":"file_tick"}));
        let action = reply(&poll, json!({"call":CALL}));
        let complete = app.step(action.clone());
        assert_eq!(complete["request"]["body"]["text"], "selected");
        assert!(app.step(action)["request"].is_null());
        assert_eq!(
            app.step(reply(&complete, json!({"ok":true})))["sharing"],
            false
        );
    }

    #[test]
    fn switching_to_a_browser_keeps_only_the_pairing_proof() {
        let mut app = Mobile::default();
        let pair = app.step(
            json!({"op":"pair","origin":"https://test.example","label":"test","segment":"lab"}),
        );
        app.step(reply(&pair, json!({"code":"123"})));
        app.step(json!({"op":"suspend"}));
        let claim = app.step(json!({"op":"resume"}));
        let body = &claim["request"]["body"];
        assert_eq!(body["code"], "123");
        assert_eq!(
            pair["request"]["body"]["proof"],
            format!("{:x}", Sha256::digest(body["secret"].as_str().unwrap()))
        );
    }
}
