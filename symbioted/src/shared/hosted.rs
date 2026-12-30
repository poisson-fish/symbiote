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
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, version::TLS13},
};
use tokio_util::codec::{FramedRead, LinesCodec};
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

impl Call {
    fn request(self, user: &Login, origin: &str) -> Result<Request<Body>> {
        name(&self.segment)?;
        ensure!(self.path.len() < 4096, "long path");
        let path = self.path.split('?').next().unwrap_or_default();
        let post = matches!(
            path,
            "organize" | "share" | "command" | "image" | "providers"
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
async fn respond(router: Router, req: Request<Body>, id: u32, tx: Frames) -> Result<()> {
    let response = router.oneshot(req).await.unwrap();
    let mut headers = serde_json::Map::new();
    for key in [
        "x-symbiote-target",
        "x-symbiote-history-only",
        "x-symbiote-provider-status",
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
) -> Result<()> {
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
        .map(|((scope, kind), _)| management::Owner {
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
    let mut pending = HashMap::new();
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
            Ok(())=inventory.changed(),if events && app.manager.managed=>{
                segments=accounts::segments(&db,&user.actor)?;
                tx.try_send(json!({"updated":true,"segments":segments}))?;
            }
            Ok(())=changes.changed()=>{
                if user.account && !session_verified && management::require_verified(&db)? {
                    return Ok(());
                }
                if events {
                    segments=accounts::segments(&db,&user.actor)?;
                    tx.try_send(json!({"updated":true,"segments":segments}))?;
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
                    if let Some(cancel)=pending.get(&u32::try_from(id)?) {tokio_util::sync::CancellationToken::cancel(cancel);}
                    continue;
                }
                if msg.get("updates")==Some(&Value::Bool(true)){
                    events=true;
                    continue;
                }
                if user.account && !session_verified && management::require_verified(&db)? {
                    return Ok(());
                }
                let id=u32::try_from(msg["id"].as_u64().context("missing id")?)?;
                ensure!(id>last,"invalid order");
                last=id;
                let manage=msg.get("manage");
                if pending.len()>=if manage.is_some(){8}else{7}{
                    tx.try_send(json!({"id":id,"status":429,"end":true}))?;
                    continue;
                }
                if let Some(data)=manage{
                    let Some(owner)=owner.clone() else{
                        tx.try_send(json!({"id":id,"status":403,"end":true}))?;
                        continue;
                    };
                    let Ok(cmd)=serde_json::from_value::<management::Command>(data.clone()) else{
                        tx.try_send(json!({"id":id,"status":400,"end":true}))?;
                        continue;
                    };
                    let cancel=tokio_util::sync::CancellationToken::new();
                    pending.insert(id,cancel.clone());
                    let (tx,app)=(tx.clone(),app.clone());
                    tasks.spawn(async move{
                        tokio::select!{
                            biased;
                            _=cancel.cancelled()=>(),
                            result=management::execute(&app,&owner,cmd)=>{
                                let response=match result{
                                    Ok(value)=>json!({"id":id,"status":200,"result":value,"end":true}),
                                    Err(err)=>json!({"id":id,"status":403,"error":err.to_string(),"end":true})
                                };
                                tx.send(response).await?;
                            }
                        }
                        Ok::<_,anyhow::Error>(id)
                    });
                    continue;
                }
                let call:Call=serde_json::from_value(msg)?;
                debug_assert_eq!(id,call.id);
                let mut req=call.request(&user,&app.cfg.origin)?;
                if let Some(owner) = owner.clone() {
                    req.extensions_mut().insert(owner);
                }
                let cancel=tokio_util::sync::CancellationToken::new();
                pending.insert(id,cancel.clone());
                let (tx,router)=(tx.clone(),router.clone());
                tasks.spawn(async move {
                    tokio::select!{
                        _=cancel.cancelled()=>(),
                        result=respond(router,req,id,tx)=>result?,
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
