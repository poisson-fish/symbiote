//! Private mTLS listener. Only workers enter the tool dispatch channel.
use super::{state::open, *};
use rusqlite::{Connection, params};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::Instant,
};
use tokio::{
    net::TcpListener,
    sync::Semaphore,
    time::{interval, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{RootCertStore, ServerConfig, server::WebPkiClientVerifier},
};

struct Request {
    workspace: String,
    enabled: Arc<std::sync::atomic::AtomicBool>,
    job: Option<Job>,
    stream: Option<stream::Stream>,
    allowed: Box<dyn Fn() -> bool + Send>,
    reply: mpsc::SyncSender<Answer>,
    deadline: Instant,
}
impl Request {
    fn valid(&self) -> bool {
        self.enabled.load(Relaxed) && Instant::now() < self.deadline && (self.allowed)()
    }
}
#[derive(Clone)]
pub(super) struct Peer {
    workspace: String,
    enabled: Arc<std::sync::atomic::AtomicBool>,
    pub tools: Vec<String>,
    pub approval: ApprovalMode,
    pub policy: String,
    pub root: String,
    tx: tokio::sync::mpsc::Sender<Request>,
}
impl Peer {
    pub(super) fn connected(&self) -> bool {
        self.enabled.load(Relaxed) && !self.tx.is_closed()
    }

    // Called from a blocking agent or inspection thread only.
    pub fn call(
        &self,
        job: Job,
        deadline: Instant,
        allowed: impl Fn() -> bool + Send + 'static,
    ) -> Result<Answer> {
        self.exchange(job, deadline, allowed, None)
    }
    pub fn exchange(
        &self,
        job: Job,
        deadline: Instant,
        allowed: impl Fn() -> bool + Send + 'static,
        stream: Option<stream::Stream>,
    ) -> Result<Answer> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .try_send(Request {
                workspace: self.workspace.clone(),
                enabled: self.enabled.clone(),
                job: Some(job),
                stream,
                allowed: Box::new(allowed),
                reply,
                deadline,
            })
            .map_err(|_| anyhow::anyhow!("busy or disconnected"))?;
        Ok(rx.recv_timeout(deadline.saturating_duration_since(Instant::now()) + LEASE)?)
    }
}
// These counts stay at the agent. The relay does not learn when a job starts.
#[derive(Default, Serialize)]
pub(super) struct LeaseMetrics {
    pub agent_probes: AtomicU64,
    idle_beats: AtomicU64,
    starts: AtomicU64,
    renewals: AtomicU64,
    worker: Traffic,
    provider: Traffic,
}

#[derive(Default, Serialize)]
pub(super) struct Traffic {
    control_frames: AtomicU64,
    control_bytes: AtomicU64,
    data_frames: AtomicU64,
    data_bytes: AtomicU64,
}

// Only count established role sessions, after enrollment. Lengths are the
// actual encoded envelopes, before WebSocket framing, with no second encode.
pub(super) struct Channel<'a, S, T> {
    pub ws: WebSocketStream<S>,
    pub traffic: Option<&'a Traffic>,
    pub is_control: fn(&T) -> bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin, T: Serialize + DeserializeOwned> Channel<'_, S, T> {
    fn record(&self, frame: &T, size: usize) {
        if let Some(t) = self.traffic {
            let (frames, bytes) = if (self.is_control)(frame) {
                (&t.control_frames, &t.control_bytes)
            } else {
                (&t.data_frames, &t.data_bytes)
            };
            frames.fetch_add(1, Relaxed);
            bytes.fetch_add(size as u64, Relaxed);
        }
    }

    pub async fn send(&mut self, frame: &T) -> Result<()> {
        let size = send_sized(&mut self.ws, frame).await?;
        self.record(frame, size);
        Ok(())
    }

    pub async fn send_binary(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= MAX_FRAME, "oversize binary frame");
        timeout(LEASE, self.ws.send(Message::Binary(data.to_vec().into()))).await??;
        if let Some(t) = self.traffic {
            t.data_frames.fetch_add(1, Relaxed);
            t.data_bytes.fetch_add(data.len() as u64, Relaxed);
        }
        Ok(())
    }

    pub async fn receive(&mut self) -> Result<T> {
        let (frame, size) = receive_sized(&mut self.ws).await?;
        self.record(&frame, size);
        Ok(frame)
    }
}

#[derive(Default, Clone)]
pub(super) struct Hub {
    pub(super) inventory: tokio::sync::watch::Sender<()>,
    pub(super) relay_leases: Arc<LeaseMetrics>,
    workers: Arc<Mutex<HashMap<String, Peer>>>,
    machines: Arc<Mutex<std::collections::HashSet<String>>>,
    pub(super) providers: provider::Providers,
}
impl Hub {
    pub fn enable(&self, id: &str, enabled: bool) {
        for peer in self
            .workers
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.root == id)
        {
            peer.enabled.store(enabled, Relaxed);
        }
        self.inventory.send_replace(());
    }
    pub fn connected(&self, worker: &str) -> bool {
        self.workers.lock().unwrap().contains_key(worker)
    }
    pub fn peer(&self, worker: &str) -> Result<Peer> {
        self.workers
            .lock()
            .unwrap()
            .get(worker)
            .filter(|p| p.enabled.load(Relaxed))
            .cloned()
            .context("offline")
    }
    pub async fn listen(self, dir: PathBuf, listener: TcpListener, network: Network) -> Result<()> {
        let slots = Arc::new(Semaphore::new(64));
        loop {
            let (tcp, addr) = listener.accept().await?;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let std::net::IpAddr::V4(ip) = addr.ip() else {
                continue;
            };
            if network.validate(ip).is_err() {
                continue;
            }
            let local = tcp.local_addr()?.ip() == addr.ip();
            let hub = self.clone();
            let dir = dir.clone();
            tokio::spawn(async move {
                let _slot = slot;
                if tcp.set_nodelay(true).is_ok() {
                    let _ = hub.accept(&dir, tcp, local, false).await;
                }
            });
        }
    }
    pub(super) async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        dir: &Path,
        tcp: S,
        local: bool,
        relayed: bool,
    ) -> Result<()> {
        // A relay hides co-location. Keep the independent-consent guard
        // conservative even when two different machines use the same UID.
        let local_uid = (local || relayed).then(local_account_id).transpose()?;
        let mut db = open(dir)?;
        let mut roots = RootCertStore::empty();
        {
            let mut q = db.prepare(
                "SELECT cert FROM workers WHERE invite IS NULL OR expires>?1
                 UNION ALL SELECT cert FROM providers WHERE invite IS NULL OR expires>?1",
            )?;
            for row in q.query_map([now() as i64], |r| r.get::<_, Vec<u8>>(0))? {
                roots.add(row?.into())?;
            }
        }
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), crypto()).build()?;
        let cfg = ServerConfig::builder_with_provider(crypto())
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert(&dir.join("identity.pem"))?], key(dir)?)?;
        let (mut ws, pin) = timeout(Duration::from_secs(5), async {
            let tls = TlsAcceptor::from(Arc::new(cfg)).accept(tcp).await?;
            let pin = digest(
                tls.get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|v| v.first())
                    .context("missing certificate")?,
            );
            let ws = tokio_tungstenite::accept_async_with_config(tls, ws_limits()).await?;
            Ok::<_, anyhow::Error>((ws, pin))
        })
        .await??;
        // The pinned leaf chooses the protocol before we decode any claims.
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM providers WHERE fingerprint=?)",
            [&pin],
            |r| r.get::<_, bool>(0),
        )? {
            return self
                .providers
                .accept(db, ws, pin, relayed.then_some(&self.relay_leases.provider))
                .await;
        }
        let hello = timeout(LEASE, receive(&mut ws)).await??;
        let Packet::Hello {
            worker,
            presence_seconds,
            invite,
            workspace_count,
            unavailable,
        } = hello
        else {
            bail!("expected hello")
        };
        ensure!(
            workspace_count.saturating_add(unavailable.len()) <= 256,
            "Too many workspaces"
        );
        let workspaces = timeout(LEASE, async {
            let mut items = Vec::with_capacity(workspace_count);
            for _ in 0..workspace_count {
                let Packet::Workspace { offer } = receive(&mut ws).await? else {
                    bail!("Expected workspace")
                };
                items.push(offer);
            }
            Ok::<_, anyhow::Error>(items)
        })
        .await??;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Request>(32);
        let (binding, registered) = {
            let mut peers = self.workers.lock().unwrap();
            ensure!(
                !self.machines.lock().unwrap().contains(&worker)
                    && workspaces.iter().all(|w| !peers.contains_key(&w.name)),
                "already connected"
            );
            let binding = enroll(&mut db, &worker, &pin, &workspaces, &unavailable, invite)?;
            let mut registered = Vec::new();
            for item in workspaces {
                let (root, enabled): (String, bool) = db.query_row(
                    "SELECT binding,enabled FROM workspaces WHERE machine=? AND name=?",
                    params![worker, item.name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let peer = Peer {
                    tx: tx.clone(),
                    tools: item.tools,
                    approval: item.approval,
                    policy: item.policy,
                    workspace: item.name.clone(),
                    root,
                    enabled: Arc::new(std::sync::atomic::AtomicBool::new(enabled)),
                };
                registered.push((item.name, peer));
            }
            self.machines.lock().unwrap().insert(worker.clone());
            peers.extend(registered.iter().cloned());
            (binding, registered)
        };
        self.inventory.send_replace(());
        let machine = worker.clone();
        let names = registered
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        let result = async move {
            send(&mut ws, &Packet::Welcome { local_uid }).await?;
            let mut channel = Channel {
                ws,
                traffic: relayed.then_some(&self.relay_leases.worker),
                is_control: |frame| match frame {
                    Packet::Beat | Packet::Renew { .. } | Packet::Cancel { .. } => true,
                    Packet::Input { text, .. } => text.is_empty(),
                    _ => false,
                },
            };
            let path = dir.to_owned();
            tokio::task::spawn_blocking(move || {
                for (w,peer) in registered {if peer.enabled.load(Relaxed) && reconcile(&path, &w, peer).is_err() {
                    eprintln!("Worker reconciliation interrupted");
                }}
            });
            let mut tick = interval(TICK);
            let mut presence = Presence::new(presence_seconds);
            let mut active: Option<(Uuid, Request)> = None;
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        presence.check(active.is_some())?;
                        check(&db, &worker, &pin, &binding)?;
                        let Some((id, request)) = &mut active else { continue };
                        let id = *id;
                        if !request.valid() {
                            channel.send(&Packet::Cancel { id }).await?;
                            continue;
                        }
                        channel.send(&Packet::Renew { id }).await?;
                        if relayed {
                            self.relay_leases.renewals.fetch_add(1, Relaxed);
                        }
                        if let Some(io) = &request.stream {
                            let text = io.read_input();
                            if !text.is_empty() && request.valid() {
                                channel.send(&Packet::Input { id, text }).await?;
                            }
                        }
                    }
                    Some(mut request) = rx.recv(), if active.is_none() => {
                        check(&db, &worker, &pin, &binding)?;
                        if !request.valid() { continue }
                        presence.observe(false)?;
                        let id = Uuid::new_v4();
                        // Keep the guard but release the argument buffer once sent.
                        let job = request.job.take().context("missing job")?;
                        channel.send(&Packet::Start { id, workspace:request.workspace.clone(), job: Box::new(job) }).await?;
                        if relayed { self.relay_leases.starts.fetch_add(1, Relaxed); }
                        active = Some((id, request));
                    }
                    msg = channel.receive() => {
                        presence.observe(active.is_some())?;
                        match msg? {
                            Packet::Beat => {
                                if active.is_none() {
                                    channel.send(&Packet::Beat).await?;
                                    if relayed { self.relay_leases.idle_beats.fetch_add(1, Relaxed); }
                                }
                            }
                            Packet::Output {id,text}=>{
                                let (sent,request)=active.as_ref().context("unexpected stream")?;
                                ensure!(id==*sent,"wrong stream");
                                if request.valid(){request.stream.as_ref().context("no terminal")?.output(&text)?;}
                            }
                            Packet::Done { id, answer } => {
                                let (sent, request) = active.take().context("unsolicited result")?;
                                ensure!(id == sent, "mismatched result");
                                check(&db, &worker, &pin, &binding)?;
                                let _ = request.reply.send(answer);
                            }
                            _ => bail!("unexpected worker packet"),
                        }
                    }
                }
            }
        }
        .await;
        {
            let mut peers = self.workers.lock().unwrap();
            self.machines.lock().unwrap().remove(&machine);
            for name in names {
                peers.remove(&name);
            }
        }
        self.inventory.send_replace(());
        result
    }
}
fn check(db: &Connection, worker: &str, pin: &str, binding: &str) -> Result<()> {
    // A remove and re-enrollment between ticks must retire the original
    // connection even if the operator reuses the name and certificate.
    db.query_row(
        "SELECT 1 FROM workers WHERE name=? AND fingerprint=? AND binding=? AND invite IS NULL",
        params![worker, pin, binding],
        |_| Ok(()),
    )?;
    Ok(())
}
fn enroll(
    db: &mut Connection,
    worker: &str,
    pin: &str,
    workspaces: &[WorkspaceOffer],
    unavailable: &[String],
    invite: Option<String>,
) -> Result<String> {
    use rusqlite::OptionalExtension;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(secret) = invite {
        ensure!(tx.execute("UPDATE workers SET invite=NULL,expires=NULL WHERE name=? AND fingerprint=? AND invite=? AND expires>?",
            params![worker,pin,digest(secret),now() as i64])?==1,"invalid invitation");
    }
    let binding = tx.query_row(
        "SELECT binding FROM workers WHERE name=? AND fingerprint=? AND invite IS NULL",
        params![worker, pin],
        |r| r.get(0),
    )?;
    ensure!(workspaces.len() <= 256, "invalid inventory");
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE name=?1 AND machine<>?1)",
            [worker],
            |r| r.get::<_, bool>(0)
        )?,
        "Reserved machine name"
    );
    // A models-only machine consumes its invitation without retaining
    // provisional permissions for a folder it did not offer.
    let mut seen = std::collections::HashSet::new();
    for id in unavailable {
        name(id)?;
        ensure!(seen.insert(id.as_str()), "Duplicate workspace");
    }
    if !seen.contains(worker) && !workspaces.iter().any(|w| w.name == worker) {
        tx.execute("DELETE FROM grants WHERE worker=?", [worker])?;
    }
    for item in workspaces {
        name(&item.name)?;
        let label = display_label(&item.label)?;
        ensure!(
            seen.insert(item.name.as_str())
                && item.root.len() == 64
                && item.policy.len() == 64
                && item.tools.len() <= 22
                && item
                    .tools
                    .iter()
                    .filter(|s| command_kind(s).is_some())
                    .count()
                    <= 1
                && item.tools.iter().all(|s| s
                    .strip_prefix("runner:")
                    .is_some_and(|id| name(id).is_ok())
                    || matches!(
                        s.as_str(),
                        "read"
                            | "list"
                            | "search"
                            | "grep"
                            | "create"
                            | "edit_lines"
                            | "powershell"
                            | "shell"
                            | "sandbox"
                            | "patch"
                            | "test"
                            | "range"
                            | "transfer"
                            | "desktop"
                            | "terminal"
                    )),
            "invalid inventory"
        );
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT machine,root FROM workspaces WHERE name=?",
                [&item.name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((owner, root)) = prior {
            ensure!(
                owner == worker && root == item.root,
                "workspace identity changed"
            );
        } else {
            // Only the name approved at enrollment can consume preexisting grants.
            if item.name != worker {
                ensure!(item.name.starts_with("ws-") && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workers WHERE name=?1 UNION ALL SELECT 1 FROM grants WHERE worker=?1)",
                    [&item.name],|r|r.get::<_,bool>(0))?,"reserved workspace");
            }
            tx.execute(
                "INSERT INTO workspaces(name,machine,root,label) VALUES(?,?,?,?)",
                params![item.name, worker, item.root, label],
            )?;
            if item.name != worker {
                workspaces::grant_owner(&tx, &item.name)?;
            }
        }
    }
    let previous = tx
        .prepare("SELECT name FROM workspaces WHERE machine=?")?
        .query_map([worker], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in previous {
        if !seen.contains(id.as_str()) {
            tx.execute("DELETE FROM workspaces WHERE name=?", [id])?;
        }
    }
    tx.commit()?;
    Ok(binding)
}
// A denied lookup says nothing about whether the earlier execution ran.
// The journal records an actual denial as a Result containing Denied.
pub(super) fn receipt(answer: Answer) -> Answer {
    match answer {
        Answer::Result { .. } | Answer::Absent => answer,
        _ => Answer::Unknown,
    }
}

pub(super) fn record(db: &Connection, call: Uuid, answer: &Answer) -> Result<()> {
    let status = match answer {
        Answer::Result {
            result: ToolResult::Applied,
        } => "applied",
        Answer::Result {
            result: ToolResult::Output { status, .. },
        } if status == "range" => "read",
        Answer::Result {
            result: ToolResult::Output { status, .. },
        } => crate::agent::history::execution_status(status).unwrap_or("unknown"),
        Answer::Result {
            result: ToolResult::Denied,
        }
        | Answer::Denied => "denied",
        Answer::Result { .. } => "read",
        Answer::Absent => "not accepted",
        _ => "unknown",
    };
    let tx = db.unchecked_transaction()?;
    // A late reconnect or failed lookup must not overwrite a settled receipt.
    // An absent marker can precede dequeue of a newly sent job on reconnect.
    if tx.execute(
        "UPDATE calls SET status=? WHERE call=? AND status IN ('sent','unknown','not accepted')",
        params![status, call.to_string()],
    )? == 1
    {
        // Keep the approval audit vocabulary stable. The calls ledger
        // distinguishes command success, failure and unknown completion.
        let audit = match status {
            "exit 0" | "nonzero exit" | "terminated" => "executed",
            other => other,
        };
        tx.execute(
            "UPDATE approvals SET outcome=?,finished_ms=? WHERE call=? AND decision='approved'",
            params![audit, now() as i64, call.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(())
}
fn reconcile(dir: &Path, worker: &str, peer: Peer) -> Result<()> {
    let db = open(dir)?;
    let mut cursor = 0i64;
    let last: i64 = db.query_row("SELECT coalesce(max(rowid),0) FROM calls", [], |r| r.get(0))?;
    while cursor < last {
        let calls = {
            let mut q = db.prepare(
                "SELECT rowid,call FROM calls WHERE worker=? AND root=?
                 AND status IN ('sent','unknown') AND rowid>? AND rowid<=?
                 ORDER BY rowid LIMIT 32",
            )?;
            q.query_map(params![worker, peer.root, cursor, last], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if calls.is_empty() {
            break;
        }
        for (row, raw) in calls {
            let call = raw.parse()?;
            let answer = peer.call(Job::Lookup { call }, Instant::now() + LEASE, || true)?;
            record(&db, call, &receipt(answer))?;
            cursor = row;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmed_matching_worker_receipts_resolve_prior_execution() -> Result<()> {
        use crate::protocol::{CallId, Effect, Event, EventKind, RequestId, RunId, SessionId};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("history.sqlite3");
        let db = Connection::open(&path)?;
        db.execute_batch(include_str!("../schema.sql"))?;
        db.execute_batch(include_str!("shared.sql"))?;
        let session = SessionId::random();
        let run = RunId::random();
        let call = CallId::random();
        db.execute(
            "INSERT INTO sessions VALUES(?,'workspace')",
            [session.to_string()],
        )?;
        db.execute(
            "INSERT INTO runs VALUES(?,?,'request',1)",
            params![run.to_string(), session.to_string()],
        )?;
        db.execute("INSERT INTO scopes(session,owner,segment,worker,root,profile,destination) VALUES(?,'ari','lab','desk','root','chat','pin')",[session.to_string()])?;
        db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms,decision) VALUES(?,?,'ari','desk','shell','','','',0,0,'approved')",params![call.to_string(),run.to_string()])?;
        db.execute(
            "INSERT INTO turns VALUES(?,'ari','local','chat',0)",
            [run.to_string()],
        )?;
        db.execute(
            "INSERT INTO calls VALUES(?,?,'desk','other-root','sent',0)",
            params![call.to_string(), run.to_string()],
        )?;
        let mut history = crate::agent::History::default();
        history.observe(&Event {
            session,
            run,
            sequence: 1,
            kind: EventKind::User {
                request: RequestId::random(),
                text: "check".into(),
            },
        });
        history.observe(&Event {
            session,
            run,
            sequence: 2,
            kind: EventKind::Action {
                call,
                effect: Effect::Execute,
            },
        });
        let result = |status: &str| Answer::Result {
            result: ToolResult::Output {
                status: status.into(),
                text: "workspace contents".into(),
                omitted_bytes: 0,
                handle: None,
            },
        };
        assert!(matches!(receipt(Answer::Denied), Answer::Unknown));
        record(&db, call.into(), &Answer::Absent)?;
        record(&db, call.into(), &result("unknown"))?;
        let status = || {
            db.query_row("SELECT status FROM calls", [], |row| {
                row.get::<_, String>(0)
            })
        };
        assert_eq!(status()?, "unknown");
        record(&db, call.into(), &result("exit 1"))?;
        record(&db, call.into(), &Answer::Unknown)?;
        assert_eq!(status()?, "nonzero exit");
        let store = crate::store::Store::shared(Connection::open(path)?, session);
        store.recover_history(&mut history)?;
        assert!(history.unresolved());
        db.execute("UPDATE calls SET root='root'", [])?;
        store.recover_history(&mut history)?;
        assert!(!history.unresolved());
        Ok(())
    }

    #[test]
    fn enrollment_requires_both_pins_and_an_unused_live_invitation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = state::init(&dir.path().canonicalize()?)?;
        db.execute(
            "INSERT INTO workers(name,fingerprint,cert,invite,expires) VALUES('alpha','pin',X'00',?,0)",
            [digest("ticket")],
        )?;
        let offer = |path: &str| {
            [WorkspaceOffer {
                name: "alpha".into(),
                label: "A".into(),
                root: digest(path),
                policy: digest("policy"),
                tools: vec![],
                approval: ApprovalMode::Ask,
            }]
        };
        let ticket = || Some("ticket".to_owned());
        assert!(enroll(&mut db, "alpha", "pin", &offer("root"), &[], ticket()).is_err());
        db.execute("UPDATE workers SET expires=?", [now() as i64 + 30_000])?;
        assert!(enroll(&mut db, "alpha", "pin", &offer("root"), &[], None).is_err());
        assert!(enroll(&mut db, "alpha", "other", &offer("root"), &[], ticket()).is_err());
        assert!(enroll(&mut db, "unknown", "pin", &offer("root"), &[], ticket()).is_err());
        enroll(&mut db, "alpha", "pin", &offer("root"), &[], ticket())?;
        assert!(enroll(&mut db, "alpha", "pin", &offer("root"), &[], ticket()).is_err());
        assert!(enroll(&mut db, "alpha", "pin", &offer("new-root"), &[], None).is_err());
        let binding = enroll(&mut db, "alpha", "pin", &offer("root"), &[], None)?;
        state::admin(&dir.path().canonicalize()?, "unpair", &["alpha"])?;
        assert!(check(&db, "alpha", "pin", &binding).is_err());
        db.execute(
            "INSERT INTO workers(name,fingerprint,cert) VALUES('alpha','pin',X'00')",
            [],
        )?;
        assert!(check(&db, "alpha", "pin", &binding).is_err());
        Ok(())
    }
    #[test]
    fn inventory_is_atomic_and_scoped_to_the_enrolled_machine() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = state::init(&dir.path().canonicalize()?)?;
        db.execute_batch(
            "INSERT INTO workers(name,fingerprint,cert) VALUES('one','1',X'00'),('two','2',X'01');
            INSERT INTO accounts(name,uid,owner) VALUES('alex','owner',1);",
        )?;
        let offer = |name: &str| WorkspaceOffer {
            name: name.into(),
            label: "Folder".into(),
            root: digest(name),
            tools: vec!["read".into()],
            approval: ApprovalMode::Ask,
            policy: digest("policy"),
        };
        enroll(
            &mut db,
            "one",
            "1",
            &[offer("one"), offer("ws-a")],
            &[],
            None,
        )?;
        enroll(&mut db, "two", "2", &[], &[], None)?;
        assert!(
            enroll(
                &mut db,
                "two",
                "2",
                &[offer("ws-b"), offer("ws-a")],
                &[],
                None
            )
            .is_err()
        );
        assert!(
            enroll(
                &mut db,
                "one",
                "1",
                &[offer("ws-a"), offer("ws-a")],
                &[],
                None
            )
            .is_err()
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM workspaces", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        let binding = |db: &Connection| {
            db.query_row(
                "SELECT binding FROM workspaces WHERE name='ws-a'",
                [],
                |r| r.get::<_, String>(0),
            )
        };
        let first = binding(&db)?;
        enroll(
            &mut db,
            "one",
            "1",
            &[offer("one")],
            &["ws-a".to_owned()],
            None,
        )?;
        assert_eq!(first, binding(&db)?);
        enroll(&mut db, "one", "1", &[offer("one")], &[], None)?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM grants WHERE worker='ws-a'", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        enroll(
            &mut db,
            "one",
            "1",
            &[offer("one"), offer("ws-a")],
            &[],
            None,
        )?;
        assert_ne!(first, binding(&db)?);
        Ok(())
    }
    #[test]
    fn worker_protocol_rejects_unsupported_and_ambiguous_frames() {
        assert!(decode::<Packet>(b"{\"version\":0,\"body\":{\"kind\":\"beat\"}}\n").is_err());
        assert!(decode::<Packet>(b"{\"version\":1,\"body\":{\"kind\":\"beat\"}}\n{}\n").is_err());
        assert!(decode::<Packet>(&vec![0; MAX_FRAME + 1]).is_err());
    }
}
