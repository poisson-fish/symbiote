//! Paired terminal operations. Keep ephemeral payloads off the event stream.
use super::{
    api::App,
    hub::Peer,
    state::{Client, Scope, open},
    *,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use protocol::device::*;
use rusqlite::{Connection, params};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub(super) type Attendance = Mutex<HashMap<(String, Uuid), Instant>>;

struct Connected(Arc<AtomicBool>);
impl Drop for Connected {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) async fn device(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(cmd): Json<DeviceCommand>,
) -> Result<Json<DeviceReply>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if c.browser {
        return Err(StatusCode::FORBIDDEN);
    }
    let guard = Connected(Arc::new(AtomicBool::new(true)));
    let op = Op {
        app,
        c,
        open: guard.0.clone(),
    };
    let reply = tokio::task::spawn_blocking(move || op.handle(db, cmd))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::FORBIDDEN)?;
    drop(guard);
    Ok(Json(reply))
}

#[derive(Clone)]
struct Op {
    app: Arc<App>,
    c: Client,
    open: Arc<AtomicBool>,
}
impl Op {
    fn peer(&self, db: &Connection, worker: &str, tool: &str) -> Result<Peer> {
        ensure!(self.open.load(Ordering::Acquire), "disconnected");
        let rights = self.c.rights(db, worker)?;
        ensure!(rights.contains(tool) && rights.contains("read"), "denied");
        if tool == "transfer" {
            ensure!(rights.contains("approve"), "approval denied");
        }
        let p = self.app.hub.peer(worker)?;
        ensure!(
            p.tools.iter().any(|t| t == tool)
                && tool_policy::Policy::load(db, &p.root)?.allows(tool),
            "disabled"
        );
        Ok(p)
    }
    fn endpoints(&self, db: &Connection, r: &CopyFile) -> Result<(Peer, Peer)> {
        ensure!(
            r.source != r.destination && r.path.len() <= 512 && r.new_path.len() <= 512,
            "invalid transfer"
        );
        let scope = Scope::load(db, &self.c, r.session, true)?;
        ensure!(scope.worker == r.source, "wrong session");
        let src = self.peer(db, &r.source, "transfer")?;
        let dst = self.peer(db, &r.destination, "transfer")?;
        ensure!(scope.root == src.root, "wrong root");
        Ok((src, dst))
    }
    fn issue(
        &self,
        db: &Connection,
        call: Uuid,
        tool: &str,
        (source, dest): (&str, &str),
        revision: &str,
        expires: u64,
    ) -> Result<()> {
        db.execute(
            "UPDATE operations SET status='expired' WHERE status='pending' AND expires<=?",
            [now() as i64],
        )?;
        db.execute(
            "INSERT INTO operations VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                call.to_string(),
                self.c.actor,
                self.c.id,
                self.c.segment,
                source,
                dest,
                tool,
                revision,
                expires as i64,
                if tool == "transfer" {
                    "pending"
                } else {
                    "sent"
                }
            ],
        )?;
        Ok(())
    }
    fn transfer(
        &self,
        db: &Connection,
        r: &CopyFile,
        decision: Option<(&Quote, bool)>,
    ) -> Result<DeviceReply> {
        let (src, dst) = self.endpoints(db, r)?;
        let expires = decision.map_or_else(|| now() + 60000, |(q, _)| q.expires);
        ensure!(expires > now(), "expired");
        let deadline =
            Instant::now() + Duration::from_millis(expires.saturating_sub(now()).min(12000));
        let bindings = (
            src.root.clone(),
            src.policy.clone(),
            dst.root.clone(),
            dst.policy.clone(),
        );
        let stamp =
            |q: &Quote| -> Result<String> { Ok(digest(serde_json::to_vec(&(q, &bindings))?)) };
        let op = self.clone();
        let request = r.clone();
        let expected = bindings.clone();
        let live = move || {
            now() < expires
                && open(&op.app.dir)
                    .and_then(|db| op.endpoints(&db, &request))
                    .is_ok_and(|(a, b)| (a.root, a.policy, b.root, b.policy) == expected)
        };
        // Compare the server's original digest before asking for any file bytes.
        let Some((q, approve)) = decision else {
            let info = |p: &Peer, path: &str, destination: bool| -> Result<_> {
                let Answer::FileInfo { revision, bytes } = p.call(
                    Job::FileInfo {
                        path: path.into(),
                        destination,
                    },
                    deadline,
                    live.clone(),
                )?
                else {
                    bail!("no file revision")
                };
                ensure!(
                    revision.len() == 64
                        && revision.bytes().all(|c| c.is_ascii_hexdigit())
                        && bytes <= 24 * 1024,
                    "invalid metadata"
                );
                Ok((revision, bytes))
            };
            let (source_revision, bytes) = info(&src, &r.path, false)?;
            let (destination_revision, _) = info(&dst, &r.new_path, true)?;
            ensure!(live(), "revoked");
            let quote = Quote {
                request: r.clone(),
                bytes,
                source_revision,
                destination_revision,
                actor: self.c.actor.clone(),
                segment: self.c.segment.clone(),
                call: Uuid::new_v4(),
                expires,
            };
            self.issue(
                db,
                quote.call,
                "transfer",
                (&r.source, &r.destination),
                &stamp(&quote)?,
                expires,
            )?;
            return Ok(DeviceReply::Preview {
                quote: Box::new(quote),
            });
        };
        let call = q.call.to_string();
        let changed = db.execute(
            "UPDATE operations SET status=? WHERE call=? AND client=? AND revision=? AND expires>?
             AND status='pending' AND tool='transfer'",
            params![
                if approve { "sent" } else { "denied" },
                call,
                self.c.id,
                stamp(q)?,
                now() as i64
            ],
        )?;
        ensure!(changed == 1, "stale approval");
        if !approve {
            return Ok(DeviceReply::Done);
        }
        let result = (|| -> Result<()> {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let Answer::Data { data } = src.call(
                Job::Export {
                    path: r.path.clone(),
                    revision: q.source_revision.clone(),
                    expires,
                },
                deadline,
                live.clone(),
            )?
            else {
                bail!("changed source")
            };
            ensure!(
                live() && STANDARD.decode(&data)?.len() as u64 == q.bytes,
                "copy stopped"
            );
            let answer = dst.call(
                Job::Import {
                    path: r.new_path.clone(),
                    revision: q.destination_revision.clone(),
                    call: q.call,
                    data,
                    expires,
                },
                deadline,
                live,
            )?;
            ensure!(
                matches!(
                    answer,
                    Answer::Result {
                        result: ToolResult::Applied
                    }
                ),
                "not confirmed"
            );
            Ok(())
        })();
        db.execute(
            "UPDATE operations SET status=? WHERE call=?",
            params![
                if result.is_ok() {
                    "copied"
                } else {
                    "unconfirmed"
                },
                call
            ],
        )?;
        result?;
        Ok(DeviceReply::Done)
    }

    fn handle(&self, db: Connection, cmd: DeviceCommand) -> Result<DeviceReply> {
        match cmd {
            DeviceCommand::Preview { request } => self.transfer(&db, &request, None),
            DeviceCommand::Decide { quote, approve } => {
                self.transfer(&db, &quote.request, Some((&quote, approve)))
            }
            DeviceCommand::Attend { call } => {
                let mut active = self.app.attendance.lock().unwrap();
                let last = active
                    .get_mut(&(self.c.id.clone(), call))
                    .context("no active request")?;
                ensure!(last.elapsed() < LEASE, "expired");
                *last = Instant::now();
                Ok(DeviceReply::Done)
            }
            DeviceCommand::Desktop {
                worker,
                request,
                call,
            } => {
                let peer = self.peer(&db, &worker, "desktop")?;
                let expires = now() + 25000;
                self.issue(
                    &db,
                    call,
                    "desktop",
                    (&worker, &worker),
                    &digest(serde_json::to_vec(&request)?),
                    expires,
                )?;
                let key = (self.c.id.clone(), call);
                self.app
                    .attendance
                    .lock()
                    .unwrap()
                    .insert(key.clone(), Instant::now());
                let op = self.clone();
                let ticket = key.clone();
                let capture = matches!(request, Desktop::Capture);
                let target = worker.clone();
                let answer = peer.call(
                    Job::Desktop {
                        actor: self.c.actor.clone(),
                        call,
                        expires,
                        request,
                    },
                    Instant::now() + Duration::from_secs(25),
                    move || {
                        op.app
                            .attendance
                            .lock()
                            .unwrap()
                            .get(&ticket)
                            .is_some_and(|last| last.elapsed() < LEASE)
                            && open(&op.app.dir)
                                .and_then(|db| op.peer(&db, &target, "desktop"))
                                .is_ok()
                    },
                );
                self.app.attendance.lock().unwrap().remove(&key);
                let result = match answer {
                    Ok(Answer::Desktop { jpeg: Some(jpeg) }) if capture && jpeg.len() <= 48000 => {
                        Ok(DeviceReply::Screen { jpeg })
                    }
                    Ok(Answer::Desktop { jpeg: None }) if !capture => Ok(DeviceReply::Done),
                    _ => Err(anyhow::anyhow!("no confirmed desktop result")),
                };
                db.execute(
                    "UPDATE operations SET status=? WHERE call=?",
                    params![
                        if result.is_ok() {
                            "completed"
                        } else {
                            "unconfirmed"
                        },
                        call.to_string()
                    ],
                )?;
                self.peer(&db, &worker, "desktop")?;
                result
            }
        }
    }
}
