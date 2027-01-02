//! Outbound-only provider. Each pinned host has an independent link.
use super::*;
use crate::agent::{
    Control, Provider,
    profile::ChatCompletions,
    provider::{infer, validate as validate_request},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddrV4,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{sync::mpsc, time::timeout};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    enabled: bool,
    provider: String,
    gateway: SocketAddrV4,
    #[serde(default)]
    hosts: BTreeMap<String, SocketAddrV4>,
    grants: Vec<Grant>,
    #[serde(default)]
    profiles: BTreeMap<String, Publication>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    billing_owner: String,
    max_concurrent_requests: Option<u8>,
    subscription: Option<SubscriptionProfile>,
    #[serde(default)]
    quota: quota::Quota,
    owner_issuer: Option<String>,
    // A team profile requires explicit null. The UUID is private to B.
    #[serde(deserialize_with = "Option::deserialize")]
    owner: Option<Uuid>,
}

// Never accept a subscription endpoint, cookie, token, or user-provided
// headers. Ordinary profiles still come from profiles.json.
#[derive(Deserialize)]
#[serde(tag = "adapter", rename_all = "snake_case", deny_unknown_fields)]
enum SubscriptionProfile {
    OllamaCloud {
        model: String,
        context_tokens: u64,
        #[serde(default)]
        limits: Limits,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    issuer: String,
    account: Uuid,
    // Profile -> allowed segments. Enrollment alone publishes nothing.
    #[serde(default)]
    profiles: BTreeMap<String, Vec<String>>,
}

impl Publication {
    fn load(&self, path: &Path, name: &str) -> Result<ChatCompletions> {
        let mut adapter = match &self.subscription {
            Some(SubscriptionProfile::OllamaCloud {
                model,
                context_tokens,
                limits,
            }) => ChatCompletions::ollama_cloud(name, model, *context_tokens, *limits),
            None => ChatCompletions::shared(path, name),
        }?;
        self.quota.validate()?;
        let limit = self
            .max_concurrent_requests
            .or(adapter.explicit_max)
            .or(self.quota.concurrent)
            .unwrap_or(0);
        ensure!(limit <= 32, "maximum concurrent requests must be 0–32");
        adapter.profile.max_concurrent_requests = limit;
        let name = name.to_owned();
        let source = path.to_owned();
        adapter.schedule(path, move || {
            let policy = source.with_file_name("provider.json");
            if !policy.try_exists()? {
                return Ok(limit);
            }
            capacities(&policy)?
                .get(&name)
                .copied()
                .context("profile removed")
        });
        Ok(adapter)
    }

    fn revision(&self, issuer: &str, model: &ChatCompletions) -> Result<String> {
        Ok(digest(serde_json::to_vec(&(
            issuer,
            model.scope(),
            self.owner,
            &self.billing_owner,
        ))?))
    }
}

impl Policy {
    // The issuer is the pinned TLS leaf, never a field asserted on the wire.
    fn allowed(&self, issuer: &str, account: Uuid) -> bool {
        self.enabled
            && self
                .grants
                .iter()
                .any(|g| g.issuer == issuer && g.account == account)
    }

    fn owner_allows(&self, publication: &Publication, issuer: &str, account: Uuid) -> bool {
        if publication.subscription.is_some() {
            // All aliases of B's signed-in local application must have one
            // explicit subscriber across ALL links, even with broad grants.
            return self
                .profiles
                .values()
                .filter(|p| p.subscription.is_some())
                .all(|p| p.owner == Some(account) && p.owner_issuer.as_deref() == Some(issuer));
        }
        let Some(owner) = publication.owner else {
            return true;
        };
        let issuing_host = match publication.owner_issuer.as_deref() {
            Some(pin) => pin == issuer,
            // Existing single-host policies have an unambiguous issuer.
            None => self.hosts.is_empty() && self.grants.iter().all(|g| g.issuer == issuer),
        };
        owner == account && issuing_host
    }

    fn permits(&self, issuer: &str, profile: &str, access: &Access) -> bool {
        let Some(publication) = self.profiles.get(profile) else {
            return false;
        };
        self.owner_allows(publication, issuer, access.account)
            && self.enabled
            && self.grants.iter().any(|g| {
                g.issuer == issuer
                    && g.account == access.account
                    && g.profiles
                        .get(profile)
                        .is_some_and(|segments| segments.contains(&access.segment))
            })
    }

    fn advertise(
        &self,
        issuer: &str,
        accounts: &[Uuid],
        dir: &Path,
        watched: &mut BTreeMap<PathBuf, String>,
    ) -> Result<Vec<Advertisement>> {
        let path = dir.join("profiles.json");
        let mut profiles = vec![];
        for (id, publication) in &self.profiles {
            publication.quota.validate()?;
            ensure!(
                publication.subscription.is_some()
                    || publication.owner.is_some()
                    || publication.owner_issuer.is_none(),
                "invalid owner"
            );
            let mut audience = BTreeSet::new();
            for grant in &self.grants {
                if grant.issuer != issuer
                    || !accounts.contains(&grant.account)
                    || !self.owner_allows(publication, issuer, grant.account)
                {
                    continue;
                }
                if let Some(segments) = grant.profiles.get(id) {
                    for segment in segments {
                        audience.insert(Access {
                            account: grant.account,
                            segment: segment.clone(),
                        });
                    }
                }
            }
            if audience.is_empty() {
                continue;
            }
            if publication.subscription.is_none() && !watched.contains_key(&path) {
                watched.insert(path.clone(), policy_digest(&path, &read(&path)?)?);
            }
            ensure!(profiles.len() < MAX_PROFILES, "too many profiles");
            let model = publication.load(&path, id)?;
            // scope() includes the full endpoint, tailnet IP and CA digest.
            // Never serialize that private scope or use credential bytes as a pin.
            let revision = publication.revision(issuer, &model)?;
            let limits = model.limits();
            if let Some((path, hash)) = model.trust_anchor {
                watched.insert(path, hash);
            }
            profiles.push(Advertisement {
                profile: model.profile,
                limits,
                billing_owner: publication.billing_owner.clone(),
                revision,
                audience: audience.into_iter().collect(),
            });
        }
        validate(&profiles, accounts)?;
        Ok(profiles)
    }
}

// Exclude only scheduling inputs. Grants, quotas, credentials and endpoints
// still invalidate all outstanding calls on a policy change.
fn policy_digest(path: &Path, bytes: &[u8]) -> Result<String> {
    let mut config: serde_json::Value = match path.file_name().and_then(|p| p.to_str()) {
        Some("provider.json" | "profiles.json") => serde_json::from_slice(bytes)?,
        _ => return Ok(digest(bytes)),
    };
    let file = path.ends_with("profiles.json");
    let profiles = if file {
        &mut config
    } else {
        &mut config["profiles"]
    };
    if let Some(profiles) = profiles.as_object_mut() {
        for item in profiles.values_mut() {
            let object = item.as_object_mut().context("invalid profile")?;
            object.remove("max_concurrent_requests");
            if !file && let Some(quota) = object.get_mut("quota").and_then(|v| v.as_object_mut()) {
                quota.remove("concurrent");
                if quota.is_empty() {
                    object.remove("quota");
                }
            }
        }
    }
    Ok(digest(serde_json::to_vec(&config)?))
}

fn capacities(policy: &Path) -> Result<BTreeMap<String, u8>> {
    #[derive(Deserialize)]
    struct Setting {
        max_concurrent_requests: Option<u8>,
    }
    let cfg: Policy = serde_json::from_slice(&read(policy)?)?;
    let path = policy.with_file_name("profiles.json");
    let local: BTreeMap<String, Setting> = if path.try_exists()? {
        serde_json::from_slice(&read(&path)?)?
    } else {
        BTreeMap::new()
    };
    let mut result = BTreeMap::new();
    for (id, publication) in cfg.profiles {
        publication.quota.validate()?;
        let n = publication
            .max_concurrent_requests
            .or_else(|| {
                local
                    .get(&id)
                    .filter(|_| publication.subscription.is_none())
                    .and_then(|s| s.max_concurrent_requests)
            })
            .or(publication.quota.concurrent)
            .unwrap_or(0);
        ensure!(n <= 32, "maximum concurrent requests must be 0–32");
        result.insert(id, n);
    }
    Ok(result)
}

fn current(files: &BTreeMap<PathBuf, String>) -> Result<()> {
    for (path, expected) in files {
        ensure!(
            policy_digest(path, &read(path)?)? == *expected,
            "provider policy changed"
        );
    }
    Ok(())
}

pub(in crate::shared) async fn connect(
    dir: &Path,
    host: Option<&str>,
    relay: Option<relay::Link>,
) -> Result<()> {
    let path = dir.join("provider.json");
    let data = read(&path)?;
    let policy: Policy =
        serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!("invalid provider.json"))?;
    name(&policy.provider)?;
    let (link, address) = if let Some(host) = host {
        name(host)?;
        let address = *policy.hosts.get(host).context("unknown provider host")?;
        (private_dir(&dir.join("hosts").join(host))?, address)
    } else {
        (dir.to_owned(), policy.gateway)
    };
    let _lock = lock(&link)?;
    let gateway = link.join("gateway.pem");
    let issuer = digest(cert(&gateway)?);
    ensure!(
        policy.enabled && policy.grants.iter().any(|g| g.issuer == issuer),
        "provider disabled or host not authorized"
    );
    ensure!(
        is_provider_identity(&cert(&link.join("identity.pem"))?)?,
        "expected provider identity"
    );
    let cfg = uplink::client(&link, &issuer)?;
    let mut ws = uplink::dial(address, &issuer, cfg, "provider", relay.as_ref()).await?;
    let mut watched = BTreeMap::from([(path.clone(), policy_digest(&path, &data)?)]);
    let invite = link.join("invite");
    // Never include deserializer errors, invitations or peer data in logs.
    let cadence = relay.map(|link| link.presence_seconds).unwrap_or_default();
    let profiles = enroll(
        &mut ws,
        &policy,
        &issuer,
        dir,
        &invite,
        &mut watched,
        cadence,
    )
    .await
    .map_err(|_| anyhow::anyhow!("provider enrollment refused or interrupted"))?;
    eprintln!("Provider connected.");
    Published {
        continuations: Default::default(),
        dir,
        issuer: &issuer,
        policy: &policy,
        profiles,
        watched,
    }
    .serve(&mut ws, cadence)
    .await
    .map_err(|_| anyhow::anyhow!("provider disconnected or policy changed"))
}

async fn enroll<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    policy: &Policy,
    issuer: &str,
    dir: &Path,
    path: &Path,
    watched: &mut BTreeMap<PathBuf, String>,
    presence_seconds: Cadence,
) -> Result<Vec<Advertisement>> {
    current(watched)?;
    let invite = uplink::invitation(path)?;
    send(
        ws,
        &Frame::ProviderHello {
            provider: policy.provider.clone(),
            presence_seconds,
            invite: invite.clone(),
        },
    )
    .await?;
    let Frame::Offer { accounts } = timeout(LEASE, receive(ws)).await?? else {
        bail!("missing offer")
    };
    let accounts: Vec<_> = accounts
        .into_iter()
        .filter(|uid| policy.allowed(issuer, *uid))
        .collect();
    ensure!(!accounts.is_empty(), "no authorized accounts");
    let profiles = policy.advertise(issuer, &accounts, dir, watched)?;
    current(watched)?;
    send(
        ws,
        &Frame::Accept {
            accounts,
            profiles: profiles.clone(),
        },
    )
    .await?;
    let Frame::ProviderWelcome {} = timeout(LEASE, receive(ws)).await?? else {
        bail!("not enrolled")
    };
    if invite.is_some() && uplink::invitation(path)? == invite {
        fs::remove_file(path)?;
    }
    current(watched)?;
    Ok(profiles)
}

// One HTTP reader per admitted request. The single-slot channel and the credit window
// keep the blocking adapter bounded without blocking heartbeats or cancel.
struct Active {
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    credit: usize,
    rx: mpsc::Receiver<Frame>,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        // Dropping rx also releases a reader blocked on a full channel.
    }
}

impl Active {
    fn start(
        id: Uuid,
        mut request: Inference,
        mut model: ChatCompletions,
        published: &Published<'_>,
    ) -> Result<Self, ErrorCode> {
        if id.is_nil() || request.session.is_nil() {
            return Err(ErrorCode::InvalidRequest);
        }
        if model.profile.features.contains(&Feature::Replay) != request.turn.is_some() {
            return Err(ErrorCode::InvalidRequest);
        }
        let cache = published.continuations.clone();
        let key = ChannelKey::from(&request);
        let replay = if let Some(turn) = request.turn {
            let store = cache
                .open(&key, turn, &request.context)
                .map_err(|_| ErrorCode::InvalidRequest)?;
            model.set_replay(store.store.clone());
            Some(store)
        } else {
            None
        };
        let input = validate_request(&model, &request.context)?;
        let quota = published.policy.profiles[&request.profile].quota;
        let dir = published.dir.to_owned();
        let issuer = published.issuer.to_owned();
        let watched = published.watched.clone();
        let remaining = request.deadline_ms.saturating_sub(now());
        if remaining == 0 {
            return Err(ErrorCode::LimitReached);
        }
        let deadline = Instant::now()
            + Duration::from_millis(remaining).min(Duration::from_secs(model.limits().seconds));
        let cancel = Arc::new(AtomicBool::default());
        let (tx, rx) = mpsc::channel(1);
        let active = Self {
            deadline,
            credit: WINDOW,
            cancel: cancel.clone(),
            rx,
        };
        tokio::task::spawn_blocking(move || {
            let control = Control {
                cancel: &cancel,
                deadline,
            };
            // The journal lock and fsync must not stall heartbeats. An
            // abandoned reservation is always treated as uncertain.
            let result = (|| {
                if control.stopped() {
                    return Err(ErrorCode::LimitReached);
                }
                let permit = model
                    .acquire(control, &mut || {
                        tx.blocking_send(Frame::Queued { id })?;
                        Ok(())
                    })
                    .map_err(|_| {
                        if control.stopped() {
                            ErrorCode::LimitReached
                        } else {
                            ErrorCode::ProfileUnavailable
                        }
                    })?;
                current(&watched).map_err(|_| ErrorCode::Revoked)?;
                if control.stopped() {
                    return Err(ErrorCode::LimitReached);
                }
                let reservation = quota.reserve(
                    &dir,
                    &request.profile,
                    &issuer,
                    id,
                    input,
                    request.context.reply_tokens,
                )?;
                request.context.reply_tokens = reservation.reply;
                current(&watched).map_err(|_| ErrorCode::Revoked)?;
                if control.stopped() {
                    return Err(ErrorCode::LimitReached);
                }
                tx.blocking_send(Frame::Started { id })
                    .map_err(|_| ErrorCode::InferenceFailed)?;
                let mut usage = protocol::Usage::default();
                let result = infer(
                    &model,
                    &request.context,
                    input,
                    control,
                    &mut usage,
                    |text| {
                        tx.blocking_send(Frame::Delta { id, text })
                            .map_err(|_| anyhow::anyhow!("stream closed"))
                    },
                );
                drop(permit);
                reservation
                    .settle(usage, result.is_err())
                    .map_err(|_| ErrorCode::InferenceFailed)?;
                result
            })();
            let replay_bytes = replay.map(|lease| {
                let bytes = lease.store.overhead_bytes() as u32;
                if result.as_ref().is_ok_and(|r| {
                    r.pending.is_some()
                        || (!request.context.observations.is_empty() && r.rejected.is_some())
                }) {
                    lease.preserve();
                }
                bytes
            });
            let frame = match result {
                Ok(completion) => Frame::Finished {
                    id,
                    tool: completion.pending.or(completion.rejected),
                    replay_bytes,
                    usage: completion.reported,
                },
                Err(code) => Frame::Failed { id, code },
            };
            let _ = tx.blocking_send(frame);
        });
        Ok(active)
    }
}

struct Published<'a> {
    continuations: Arc<crate::shared::replay::ReplayCache>,
    dir: &'a Path,
    issuer: &'a str,
    policy: &'a Policy,
    profiles: Vec<Advertisement>,
    watched: BTreeMap<PathBuf, String>,
}

impl Published<'_> {
    fn authorized(&self, request: &ChannelKey) -> Result<&Advertisement, ErrorCode> {
        if !self
            .policy
            .permits(self.issuer, &request.profile, &request.access)
        {
            return Err(ErrorCode::Revoked);
        }
        self.profiles
            .iter()
            .find(|ad| {
                ad.profile.name == request.profile
                    && ad.revision == request.revision
                    && ad.audience.binary_search(&request.access).is_ok()
            })
            .ok_or(ErrorCode::Revoked)
    }

    fn resolve(&self, request: &Inference) -> Result<ChatCompletions, ErrorCode> {
        let ad = self.authorized(&ChannelKey::from(request))?;
        // Re-read the credential on each call. Recheck the private destination
        // (including its trust anchor) before allowing any context to leave.
        let publication = &self.policy.profiles[&ad.profile.name];
        let model = publication
            .load(&self.dir.join("profiles.json"), &ad.profile.name)
            .map_err(|_| ErrorCode::ProfileUnavailable)?;
        let revision = publication
            .revision(self.issuer, &model)
            .map_err(|_| ErrorCode::ProfileUnavailable)?;
        if revision != ad.revision || current(&self.watched).is_err() {
            return Err(ErrorCode::Revoked);
        }
        Ok(model)
    }

    async fn check<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        ws: &mut WebSocketStream<S>,
        active: &mut BTreeMap<Uuid, Active>,
    ) -> Result<()> {
        if current(&self.watched).is_err() {
            // Stop the HTTP reader before waiting for any network write.
            active.clear();
            let _ = send(ws, &Frame::Revoked {}).await;
            bail!("policy changed");
        }
        Ok(())
    }

    async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        ws: &mut WebSocketStream<S>,
        cadence: Cadence,
    ) -> Result<()> {
        let mut tick = interval(TICK);
        let mut presence = Presence::new(cadence);
        let mut active = BTreeMap::<Uuid, Active>::new();
        let mut limits: BTreeMap<_, _> = self
            .profiles
            .iter()
            .map(|p| (p.profile.name.clone(), p.profile.max_concurrent_requests))
            .collect();
        let config = self.dir.join("provider.json");
        let mut cache: Option<transfer::Snapshot> = None;
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    presence.check(!active.is_empty())?;
                    self.continuations.expire();
                    if cache.as_ref().is_some_and(transfer::Snapshot::expired) {
                        cache = None;
                    }
                    self.check(ws, &mut active).await?;
                    if self.watched.contains_key(&config) {
                        let settings = capacities(&config)?;
                        for (name, old) in &mut limits {
                            let value = *settings.get(name).context("publication removed")?;
                            if *old != value {
                                send(ws, &Frame::Capacity { profile: name.clone(), max_concurrent_requests: value }).await?;
                                *old = value;
                            }
                        }
                    }
                    let expired: Vec<_> = active.iter().filter_map(|(id, a)|
                        (Instant::now() >= a.deadline).then_some(*id)).collect();
                    for id in expired {
                        active.remove(&id);
                        send(ws, &Frame::Failed {id, code: ErrorCode::LimitReached}).await?;
                    }
                    if !active.is_empty() { send(ws, &Frame::Beat {}).await?; }
                }
                due = presence.probe(), if active.is_empty() => {
                    due?;
                    send(ws, &Frame::Beat {}).await?;
                }
                msg = receive(ws) => {
                    presence.observe(!active.is_empty())?;
                    match msg? {
                        Frame::Beat {} => {},
                        Frame::Prepare {id, target, deadline_ms, image} => {
                            ensure!(active.len() < MAX_IN_FLIGHT && !active.contains_key(&id), "overlapping requests");
                            self.check(ws, &mut active).await?;
                            let approved = self.authorized(&target).map_err(|_| anyhow::anyhow!("denied"))?;
                            let features = &approved.profile.features;
                            let compact = features.contains(&Feature::Compact);
                            ensure!(if image.is_some() {features.contains(&Feature::Images)} else {compact},
                                "unsupported transfer");
                            let download = transfer::Download {id, target, deadline_ms, image};
                            let (request, attachment) = timeout(LEASE,
                                download.receive(ws, &mut cache, compact, || current(&self.watched))).await??;
                            presence.observe(false)?;
                            self.check(ws, &mut active).await?;
                            let result = self.resolve(&request).and_then(|mut model| {
                                model.image = attachment.map(|a| a.data);
                                Active::start(id, request, model, self)
                            });
                            match result {
                                Ok(task) => { active.insert(id, task); },
                                Err(code) => send(ws, &Frame::Failed {id, code}).await?,
                            }
                        }
                        Frame::Infer {id, request} => {
                            ensure!(active.len() < MAX_IN_FLIGHT && !active.contains_key(&id), "overlapping requests");
                            self.check(ws, &mut active).await?;
                            let result = self.resolve(&request)
                                .and_then(|model| Active::start(id, *request, model, self));
                            match result {
                                Ok(task) => { active.insert(id, task); },
                                Err(code) => send(ws, &Frame::Failed {id, code}).await?,
                            }
                        }
                        // Acknowledgments or a cancellation can cross the final frame.
                        Frame::Ack {id} => if let Some(task) = active.get_mut(&id) {
                            ensure!(task.credit < WINDOW, "invalid acknowledgment");
                            task.credit += 1;
                        },
                        Frame::Cancel {id} => if let Some(task) = active.remove(&id) {
                            drop(task);
                            send(ws, &Frame::Failed {id, code: ErrorCode::InferenceFailed}).await?;
                        },
                        _ => bail!("unexpected host frame"),
                    }
                }
                (id, part) = std::future::poll_fn(|cx| {
                    for (&id, task) in &mut active {
                        if task.credit > 0 && let std::task::Poll::Ready(frame) = task.rx.poll_recv(cx) {
                            return std::task::Poll::Ready((id, frame));
                        }
                    }
                    std::task::Poll::Pending
                }) => {
                    self.check(ws, &mut active).await?;
                    let task = active.get_mut(&id).unwrap();
                    let frame = if Instant::now() >= task.deadline {
                        Frame::Failed {id, code: ErrorCode::LimitReached}
                    } else {
                        part.context("reader stopped")?
                    };
                    if matches!(frame, Frame::Delta {..}) {
                        task.credit -= 1;
                    } else if matches!(frame, Frame::Failed { .. } | Frame::Finished { .. }) {
                        active.remove(&id);
                        if active.is_empty() { presence.observe(true)?; }
                    }
                    send(ws, &frame).await?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduling_limits_preserve_enrollment_quota_and_destination() -> Result<()> {
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let policy = dir.path().join("provider.json");
        let profile = dir.path().join("profiles.json");
        create(
            &profile,
            &serde_json::to_vec(&json!({"local": {
                "model":"model", "endpoint":"http://127.0.0.1/v1", "destination":"local",
                "context_tokens":8192, "outbound":"prompt_only", "features":[]
            }}))?,
        )?;
        let mut config = json!({
            "enabled":true,"provider":"gpu","gateway":"100.64.0.42:9443","grants":[],
            "profiles":{"local":{"billing_owner":"team","owner":null,"quota":{"concurrent":3,"daily_calls":25}}}
        });
        let load = |cfg: &serde_json::Value| -> Result<_> {
            let policy: Policy = serde_json::from_value(cfg.clone())?;
            let publication = &policy.profiles["local"];
            let model = publication.load(&profile, "local")?;
            Ok((
                publication.revision("host", &model)?,
                model.profile.max_concurrent_requests,
            ))
        };
        let (pin, legacy) = load(&config)?;
        assert_eq!(legacy, 3);
        let hash = policy_digest(&policy, &serde_json::to_vec(&config)?)?;
        config["profiles"]["local"]["max_concurrent_requests"] = json!(0);
        assert_eq!(load(&config)?, (pin.clone(), 0));
        assert_eq!(hash, policy_digest(&policy, &serde_json::to_vec(&config)?)?);
        config["profiles"]["local"]["max_concurrent_requests"] = json!(32);
        assert_eq!(load(&config)?, (pin, 32));
        config["profiles"]["local"]["quota"]["daily_calls"] = json!(24);
        assert_ne!(hash, policy_digest(&policy, &serde_json::to_vec(&config)?)?);
        config["profiles"]["local"]["max_concurrent_requests"] = json!(33);
        assert!(load(&config).is_err());
        Ok(())
    }

    #[test]
    fn subscription_requires_one_explicit_subscriber_even_across_aliases() -> Result<()> {
        use serde_json::json;
        let uid = Uuid::new_v4();
        let grant = |issuer| json!({"issuer":issuer, "account":uid, "profiles":{"plan":["lab"]}});
        let adapter =
            json!({"adapter":"ollama_cloud", "model":"example:cloud", "context_tokens":4096});
        let mut config = json!({
            "enabled":true, "provider":"gpu", "gateway":"100.64.0.42:9443",
            "grants":[grant("east"),grant("west")],
            "profiles":{"plan":{"owner":uid, "owner_issuer":"east", "billing_owner":"ari",
                "subscription":adapter}}
        });
        let policy: Policy = serde_json::from_value(config.clone())?;
        let access = Access {
            account: uid,
            segment: "lab".into(),
        };
        assert!(policy.permits("east", "plan", &access));
        assert!(!policy.permits("west", "plan", &access));
        let dir = tempfile::tempdir()?;
        let profiles = policy.advertise("east", &[uid], dir.path(), &mut BTreeMap::new())?;
        assert_eq!(profiles.len(), 1);
        assert!(
            policy
                .advertise("west", &[uid], dir.path(), &mut BTreeMap::new())?
                .is_empty()
        );
        for key in [
            "secret_file",
            "cookie",
            "endpoint",
            "ca_file",
            "headers",
            "outbound",
        ] {
            let mut bad = adapter.clone();
            bad[key] = json!("override");
            assert!(serde_json::from_value::<SubscriptionProfile>(bad).is_err());
        }
        for model in ["local", ":cloud", "a/b:cloud", "bad?key:cloud"] {
            assert!(ChatCompletions::ollama_cloud("plan", model, 4096, Limits::default()).is_err());
        }
        for (field, value) in [
            ("owner", json!(null)),
            ("owner", json!(Uuid::new_v4())),
            ("owner_issuer", json!(null)),
            ("owner_issuer", json!("west")),
        ] {
            config["profiles"]["alias"] = config["profiles"]["plan"].clone();
            config["profiles"]["alias"][field] = value;
            let policy: Policy = serde_json::from_value(config.clone())?;
            assert!(!policy.permits("east", "plan", &access));
            assert!(!policy.permits("west", "alias", &access));
        }
        Ok(())
    }

    #[test]
    fn account_authority_is_scoped_to_the_issuing_host() -> Result<()> {
        let account = Uuid::new_v4();
        let other = Uuid::new_v4();
        let mut policy = Policy {
            enabled: true,
            provider: "alpha".into(),
            gateway: "100.64.0.42:9443".parse()?,
            hosts: BTreeMap::new(),
            profiles: BTreeMap::new(),
            grants: vec![
                Grant {
                    issuer: "a".into(),
                    account,
                    profiles: BTreeMap::new(),
                },
                Grant {
                    issuer: "b".into(),
                    account: other,
                    profiles: BTreeMap::new(),
                },
            ],
        };
        assert!(policy.allowed("a", account));
        assert!(!policy.allowed("a", other));
        assert!(!policy.allowed("b", account));
        assert!(!policy.allowed("c", account));
        policy.enabled = false;
        assert!(!policy.allowed("a", account));
        Ok(())
    }

    #[test]
    fn personal_profile_never_follows_an_identical_uuid_to_a_second_issuer() -> Result<()> {
        use serde_json::json;
        let account = Uuid::new_v4();
        let mut policy: Policy = serde_json::from_value(json!({
            "enabled":true,"provider":"gpu","gateway":"100.64.0.42:9443",
            "hosts":{"west":"100.64.0.43:9443"},
            "profiles":{"chat":{"owner":account,"billing_owner":"ari"}},
            "grants":(["east","west"].map(|issuer| json!({
                "account":account,"issuer":issuer,"profiles":{"chat":["lab"]}
            })))
        }))?;
        let access = Access {
            account,
            segment: "lab".into(),
        };
        assert!(!policy.permits("east", "chat", &access));
        policy.profiles.get_mut("chat").unwrap().owner_issuer = Some("east".into());
        assert!(policy.permits("east", "chat", &access));
        assert!(!policy.permits("west", "chat", &access));
        policy.grants.remove(0);
        assert!(!policy.permits("east", "chat", &access));
        Ok(())
    }

    #[tokio::test]
    async fn a_full_window_still_accepts_heartbeats_and_cancellation() -> Result<()> {
        use serde_json::json;
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt, duplex},
            net::TcpListener,
        };
        use tokio_tungstenite::tungstenite::protocol::Role;

        let model = TcpListener::bind("127.0.0.1:0").await?;
        let dir = tempfile::tempdir()?;
        create(
            &dir.path().join("profiles.json"),
            &serde_json::to_vec(&json!({
                "chat": {"endpoint":format!("http://{}/v1", model.local_addr()?),
                    "destination":"local", "outbound":"prompt_only", "model":"fixture",
                    "features":[], "context_tokens":4096}
            }))?,
        )?;
        let account = Uuid::new_v4();
        let policy: Policy = serde_json::from_value(json!({
            "enabled":true,"provider":"gpu","gateway":"100.64.0.42:9443",
            "profiles":{"chat":{"owner":account,"billing_owner":"ari"}},
            "grants":[{"account":account,"issuer":"host","profiles":{"chat":["lab"]}}]
        }))?;
        let mut watched = BTreeMap::new();
        let profiles = policy.advertise("host", &[account], dir.path(), &mut watched)?;
        let id = Uuid::new_v4();
        let mut request: Inference = serde_json::from_value(json!({
            "session":Uuid::new_v4(), "access":{"account":account,"segment":"other"},
            "profile":"chat", "revision":profiles[0].revision, "deadline_ms":now()+5000,
            "context":{"instruction":"answer","user":"hi","reply_tokens":32,"tools":[],"observations":[]}
        }))?;
        let published = Published {
            continuations: Default::default(),
            dir: dir.path(),
            issuer: "host",
            policy: &policy,
            profiles,
            watched,
        };
        assert!(published.resolve(&request).is_err());
        request.access.segment = "lab".into();
        let (a, b) = duplex(MAX_FRAME);
        let mut host = WebSocketStream::from_raw_socket(a, Role::Server, ws_limits()).await;
        let mut provider = WebSocketStream::from_raw_socket(b, Role::Client, ws_limits()).await;
        let client = async {
            let frame = Frame::Infer {
                id,
                request: Box::new(request),
            };
            send(&mut host, &frame).await?;
            let (mut socket, _) = model.accept().await?;
            let mut buf = [0; 4096];
            assert!(socket.read(&mut buf).await? > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .await?;
            let delta = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"x\"}}]}\n\n";
            socket.write_all(&delta.repeat(WINDOW * 3)).await?;
            // Another session can queue on this link even when the current
            // reader has exhausted its credits. Cancellation cannot create a charge.
            let queued_id = Uuid::new_v4();
            let mut queued = serde_json::to_value(&frame)?;
            queued["id"] = json!(queued_id);
            queued["request"]["session"] = json!(Uuid::new_v4());
            send(&mut host, &serde_json::from_value::<Frame>(queued)?).await?;
            let mut cancelled = false;
            let mut count = 0;
            let mut resumed = false;
            loop {
                match receive(&mut host).await? {
                    Frame::Beat {} => {
                        send(&mut host, &Frame::Beat {}).await?;
                        if count == WINDOW && !resumed {
                            resumed = true;
                            send(&mut host, &Frame::Ack { id }).await?;
                        } else if count == WINDOW + 1 {
                            send(&mut host, &Frame::Cancel { id }).await?;
                        }
                    }
                    Frame::Started { id: sent } if sent == id => (),
                    Frame::Queued { id: sent } if sent == queued_id => {
                        send(&mut host, &Frame::Cancel { id: sent }).await?;
                    }
                    Frame::Failed { id: sent, .. } if sent == queued_id => {
                        cancelled = true;
                    }
                    Frame::Delta { id: sent, .. } if sent == id => {
                        count += 1;
                        assert!(count <= WINDOW + usize::from(resumed));
                    }
                    Frame::Failed { id: sent, .. } if sent == id => break,
                    _ => bail!("unexpected response"),
                }
            }
            assert_eq!(count, WINDOW + 1);
            assert!(cancelled);
            assert_eq!(fs::read_dir(dir.path().join("usage/.seen"))?.count(), 1);
            // Any remaining request bytes must be followed by EOF.
            socket.read_to_end(&mut vec![]).await?;
            send(&mut host, &frame).await?;
            loop {
                match receive(&mut host).await? {
                    Frame::Beat {} => send(&mut host, &Frame::Beat {}).await?,
                    Frame::Failed {
                        id: sent,
                        code: ErrorCode::Duplicate,
                    } if sent == id => break,
                    _ => bail!("expected duplicate rejection"),
                }
            }
            assert!(
                timeout(Duration::from_millis(50), model.accept())
                    .await
                    .is_err()
            );
            Ok(())
        };
        tokio::select! {
            result = published.serve(&mut provider, Cadence::default()) => result,
            result = timeout(Duration::from_secs(5), client) => result?,
        }
    }
}
