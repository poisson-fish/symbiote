//! Peer-to-peer fleet provider discovery and streaming inference over the Nexus relay.
//! Credentials and private endpoints stay strictly on the machine hosting the provider.
use super::{api::App, models::Model, state::Client, *};
use crate::{
    agent::{Chunk, Control, Counts, Limits, LiveStream, ModelRequest, Provider, Stream},
    protocol::{
        Tools,
        provider::{Destination, Feature, Outbound, PublicProfile},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    sync::{Notify, Semaphore},
    time::{sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{RootCertStore, ServerConfig, server::WebPkiClientVerifier, version::TLS13},
};
use tokio_util::codec::{FramedRead, LinesCodec};

const HANDSHAKE: Duration = Duration::from_secs(10);
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONCURRENT_INFER: usize = 8;
const MAX_FLEET_LINE: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Peer {
    pub id: Uuid,
    pub name: Option<String>,
    pub pin: String,
    pub cert: String,
    #[serde(default)]
    pub share_providers: bool,
    #[serde(default)]
    pub online: bool,
}

impl Peer {
    pub(super) fn display_name(&self) -> String {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Machine {}", &self.id.to_string()[..8]))
    }

    pub(super) fn der(&self) -> Result<CertificateDer<'static>> {
        let bytes = STANDARD.decode(&self.cert)?;
        ensure!(bytes.len() <= 4096, "oversize peer certificate");
        ensure!(digest(&bytes) == self.pin, "peer certificate mismatch");
        Ok(CertificateDer::from(bytes))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Advertised {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    replay: bool,
    id: String,
    profile: PublicProfile,
    limits: Limits,
    revision: String,
    daily_runs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command_approval: Option<ApprovalMode>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum FleetRequest {
    Describe {
        #[serde(default)]
        include_approval: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_replay: bool,
    },
    Infer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<Uuid>,
        profile: String,
        revision: String,
        context: ModelRequest,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum FleetFrame {
    Catalog { profiles: Vec<Advertised> },
    Text { text: String },
    ToolJson { json: String },
    Usage { usage: Counts },
    Replay { bytes: u32 },
    Length,
    Stop,
    Failed { message: String },
}

#[derive(Clone)]
struct CachedModel {
    replay: bool,
    peer_id: Uuid,
    peer_cert: CertificateDer<'static>,
    profile_id: String,
    remote_revision: String,
    profile: PublicProfile,
    limits: Limits,
    model: Model,
    command_approval: ApprovalMode,
}

#[derive(Clone)]
pub(super) struct Fleet {
    continuations: Arc<super::replay::ReplayCache>,
    dir: PathBuf,
    own_pin: String,
    handle: tokio::runtime::Handle,
    peers: Arc<Mutex<Vec<Peer>>>,
    models: Arc<Mutex<Vec<CachedModel>>>,
    peer_errors: Arc<Mutex<BTreeMap<Uuid, String>>>,
    notify: Arc<Notify>,
    infer_slots: Arc<Semaphore>,
}

impl Fleet {
    pub(super) fn new(dir: PathBuf, own_pin: String) -> Self {
        Self {
            dir,
            own_pin,
            continuations: Default::default(),
            handle: tokio::runtime::Handle::current(),
            peers: Default::default(),
            models: Default::default(),
            peer_errors: Default::default(),
            notify: Arc::new(Notify::new()),
            infer_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_INFER)),
        }
    }

    pub(super) fn refresh(&self) {
        self.notify.notify_one();
    }

    pub(super) fn peer_by_pin(&self, pin: &str) -> Option<Peer> {
        self.peers
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.pin == pin && p.pin != self.own_pin)
            .cloned()
    }

    pub(super) fn authorized(&self) -> Vec<Model> {
        self.models
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.model.clone())
            .collect()
    }

    pub(super) fn resolve(&self, selector: &str, expected_revision: &str) -> Result<FleetProvider> {
        let entry = self
            .models
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.model.selector == selector && m.model.revision == expected_revision)
            .cloned()
            .context("fleet provider unavailable or changed")?;
        Ok(FleetProvider {
            turn: entry.replay.then(Uuid::new_v4),
            replay_bytes: Default::default(),
            dir: self.dir.clone(),
            handle: self.handle.clone(),
            peer_id: entry.peer_id,
            peer_cert: entry.peer_cert,
            profile_id: entry.profile_id,
            remote_revision: entry.remote_revision,
            command_approval: entry.command_approval,
            profile: entry.profile,
            limits: Limits {
                context_tokens: entry.model.context_tokens(),
                ..entry.limits
            },
            label: entry.model.label(),
            scope: entry.model.revision,
        })
    }

    pub(super) async fn sync_once(&self) -> Result<bool> {
        self.continuations.expire();
        let link = relay::Link::managed(&self.dir, true)?;
        let peers = timeout(CALL_TIMEOUT, link.fleet()).await??;
        *self.peers.lock().unwrap() = peers.clone();
        let mut next = Vec::new();
        let mut active_peers = BTreeSet::new();
        for peer in &peers {
            if peer.pin == self.own_pin || !peer.online || !peer.share_providers {
                continue;
            }
            active_peers.insert(peer.id);
            let display = peer.display_name();
            let cert = match peer.der() {
                Ok(cert) => cert,
                Err(err) => {
                    self.note_peer_error(peer.id, &display, &err.to_string());
                    continue;
                }
            };
            let profiles = match fetch_catalog(&link, peer.id, cert.clone()).await {
                Ok(profiles) => {
                    self.peer_errors.lock().unwrap().remove(&peer.id);
                    profiles
                }
                Err(err) => {
                    self.note_peer_error(peer.id, &display, &err.to_string());
                    continue;
                }
            };
            let device_key = format!("fleet-{}", &peer.id.simple().to_string()[..12]);
            let binding = format!("fleet-{}", peer.id.simple());
            for item in profiles {
                if let Err(err) = validate_advertised(&item) {
                    eprintln!("Skipped invalid fleet model from {display}: {err}");
                    continue;
                }
                let Ok(mut model) = Model::remote(
                    &device_key,
                    &binding,
                    &item.revision,
                    &display,
                    &item.profile,
                ) else {
                    continue;
                };
                model.provider = display.clone();
                next.push(CachedModel {
                    replay: item.replay,
                    peer_id: peer.id,
                    peer_cert: cert.clone(),
                    profile_id: item.id,
                    remote_revision: item.revision,
                    // Older publishers do not supply a limit. Always ask in that case.
                    command_approval: item.command_approval.unwrap_or_default(),
                    profile: item.profile,
                    limits: item.limits,
                    model,
                });
            }
        }
        self.peer_errors
            .lock()
            .unwrap()
            .retain(|id, _| active_peers.contains(id));
        next.sort_by(|a, b| a.model.selector.cmp(&b.model.selector));
        let mut guard = self.models.lock().unwrap();
        // Limits are deliberately outside the destination pin. Refresh the
        // cached admission policy even when a profile keeps the same model.
        let changed = guard.len() != next.len()
            || guard.iter().zip(&next).any(|(old, new)| {
                old.model.selector != new.model.selector
                    || old.model.revision != new.model.revision
                    || old.command_approval != new.command_approval
                    || old.replay != new.replay
                    || old.limits != new.limits
            });
        if changed {
            *guard = next;
        }
        Ok(changed)
    }

    fn note_peer_error(&self, peer_id: Uuid, display: &str, msg: &str) {
        let mut errors = self.peer_errors.lock().unwrap();
        if errors.get(&peer_id).map(String::as_str) != Some(msg) {
            eprintln!("Fleet peer {display} catalog unavailable: {msg}");
            errors.insert(peer_id, msg.to_owned());
        }
    }
}

fn validate_advertised(item: &Advertised) -> Result<()> {
    let p = &item.profile;
    name(&item.id)?;
    item.limits.validate(p.context_tokens)?;
    ensure!(
        item.revision.len() == 64
            && item.revision.bytes().all(|b| b.is_ascii_hexdigit())
            && (1..=128).contains(&p.model.len())
            && p.model.bytes().all(|b| b.is_ascii_graphic())
            && p.origin.len() <= 512
            && p.context_tokens > 1
            && matches!(
                p.destination,
                Destination::Local | Destination::Hosted | Destination::Tailnet
            )
            && (p.outbound == Outbound::Workspace
                || p.features
                    .iter()
                    .all(|f| matches!(f, Feature::Usage | Feature::Anthropic))),
        "invalid fleet profile"
    );
    Ok(())
}

async fn fetch_catalog(
    link: &relay::Link,
    peer_id: Uuid,
    cert: CertificateDer<'static>,
) -> Result<Vec<Advertised>> {
    // Strict older peers close on an unknown field. Only retry catalog
    // discovery, never an inference which may already have incurred a charge.
    match describe(link, peer_id, cert.clone(), true).await {
        Ok(profiles) => Ok(profiles),
        Err(_) => describe(link, peer_id, cert, false).await,
    }
}

async fn describe(
    link: &relay::Link,
    peer_id: Uuid,
    cert: CertificateDer<'static>,
    include_replay: bool,
) -> Result<Vec<Advertised>> {
    timeout(CALL_TIMEOUT, async {
        let stream = link.dial_peer(peer_id, cert).await?;
        let (input, mut out) = tokio::io::split(stream);
        let mut req = serde_json::to_vec(&FleetRequest::Describe {
            include_approval: true,
            include_replay,
        })?;
        req.push(b'\n');
        out.write_all(&req).await?;
        out.flush().await?;
        let mut lines = FramedRead::new(input, LinesCodec::new_with_max_length(MAX_FLEET_LINE));
        let line = lines.next().await.context("closed")??;
        let FleetFrame::Catalog { profiles } = serde_json::from_str(&line)? else {
            bail!("unexpected fleet response");
        };
        Ok(profiles)
    })
    .await?
}

pub(super) async fn supervise(app: Arc<App>) {
    if app.cfg.network != Network::Nexus {
        return;
    }
    let mut last_err: Option<String> = None;
    loop {
        let active = !app.manager.managed || app.manager.claimed.load(Ordering::Relaxed);
        if active {
            match app.fleet.sync_once().await {
                Ok(true) => {
                    last_err = None;
                    app.hub.inventory.send_replace(());
                }
                Ok(false) => {
                    last_err = None;
                }
                Err(err) => {
                    let msg = err.to_string();
                    if last_err.as_deref() != Some(msg.as_str()) {
                        eprintln!("Fleet sync unavailable: {msg}");
                        last_err = Some(msg);
                    }
                }
            }
        }
        tokio::select! {
            _ = app.fleet.notify.notified() => (),
            _ = sleep(Duration::from_secs(10)) => (),
        }
    }
}

pub(super) async fn serve(app: Arc<App>, io: DuplexStream, claimed_pin: String) -> Result<()> {
    let mut peer = app.fleet.peer_by_pin(&claimed_pin);
    if peer.is_none() {
        let _ = app.fleet.sync_once().await;
        peer = app.fleet.peer_by_pin(&claimed_pin);
    }
    let peer = peer.context("unknown fleet peer")?;
    let peer_der = peer.der()?;
    let link_dir = app.dir.join("link");
    let mut roots = RootCertStore::empty();
    roots.add(peer_der)?;
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), crypto()).build()?;
    let mut cfg = ServerConfig::builder_with_provider(crypto())
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert(&link_dir.join("identity.pem"))?], key(&link_dir)?)?;
    cfg.alpn_protocols = vec![b"device.symbiote.invalid".to_vec()];
    cfg.send_tls13_tickets = 0;
    let tls = timeout(HANDSHAKE, TlsAcceptor::from(Arc::new(cfg)).accept(io)).await??;
    let leaf_pin = digest(
        tls.get_ref()
            .1
            .peer_certificates()
            .and_then(|v| v.first())
            .context("missing peer certificate")?,
    );
    ensure!(leaf_pin == claimed_pin, "peer pin mismatch");
    let (input, mut out) = tokio::io::split(tls);
    let mut lines = FramedRead::new(input, LinesCodec::new_with_max_length(MAX_FLEET_LINE));
    let raw = timeout(HANDSHAKE, lines.next())
        .await?
        .context("closed")??;
    let request: FleetRequest = serde_json::from_str(&raw)?;
    match request {
        FleetRequest::Describe {
            include_approval,
            include_replay,
        } => {
            let db = state::open(&app.dir)?;
            let shared = browser_profiles::shared_for_fleet(&app.dir, &db)?;
            let profiles = shared
                .into_iter()
                .filter(|s| {
                    include_replay
                        || !s.profile.features.iter().any(|feature| {
                            matches!(
                                feature,
                                Feature::Grep
                                    | Feature::Create
                                    | Feature::WorkerSystem
                                    | Feature::WorkerGpus
                                    | Feature::WorkerNetwork
                                    | Feature::Anthropic
                                    | Feature::Replay
                            )
                        })
                })
                .map(|s| Advertised {
                    replay: include_replay,
                    id: s.id,
                    profile: s.profile,
                    limits: s.limits,
                    revision: s.revision,
                    daily_runs: s.daily_runs,
                    command_approval: include_approval.then_some(s.command_approval),
                })
                .collect();
            let mut bytes = serde_json::to_vec(&FleetFrame::Catalog { profiles })?;
            bytes.push(b'\n');
            timeout(HANDSHAKE, out.write_all(&bytes)).await??;
            out.flush().await?;
            let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
            let _ = timeout(Duration::from_secs(2), lines.next()).await;
        }
        FleetRequest::Infer {
            turn,
            profile,
            revision,
            context,
        } => {
            let Ok(_slot) = app.fleet.infer_slots.clone().try_acquire_owned() else {
                write_frame(
                    &mut out,
                    &FleetFrame::Failed {
                        message: "Hosting machine is busy.".into(),
                    },
                )
                .await?;
                let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
                let _ = timeout(Duration::from_secs(2), lines.next()).await;
                return Ok(());
            };
            let (mut model, daily_runs, actual_revision) = {
                let db = state::open(&app.dir)?;
                browser_profiles::resolve_fleet(&app.dir, &db, &profile)?
            };
            if actual_revision != revision {
                write_frame(
                    &mut out,
                    &FleetFrame::Failed {
                        message: "Fleet model configuration changed.".into(),
                    },
                )
                .await?;
                let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
                let _ = timeout(Duration::from_secs(2), lines.next()).await;
                return Ok(());
            }
            let scope = (&leaf_pin, &profile, &revision);
            let cache = &app.fleet.continuations;
            ensure!(
                turn.is_some() || !model.profile.features.contains(&Feature::Anthropic),
                "native profile requires replay"
            );
            let mut replay = if let Some(turn) = turn {
                let store = cache.open(scope, turn, &context)?;
                model.set_replay(store.store.clone());
                Some(store)
            } else {
                None
            };
            if let Err(err) = validate_infer_request(&model, &context) {
                write_frame(
                    &mut out,
                    &FleetFrame::Failed {
                        message: err.to_string(),
                    },
                )
                .await?;
                let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
                let _ = timeout(Duration::from_secs(2), lines.next()).await;
                return Ok(());
            }
            {
                let mut db = state::open(&app.dir)?;
                if !reserve_fleet_turn(&mut db, &leaf_pin, &profile, daily_runs)? {
                    write_frame(
                        &mut out,
                        &FleetFrame::Failed {
                            message: "Daily quota reached on hosting machine.".into(),
                        },
                    )
                    .await?;
                    let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
                    let _ = timeout(Duration::from_secs(2), lines.next()).await;
                    return Ok(());
                }
            }
            let (tx, mut rx) = tokio::sync::mpsc::channel::<FleetFrame>(32);
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_worker = cancel.clone();
            let continuing = !context.observations.is_empty();
            let worker = tokio::task::spawn_blocking(move || {
                let deadline =
                    std::time::Instant::now() + Duration::from_secs(model.limits().seconds);
                let control = Control {
                    cancel: &cancel_worker,
                    deadline,
                };
                match model.controlled(&context, control) {
                    Ok(stream) => {
                        for item in stream {
                            let frame = match item {
                                Ok(Chunk::Text(text)) => {
                                    for part in crate::agent::text_frames(&text) {
                                        if tx
                                            .blocking_send(FleetFrame::Text {
                                                text: part.to_owned(),
                                            })
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    continue;
                                }
                                Ok(Chunk::ToolJson(json)) => FleetFrame::ToolJson { json },
                                Ok(Chunk::Usage(usage)) => FleetFrame::Usage { usage },
                                Ok(Chunk::Length) => FleetFrame::Length,
                                Ok(Chunk::Stop) => FleetFrame::Stop,
                                Err(e) => FleetFrame::Failed {
                                    message: e.to_string(),
                                },
                            };
                            let done = matches!(
                                frame,
                                FleetFrame::Stop | FleetFrame::Length | FleetFrame::Failed { .. }
                            );
                            if tx.blocking_send(frame).is_err() || done {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.blocking_send(FleetFrame::Failed {
                            message: e.to_string(),
                        });
                    }
                }
            });
            let mut tool = false;
            let mut accepted = false;
            while let Some(frame) = rx.recv().await {
                if let FleetFrame::ToolJson { json } = &frame {
                    tool = true;
                    accepted = serde_json::from_str::<crate::protocol::Tool>(json)
                        .is_ok_and(|action| action.validate().is_ok());
                }
                let stop = matches!(frame, FleetFrame::Stop);
                if stop
                    && tool
                    && let Some(lease) = replay.take()
                {
                    let bytes = lease.store.overhead_bytes() as u32;
                    if accepted || continuing {
                        lease.preserve();
                    } else {
                        drop(lease);
                    }
                    if write_frame(&mut out, &FleetFrame::Replay { bytes })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                let done = matches!(
                    frame,
                    FleetFrame::Stop | FleetFrame::Length | FleetFrame::Failed { .. }
                );
                if write_frame(&mut out, &frame).await.is_err() {
                    break;
                }
                if done {
                    break;
                }
            }
            cancel.store(true, Ordering::Release);
            let _ = worker.await;
            let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
            let _ = timeout(Duration::from_secs(2), lines.next()).await;
        }
    }
    Ok(())
}

async fn write_frame<W: AsyncWrite + Unpin>(out: &mut W, frame: &FleetFrame) -> Result<()> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    timeout(CALL_TIMEOUT, out.write_all(&bytes)).await??;
    timeout(CALL_TIMEOUT, out.flush()).await??;
    Ok(())
}

pub(super) struct FleetProvider {
    turn: Option<Uuid>,
    replay_bytes: Arc<AtomicUsize>,
    pub command_approval: ApprovalMode,
    dir: PathBuf,
    handle: tokio::runtime::Handle,
    peer_id: Uuid,
    peer_cert: CertificateDer<'static>,
    profile_id: String,
    remote_revision: String,
    profile: PublicProfile,
    limits: Limits,
    label: String,
    scope: String,
}

struct FleetStream<'a> {
    rx: std::sync::mpsc::Receiver<Result<FleetFrame>>,
    task: tokio::task::JoinHandle<()>,
    control: Control<'a>,
    done: bool,
}

impl Drop for FleetStream<'_> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Iterator for FleetStream<'_> {
    type Item = Result<Chunk>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if self.control.stopped() {
                self.done = true;
                self.task.abort();
                return Some(Err(anyhow::anyhow!("cancelled")));
            }
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(FleetFrame::Text { text })) => return Some(Ok(Chunk::Text(text))),
                Ok(Ok(FleetFrame::ToolJson { json })) => return Some(Ok(Chunk::ToolJson(json))),
                Ok(Ok(FleetFrame::Usage { usage })) => return Some(Ok(Chunk::Usage(usage))),
                Ok(Ok(FleetFrame::Length)) => {
                    self.done = true;
                    return Some(Ok(Chunk::Length));
                }
                Ok(Ok(FleetFrame::Stop)) => {
                    self.done = true;
                    return Some(Ok(Chunk::Stop));
                }
                Ok(Ok(FleetFrame::Failed { message })) => {
                    self.done = true;
                    return Some(Err(anyhow::anyhow!("{message}")));
                }
                Ok(Ok(FleetFrame::Catalog { .. } | FleetFrame::Replay { .. })) => {
                    self.done = true;
                    return Some(Err(anyhow::anyhow!("unexpected fleet catalog")));
                }
                Ok(Err(e)) => {
                    self.done = true;
                    return Some(Err(e));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Some(Err(anyhow::anyhow!("fleet provider disconnected")));
                }
            }
        }
    }
}

impl FleetProvider {
    fn payload(&self, request: &ModelRequest) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(&FleetRequest::Infer {
            turn: self.turn,
            profile: self.profile_id.clone(),
            revision: self.remote_revision.clone(),
            context: request.clone(),
        })?;
        ensure!(bytes.len() <= MAX_FLEET_LINE, "fleet request too large");
        bytes.push(b'\n');
        Ok(bytes)
    }
}

impl Provider for FleetProvider {
    fn input_bytes(&self, request: &ModelRequest) -> Result<usize> {
        self.profile
            .input_size(request, None)
            .map(|size| size.saturating_add(self.replay_bytes.load(Ordering::Acquire)))
    }

    fn fits_transport(&self, request: &ModelRequest) -> bool {
        self.payload(request).is_ok()
    }

    fn prepare_answer(&self, request: &mut ModelRequest) -> Result<()> {
        if self.turn.is_some() {
            request.tools.clear();
            return Ok(());
        }
        self.profile.legacy_answer(request)
    }
    fn can_trim_observations(&self) -> bool {
        self.turn.is_none()
    }

    fn label(&self) -> Option<&str> {
        Some(&self.label)
    }

    fn scope(&self) -> &str {
        &self.scope
    }

    fn limits(&self) -> Limits {
        self.limits
    }

    fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
        self.profile.tools(Some(worker))
    }
    fn worker_sections(&self) -> Vec<crate::metadata::Section> {
        self.profile.worker_sections()
    }

    fn allows_tool_preamble(&self) -> bool {
        true
    }

    fn controlled<'a>(
        &self,
        request: &ModelRequest,
        control: Control<'a>,
    ) -> Result<LiveStream<'a>> {
        let dir = self.dir.clone();
        let peer_id = self.peer_id;
        let peer_cert = self.peer_cert.clone();
        let payload = self.payload(request)?;
        let replay = self.turn.map(|_| self.replay_bytes.clone());
        let (tx, rx) = std::sync::mpsc::channel::<Result<FleetFrame>>();
        let task = self.handle.spawn(async move {
            let result = async {
                let link = relay::Link::managed(&dir, true)?;
                let stream = timeout(CALL_TIMEOUT, link.dial_peer(peer_id, peer_cert)).await??;
                let (input, mut out) = tokio::io::split(stream);
                out.write_all(&payload).await?;
                out.flush().await?;
                let mut lines =
                    FramedRead::new(input, LinesCodec::new_with_max_length(MAX_FLEET_LINE));
                while let Some(line) = timeout(Duration::from_secs(90), lines.next()).await? {
                    let frame: FleetFrame = serde_json::from_str(&line?)?;
                    if let FleetFrame::Replay { bytes } = frame {
                        ensure!(bytes <= 256 * 1024, "invalid replay size");
                        replay
                            .as_ref()
                            .context("unexpected replay size")?
                            .store(bytes as usize, Ordering::Release);
                        continue;
                    }
                    let done = matches!(
                        frame,
                        FleetFrame::Stop | FleetFrame::Length | FleetFrame::Failed { .. }
                    );
                    if tx.send(Ok(frame)).is_err() || done {
                        break;
                    }
                }
                let _ = out.shutdown().await;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(err) = result {
                let _ = tx.send(Err(err));
            }
        });
        Ok(Box::new(FleetStream {
            rx,
            task,
            control,
            done: false,
        }))
    }

    fn stream(&self, request: &ModelRequest) -> Result<Stream> {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        self.controlled(
            request,
            Control {
                cancel: &RUNNING,
                deadline: std::time::Instant::now() + Duration::from_secs(self.limits.seconds),
            },
        )
    }
}

pub(super) fn is_owner(db: &Connection, c: &Client) -> bool {
    db.query_row("SELECT owner FROM accounts WHERE name=?", [&c.actor], |r| {
        r.get::<_, bool>(0)
    })
    .unwrap_or(false)
}

fn validate_infer_request(model: &dyn Provider, context: &ModelRequest) -> Result<()> {
    let limits = model.limits();
    ensure!(
        limits
            .steps
            .is_none_or(|cap| context.observations.len() < cap.get() as usize),
        "Fleet request exceeds step limit."
    );
    let input_tokens = model.input_bytes(context)?.div_ceil(4) as u64;
    ensure!(
        context.reply_tokens > 0
            && context.reply_tokens <= limits.available_tokens(0).saturating_sub(input_tokens),
        "Fleet request exceeds context window or run budget."
    );
    Ok(())
}

// Shared browser profiles use one UTC allowance across local turns and
// remote inferences. Both paths call this while holding an immediate transaction.
pub(super) fn shared_usage(db: &Connection, profile: &str, day: i64) -> Result<u32> {
    Ok(db.query_row(
        "SELECT (SELECT count(*) FROM turns WHERE profile=?1 AND day=?2)
              + (SELECT count(*) FROM fleet_turns WHERE profile=?1 AND day=?2)",
        rusqlite::params![profile, day],
        |r| r.get(0),
    )?)
}

fn reserve_fleet_turn(
    db: &mut Connection,
    peer_pin: &str,
    profile: &str,
    daily_runs: u32,
) -> Result<bool> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let day = now() as i64 / 86_400_000;
    let used = shared_usage(&tx, profile, day)?;
    if used >= daily_runs {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO fleet_turns(id,peer,profile,day) VALUES(?,?,?,?)",
        rusqlite::params![Uuid::new_v4().to_string(), peer_pin, profile, day],
    )?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::profile::ChatCompletions;

    #[tokio::test]
    async fn fleet_counts_the_rendered_input_and_bounds_the_separate_envelope() -> Result<()> {
        let model = ChatCompletions::managed(
            "fixture",
            serde_json::json!({
                "endpoint":"http://127.0.0.1:11434/v1","destination":"local",
                "model":"fixture","context_tokens":16384,"features":["read"],"outbound":"workspace"
            }),
        )?;
        let fleet = FleetProvider {
            turn: None,
            replay_bytes: Default::default(),
            command_approval: ApprovalMode::Ask,
            dir: PathBuf::new(),
            handle: tokio::runtime::Handle::current(),
            peer_id: Uuid::nil(),
            peer_cert: CertificateDer::from(Vec::<u8>::new()),
            profile_id: "fixture".into(),
            remote_revision: "revision".into(),
            profile: model.profile.clone(),
            limits: model.limits(),
            label: String::new(),
            scope: String::new(),
        };
        let mut request: ModelRequest = serde_json::from_value(serde_json::json!({
            "instruction":"Help","user":"Inspect","reply_tokens":128,
            "tools":["list","read","search"], "observations":[{
                "action":{"tool":"read","path":"file","start":1,"count":1},
                "result":{"result":"read","lines":[{"number":1,"text":"evidence"}],"truncated":false}
            }]
        }))?;
        assert_eq!(fleet.input_bytes(&request)?, model.input_bytes(&request)?);
        assert_ne!(
            fleet.input_bytes(&request)?,
            serde_json::to_vec(&request)?.len()
        );
        assert!(fleet.fits_transport(&request));
        let mut unsupported = request.clone();
        unsupported.tools.clear();
        unsupported.observations[0].action = crate::protocol::Tool::Shell {
            script: "false".into(),
        };
        unsupported.observations[0].result = crate::protocol::ToolResult::Denied;
        assert!(fleet.prepare_answer(&mut unsupported).is_err());
        fleet.prepare_answer(&mut request)?;
        assert!(request.tools.is_empty() && request.observations.is_empty());
        assert!(request.history.contains("evidence") && !request.instruction.contains("evidence"));
        assert_eq!(fleet.input_bytes(&request)?, model.input_bytes(&request)?);
        request.history = "x".repeat(MAX_FLEET_LINE);
        assert!(!fleet.fits_transport(&request));
        Ok(())
    }

    #[test]
    fn approval_metadata_is_negotiated_with_older_agents() -> Result<()> {
        #[derive(Deserialize)]
        #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
        enum Legacy {
            Describe,
        }
        let request = serde_json::to_string(&FleetRequest::Describe {
            include_approval: true,
            include_replay: false,
        })?;
        let _: Legacy = serde_json::from_str(&request)?;
        assert!(matches!(
            serde_json::from_str::<FleetRequest>(r#"{"op":"describe"}"#)?,
            FleetRequest::Describe {
                include_approval: false,
                include_replay: false
            }
        ));
        Ok(())
    }

    #[test]
    fn fleet_quota_enforces_daily_runs_and_request_bounds() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let mut db = state::init(&dir)?;
        assert!(reserve_fleet_turn(&mut db, "peer-a", "web-gpu", 2)?);
        assert!(reserve_fleet_turn(&mut db, "peer-b", "web-gpu", 2)?);
        assert!(!reserve_fleet_turn(&mut db, "peer-a", "web-gpu", 2)?);
        let day = now() as i64 / 86_400_000;
        assert_eq!(shared_usage(&db, "web-gpu", day)?, 2);
        assert_eq!(shared_usage(&db, "web-gpu", day + 1)?, 0);
        db.execute_batch(
            "INSERT INTO sessions VALUES('session','workspace');
             INSERT INTO runs VALUES('run','session','request',1);",
        )?;
        db.execute(
            "INSERT INTO turns VALUES('run','local','client','web-gpu',?)",
            [day],
        )?;
        assert_eq!(shared_usage(&db, "web-gpu", day)?, 3);
        assert!(!reserve_fleet_turn(&mut db, "peer-b", "web-gpu", 3)?);
        // Different profile keeps its own quota.
        assert!(reserve_fleet_turn(&mut db, "peer-a", "web-other", 1)?);

        let model = ChatCompletions::managed(
            "web-gpu",
            serde_json::json!({
                "endpoint": "http://127.0.0.1:11434/v1",
                "destination": "local",
                "model": "test-model",
                "context_tokens": 2048,
                "features": ["read"],
                "outbound": "workspace",
                "limits": {"reply_tokens": 256, "run_tokens": 2048}
            }),
        )?;
        let base_req = || ModelRequest {
            instruction: "Help".into(),
            tools: vec!["read".into()],
            history: String::new(),
            reply_tokens: 128,
            user: "hello".into(),
            observations: vec![],
        };
        assert!(validate_infer_request(&model, &base_req()).is_ok());

        let mut bad_reply = base_req();
        bad_reply.reply_tokens = 257;
        assert!(validate_infer_request(&model, &bad_reply).is_ok());
        bad_reply.reply_tokens = u64::MAX;
        assert!(validate_infer_request(&model, &bad_reply).is_err());

        let mut zero_reply = base_req();
        zero_reply.reply_tokens = 0;
        assert!(validate_infer_request(&model, &zero_reply).is_err());

        let mut oversized = base_req();
        oversized.user = "x".repeat(16 * 1024);
        assert!(validate_infer_request(&model, &oversized).is_err());
        Ok(())
    }
}
