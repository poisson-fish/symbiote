//! Provider identities and authorized accounts are independent of worker
//! enrollment, inventory, dispatch and reconciliation.
use super::*;
use crate::{
    agent::{Chunk, Control, LiveStream, NotDispatched, Provider, Stream},
    shared::{
        models::Model,
        state::{Client, Scope},
    },
};
use rusqlite::{Connection, TransactionBehavior, params};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};
use tokio::{sync::mpsc as channel, time::timeout};

// Only fixed, credential-free descriptions cross into events and clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::shared) enum Problem {
    Unavailable,
    Revoked,
    Quota,
    Busy,
    Duplicate,
    Interrupted,
    InvalidResponse,
    SignInRequired,
}

impl Problem {
    pub(in crate::shared) fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Revoked => "revoked",
            Self::Quota => "quota",
            Self::Busy => "busy",
            Self::SignInRequired => "sign_in_required",
            Self::Duplicate => "duplicate",
            Self::Interrupted | Self::InvalidResponse => "interrupted",
        }
    }

    fn refused(self) -> anyhow::Error {
        anyhow::Error::new(self).context(NotDispatched)
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => {
                "Provider unavailable. Check the pinned connection and provider configuration."
            }
            Self::Revoked => {
                "Provider access revoked or the pinned profile changed. Check both hosts' grants."
            }
            Self::Quota => "Provider quota exhausted. No additional model call was sent.",
            Self::Busy => "Provider busy. No additional model call was sent.",
            Self::SignInRequired => "Subscription unavailable. Check access and run ollama signin on the provider machine. No automatic retry.",
            Self::Duplicate => {
                "Duplicate inference request blocked. Check provider usage before continuing."
            }
            Self::Interrupted | Self::InvalidResponse => {
                "Inference interrupted. The request may have been charged. No automatic retry."
            }
        })
    }
}
impl std::error::Error for Problem {}

#[derive(Default, Clone)]
pub(in crate::shared) struct Providers(Arc<Mutex<HashMap<String, Peer>>>);

struct Peer {
    revoked: Arc<AtomicBool>,
    profiles: Vec<Advertisement>,
    tx: channel::Sender<Call>,
}

#[derive(PartialEq)]
struct Offer {
    binding: String,
    accounts: Vec<Uuid>,
}

fn offer(db: &Connection, provider: &str, pin: &str, ticket: Option<&str>) -> Result<Offer> {
    // Read the binding and the granted IDs from one snapshot. An unpair and
    // reuse of this label cannot reveal the new grants to the previous peer.
    let mut stmt = db.prepare(
        "SELECT p.binding, g.uid FROM providers p JOIN provider_grants g ON g.provider=p.name
         WHERE p.name=? AND p.fingerprint=? AND p.invite IS ?
         AND (p.invite IS NULL OR p.expires>?) ORDER BY g.uid",
    )?;
    let mut rows = stmt.query(params![provider, pin, ticket, now() as i64])?;
    let first = rows.next()?.context("provider or grant unavailable")?;
    let binding = first.get(0)?;
    let mut accounts = vec![first.get::<_, String>(1)?.parse()?];
    while let Some(row) = rows.next()? {
        accounts.push(row.get::<_, String>(1)?.parse()?);
    }
    Ok(Offer { binding, accounts })
}

fn enroll(
    db: &mut Connection,
    provider: &str,
    pin: &str,
    ticket: Option<&str>,
    offered: &Offer,
) -> Result<()> {
    // Recheck after the peer responds, without holding a write lock over I/O.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(
        offer(&tx, provider, pin, ticket)? == *offered,
        "stale offer"
    );
    if ticket.is_some() {
        tx.execute(
            "UPDATE providers SET invite=NULL,expires=NULL WHERE binding=?",
            [&offered.binding],
        )?;
    }
    tx.commit()?;
    Ok(())
}

impl Providers {
    pub(in crate::shared) fn authorized(&self, db: &Connection, c: &Client) -> Result<Vec<Model>> {
        // Recheck A's grants and enrollment on every lookup, even before the
        // next heartbeat. A replacement with the same name has a new binding.
        let mut q = db.prepare(
            "SELECT p.name,p.binding,a.uid FROM registered_accounts a
             JOIN provider_grants g ON a.uid=g.uid JOIN providers p ON p.name=g.provider
             WHERE a.name=? AND p.invite IS NULL",
        )?;
        let mut rows = q.query([&c.actor])?;
        let mut models = vec![];
        while let Some(row) = rows.next()? {
            let device: String = row.get(0)?;
            let binding: String = row.get(1)?;
            let access = Access {
                account: row.get::<_, String>(2)?.parse()?,
                segment: c.segment.clone(),
            };
            let peers = self.0.lock().unwrap();
            if let Some(peer) = peers.get(&binding)
                && !peer.revoked.load(Ordering::Acquire)
            {
                for ad in &peer.profiles {
                    if ad.audience.binary_search(&access).is_ok() {
                        models.push(Model::remote(
                            &device,
                            &binding,
                            &ad.revision,
                            &ad.billing_owner,
                            &ad.profile,
                        )?);
                    }
                }
            }
        }
        Ok(models)
    }

    // Pin the actual connection for a run. Even a reconnect of the same
    // identity cannot pick up an in-flight request or a pending approval.
    pub(in crate::shared) fn resolve(
        &self,
        db: &Connection,
        c: &Client,
        scope: &Scope,
    ) -> Result<Remote> {
        let binding = scope.provider_binding.as_deref().context("no provider")?;
        let (device, profile) = scope.profile.split_once('/').context("invalid selector")?;
        let access = Access {
            account: account(db, &c.actor, device, binding).map_err(|_| Problem::Revoked)?,
            segment: c.segment.clone(),
        };
        let peers = self.0.lock().unwrap();
        let peer = peers.get(binding).ok_or(Problem::Unavailable)?;
        ensure!(!peer.revoked.load(Ordering::Acquire), Problem::Revoked);
        let ad = peer
            .profiles
            .iter()
            .find(|ad| ad.profile.name == profile && ad.audience.binary_search(&access).is_ok())
            .ok_or(Problem::Revoked)?;
        let model = Model::remote(
            device,
            binding,
            &ad.revision,
            &ad.billing_owner,
            &ad.profile,
        )?;
        ensure!(model.revision == scope.destination, Problem::Revoked);
        Ok(Remote {
            turn: ad
                .profile
                .features
                .contains(&Feature::Replay)
                .then(Uuid::new_v4),
            replay_bytes: Default::default(),
            image: None,
            previous: ad
                .profile
                .features
                .contains(&Feature::Compact)
                .then(Default::default),
            tx: peer.tx.clone(),
            revoked: peer.revoked.clone(),
            dispatched: Arc::default(),
            client: c.clone(),
            session: scope.id,
            access,
            device: device.into(),
            binding: binding.into(),
            peers: self.clone(),
            profile: ad.profile.clone(),
            revision: ad.revision.clone(),
            limits: Limits {
                context_tokens: ad.profile.context_tokens,
                ..ad.limits
            },
        })
    }

    pub(in crate::shared) async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut db: Connection,
        mut ws: WebSocketStream<S>,
        pin: String,
        traffic: Option<&hub::Traffic>,
    ) -> Result<()> {
        let Frame::ProviderHello {
            provider,
            invite,
            presence_seconds,
        } = timeout(LEASE, receive(&mut ws)).await??
        else {
            bail!("expected provider hello")
        };
        let ticket = invite.map(digest);
        let offered = offer(&db, &provider, &pin, ticket.as_deref())?;
        send(
            &mut ws,
            &Frame::Offer {
                accounts: offered.accounts.clone(),
            },
        )
        .await?;
        let Frame::Accept { accounts, profiles } = timeout(LEASE, receive(&mut ws)).await?? else {
            bail!("expected accepted accounts")
        };
        ensure!(
            !accounts.is_empty()
                && accounts.windows(2).all(|w| w[0] < w[1])
                && accounts
                    .iter()
                    .all(|uid| offered.accounts.binary_search(uid).is_ok()),
            "invalid account selection"
        );
        validate(&profiles, &accounts)?;
        enroll(&mut db, &provider, &pin, ticket.as_deref(), &offered)?;
        let binding = offered.binding.clone();
        let (tx, rx) = channel::channel(MAX_IN_FLIGHT);
        let revoked = Arc::new(AtomicBool::default());
        {
            let mut peers = self.0.lock().unwrap();
            ensure!(!peers.contains_key(&binding), "provider already connected");
            peers.insert(
                binding.clone(),
                Peer {
                    profiles,
                    tx,
                    revoked: revoked.clone(),
                },
            );
        }
        let key = binding.clone();
        let result = async move {
            send(&mut ws, &Frame::ProviderWelcome {}).await?;
            serve(
                hub::Channel {
                    ws,
                    traffic,
                    is_control: |frame| {
                        matches!(
                            frame,
                            Frame::Beat {}
                                | Frame::Ack { .. }
                                | Frame::Cancel { .. }
                                | Frame::Failed { .. }
                                | Frame::Revoked {}
                        )
                    },
                },
                rx,
                presence_seconds,
                &revoked,
                |profile, n| {
                    ensure!(n <= 32, "invalid provider limit");
                    let mut peers = self.0.lock().unwrap();
                    let peer = peers.get_mut(&key).context("unknown provider")?;
                    let ad = peer
                        .profiles
                        .iter_mut()
                        .find(|ad| ad.profile.name == profile)
                        .context("unknown profile")?;
                    ad.profile.max_concurrent_requests = n;
                    Ok(())
                },
                move |db| {
                    ensure!(
                        offer(db, &provider, &pin, None)? == offered,
                        "provider access changed"
                    );
                    Ok(())
                },
                db,
            )
            .await
        }
        .await;
        self.0.lock().unwrap().remove(&binding);
        result
    }
}

fn account(db: &Connection, actor: &str, device: &str, binding: &str) -> Result<Uuid> {
    Ok(db
        .query_row(
            "SELECT a.uid FROM registered_accounts a JOIN provider_grants g ON a.uid=g.uid
         JOIN providers p ON p.name=g.provider WHERE a.name=?
         AND p.name=? AND p.binding=? AND p.invite IS NULL",
            params![actor, device, binding],
            |r| r.get::<_, String>(0),
        )?
        .parse()?)
}

pub(in crate::shared) struct Remote {
    turn: Option<Uuid>,
    replay_bytes: Arc<AtomicUsize>,
    image: Option<Attachment>,
    previous: Option<Arc<Mutex<Vec<u8>>>>,
    revoked: Arc<AtomicBool>,
    dispatched: Arc<AtomicBool>,
    client: Client,
    tx: channel::Sender<Call>,
    session: protocol::SessionId,
    access: Access,
    device: String,
    binding: String,
    peers: Providers,
    profile: PublicProfile,
    revision: String,
    limits: Limits,
}

impl Remote {
    pub(in crate::shared) fn attach(&mut self, data: &[u8]) -> Result<()> {
        ensure!(
            self.profile.features.contains(&Feature::Images)
                && self.profile.outbound == Outbound::Workspace
                && self.profile.subscription.is_none(),
            "unsupported destination"
        );
        self.image = Some(Attachment::parse(data)?);
        Ok(())
    }

    pub(in crate::shared) fn has_image(&self) -> bool {
        self.image.is_some()
    }

    fn frame(&self, id: Uuid, context: &ModelRequest, deadline_ms: u64) -> Frame {
        Frame::Infer {
            id,
            request: Box::new(Inference {
                turn: self.turn,
                session: self.session.into(),
                access: self.access.clone(),
                profile: self.profile.name.clone(),
                revision: self.revision.clone(),
                deadline_ms,
                context: context.clone(),
            }),
        }
    }

    pub(in crate::shared) fn check(&self, db: &Connection) -> Result<()> {
        ensure!(
            !self.revoked.load(Ordering::Acquire)
                && account(db, &self.client.actor, &self.device, &self.binding).ok()
                    == Some(self.access.account),
            Problem::Revoked
        );
        ensure!(!self.tx.is_closed(), self.disconnected());
        Ok(())
    }

    fn disconnected(&self) -> Problem {
        if self.revoked.load(Ordering::Acquire) {
            Problem::Revoked
        } else if self.dispatched.load(Ordering::Acquire) {
            Problem::Interrupted
        } else {
            Problem::Unavailable
        }
    }
}

impl Provider for Remote {
    fn reports_admission(&self) -> bool {
        true
    }

    fn max_concurrent_requests(&self) -> u8 {
        self.peers
            .0
            .lock()
            .unwrap()
            .get(&self.binding)
            .and_then(|peer| {
                peer.profiles
                    .iter()
                    .find(|a| a.profile.name == self.profile.name)
            })
            .map_or(0, |ad| ad.profile.max_concurrent_requests)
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
    fn allows_tool_preamble(&self) -> bool {
        self.turn.is_some()
    }
    fn limits(&self) -> Limits {
        self.limits
    }
    fn tools(&self, worker: &dyn protocol::Tools) -> Vec<&'static str> {
        self.profile.tools(Some(worker))
    }
    fn worker_sections(&self) -> Vec<crate::metadata::Section> {
        self.profile.worker_sections()
    }
    fn input_bytes(&self, request: &ModelRequest) -> Result<usize> {
        self.profile
            .input_size(request, self.image.as_ref().map(|i| i.data.as_ref()))
            .map(|n| n.saturating_add(self.replay_bytes.load(Ordering::Acquire)))
    }
    fn fits_transport(&self, request: &ModelRequest) -> bool {
        // Check the complete envelope before the run spends a model call.
        let frame = self.frame(Uuid::nil(), request, u64::MAX);
        protocol::send(std::io::sink(), &frame).is_ok()
    }
    fn stream(&self, request: &ModelRequest) -> Result<Stream> {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        self.controlled(
            request,
            Control {
                cancel: &RUNNING,
                deadline: Instant::now() + Duration::from_secs(self.limits.seconds),
            },
        )
    }
    fn controlled<'a>(&self, r: &ModelRequest, control: Control<'a>) -> Result<LiveStream<'a>> {
        ensure!(!control.stopped(), "request stopped");
        self.input_bytes(r)?;
        let id = Uuid::new_v4();
        let remaining = control.deadline.saturating_duration_since(Instant::now());
        let request = self.frame(id, r, now() + remaining.as_millis() as u64);
        // A small text request costs less as one Infer than as a
        // Prepare/Ready exchange plus the patch and dispatch envelopes.
        let mut envelope = Vec::new();
        protocol::send(&mut envelope, &request)?;
        let previous = self
            .previous
            .clone()
            .filter(|_| self.has_image() || envelope.len() > 1024);
        let (ack, consumed) = channel::channel(WINDOW);
        // Reserve space for the final usage, tool and stop independently.
        let (reply, rx) = mpsc::sync_channel(WINDOW + 5);
        let dispatched = self.dispatched.clone();
        let revoked = self.revoked.clone();
        self.tx
            .try_send(Call {
                replay_bytes: self.turn.map(|_| self.replay_bytes.clone()),
                client: self.client.clone(),
                session: self.session,
                dispatched: dispatched.clone(),
                id,
                request: Some(request),
                image: self.image.clone(),
                previous,
                consumed,
                reply,
                deadline: control.deadline,
                cancelled: false,
            })
            .map_err(|e| match e {
                channel::error::TrySendError::Closed(_) => self.disconnected().refused(),
                channel::error::TrySendError::Full(_) => Problem::Busy.refused(),
            })?;
        let mut done = false;
        Ok(Box::new(std::iter::from_fn(move || {
            // Dropping this iterator closes the acknowledgment channel, even
            // if the agent stopped writing the session before the next delta.
            while !done && !control.stopped() {
                match rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(chunk) => {
                        if matches!(chunk, Ok(Chunk::Text(_))) {
                            let _ = ack.try_send(());
                        }
                        done = matches!(chunk, Err(_) | Ok(Chunk::Stop | Chunk::Length));
                        return Some(chunk);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        done = true;
                        let sent = dispatched.load(Ordering::Acquire);
                        let problem = if revoked.load(Ordering::Acquire) {
                            Problem::Revoked
                        } else if sent {
                            Problem::Interrupted
                        } else {
                            Problem::Unavailable
                        };
                        return Some(Err(if sent {
                            problem.into()
                        } else {
                            problem.refused()
                        }));
                    }
                }
            }
            None
        })))
    }
}

struct Call {
    replay_bytes: Option<Arc<AtomicUsize>>,
    client: Client,
    session: protocol::SessionId,
    dispatched: Arc<AtomicBool>,
    id: Uuid,
    request: Option<Frame>,
    image: Option<Attachment>,
    previous: Option<Arc<Mutex<Vec<u8>>>>,
    consumed: channel::Receiver<()>,
    reply: mpsc::SyncSender<Result<Chunk>>,
    deadline: Instant,
    cancelled: bool,
}

impl Call {
    // A grant or share may have been removed while the call was queued.
    fn authorized(&self, db: &Connection) -> bool {
        Scope::load(db, &self.client, self.session, true)
            .and_then(|scope| {
                self.client.rights(db, &scope.worker).map(|rights| {
                    scope.permits_model(db, &self.client, &rights)
                        && (self.image.is_none() || rights.contains("image"))
                })
            })
            .unwrap_or(false)
    }

    fn deliver(&self, chunk: Result<Chunk>) -> Result<()> {
        if !self.cancelled && Instant::now() < self.deadline {
            ensure!(
                !matches!(self.reply.try_send(chunk), Err(mpsc::TrySendError::Full(_))),
                "provider exceeded stream window"
            );
        }
        Ok(())
    }
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut channel: hub::Channel<'_, S, Frame>,
    mut calls: channel::Receiver<Call>,
    cadence: Cadence,
    revoked: &AtomicBool,
    capacity: impl Fn(&str, u8) -> Result<()>,
    check: impl Fn(&Connection) -> Result<()>,
    mut db: Connection,
) -> Result<()> {
    let mut tick = interval(TICK);
    let mut presence = Presence::new(cadence);
    let mut active = HashMap::<Uuid, Call>::new();
    loop {
        tokio::select! {
            _ = tick.tick() => {
                presence.check(!active.is_empty())?;
                check(&db)?;
                if !active.is_empty() {
                    channel.send(&Frame::Beat {}).await?;
                }
            }
            Some(mut call) = calls.recv(), if active.len() < MAX_IN_FLIGHT => {
                check(&db)?;
                if call.consumed.is_closed() || Instant::now() >= call.deadline { continue; }
                if !call.authorized(&db) {
                    call.deliver(Err(Problem::Revoked.refused()))?;
                    continue;
                }
                if active.is_empty() { presence.observe(false)?; }
                let mut frame = call.request.take().context("missing request")?;
                if call.image.is_some() || call.previous.is_some() {
                    let Frame::Infer {id, request} = frame else { bail!("missing inference") };
                    let previous = call.previous.as_ref().map(|p| std::mem::take(&mut *p.lock().unwrap()));
                    let mut authorize = |incoming: Option<Frame>| {
                        let db = &mut db;
                        check(db)?;
                        if let Some(frame) = incoming {
                            route(&mut active, frame, db, revoked, &capacity)?;
                        }
                        ensure!(!call.consumed.is_closed() && Instant::now() < call.deadline
                            && call.authorized(db), "transfer stopped");
                        Ok(())
                    };
                    // Aborting a partial upload drops this link. Never interpret
                    // an arbitrary residual binary fragment as another command.
                    let context = timeout(LEASE, transfer::upload(&mut channel, id, &request,
                        previous.as_deref(), call.image.as_ref(), &mut authorize)).await??;
                    authorize(None)?;
                    presence.observe(true)?;
                    if let Some(p) = &call.previous {
                        *p.lock().unwrap() = context;
                    }
                    frame = Frame::Dispatch {id};
                }
                channel.send(&frame).await?;
                active.insert(call.id, call);
            }
            (id, ack) = std::future::poll_fn(|cx| {
                for (&id, call) in &mut active {
                    if !call.cancelled && let std::task::Poll::Ready(ack) = call.consumed.poll_recv(cx) {
                        return std::task::Poll::Ready((id, ack));
                    }
                }
                std::task::Poll::Pending
            }) => {
                let call = active.get_mut(&id).unwrap();
                if ack.is_none() || Instant::now() >= call.deadline {
                    call.cancelled = true;
                    channel.send(&Frame::Cancel {id}).await?;
                } else {
                    channel.send(&Frame::Ack {id}).await?;
                }
            }
            msg = channel.receive() => {
                presence.observe(!active.is_empty())?;
                match msg? {
                    Frame::Beat {} => {
                        if active.is_empty() {
                            channel.send(&Frame::Beat {}).await?;
                        }
                    }
                    frame => {
                        check(&db)?;
                        route(&mut active, frame, &db, revoked, &capacity)?;
                    }
                }
            }
        }
    }
}

// A transfer handshake can race other requests' output frames. Route
// them by UUID even while waiting for the receiver's Ready message.
fn route(
    active: &mut HashMap<Uuid, Call>,
    frame: Frame,
    db: &Connection,
    revoked: &AtomicBool,
    capacity: impl Fn(&str, u8) -> Result<()>,
) -> Result<()> {
    match frame {
        Frame::Capacity {
            profile,
            max_concurrent_requests,
        } => capacity(&profile, max_concurrent_requests)?,
        Frame::Queued { id } => active
            .get(&id)
            .context("unsolicited queue")?
            .deliver(Ok(Chunk::Queued))?,
        Frame::Started { id } => {
            let call = active.get(&id).context("unsolicited admission")?;
            // Sending the envelope only enqueues work on the publisher.
            // Its admission frame is the boundary used by usage accounting.
            call.dispatched.store(true, Ordering::Release);
            call.deliver(Ok(Chunk::Started))?;
        }
        Frame::Revoked {} => {
            revoked.store(true, Ordering::Release);
            bail!("provider policy changed");
        }
        Frame::Delta { id, text } => {
            let call = active.get(&id).context("unsolicited delta")?;
            ensure!((1..=8192).contains(&text.len()), "invalid delta");
            call.deliver(Ok(Chunk::Text(text)))?;
        }
        Frame::Finished {
            id,
            tool,
            usage,
            replay_bytes,
        } => {
            let call = active.remove(&id).context("unsolicited completion")?;
            call.dispatched.store(false, Ordering::Release);
            if !call.authorized(db) {
                call.deliver(Err(Problem::Revoked.into()))?;
                return Ok(());
            }
            match (&call.replay_bytes, replay_bytes) {
                (Some(total), Some(bytes)) if bytes <= 256 * 1024 => {
                    total.store(bytes as usize, Ordering::Release)
                }
                (None, None) => (),
                _ => bail!("unnegotiated replay"),
            }
            if let Some(counts) = usage {
                call.deliver(Ok(Chunk::Usage(counts)))?;
            }
            if let Some(action) = tool {
                call.deliver(Ok(Chunk::ToolJson(serde_json::to_string(&action)?)))?;
            }
            call.deliver(Ok(Chunk::Stop))?;
        }
        Frame::Failed { id, code } => {
            let call = active.remove(&id).context("unsolicited failure")?;
            call.dispatched.store(false, Ordering::Release);
            call.deliver(match code {
                ErrorCode::LimitReached => Ok(Chunk::Length),
                ErrorCode::QuotaExhausted => Err(Problem::Quota.refused()),
                ErrorCode::Busy => Err(Problem::Busy.refused()),
                ErrorCode::Duplicate => Err(Problem::Duplicate.refused()),
                ErrorCode::Revoked => Err(Problem::Revoked.refused()),
                ErrorCode::SignInRequired => Err(Problem::SignInRequired.into()),
                ErrorCode::ProfileUnavailable => Err(Problem::Unavailable.refused()),
                ErrorCode::InvalidRequest | ErrorCode::InferenceFailed => {
                    Err(Problem::InvalidResponse.into())
                }
            })?;
        }
        _ => bail!("unexpected provider frame"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::state;

    #[test]
    fn invitation_is_bound_live_and_single_use_even_for_overlapping_offers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().canonicalize()?;
        let mut db = state::init(&dir)?;
        let uid = Uuid::new_v4();
        db.execute(
            "INSERT INTO accounts(name,uid,owner,passkey) VALUES('ari',?,1,'registered')",
            [uid.to_string()],
        )?;
        let hash = digest("ticket");
        db.execute(
            "INSERT INTO providers(name,fingerprint,cert,invite,expires) VALUES('gpu','pin',X'00',?,?)",
            params![hash, now() as i64 + 60_000],
        )?;
        let ticket = Some(hash.as_str());
        assert!(offer(&db, "gpu", "pin", ticket).is_err());
        state::admin(&dir, "grant-provider", &["gpu", "ari"])?;
        assert!(offer(&db, "gpu", "other", ticket).is_err());
        assert!(offer(&db, "other", "pin", ticket).is_err());
        assert!(offer(&db, "gpu", "pin", None).is_err());
        assert!(offer(&db, "gpu", "pin", Some("wrong")).is_err());
        let first = offer(&db, "gpu", "pin", ticket)?;
        assert_eq!(first.accounts, vec![uid]);
        db.execute("UPDATE providers SET expires=0", [])?;
        assert!(enroll(&mut db, "gpu", "pin", ticket, &first).is_err());
        db.execute("UPDATE providers SET expires=?", [now() as i64 + 60_000])?;
        state::admin(&dir, "revoke-provider", &["gpu", "ari"])?;
        assert!(enroll(&mut db, "gpu", "pin", ticket, &first).is_err());
        state::admin(&dir, "grant-provider", &["gpu", "ari"])?;
        let second = offer(&db, "gpu", "pin", ticket)?;
        enroll(&mut db, "gpu", "pin", ticket, &first)?;
        assert!(enroll(&mut db, "gpu", "pin", ticket, &second).is_err());
        assert!(offer(&db, "gpu", "pin", ticket).is_err());
        assert!(offer(&db, "gpu", "pin", None)? == first);
        state::admin(&dir, "recover", &["ari"])?;
        assert!(offer(&db, "gpu", "pin", None).is_err());
        assert!(state::admin(&dir, "grant-provider", &["gpu", "ari"]).is_err());
        Ok(())
    }

    #[test]
    fn roles_cannot_share_a_certificate_key_or_protocol() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().canonicalize()?;
        let pair = rcgen::generate_simple_self_signed(vec!["alpha".into()])?;
        let worker = &pair.cert;
        let provider = rcgen::CertificateParams::new(vec![PROVIDER_ROLE.into()])?
            .self_signed(&pair.signing_key)?;
        let admin = |cmd, cert: &rcgen::Certificate| -> Result<()> {
            let path = dir.join("peer.pem");
            fs::write(&path, cert.pem())?;
            state::admin(
                &dir,
                cmd,
                &["alpha", path.to_str().unwrap(), &digest(cert.der())],
            )
        };
        assert!(admin("enroll-provider", worker).is_err());
        assert!(admin("enroll", &provider).is_err());
        fs::write(dir.join("identity.pem"), worker.pem())?;
        assert!(admin("enroll", worker).is_err());
        assert!(admin("enroll-provider", &provider).is_err());
        fs::remove_file(dir.join("identity.pem"))?;
        admin("enroll", worker)?;
        assert!(state::check_peer_keys(&state::open(&dir)?, worker.der()).is_err());
        assert!(admin("enroll-provider", &provider).is_err());
        let mut hello = vec![];
        protocol::send(
            &mut hello,
            &Frame::ProviderHello {
                provider: "alpha".into(),
                presence_seconds: Cadence::default(),
                invite: None,
            },
        )?;
        assert!(decode::<Packet>(&hello).is_err());
        for claim in ["agent", "agent_host", "provider", "profiles"] {
            let mut packet = serde_json::json!({
                "kind":"hello", "worker":"alpha", "tools":["read"], "policy":digest("policy"),
                "workspace":digest("workspace")
            });
            packet[claim] = serde_json::json!(true);
            assert!(serde_json::from_value::<Packet>(packet).is_err());
        }
        for body in [
            r#"{"kind":"hello","worker":"alpha"}"#,
            r#"{"kind":"start"}"#,
            r#"{"kind":"beat","op":"prompt"}"#,
            r#"{"kind":"offer","accounts":[],"issuer":"other"}"#,
        ] {
            let raw = format!("{{\"version\":1,\"body\":{body}}}\n");
            assert!(decode::<Frame>(raw.as_bytes()).is_err());
        }
        Ok(())
    }
}
