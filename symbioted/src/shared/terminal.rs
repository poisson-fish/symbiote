//! A different grant, consent flow, identifier and endpoint from a test approval.
//! A lost client cannot reconnect to a shell. It must request a new one.
use super::{
    api::App,
    state::Client,
    stream::{Stream, Terminal},
    *,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Preview {
        worker: String,
        seconds: u64,
    },
    Begin {
        call: Uuid,
        consent: String,
    },
    Exchange {
        call: Uuid,
        sequence: u64,
        input: String,
    },
    Stop {
        call: Uuid,
    },
}
#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<Uuid, Session>>);
struct Session {
    grant: Terminal,
    root: String,
    client: Client,
    stream: Stream,
    next: Option<u64>,
    deadline: Instant,
    touch: Instant,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release)
    }
}
fn allowed(db: &Connection, c: &Client, worker: &str, root: &str) -> Result<()> {
    let r = c.rights(db, worker)?;
    ensure!(
        !c.browser
            && r.contains("terminal")
            && r.contains("read")
            && tool_policy::Policy::load(db, root)?.allows("terminal"),
        "denied"
    );
    db.query_row(
        "SELECT 1 FROM available_workspaces WHERE name=? AND binding=?",
        params![worker, root],
        |_| Ok(()),
    )?;
    Ok(())
}
impl Session {
    fn valid(&self, db: &Connection) -> bool {
        let age = if self.next.is_some() {
            LEASE
        } else {
            Duration::from_secs(30)
        };
        Instant::now() < self.deadline
            && now() < self.grant.expires
            && self.touch.elapsed() < age
            && allowed(db, &self.client, &self.grant.worker, &self.root).is_ok()
    }
    fn begin(&mut self, app: &App, db: &Connection) -> Result<()> {
        let grant = self.grant.clone();
        let peer = app.hub.peer(&grant.worker)?;
        ensure!(
            self.next.is_none()
                && peer.root == self.root
                && peer.policy == grant.policy
                && peer.tools.iter().any(|s| s == "terminal"),
            "already used or changed"
        );
        db.execute(
            "INSERT INTO operations VALUES(?,?,?,?,?,?,'terminal',?,?,'sent')",
            params![
                grant.call.to_string(),
                grant.actor,
                grant.client,
                grant.segment,
                grant.worker,
                self.root,
                grant.policy,
                grant.expires as i64
            ],
        )?;
        self.next = Some(0);
        let stop = self.stop.clone();
        let done = self.finished.clone();
        let stream = self.stream.clone();
        let dir = app.dir.clone();
        let c = self.client.clone();
        let root = self.root.clone();
        let deadline = self.deadline;
        std::thread::spawn(move || {
            let path = dir.clone();
            let call = grant.call;
            let worker = grant.worker.clone();
            let answer = peer.exchange(
                Job::Terminal { grant },
                deadline,
                move || {
                    !stop.load(Ordering::Acquire)
                        && state::open(&path)
                            .and_then(|db| allowed(&db, &c, &worker, &root))
                            .is_ok()
                },
                Some(stream),
            );
            let status = match answer {
                Ok(Answer::Closed) => "closed",
                Ok(Answer::Denied) => "denied",
                _ => "unknown",
            };
            if let Ok(db) = state::open(&dir) {
                let _ = db.execute(
                    "UPDATE operations SET status=? WHERE call=?",
                    params![status, call.to_string()],
                );
            }
            done.store(true, Ordering::Release);
        });
        Ok(())
    }
}
impl Sessions {
    pub fn sweep(&self, db: &Connection) {
        self.0.lock().unwrap().retain(|_, s| s.valid(db));
    }
    fn execute(&self, app: &App, db: &Connection, c: Client, cmd: Command) -> Result<Value> {
        let mut sessions = self.0.lock().unwrap();
        let call = match &cmd {
            Command::Preview { worker, seconds } => {
                ensure!(
                    (1..=120).contains(seconds) && sessions.len() < 32,
                    "invalid duration or busy"
                );
                let peer = app.hub.peer(worker)?;
                allowed(db, &c, worker, &peer.root)?;
                ensure!(peer.tools.iter().any(|t| t == "terminal"), "disabled");
                let call = Uuid::new_v4();
                let grant = Terminal {
                    call,
                    actor: c.actor.clone(),
                    client: c.id.clone(),
                    segment: c.segment.clone(),
                    worker: worker.clone(),
                    policy: peer.policy,
                    expires: now() + seconds * 1000,
                };
                let response = json!({"grant":grant,"workspace":peer.root});
                sessions.insert(
                    call,
                    Session {
                        grant,
                        client: c,
                        root: peer.root,
                        stream: Stream::default(),
                        next: None,
                        deadline: Instant::now() + Duration::from_secs(*seconds),
                        touch: Instant::now(),
                        stop: Arc::default(),
                        finished: Arc::default(),
                    },
                );
                return Ok(response);
            }
            Command::Begin { call, .. }
            | Command::Exchange { call, .. }
            | Command::Stop { call } => *call,
        };
        let session = sessions.get_mut(&call).context("not active")?;
        ensure!(
            session.client.id == c.id
                && session.client.actor == c.actor
                && session.client.segment == c.segment
                && session.valid(db),
            "denied"
        );
        match cmd {
            Command::Begin { consent, .. } if consent == "TERMINAL" => {
                session.begin(app, db)?;
                session.touch = Instant::now();
                Ok(json!({"started":true}))
            }
            Command::Exchange {
                sequence, input, ..
            } => {
                ensure!(
                    session.next == Some(sequence) && input.len() <= 2048 && !input.contains('\0'),
                    "invalid stream"
                );
                session.next = Some(sequence + 1);
                session.touch = Instant::now();
                let done = session.finished.load(Ordering::Acquire);
                if !done {
                    session.stream.input(&input)?;
                }
                let output = session.stream.read_output();
                let closed = done && output.is_empty();
                if closed {
                    sessions.remove(&call);
                }
                Ok(json!({"output":output,"closed":closed}))
            }
            Command::Stop { .. } => {
                sessions.remove(&call);
                Ok(json!({"closed":true}))
            }
            _ => bail!("session consent required"),
        }
    }
}
pub(super) async fn handle(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> Result<Json<Value>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    app.terminals
        .execute(&app, &db, c, cmd)
        .map(Json)
        .map_err(|_| StatusCode::FORBIDDEN)
}
