//! Typed management and chat operations share one browser TLS channel.
//! An untrusted routing assignment never reaches a raw HTTP or worker listener.
use super::*;
use axum::{
    Router,
    body::Body,
    http::{Method, Request},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{hmac, signature};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, version::TLS13},
};
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const HANDSHAKE: Duration = Duration::from_secs(10);
const PROTOCOL: &[u8] = b"symbiote-browser/1";

pub(super) fn invite(dir: &Path, actor: &str) -> Result<Value> {
    let cfg: state::Config = state::config(dir)?;
    ensure!(cfg.network == Network::Nexus, "Select Nexus relay first");
    let pin = digest(cert(&dir.join("link/identity.pem"))?);
    let secret = state::token();
    let db = state::init(dir)?;
    ensure!(
        db.execute(
            "INSERT OR REPLACE INTO browser_invites SELECT uid,?,? FROM accounts WHERE name=?",
            params![digest(&secret), now() as i64 + 600_000, actor]
        )? == 1,
        "Unknown account"
    );
    Ok(json!({"code":format!("sym1-web-{pin}.{secret}")}))
}

// Account mode is granted only from trusted local setup. Re-enrolling a
// gateway, changing service origins or recovering an account breaks the link.
pub(super) fn access(dir: &Path, actor: &str, principal: &str) -> Result<Value> {
    let cfg: state::Config = state::config(dir)?;
    ensure!(cfg.network == Network::Nexus, "Select Nexus relay first");
    let mut db = state::init(dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    set_access(&tx, &relay::nexus_origin()?, actor, principal)?;
    tx.commit()?;
    Ok(json!({}))
}

fn account_secret(db: &Connection, id: &str) -> Result<String> {
    db.execute(
        "INSERT OR IGNORE INTO settings VALUES ('account-key',?)",
        [state::token()],
    )?;
    let key: String = db.query_row(
        "SELECT value FROM settings WHERE name='account-key'",
        [],
        |r| r.get(0),
    )?;
    Ok(digest(hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        id.as_bytes(),
    )))
}

pub(super) fn set_access(
    db: &Connection,
    origin: &str,
    actor: &str,
    principal: &str,
) -> Result<()> {
    let uid: String = db.query_row("SELECT uid FROM accounts WHERE name=?", [actor], |r| {
        r.get(0)
    })?;
    db.execute(
        "DELETE FROM clients WHERE id IN (SELECT client FROM nexus_access WHERE uid=?)",
        [&uid],
    )?;
    if !principal.is_empty() {
        ensure!(
            principal.split('/').count() == 3
                && principal
                    .split('/')
                    .all(|s| Uuid::parse_str(s).is_ok_and(|id| id.to_string() == s)),
            "Use the chat access ID from Nexus"
        );
        let id = Uuid::new_v4().to_string();
        let hash = digest(account_secret(db, &id)?);
        db.execute(
            "INSERT INTO clients VALUES(?,?,?,'nexus-account',NULL,?)",
            params![id, hash, actor, i64::MAX],
        )?;
        db.execute(
            "INSERT INTO nexus_access VALUES(?,?,?,?)",
            params![origin, principal, uid, id],
        )
        .context("This Nexus account is already linked to another gateway user")?;
    }
    Ok(())
}

fn mapped(db: &Connection, origin: &str, principal: &str) -> Result<Option<(String, String)>> {
    Ok(db
        .query_row(
            "SELECT c.id,c.actor FROM nexus_access n JOIN accounts a ON n.uid=a.uid
        JOIN clients c ON n.client=c.id AND c.actor=a.name
        WHERE n.origin=? AND n.principal=? AND c.label='nexus-account' AND c.expires>?",
            params![origin, principal, now() as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    public: String,
    signature: String,
    code: Option<String>,
    claim: Option<String>,
}

impl Proof {
    fn verify(&self, challenge: &[u8]) -> Result<Vec<u8>> {
        let public = STANDARD.decode(&self.public)?;
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &public)
            .verify(challenge, &STANDARD.decode(&self.signature)?)
            .map_err(|_| anyhow::anyhow!("invalid proof"))?;
        Ok(public)
    }
}

struct Login {
    cookie: String,
    csrf: String,
    account: bool,
    actor: String,
    id: String,
}

fn login(
    db: &mut Connection,
    challenge: &[u8],
    proof: Proof,
    principal: Option<&str>,
) -> Result<Login> {
    let public = proof.verify(challenge)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if proof.code.is_none()
        && let Some((scope, kind)) = principal.and_then(|p| p.rsplit_once('/'))
        && matches!(kind, "verified" | "password")
        && (kind == "verified" || !management::require_verified(&tx)?)
        && let Some((id, actor)) = mapped(&tx, &relay::nexus_origin()?, scope)?
    {
        let secret = account_secret(&tx, &id)?;
        tx.commit()?;
        return Ok(Login::new(id, actor, secret, true));
    }
    // Make a stable, gateway-only credential for the existing revocable client
    // checks. Neither the public key nor a value supplied by Nexus is a cookie.
    tx.execute(
        "INSERT OR IGNORE INTO settings VALUES ('browser-key',?)",
        [state::token()],
    )?;
    let key: String = tx.query_row(
        "SELECT value FROM settings WHERE name='browser-key'",
        [],
        |r| r.get(0),
    )?;
    let secret = digest(hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        &public,
    ));
    let hash = digest(&secret);
    if let Some(code) = proof.code {
        let uid: String = tx.query_row(
            "DELETE FROM browser_invites WHERE digest=? AND expires>? RETURNING uid",
            params![digest(code), now() as i64],
            |r| r.get(0),
        )?;
        ensure!(tx.execute("INSERT INTO clients SELECT ?,?,name,'nexus-browser',NULL,? FROM accounts WHERE uid=?",
            params![Uuid::new_v4().to_string(), hash, now() as i64 + 30*86_400_000, uid])? == 1, "unknown account");
    }
    let (id, actor) = tx.query_row(
        "SELECT id,actor FROM clients WHERE digest=? AND segment IS NULL AND expires>?",
        params![hash, now() as i64],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    tx.commit()?;
    Ok(Login::new(id, actor, secret, false))
}
impl Login {
    fn new(id: String, actor: String, secret: String, account: bool) -> Self {
        Login {
            account,
            id,
            actor,
            cookie: format!("__Host-sym={secret}"),
            csrf: digest(format!("symbiote-csrf:{secret}")),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: u32,
    path: String,
    segment: String,
    body: Option<String>,
    revision: Option<String>,
    destination: Option<String>,
}

enum Verification {
    None,
    Change,
    Review(protocol::SessionId, protocol::RunId, protocol::CallId),
}

impl Call {
    fn verification(&self, reviews: &Reviews) -> Result<Verification> {
        Ok(match self.path.split('?').next() {
            Some("providers" | "share") => Verification::Change,
            Some("approval-profile") => {
                let selection = serde_json::from_slice::<approvals::Select>(
                    &STANDARD.decode(self.body.as_deref().context("missing approval profile")?)?,
                )?;
                if selection.requires_confirmation() {
                    Verification::Change
                } else {
                    Verification::None
                }
            }
            Some("command") => match decode::<protocol::Command>(
                &STANDARD.decode(self.body.as_deref().context("missing command")?)?,
            )? {
                protocol::Command::Decide {
                    session,
                    run,
                    call,
                    approve: true,
                    handoff,
                } if handoff.is_some() || !reviews.active(session) => {
                    Verification::Review(session, run, call)
                }
                _ => Verification::None,
            },
            _ => Verification::None,
        })
    }

    #[cfg(test)]
    fn requires_confirmation(&self, reviews: &Reviews) -> Result<bool> {
        Ok(!matches!(self.verification(reviews)?, Verification::None))
    }

    fn request(self, user: &Login, origin: &str) -> Result<Request<Body>> {
        name(&self.segment)?;
        ensure!(self.path.len() < 4096, "long path");
        let path = self.path.split('?').next().unwrap_or_default();
        let post = matches!(
            path,
            "approval-profile"
                | "lock-turbo"
                | "organize"
                | "share"
                | "command"
                | "image"
                | "providers"
        );
        ensure!(
            (post || matches!(path, "discover" | "sessions" | "pending" | "events"))
                && post == self.body.is_some(),
            "unsupported chat method"
        );
        let mut req = Request::builder()
            .method(if post { Method::POST } else { Method::GET })
            .uri(format!("/v1/{}", self.path))
            .header(
                "host",
                origin
                    .strip_prefix("http://")
                    .context("unexpected origin")?,
            )
            .header("origin", origin)
            .header("cookie", &user.cookie)
            .header("x-symbiote-csrf", &user.csrf)
            .header("x-symbiote-segment", self.segment)
            .header(
                "content-type",
                if path == "image" {
                    "application/octet-stream"
                } else {
                    "application/json"
                },
            );
        if let Some(v) = self.revision {
            req = req.header("x-symbiote-revision", v);
        }
        if let Some(v) = self.destination {
            req = req.header("x-symbiote-destination", v);
        }
        let data = STANDARD.decode(self.body.unwrap_or_default())?;
        ensure!(
            data.len()
                <= MAX_FRAME
                    + if path == "image" {
                        crate::images::MAX_IMAGE
                    } else {
                        0
                    },
            "oversize request"
        );
        Ok(req.body(Body::from(data))?)
    }
}

type Frames = mpsc::Sender<Value>;

// This marker is constructed only after validating a one-shot response on
// the same relay stream. It never comes from JSON, HTTP headers or a profile.
#[derive(Clone)]
pub(super) struct Confirmed(());

const WINDOW: Duration = Duration::from_secs(15 * 60);

// An admitted run keeps only its original grant. A new connection or a
// later unlock cannot revive it. Management changes invalidate it immediately.
#[derive(Clone)]
pub(super) struct Turbo {
    version: i64,
    until: tokio::time::Instant,
    expires_ms: u64,
    cancelled: CancellationToken,
    policy: tokio::sync::watch::Receiver<u64>,
}

impl Turbo {
    pub(super) fn remaining(&self) -> Duration {
        if self.cancelled.is_cancelled() || self.policy.has_changed().unwrap_or(true) {
            return Duration::ZERO;
        }
        // Monotonic clocks can pause across system sleep. Bound the window
        // by wall time too, without allowing a clock rollback to extend it.
        self.until
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_millis(self.expires_ms.saturating_sub(now())))
    }
}

// Each authenticated stream has separate manual and automatic windows.
// A verified manual decision can never grant automatic execution.
#[derive(Default, Clone)]
pub(super) struct Reviews {
    manual: Arc<std::sync::Mutex<HashMap<Uuid, tokio::time::Instant>>>,
    turbo: Arc<std::sync::Mutex<HashMap<Uuid, Turbo>>>,
    closed: CancellationToken,
}

impl Reviews {
    pub(super) fn turbo(&self, chat: protocol::SessionId, version: i64) -> Option<Turbo> {
        self.turbo
            .lock()
            .unwrap()
            .get(&chat.into())
            .filter(|g| g.version == version && !g.remaining().is_zero())
            .cloned()
    }

    pub(super) fn unlock(
        &self,
        chat: protocol::SessionId,
        version: i64,
        _: Confirmed,
        policy: tokio::sync::watch::Receiver<u64>,
    ) -> Turbo {
        let mut grants = self.turbo.lock().unwrap();
        grants.retain(|_, g| !g.remaining().is_zero());
        if let Some(g) = grants.get(&chat.into())
            && g.version == version
        {
            return g.clone();
        }
        let grant = Turbo {
            version,
            until: tokio::time::Instant::now() + WINDOW,
            expires_ms: now() + WINDOW.as_millis() as u64,
            cancelled: self.closed.child_token(),
            policy,
        };
        if let Some(old) = grants.insert(chat.into(), grant.clone()) {
            old.cancelled.cancel();
        }
        grant
    }

    pub(super) fn lock(&self, chat: protocol::SessionId) {
        if let Some(grant) = self.turbo.lock().unwrap().remove(&chat.into()) {
            grant.cancelled.cancel();
        }
    }

    fn active(&self, chat: protocol::SessionId) -> bool {
        !self.remaining(chat).is_zero()
    }

    pub(super) fn remaining(&self, chat: protocol::SessionId) -> Duration {
        self.manual
            .lock()
            .unwrap()
            .get(&Uuid::from(chat))
            .map(|until| until.saturating_duration_since(tokio::time::Instant::now()))
            .unwrap_or_default()
    }

    pub(super) fn approved(&self, chat: protocol::SessionId, _: Confirmed) {
        let mut chats = self.manual.lock().unwrap();
        let now = tokio::time::Instant::now();
        chats.retain(|_, until| *until > now);
        chats.entry(chat.into()).or_insert(now + WINDOW);
    }
}

pub(super) struct ReviewAccess {
    pub reviews: Reviews,
    pub confirmed: Option<Confirmed>,
}

impl ReviewAccess {
    pub(super) fn allows(&self, chat: protocol::SessionId) -> bool {
        self.confirmed.is_some() || self.reviews.active(chat)
    }
}

struct Pending {
    cancel: tokio_util::sync::CancellationToken,
    proof: Option<oneshot::Sender<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    confirm: u32,
    proof: String,
}

struct Challenge {
    nonce: String,
    proof: oneshot::Receiver<String>,
    key: Arc<hmac::Key>,
    review: Option<(u64, CancellationToken)>,
}

impl Challenge {
    fn new(key: Arc<hmac::Key>) -> (Self, oneshot::Sender<String>) {
        let (send, proof) = oneshot::channel();
        (
            Self {
                nonce: state::token(),
                proof,
                key,
                review: None,
            },
            send,
        )
    }

    async fn verify(self, id: u32, tx: &Frames) -> Result<Confirmed> {
        let (expires, resolved) = self.review.unwrap_or((u64::MAX, CancellationToken::new()));
        let remaining =
            Duration::from_millis(expires.saturating_sub(now())).min(Duration::from_secs(90));
        ensure!(
            !remaining.is_zero() && !resolved.is_cancelled(),
            "review ended"
        );
        let tag = tokio::select! {
            biased;
            _ = resolved.cancelled() => bail!("review ended"),
            result = timeout(remaining, async {
                tx.send(json!({"id":id,"status":428,"challenge":self.nonce})).await?;
                Ok::<_,anyhow::Error>(self.proof.await?)
            }) => result??,
        };
        ensure!(tag.len() == 44, "invalid confirmation");
        hmac::verify(&self.key, self.nonce.as_bytes(), &STANDARD.decode(tag)?)
            .map_err(|_| anyhow::anyhow!("invalid confirmation"))?;
        Ok(Confirmed(()))
    }
}

enum Operation {
    Manage(management::Owner, management::Command),
    Chat(Request<Body>),
}

impl Operation {
    async fn run(
        self,
        app: Arc<api::App>,
        router: Router,
        id: u32,
        tx: Frames,
        challenge: Option<Challenge>,
    ) -> Result<()> {
        let confirmed = if let Some(challenge) = challenge {
            let Ok(marker) = challenge.verify(id, &tx).await else {
                tx.send(json!({"id":id,"status":410,"error":"Confirmation failed or expired","end":true})).await?;
                return Ok(());
            };
            Some(marker)
        } else {
            None
        };
        match self {
            Operation::Manage(owner, cmd) => {
                let response = match management::execute(&app, &owner, cmd, confirmed).await {
                    Ok(value) => json!({"id":id,"status":200,"result":value,"end":true}),
                    Err(err) => json!({"id":id,"status":403,"error":err.to_string(),"end":true}),
                };
                tx.send(response).await?;
                Ok::<_, anyhow::Error>(())
            }
            Operation::Chat(mut req) => {
                if let Some(marker) = confirmed {
                    req.extensions_mut().insert(marker);
                }
                respond(router, req, id, tx).await
            }
        }
    }
}

async fn respond(router: Router, req: Request<Body>, id: u32, tx: Frames) -> Result<()> {
    let response = router.oneshot(req).await.unwrap();
    let mut headers = serde_json::Map::new();
    for key in [
        "x-symbiote-target",
        "x-symbiote-history-only",
        "x-symbiote-provider-status",
        "x-symbiote-review-seconds",
    ] {
        if let Some(v) = response.headers().get(key) {
            headers.insert(key.into(), json!(v.to_str()?));
        }
    }
    tx.send(json!({"id":id,"status":response.status().as_u16(),"headers":headers}))
        .await?;
    let mut stream = response.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        for data in chunk?.chunks(24 * 1024) {
            tx.send(json!({"id":id,"data":STANDARD.encode(data)}))
                .await?;
        }
    }
    tx.send(json!({"id":id,"end":true})).await?;
    Ok(())
}

pub(super) async fn serve(
    io: DuplexStream,
    app: Arc<api::App>,
    router: Router,
    principal: Option<String>,
    owner_until: Option<u64>,
    confirm_key: Option<String>,
) -> Result<()> {
    let owner_until = owner_until.filter(|until| *until > now());
    let confirm_key =
        confirm_key.map(|key| Arc::new(hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes())));
    let link = app.dir.join("link");
    let mut cfg = ServerConfig::builder_with_provider(crypto())
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert(&link.join("identity.pem"))?], key(&link)?)?;
    cfg.alpn_protocols = vec![PROTOCOL.to_vec()];
    cfg.send_tls13_tickets = 0;
    let tls = timeout(HANDSHAKE, TlsAcceptor::from(Arc::new(cfg)).accept(io)).await??;
    ensure!(
        tls.get_ref().1.alpn_protocol() == Some(PROTOCOL),
        "missing browser protocol"
    );
    let challenge =
        tls.get_ref()
            .1
            .export_keying_material([0; 32], b"EXPORTER-Symbiote-Browser-v1", None)?;
    let (input, mut out) = tokio::io::split(tls);
    let mut input = FramedRead::new(input, LinesCodec::new_with_max_length(2048));
    let proof = timeout(HANDSHAKE, input.next())
        .await?
        .context("closed")??;
    let proof: Proof = serde_json::from_str(&proof)?;
    let mut db = state::open(&app.dir)?;
    let parsed_principal = principal
        .as_deref()
        .and_then(|p| p.rsplit_once('/'))
        .filter(|(_, kind)| matches!(*kind, "verified" | "password"));
    if app.manager.managed && management::pending(&db)? {
        ensure!(proof.code.is_none(), "No pairing codes during activation");
        proof.verify(&challenge)?;
        let Some(((scope, _), _)) = parsed_principal.zip(owner_until) else {
            out.write_all(b"{\"denied\":true,\"verify\":true}\n")
                .await?;
            out.flush().await?;
            let _ = timeout(Duration::from_secs(1), input.next()).await;
            return Ok(());
        };
        let activated = proof
            .claim
            .as_deref()
            .is_some_and(|secret| management::activate(&app, scope, secret).is_ok());
        if !activated {
            out.write_all(b"{\"denied\":true,\"cancelled\":true}\n")
                .await?;
            out.flush().await?;
            let _ = timeout(Duration::from_secs(1), input.next()).await;
            return Ok(());
        }
    }
    let user = match login(&mut db, &challenge, proof, principal.as_deref()) {
        Ok(user) => user,
        Err(_) => {
            let verify = if let Some((scope, "password")) = parsed_principal {
                management::require_verified(&db)?
                    && mapped(&db, &relay::nexus_origin()?, scope)?.is_some()
            } else {
                false
            };
            out.write_all(if verify {
                b"{\"denied\":true,\"verify\":true}\n"
            } else {
                b"{\"denied\":true}\n"
            })
            .await?;
            out.flush().await?;
            // Let the peer consume the refusal before releasing its mux stream.
            let _ = timeout(Duration::from_secs(1), input.next()).await;
            return Ok(());
        }
    };
    let session_verified = parsed_principal.is_some_and(|(_, kind)| kind == "verified");
    let (tx, mut rx) = mpsc::channel::<Value>(8);
    let owner = parsed_principal
        .zip(owner_until)
        .filter(|_| user.account && app.manager.managed)
        .map(|((scope, kind), until)| management::Owner {
            until,
            scope: scope.to_string(),
            verified: kind == "verified",
            client: user.id.clone(),
            actor: user.actor.clone(),
        })
        .filter(|o| o.allowed(&db));
    let mut inventory = app.hub.inventory.subscribe();
    let mut changes = app.manager.changes.subscribe();
    let mut segments = accounts::segments(&db, &user.actor)?;
    let mut events = false;
    tx.send(json!({
        "actor": user.actor,
        "segments": segments,
        "account": user.account,
        "updates_v1": true,
        "management_v1": owner.is_some(),
        "confirm_actions": user.account,
        "turbo_v1": user.account,
        "desktop": app.manager.managed,
        "managed": app.manager.managed,
        "native_picker": app.manager.native_picker
    }))
    .await?;
    let writer = async {
        while let Some(v) = rx.recv().await {
            let mut bytes = serde_json::to_vec(&v)?;
            bytes.push(b'\n');
            timeout(HANDSHAKE, out.write_all(&bytes)).await??;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(writer);
    let mut input = input.map_decoder(|_| LinesCodec::new_with_max_length(3 * 1024 * 1024));
    let mut tasks = JoinSet::new();
    let mut pending = HashMap::<u32, Pending>::new();
    let reviews = Reviews::default();
    // Runs and blocking request handlers may outlive this TLS connection.
    let _disconnect = reviews.closed.clone().drop_guard();
    let mut last = 0;
    let mut watch = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            result=&mut writer => return result,
            _=watch.tick()=>{
                db.query_row("SELECT 1 FROM clients WHERE id=? AND expires>?",params![user.id,now() as i64],|_|Ok(()))?;
                if user.account && !session_verified && management::require_verified(&db)? {
                    return Ok(());
                }
                if segments.is_empty() {
                    let next=accounts::segments(&db,&user.actor)?;
                    if !next.is_empty(){
                        if !events{return Ok(())}
                        segments=next;
                        tx.try_send(json!({"updated":true,"segments":segments}))?;
                    }
                }
            }
            Ok(())=inventory.changed(),if events=>{
                segments=accounts::segments(&db,&user.actor)?;
                tx.try_send(json!({"updated":true,"segments":segments}))?;
            }
            Ok(())=changes.changed()=>{
                if user.account && !session_verified && management::require_verified(&db)? {
                    return Ok(());
                }
                if events {
                    segments=accounts::segments(&db,&user.actor)?;
                    tx.try_send(json!({"updated":true,"segments":segments,"turbo_locked":true}))?;
                }
            }
            Some(done)=tasks.join_next()=>{pending.remove(&done??);},
            line=input.next()=>{
                let Some(line)=line else { return Ok(()) };
                let msg: Value = serde_json::from_str(&line?)?;
                if msg.get("ping")==Some(&Value::Bool(true)) {
                    tx.try_send(json!({"pong":true}))?;
                    continue;
                }
                if let Some(id)=msg.get("cancel").and_then(Value::as_u64) {
                    if let Some(p)=pending.get(&u32::try_from(id)?) {p.cancel.cancel();}
                    continue;
                }
                if msg.get("updates")==Some(&Value::Bool(true)){
                    events=true;
                    continue;
                }
                if user.account && !session_verified && management::require_verified(&db)? {
                    return Ok(());
                }
                if msg.get("confirm").is_some() {
                    let confirmation: Confirmation = serde_json::from_value(msg)?;
                    if let Some(proof) = pending.get_mut(&confirmation.confirm).and_then(|p| p.proof.take()) {
                        let _ = proof.send(confirmation.proof);
                    }
                    continue;
                }
                let id=u32::try_from(msg["id"].as_u64().context("missing id")?)?;
                ensure!(id>last,"invalid order");
                last=id;
                let manage=msg.get("manage");
                if pending.len()>=if manage.is_some(){8}else{7}{
                    tx.try_send(json!({"id":id,"status":429,"end":true}))?;
                    continue;
                }
                let (operation, verification) = if let Some(data)=manage{
                    let Some(owner)=owner.clone() else{
                        tx.try_send(json!({"id":id,"status":403,"end":true}))?;
                        continue;
                    };
                    let Ok(cmd)=serde_json::from_value::<management::Command>(data.clone()) else{
                        tx.try_send(json!({"id":id,"status":400,"end":true}))?;
                        continue;
                    };
                    let verification = if cmd.requires_confirmation() { Verification::Change } else { Verification::None };
                    (Operation::Manage(owner, cmd), verification)
                } else {
                    let call:Call=serde_json::from_value(msg)?;
                    debug_assert_eq!(id,call.id);
                    let verification = if user.account { call.verification(&reviews)? } else { Verification::None };
                    let mut req=call.request(&user,&app.cfg.origin)?;
                    if user.account {
                        req.extensions_mut().insert(reviews.clone());
                        if req.uri().path() == "/v1/approval-profile" {
                            req.extensions_mut().insert(app.manager.changes.subscribe());
                        }
                    }
                    if let Some(owner) = owner.clone() {
                        req.extensions_mut().insert(owner);
                    }
                    (Operation::Chat(req), verification)
                };
                let (challenge,proof) = if !matches!(verification, Verification::None) {
                    let Some(key)=confirm_key.clone() else {
                        tx.try_send(json!({"id":id,"status":403,"error":"Update Nexus to confirm this action","end":true}))?;
                        continue;
                    };
                    let (mut challenge,proof) = Challenge::new(key);
                    if let Verification::Review(session, run, call) = verification {
                        let live = app.live.lock().unwrap().get(&session.to_string()).cloned();
                        let Some(lifetime) = live.filter(|r| r.run == run && r.client.actor == user.actor)
                            .and_then(|r| r.review_lifetime(call)) else {
                            tx.try_send(json!({"id":id,"status":410,"end":true}))?;
                            continue;
                        };
                        challenge.review = Some(lifetime);
                    }
                    (Some(challenge), Some(proof))
                } else { (None,None) };
                let cancel=tokio_util::sync::CancellationToken::new();
                pending.insert(id,Pending {cancel:cancel.clone(),proof});
                let (tx,app,router)=(tx.clone(),app.clone(),router.clone());
                // Keep the parsed operation here. A confirmation cannot supply
                // an alternative revision, command, worker or permission set.
                tasks.spawn(async move {
                    tokio::select!{
                        biased;
                        _=cancel.cancelled()=>(),
                        result=operation.run(app,router,id,tx,challenge)=>result?,
                    }
                    Ok::<_,anyhow::Error>(id)
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_user_requires_the_exact_verified_principal_and_live_local_grant() -> Result<()> {
        use ring::signature::KeyPair;
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        state::administer(dir, "bootstrap", &["alex"])?;
        let mut db = state::init(dir)?;
        let origin = relay::nexus_origin()?;
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()].map(|n| n.to_string());
        let scope = ids.join("/");
        set_access(&db, &origin, "alex", &scope)?;
        assert!(mapped(&db, "https://other.invalid", &scope)?.is_none());
        let rng = ring::rand::SystemRandom::new();
        let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
        let der = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let key = signature::EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap();
        let challenge = b"test session";
        let proof = || Proof {
            public: STANDARD.encode(key.public_key().as_ref()),
            signature: STANDARD.encode(key.sign(&rng, challenge).unwrap().as_ref()),
            code: None,
            claim: None,
        };
        assert!(login(&mut db, challenge, proof(), None).is_err());
        // Password sign-in works by default unless per-agent verification is enabled.
        let pw_user = login(
            &mut db,
            challenge,
            proof(),
            Some(&format!("{scope}/password")),
        )?;
        assert!(pw_user.account);
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES('require-verified','on')",
            [],
        )?;
        assert!(
            login(
                &mut db,
                challenge,
                proof(),
                Some(&format!("{scope}/password"))
            )
            .is_err()
        );
        for index in 0..3 {
            let mut wrong = ids.clone();
            wrong[index] = Uuid::new_v4().to_string();
            assert!(
                login(
                    &mut db,
                    challenge,
                    proof(),
                    Some(&format!("{}/verified", wrong.join("/")))
                )
                .is_err()
            );
        }
        let principal = format!("{scope}/verified");
        let user = login(&mut db, challenge, proof(), Some(&principal))?;
        assert!(user.account);
        assert_eq!(user.actor, "alex");
        assert!(accounts::segments(&db, "alex")?.is_empty());
        set_access(&db, &origin, "alex", "")?;
        assert!(login(&mut db, challenge, proof(), Some(&principal)).is_err());
        set_access(&db, &origin, "alex", &scope)?;
        state::administer(dir, "recover", &["alex"])?;
        assert!(login(&mut db, challenge, proof(), Some(&principal)).is_err());
        Ok(())
    }

    fn call(path: &str, body: Option<&str>) -> Call {
        Call {
            id: 1,
            path: path.to_owned(),
            segment: "engineering".to_owned(),
            body: body.map(|s| STANDARD.encode(s)),
            revision: None,
            destination: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn confirmations_expire_and_are_bound_to_one_request_on_one_channel() -> Result<()> {
        let key = Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &[1; 32]));
        let (tx, mut rx) = mpsc::channel(8);
        let (first, send) = Challenge::new(key.clone());
        let proof = STANDARD.encode(hmac::sign(&key, first.nonce.as_bytes()));
        send.send(proof.clone()).unwrap();
        first.verify(1, &tx).await?;
        assert_eq!(rx.recv().await.unwrap()["status"], 428);

        let (second, send) = Challenge::new(key.clone());
        send.send(proof).unwrap();
        assert!(second.verify(2, &tx).await.is_err());
        let (third, send) = Challenge::new(key.clone());
        let other = hmac::Key::new(hmac::HMAC_SHA256, &[2; 32]);
        send.send(STANDARD.encode(hmac::sign(&other, third.nonce.as_bytes())))
            .unwrap();
        assert!(third.verify(3, &tx).await.is_err());
        let (expired, send) = Challenge::new(key);
        assert!(expired.verify(4, &tx).await.is_err());
        assert!(send.send(String::new()).is_err());
        assert!(
            serde_json::from_value::<Confirmation>(
                json!({"confirm":1,"proof":"ignored","manage":{}})
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn turbo_is_scoped_fixed_and_revocable_even_after_run_admission() {
        let chat = protocol::SessionId::random();
        let other = protocol::SessionId::random();
        let reviews = Reviews::default();
        let disconnect = reviews.closed.clone().drop_guard();
        let (policy, _) = tokio::sync::watch::channel(0);
        let unlock = || reviews.unlock(chat, 1, Confirmed(()), policy.subscribe());
        reviews.approved(other, Confirmed(()));
        assert!(reviews.turbo(other, 1).is_none());
        let first = unlock();
        assert!(!reviews.active(chat));
        assert!(reviews.turbo(chat, 1).is_some());
        assert!(reviews.turbo(chat, 2).is_none());
        assert!(reviews.turbo(other, 1).is_none());
        assert!(Reviews::default().turbo(chat, 1).is_none());
        tokio::time::advance(Duration::from_secs(899)).await;
        assert_eq!(unlock().remaining(), Duration::from_secs(1));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(reviews.turbo(chat, 1).is_none());
        let second = unlock();
        assert!(first.remaining().is_zero());
        reviews.lock(chat);
        assert!(second.remaining().is_zero());
        let third = unlock();
        policy.send_replace(1);
        assert!(third.remaining().is_zero());
        let fourth = unlock();
        assert!(!fourth.remaining().is_zero());
        drop(disconnect);
        assert!(fourth.remaining().is_zero());
        assert!(unlock().remaining().is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn live_review_ends_verification_on_resolution_or_deadline() {
        let key = Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &[1; 32]));
        for (limit, cancel) in [(30_000, false), (u64::MAX, false), (u64::MAX, true)] {
            let (tx, mut rx) = mpsc::channel(1);
            let (mut challenge, proof) = Challenge::new(key.clone());
            let resolved = CancellationToken::new();
            challenge.review = Some((now().saturating_add(limit), resolved.clone()));
            let start = tokio::time::Instant::now();
            let task = tokio::spawn(async move { challenge.verify(1, &tx).await });
            assert_eq!(rx.recv().await.unwrap()["status"], 428);
            if cancel {
                resolved.cancel();
            }
            assert!(task.await.unwrap().is_err());
            let expected = if cancel { 0 } else { limit.min(90_000) };
            assert!(start.elapsed().as_millis().abs_diff(expected.into()) < 100);
            assert!(proof.send(String::new()).is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn review_windows_are_fixed_and_scoped_to_the_chat_and_stream() -> Result<()> {
        let chat = protocol::SessionId::random();
        let other = protocol::SessionId::random();
        let reviews = Reviews::default();
        let access = ReviewAccess {
            reviews: reviews.clone(),
            confirmed: None,
        };
        assert!(!access.allows(chat));
        let mut bytes = Vec::new();
        protocol::send(
            &mut bytes,
            &protocol::Command::Decide {
                session: chat,
                run: protocol::RunId::random(),
                call: protocol::CallId::random(),
                approve: true,
                handoff: None,
            },
        )?;
        let approval = call("command", Some(std::str::from_utf8(&bytes)?));
        assert!(approval.requires_confirmation(&reviews)?);
        reviews.approved(chat, Confirmed(()));
        assert!(!approval.requires_confirmation(&reviews)?);
        assert!(approval.requires_confirmation(&Reviews::default())?);
        assert!(!access.allows(other));
        assert!(call("providers", Some("{}")).requires_confirmation(&reviews)?);
        assert!(call("share", Some("{}")).requires_confirmation(&reviews)?);
        tokio::time::advance(Duration::from_secs(899)).await;
        assert!(access.allows(chat));
        // Even concurrent successful fresh requests cannot extend the first window.
        reviews.approved(chat, Confirmed(()));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!access.allows(chat));
        assert!(approval.requires_confirmation(&reviews)?);
        Ok(())
    }

    #[test]
    fn handoff_always_requires_its_own_confirmation() -> Result<()> {
        let reviews = Reviews::default();
        let chat = protocol::SessionId::random();
        reviews.approved(chat, Confirmed(()));
        let mut bytes = Vec::new();
        protocol::send(
            &mut bytes,
            &protocol::Command::Decide {
                session: chat,
                run: protocol::RunId::random(),
                call: protocol::CallId::random(),
                approve: true,
                handoff: Some(Box::new(protocol::HandoffConfig {
                    task: "Review".into(),
                    workspace: protocol::WorkspaceChoice::Existing {
                        binding: "a".repeat(32),
                    },
                    permissions: Default::default(),
                })),
            },
        )?;
        assert!(reviews.active(chat));
        assert!(
            call("command", Some(std::str::from_utf8(&bytes)?)).requires_confirmation(&reviews)?
        );
        Ok(())
    }

    #[test]
    fn only_a_positive_command_decision_requires_confirmation() -> Result<()> {
        let reviews = Reviews::default();
        for approve in [true, false] {
            let mut bytes = Vec::new();
            protocol::send(
                &mut bytes,
                &protocol::Command::Decide {
                    session: protocol::SessionId::random(),
                    run: protocol::RunId::random(),
                    call: protocol::CallId::random(),
                    approve,
                    handoff: None,
                },
            )?;
            let line = std::str::from_utf8(&bytes)?;
            assert_eq!(
                call("command?x=1", Some(line)).requires_confirmation(&reviews)?,
                approve
            );
            assert!(
                call("command", Some(&line.repeat(2)))
                    .requires_confirmation(&reviews)
                    .is_err()
            );
        }
        assert!(call("providers", Some("{}")).requires_confirmation(&reviews)?);
        assert!(call("share", Some("{}")).requires_confirmation(&reviews)?);
        for (profile, required) in [
            ("read_only", false),
            ("restricted", false),
            ("turbo", true),
            ("unrestricted", true),
        ] {
            let data =
                json!({"session":protocol::SessionId::random(),"expected":0,"profile":profile});
            assert_eq!(
                call("approval-profile", Some(&data.to_string()))
                    .requires_confirmation(&reviews)?,
                required
            );
        }
        assert!(!call("discover", None).requires_confirmation(&reviews)?);
        Ok(())
    }

    #[test]
    fn browser_requests_are_limited_to_chat_operations() {
        let user = Login {
            account: false,
            id: "test".to_owned(),
            actor: "ari".to_owned(),
            cookie: "__Host-sym=example".to_owned(),
            csrf: "example".to_owned(),
        };
        let request = |call: Call| call.request(&user, "http://sym-test.localhost:5000");
        for path in [
            "auth",
            "terminal",
            "phone",
            "devices",
            "events/../auth",
            "/sessions",
            "https://example.test",
            "events%2Fauth",
        ] {
            assert!(request(call(path, None)).is_err());
            assert!(request(call(path, Some("{}"))).is_err());
        }
        assert!(request(call("command", None)).is_err());
        assert!(request(call("sessions", Some("{}"))).is_err());
        let mut bad = call("image", Some("test"));
        bad.destination = Some("a\r\nhost: example.test".to_owned());
        assert!(request(bad).is_err());
        let events = request(call("events?session=1&after=0", None)).unwrap();
        assert_eq!(events.method(), Method::GET);
        assert_eq!(events.headers()["cookie"], user.cookie);
        assert_eq!(events.headers()["x-symbiote-segment"], "engineering");
        assert_eq!(
            request(call("command", Some("{}"))).unwrap().method(),
            Method::POST
        );
    }
}
