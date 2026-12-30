//! Explicit, local administration session. No routes are installed on either
//! the shared HTTPS service or the outbound worker connection.
use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{convert::Infallible, net::SocketAddrV4, sync::Mutex};
use tokio::time::{Instant, timeout_at};

#[cfg(feature = "gateway")]
mod client;
#[cfg(feature = "gateway")]
pub(super) mod gateway;
#[cfg(feature = "remote-worker")]
mod worker;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    #[cfg(feature = "gateway")]
    Gateway,
    #[cfg(feature = "gateway")]
    Client,
    #[cfg(feature = "remote-worker")]
    Worker,
}

pub(super) fn run(dir: &Path, role: Role) -> Result<()> {
    for (file, kind) in [
        ("gateway.json", "gateway"),
        ("worker.json", "worker"),
        ("browser.json", "client"),
    ] {
        ensure!(
            !dir.join(file).try_exists()? || json!(role) == kind,
            "Use separate state directories for each role"
        );
    }
    let guard = lock(&private_dir(&dir.join("setup"))?)?;
    let link = private_dir(&dir.join("link"))?;
    if !link.join("identity.pem").try_exists()? {
        relay::cli(&link, "relay-identity", &[])?;
    }
    let rt = runtime()?;
    let Some(relayed) = rt.block_on(serve(dir, role))? else {
        return Ok(());
    };
    drop(guard);
    let path = relayed
        .then(|| link.to_str().context("invalid link directory"))
        .transpose()?;
    match role {
        #[cfg(feature = "gateway")]
        Role::Client => rt.block_on(relay::Browser::load(dir)?.serve(dir)),
        #[cfg(feature = "gateway")]
        Role::Gateway => rt.block_on(api::serve(dir.into(), path, true)),
        #[cfg(feature = "remote-worker")]
        Role::Worker => rt.block_on(node::connect(
            dir,
            path.map(|p| relay::Link::load(p, false)).transpose()?,
        )),
    }
}

struct Session<'a> {
    role: Role,
    dir: &'a Path,
    host: String,
    token: String,
    claimed: bool,
    #[cfg(feature = "gateway")]
    oauth: Option<chatgpt::Attempt>,
    start: Option<bool>,
    deadline: Instant,
}

fn secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn serve(dir: &Path, role: Role) -> Result<Option<bool>> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let host = listener.local_addr()?.to_string();
    let token = secret();
    println!(
        "Open once on this computer. Keep the link private. Setup closes in 15 minutes.\nhttp://{host}/#{token}"
    );
    let deadline = Instant::now() + Duration::from_secs(900);
    let state = Mutex::new(Session {
        dir,
        host,
        role,
        token,
        claimed: false,
        #[cfg(feature = "gateway")]
        oauth: None,
        start: None,
        deadline,
    });
    // Serialize mutations. Bound idle connections as well as complete requests.
    while let Ok(accepted) = timeout_at(deadline, listener.accept()).await {
        let (stream, _) = accepted?;
        let external = tokio::sync::Notify::new();
        let connection = http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(16384)
            .serve_connection(
                TokioIo::new(stream),
                service_fn(|req| handle(&state, req, &external)),
            );
        tokio::pin!(connection);
        tokio::select! {
            _ = timeout_at(deadline.min(Instant::now()+Duration::from_secs(4)), &mut connection) => {},
            _ = external.notified() => {
                let _ = timeout_at(deadline.min(Instant::now()+Duration::from_secs(25)),connection).await;
            }
        }
        if let Some(relay) = state.lock().unwrap().start {
            return Ok(Some(relay));
        }
    }
    Ok(None)
}

fn response(status: u16, mime: &str, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder().status(status)
        .header("Content-Type",mime).header("Cache-Control","no-store")
        .header("X-Content-Type-Options","nosniff").header("Referrer-Policy","no-referrer")
        .header("Content-Security-Policy","default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
        .body(Full::new(body.into())).unwrap()
}

async fn handle(
    state: &Mutex<Session<'_>>,
    req: Request<Incoming>,
    _external: &tokio::sync::Notify,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let denied = || response(403, "text/plain", "Setup unavailable");
    let (head, body) = req.into_parts();
    let header = |key: &str| {
        head.headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    let host = header("host");
    if host != state.lock().unwrap().host || head.uri.authority().is_some() {
        return Ok(denied());
    }
    #[cfg(feature = "gateway")]
    if head.method == "GET" && head.uri.path() == "/auth/callback" {
        let Ok(callback) =
            serde_urlencoded::from_str::<chatgpt::Callback>(head.uri.query().unwrap_or(""))
        else {
            return Ok(denied());
        };
        let (dir, attempt) = {
            let mut session = state.lock().unwrap();
            if session.deadline <= Instant::now()
                || !session
                    .oauth
                    .as_ref()
                    .is_some_and(|flow| flow.matches(&callback))
            {
                return Ok(denied());
            }
            (session.dir, session.oauth.take().unwrap())
        };
        _external.notify_one();
        return Ok(if attempt.finish(dir, callback).await.is_ok() {
            response(
                200,
                "text/plain",
                "ChatGPT plan connected. Return to Symbiote setup to select a model.",
            )
        } else {
            response(
                400,
                "text/plain",
                "Could not authorize ChatGPT plan usage. Check eligibility and consent, then try again from Symbiote setup.",
            )
        });
    }
    if head.uri.query().is_some() {
        return Ok(denied());
    }
    let path = head.uri.path();
    if head.method == "GET" {
        return Ok(match path {
            "/" => response(
                200,
                "text/html; charset=utf-8",
                include_str!("setup/index.html"),
            ),
            "/setup.js" => response(
                200,
                "text/javascript; charset=utf-8",
                include_str!("setup/setup.js"),
            ),
            "/setup.css" => response(200, "text/css", include_str!("setup/setup.css")),
            _ => denied(),
        });
    }
    if head.method != "POST"
        || path != "/setup"
        || header("origin") != format!("http://{host}")
        || header("content-type") != "application/json"
    {
        return Ok(denied());
    }
    let Ok(body) = Limited::new(body, 24576).collect().await else {
        return Ok(denied());
    };
    let Ok(input) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
        return Ok(denied());
    };
    let op = input["op"].as_str().unwrap_or("");
    #[cfg(feature = "gateway")]
    if matches!(op, "chatgpt_models" | "chatgpt_logout") {
        let dir = {
            let mut session = state.lock().unwrap();
            if !session.claimed
                || !matches!(session.role, Role::Gateway)
                || session.deadline <= Instant::now()
                || digest(header("x-setup")) != digest(&session.token)
            {
                return Ok(denied());
            }
            session.oauth = None;
            session.dir
        };
        _external.notify_one();
        let result = if op == "chatgpt_models" {
            chatgpt::models(dir).await
        } else {
            chatgpt::logout(dir).await
        };
        return Ok(match result {
            Ok(data) => response(200, "application/json", data.to_string()),
            Err(_) => response(
                400,
                "application/json",
                r#"{"error":"Check your connection, stop the gateway and sign in again if needed."}"#,
            ),
        });
    }
    let mut state = state.lock().unwrap();
    if state.deadline <= Instant::now() || digest(header("x-setup")) != digest(&state.token) {
        return Ok(denied());
    }
    if state.claimed == (op == "claim") {
        return Ok(denied());
    }
    let result = if !state.claimed {
        state.claimed = true;
        state.token = secret();
        Ok(
            json!({"token":state.token,"role":state.role,"dir":state.dir,"platform":std::env::consts::OS}),
        )
    } else {
        state.command(op, &input)
    };
    let (status, value) = match result {
        Ok(value) => (200, value),
        Err(error) => (400, json!({"error":error.to_string()})),
    };
    Ok(response(status, "application/json", value.to_string()))
}

impl Session<'_> {
    fn command(&mut self, op: &str, input: &Value) -> Result<Value> {
        #[cfg(feature = "gateway")]
        if op == "chatgpt_login" && matches!(self.role, Role::Gateway) {
            let (attempt, url) = chatgpt::start(self.dir, &self.host)?;
            self.oauth = Some(attempt);
            return Ok(url);
        }
        let link = self.dir.join("link");
        if op == "directories" {
            #[cfg(feature = "gateway")]
            ensure!(
                !matches!(self.role, Role::Client),
                "Not a folder-sharing machine"
            );
            return directories(self.dir, input);
        }
        if op == "start" {
            let _guard = lock(self.dir)?;
            let file = match self.role {
                #[cfg(feature = "gateway")]
                Role::Gateway => "gateway.json",
                #[cfg(feature = "gateway")]
                Role::Client => "browser.json",
                #[cfg(feature = "remote-worker")]
                Role::Worker => "worker.json",
            };
            let config: Value = serde_json::from_slice(&read(&self.dir.join(file))?)?;
            let relayed = input["relay"] == true;
            ensure!(
                !relayed || config.get("network").is_none_or(|v| v == "tailscale"),
                "This network mode manages its own route"
            );
            if config["network"] == "nexus" {
                relay::Link::managed(self.dir, file == "gateway.json")?;
            }
            if relayed {
                let hosting = match self.role {
                    #[cfg(feature = "gateway")]
                    Role::Gateway => true,
                    #[cfg(feature = "gateway")]
                    Role::Client => bail!("Use the paired client route"),
                    #[cfg(feature = "remote-worker")]
                    Role::Worker => false,
                };
                relay::Link::load(link.to_str().context("invalid link directory")?, hosting)?;
            }
            #[cfg(feature = "gateway")]
            if matches!(self.role, Role::Gateway)
                && let Some(link) = input.get("link")
            {
                gateway::command(self.dir, "access", link)?;
            }
            self.start = Some(relayed);
            return Ok(json!({}));
        }
        if op == "info" {
            let der = cert(&link.join("identity.pem"))?;
            let mut value = match self.role {
                #[cfg(feature = "gateway")]
                Role::Gateway => gateway::info(self.dir)?,
                #[cfg(feature = "gateway")]
                Role::Client => client::info(self.dir)?,
                #[cfg(feature = "remote-worker")]
                Role::Worker => worker::info(self.dir)?,
            };
            value["link"] = json!({"nexus":relay::nexus_origin()?,"pin":digest(&der),"certificate":URL.encode(der),"configured":link.join("link.json").try_exists()?});
            return Ok(value);
        }
        match self.role {
            #[cfg(feature = "gateway")]
            Role::Gateway => gateway::command(self.dir, op, input),
            #[cfg(feature = "gateway")]
            Role::Client => client::command(self.dir, op, input),
            #[cfg(feature = "remote-worker")]
            Role::Worker => worker::command(self.dir, op, input),
        }
    }
}

// Only a local, authenticated setup session can enumerate folders.
// Resolve every request from the operator's configured root, including parent navigation.
fn directories(state: &Path, input: &Value) -> Result<Value> {
    let base = std::env::var_os("SYMBIOTE_PICKER_ROOT")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .context("Enter an absolute folder path")?
        .canonicalize()?;
    let mut current = base.clone();
    if let Some(relative) = input["folder"].as_str() {
        for part in Path::new(relative).components() {
            let std::path::Component::Normal(part) = part else {
                bail!("Invalid directory")
            };
            ensure!(!part.to_string_lossy().starts_with('.'), "Hidden directory");
            current.push(part);
            ensure!(
                fs::symlink_metadata(&current)?.is_dir(),
                "Invalid directory"
            );
        }
    }
    let current = current.canonicalize()?;
    ensure!(
        current.starts_with(&base) && !current.starts_with(state),
        "Private directory"
    );
    let mut children = Vec::new();
    for item in fs::read_dir(&current)?.flatten() {
        if let Ok(name) = item.file_name().into_string()
            && !name.starts_with('.')
            && !name.chars().any(char::is_control)
            && item.file_type().is_ok_and(|t| t.is_dir())
            && !item.path().starts_with(state)
        {
            children.push(name);
        }
    }
    children.sort();
    let relative = current.strip_prefix(&base)?;
    let offset = input["offset"].as_u64().unwrap_or(0) as usize;
    let entries = children
        .iter()
        .skip(offset)
        .take(100)
        .map(|name| json!({"name":name,"folder":relative.join(name)}))
        .collect::<Vec<_>>();
    Ok(
        json!({"path":current,"parent":relative.parent(),"folder":relative,"entries":entries,"more":offset.saturating_add(entries.len())<children.len()}),
    )
}

fn field<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing {key}"))
}

fn pem(encoded: &str) -> Result<String> {
    let der = URL.decode(encoded).context("Invalid certificate")?;
    ensure!(der.len() <= 4096, "Certificate too large");
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(der.clone()))?;
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in STANDARD.encode(der).as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(line)?);
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    Ok(pem)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerRequest {
    add_publisher: bool,
    provider: String,
    worker: String,
    certificate: String,
    link: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    address: SocketAddrV4,
    relay: String,
    agent: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    provider_account: Option<Uuid>,
    #[serde(default)]
    network: Network,
    #[serde(skip_serializing_if = "Option::is_none")]
    nexus_agent: Option<String>,
    request: String,
    gateway: SocketAddrV4,
    certificate: String,
    expires: u64,
    invite: String,
    route: Option<Route>,
}

fn encode(kind: &str, value: &impl Serialize) -> Result<Value> {
    let code = format!("sym1-{kind}-{}", URL.encode(serde_json::to_vec(value)?));
    Ok(json!({"code":code,"check":digest(&code)}))
}

fn decode_code<T: DeserializeOwned>(kind: &str, input: &Value) -> Result<(T, String)> {
    let code = field(input, "code")?.trim();
    let payload = code
        .strip_prefix(&format!("sym1-{kind}-"))
        .context("Check the pairing code type")?;
    let value = URL
        .decode(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .context("Invalid pairing code")?;
    Ok((value, digest(code)))
}

fn save_nexus(dir: &Path, agent: &str, hosting: bool) -> Result<()> {
    let route = json!({"nexus":true,"agent":agent});
    create(
        &dir.join("link/link.json"),
        &serde_json::to_vec_pretty(&route)?,
    )?;
    relay::Link::managed(dir, hosting)?;
    Ok(())
}

fn save_route(dir: &Path, route: &Route, hosting: bool) -> Result<()> {
    relay::private_address(route.address)?;
    let link = dir.join("link");
    let agent = pem(&route.agent)?;
    let relay = pem(&route.relay)?;
    let route = json!({"address":route.address,"agent":digest(URL.decode(&route.agent)?),"relay":digest(URL.decode(&route.relay)?)});
    ensure!(
        route["agent"] != route["relay"],
        "Use separate relay and gateway identities"
    );
    if hosting {
        ensure!(
            route["agent"] == digest(cert(&link.join("identity.pem"))?),
            "Wrong gateway link"
        );
    } else {
        create(&link.join("agent.pem"), agent.as_bytes())?;
    }
    create(&link.join("relay.pem"), relay.as_bytes())?;
    create(&link.join("link.json"), &serde_json::to_vec_pretty(&route)?)?;
    relay::Link::load(link.to_str().context("invalid link directory")?, hosting)?;
    Ok(())
}

pub(super) fn replace(dir: &Path, file: &str, value: &Value) -> Result<()> {
    let path = dir.join(file);
    if path.try_exists()? {
        read(&path)?;
    }
    let temp = dir.join(Uuid::new_v4().to_string());
    create(&temp, &serde_json::to_vec_pretty(value)?)?;
    fs::rename(temp, path)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}
