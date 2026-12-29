//! A hosted browser is a separate, chat-only protocol inside pinned TLS.
//! An untrusted routing assignment never reaches a raw HTTP or worker listener.
use super::*;
use axum::{
    Router,
    body::Body,
    http::{Method, Request},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{hmac, signature};
use rusqlite::{Connection, params};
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
    let cfg: state::Config = serde_json::from_slice(&read(&dir.join("gateway.json"))?)?;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    public: String,
    signature: String,
    code: Option<String>,
}

struct Login {
    cookie: String,
    csrf: String,
    actor: String,
    id: String,
}

fn login(db: &mut Connection, challenge: &[u8], proof: Proof) -> Result<Login> {
    let public = STANDARD.decode(proof.public)?;
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &public)
        .verify(challenge, &STANDARD.decode(proof.signature)?)
        .map_err(|_| anyhow::anyhow!("invalid proof"))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
    Ok(Login {
        id,
        actor,
        cookie: format!("__Host-sym={secret}"),
        csrf: digest(format!("symbiote-csrf:{secret}")),
    })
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
        let post = matches!(path, "organize" | "share" | "command" | "image");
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

pub(super) async fn serve(io: DuplexStream, app: Arc<api::App>, router: Router) -> Result<()> {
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
    let mut db = state::open(&app.dir)?;
    let user = match login(&mut db, &challenge, serde_json::from_str(&proof)?) {
        Ok(user) => user,
        Err(_) => {
            out.write_all(b"{\"denied\":true}\n").await?;
            out.flush().await?;
            // Let the peer consume the refusal before releasing its mux stream.
            let _ = timeout(Duration::from_secs(1), input.next()).await;
            return Ok(());
        }
    };
    let (tx, mut rx) = mpsc::channel::<Value>(8);
    let segments = accounts::segments(&db, &user.actor)?;
    tx.send(json!({"actor":user.actor,"segments":segments}))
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
                // A first worker may finish pairing after the browser. Reopen
                // the session with current permissions when it becomes ready.
                if segments.is_empty() && !accounts::segments(&db,&user.actor)?.is_empty() {
                    return Ok(());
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
                let call:Call=serde_json::from_value(msg)?;
                let id=call.id;
                ensure!(id>last && pending.len()<8,"too many requests");
                last=id;
                let req=call.request(&user,&app.cfg.origin)?;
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
