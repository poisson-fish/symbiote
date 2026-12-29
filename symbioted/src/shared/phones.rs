//! A phone gets a separate, ephemeral worker identity for one chosen text file.
//! No enrollment, file contents or work queue survives the foreground lease.
use super::{api::App, state::Client, *};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Phones(Mutex<HashMap<String, Offer>>);

struct Offer {
    owner: Client,
    lease: Uuid,
    until: Instant,
    request: Option<Request>,
}
struct Request {
    call: Uuid,
    requester: Client,
    sent: bool,
    reply: oneshot::Sender<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Enroll {
        consent: bool,
    },
    Poll {
        lease: Uuid,
    },
    Complete {
        lease: Uuid,
        call: Uuid,
        text: String,
    },
    Disable {
        lease: Uuid,
    },
    Read {
        worker: String,
    },
}

fn allowed(db: &Connection, c: &Client, worker: &str) -> bool {
    !c.browser && c.rights(db, worker).is_ok_and(|r| r.contains("phone-file"))
}
impl Offer {
    fn valid(&self, db: &Connection, worker: &str) -> bool {
        Instant::now() < self.until
            && allowed(db, &self.owner, worker)
            && self
                .request
                .as_ref()
                .is_none_or(|r| !r.reply.is_closed() && allowed(db, &r.requester, worker))
    }
    fn visible(&self, c: &Client) -> bool {
        self.owner.actor == c.actor && self.owner.segment == c.segment
    }
}
impl Phones {
    pub fn sweep(&self, db: &Connection) {
        self.0
            .lock()
            .unwrap()
            .retain(|worker, o| o.valid(db, worker));
    }
    pub fn discover(&self, db: &Connection, c: &Client, workers: &mut Vec<Value>) {
        for (worker, o) in self.0.lock().unwrap().iter() {
            if o.visible(c) && o.valid(db, worker) && allowed(db, c, worker) {
                workers.push(json!({"worker":worker,"online":true,"profiles":[],"models":[],"tools":["phone-file"],"sections":[]}));
            }
        }
    }
    fn update(&self, db: &Connection, c: &Client, cmd: Command) -> Result<Value> {
        let worker = format!("phone-{}", c.id);
        let mut offers = self.0.lock().unwrap();
        ensure!(allowed(db, c, &worker), "disabled");
        if let Command::Enroll { consent: true } = cmd {
            ensure!(offers.len() < 64, "busy");
            let lease = Uuid::new_v4();
            offers.insert(
                worker.clone(),
                Offer {
                    owner: c.clone(),
                    lease,
                    until: Instant::now() + LEASE,
                    request: None,
                },
            );
            return Ok(json!({"worker":worker,"lease":lease}));
        }
        let offer = offers.get_mut(&worker).context("unavailable")?;
        ensure!(offer.valid(db, &worker), "expired");
        match cmd {
            Command::Disable { lease } if lease == offer.lease => {
                offers.remove(&worker);
            }
            Command::Poll { lease } if lease == offer.lease => {
                offer.until = Instant::now() + LEASE;
                if let Some(r) = &mut offer.request {
                    ensure!(!r.sent, "already sent");
                    r.sent = true;
                    return Ok(json!({"call":r.call}));
                }
            }
            Command::Complete { lease, call, text } if lease == offer.lease => {
                ensure!(
                    text.len() <= 8192
                        && !text.contains('\0')
                        && offer
                            .request
                            .as_ref()
                            .is_some_and(|r| r.sent && r.call == call),
                    "invalid reply"
                );
                let r = offer.request.take().unwrap();
                offers.remove(&worker);
                r.reply.send(text).map_err(|_| anyhow::anyhow!("gone"))?;
            }
            _ => bail!("unavailable"),
        }
        Ok(json!({"ok":true}))
    }
    async fn read(&self, db: Connection, c: Client, worker: String) -> Result<Value> {
        let (reply, rx) = oneshot::channel();
        {
            let mut offers = self.0.lock().unwrap();
            let o = offers.get_mut(&worker).context("unavailable")?;
            ensure!(
                o.valid(&db, &worker)
                    && o.visible(&c)
                    && o.owner.id != c.id
                    && allowed(&db, &c, &worker)
                    && o.request.is_none(),
                "unavailable"
            );
            o.request = Some(Request {
                requester: c.clone(),
                call: Uuid::new_v4(),
                sent: false,
                reply,
            });
        }
        let text = tokio::time::timeout(LEASE * 2, rx).await??;
        ensure!(allowed(&db, &c, &worker), "revoked");
        Ok(json!({"text":text}))
    }
}

pub(super) async fn handle(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(cmd): Json<Command>,
) -> Result<Json<Value>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    match cmd {
        Command::Read { worker } => app.phones.read(db, c, worker).await,
        _ => app.phones.update(&db, &c, cmd),
    }
    .map(Json)
    .map_err(|_| StatusCode::FORBIDDEN)
}
