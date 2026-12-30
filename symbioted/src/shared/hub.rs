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
    job: Option<Job>,
    stream: Option<stream::Stream>,
    allowed: Box<dyn Fn() -> bool + Send>,
    reply: mpsc::SyncSender<Answer>,
    deadline: Instant,
}
impl Request {
    fn valid(&self) -> bool {
        Instant::now() < self.deadline && (self.allowed)()
    }
}
#[derive(Clone)]
pub(super) struct Peer {
    pub tools: Vec<String>,
    pub approval: ApprovalMode,
    pub policy: String,
    pub root: String,
    tx: tokio::sync::mpsc::Sender<Request>,
}
impl Peer {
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
    pub(super) providers: provider::Providers,
}
impl Hub {
    pub fn peer(&self, worker: &str) -> Result<Peer> {
        self.workers
            .lock()
            .unwrap()
            .get(worker)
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
            tools,
            approval,
            policy,
            workspace,
        } = hello
        else {
            bail!("expected hello")
        };
        ensure!(
            workspace.len() == 64
                && policy.len() == 64
                && tools.len() <= 10
                && tools.iter().filter(|s| command_kind(s).is_some()).count() <= 1
                && tools.iter().all(|s| matches!(
                    s.as_str(),
                    "read"
                        | "list"
                        | "search"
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
        let binding = enroll(&mut db, &worker, &pin, &workspace, invite)?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let peer = Peer {
            tx,
            tools,
            approval,
            policy,
            root: binding.clone(),
        };
        {
            let mut peers = self.workers.lock().unwrap();
            ensure!(!peers.contains_key(&worker), "already connected");
            peers.insert(worker.clone(), peer.clone());
        }
        self.inventory.send_replace(());
        let registered = worker.clone();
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
            let w = worker.clone();
            tokio::task::spawn_blocking(move || {
                if reconcile(&path, &w, peer).is_err() {
                    eprintln!("Worker reconciliation interrupted");
                }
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
                        channel.send(&Packet::Start { id, job: Box::new(job) }).await?;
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
        self.workers.lock().unwrap().remove(&registered);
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
    workspace: &str,
    invite: Option<String>,
) -> Result<String> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(secret) = invite {
        let changed = tx.execute(
            "UPDATE workers SET workspace=?,invite=NULL,expires=NULL
            WHERE name=? AND fingerprint=? AND invite=? AND expires>?
            AND (workspace IS NULL OR workspace=?)",
            params![
                workspace,
                worker,
                pin,
                digest(secret),
                now() as i64,
                workspace
            ],
        )?;
        ensure!(changed == 1, "invalid invitation");
    } else {
        tx.query_row(
            "SELECT 1 FROM workers WHERE name=? AND fingerprint=? AND workspace=? AND invite IS NULL",
            params![worker, pin, workspace],
            |_| Ok(()),
        )?;
    }
    let binding = tx.query_row("SELECT binding FROM workers WHERE name=?", [worker], |r| {
        r.get(0)
    })?;
    tx.commit()?;
    Ok(binding)
}
pub(super) fn record(db: &Connection, call: Uuid, answer: &Answer) -> Result<()> {
    let status = match answer {
        Answer::Result {
            result: ToolResult::Applied,
        } => "applied",
        Answer::Result {
            result: ToolResult::Output { status, .. },
        } => match status.as_str() {
            "cancelled" => "cancelled",
            "timeout" => "timeout",
            "output limit" => "output limit",
            _ => "executed",
        },
        Answer::Result {
            result: ToolResult::Denied,
        }
        | Answer::Denied => "denied",
        Answer::Result { .. } => "read",
        Answer::Absent => "not accepted",
        _ => "unknown",
    };
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE calls SET status=? WHERE call=?",
        params![status, call.to_string()],
    )?;
    tx.execute(
        "UPDATE approvals SET outcome=?,finished_ms=? WHERE call=? AND decision='approved'",
        params![status, now() as i64, call.to_string()],
    )?;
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
            record(&db, call, &answer)?;
            cursor = row;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enrollment_requires_both_pins_and_an_unused_live_invitation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = state::init(&dir.path().canonicalize()?)?;
        db.execute(
            "INSERT INTO workers(name,fingerprint,cert,invite,expires,workspace) VALUES('alpha','pin',X'00',?,0,NULL)",
            [digest("ticket")],
        )?;
        let ticket = || Some("ticket".to_owned());
        assert!(enroll(&mut db, "alpha", "pin", "root", ticket()).is_err());
        db.execute("UPDATE workers SET expires=?", [now() as i64 + 30_000])?;
        assert!(enroll(&mut db, "alpha", "pin", "root", None).is_err());
        assert!(enroll(&mut db, "alpha", "other", "root", ticket()).is_err());
        assert!(enroll(&mut db, "unknown", "pin", "root", ticket()).is_err());
        enroll(&mut db, "alpha", "pin", "root", ticket())?;
        assert!(enroll(&mut db, "alpha", "pin", "root", ticket()).is_err());
        assert!(enroll(&mut db, "alpha", "pin", "new-root", None).is_err());
        let binding = enroll(&mut db, "alpha", "pin", "root", None)?;
        state::admin(&dir.path().canonicalize()?, "unpair", &["alpha"])?;
        assert!(check(&db, "alpha", "pin", &binding).is_err());
        db.execute(
            "INSERT INTO workers(name,fingerprint,cert,workspace) VALUES('alpha','pin',X'00','root')",
            [],
        )?;
        assert!(check(&db, "alpha", "pin", &binding).is_err());
        Ok(())
    }
    #[test]
    fn worker_protocol_rejects_unsupported_and_ambiguous_frames() {
        assert!(decode::<Packet>(b"{\"version\":0,\"body\":{\"kind\":\"beat\"}}\n").is_err());
        assert!(decode::<Packet>(b"{\"version\":1,\"body\":{\"kind\":\"beat\"}}\n{}\n").is_err());
        assert!(decode::<Packet>(&vec![0; MAX_FRAME + 1]).is_err());
    }
}
