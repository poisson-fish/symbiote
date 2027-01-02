//! HTTPS commands reuse local frames. SSE reads the durable cursor directly,
//! so a slow client cannot block a turn or create an unbounded event backlog.
use super::{
    accounts::{self, Accounts},
    hub::Hub,
    models::Catalog,
    provider::Problem,
    runs::{self, Live},
    state::{self, Client, Config, Scope, open},
    *,
};
use crate::{protocol::*, store::Store};
use axum::{
    Json,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response, Sse, sse},
    routing::{get, post},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::{
    net::TcpListener,
    sync::Semaphore,
    time::{sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};

pub(super) struct App {
    pub(super) host_pin: String,
    uploads: Arc<Semaphore>,
    pub manager: management::Manager,
    pub fleet: fleet::Fleet,
    pub dir: PathBuf,
    pub cfg: Config,
    pub terminals: super::terminal::Sessions,
    pub phones: super::phones::Phones,
    pub attendance: super::devices::Attendance,
    pub auth: Accounts,
    pub hub: Hub,
    pub live: Mutex<HashMap<String, Arc<Live>>>,
    pub agent_changed: std::sync::Condvar,
    pub parallel_children: Arc<Semaphore>,
}
impl App {
    pub(super) fn client(&self, headers: &HeaderMap) -> Result<(Connection, Client)> {
        let db = open(&self.dir)?;
        if !headers.contains_key(header::AUTHORIZATION) {
            let (id, actor) = accounts::verified(&db, headers)?;
            let segment = headers
                .get("x-symbiote-segment")
                .context("choose a segment")?
                .to_str()?;
            name(segment)?;
            return Ok((
                db,
                Client {
                    id,
                    actor,
                    segment: segment.into(),
                    browser: true,
                },
            ));
        }
        let secret = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .context("authentication required")?;
        let client = Client::from_token(&db, secret)?;
        Ok((db, client))
    }
    fn recover(&self, db: &Connection) -> Result<()> {
        db.execute(
            "INSERT OR IGNORE INTO settings VALUES ('origin',?)",
            [&self.cfg.origin],
        )?;
        db.query_row(
            "SELECT 1 FROM settings WHERE name='origin' AND value=?",
            [&self.cfg.origin],
            |_| Ok(()),
        )
        .context("gateway origin changed")?;
        db.execute("UPDATE operations SET status=CASE status WHEN 'pending' THEN 'expired' ELSE 'unknown' END WHERE status IN ('pending','sent')",[])?;
        let mut q = db.prepare("SELECT session,id FROM runs WHERE finished=0")?;
        let pending = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (session, run) in pending {
            Store::shared(open(&self.dir)?, session.parse()?).append(
                run.parse()?,
                EventKind::Finished {
                    reason: Finish::Interrupted,
                    usage: Usage::default(),
                },
            )?;
        }
        db.execute("UPDATE calls SET status='unknown' WHERE status='sent'", [])?;
        Ok(())
    }
}
async fn protect(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let origin = h.get(header::ORIGIN);
    let cookie_post = h.contains_key(header::COOKIE) && req.method() == axum::http::Method::POST;
    // Cleartext is restricted to the exact localhost authority, including
    // port, even on authenticated client tunnels. Reject DNS rebinding.
    let wrong_host = app
        .cfg
        .origin
        .strip_prefix("http://")
        .is_some_and(|expected| {
            h.get(header::HOST).is_none_or(|v| v != expected) || req.uri().authority().is_some()
        });
    let mut res = if wrong_host
        || origin.is_some_and(|v| v != app.cfg.origin.as_str())
        || (cookie_post && origin.is_none())
        || (h.contains_key(header::COOKIE)
            && h.get("sec-fetch-site")
                .is_some_and(|v| v != "same-origin" && v != "none"))
    {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        concat!(
            "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; style-src 'self'; ",
            "worker-src 'self'; img-src 'self' blob:; font-src 'self'; manifest-src 'self'; ",
            "frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        )
        .parse()
        .unwrap(),
    );
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    res
}
async fn serve_chat<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    accept: Option<TlsAcceptor>,
    router: axum::Router,
) {
    if let Some(accept) = accept {
        if let Ok(Ok(tls)) = timeout(Duration::from_secs(5), accept.accept(stream)).await {
            serve_http(tls, router).await;
        }
    } else {
        serve_http(stream, router).await;
    }
}

pub(super) async fn serve_http<S: AsyncRead + AsyncWrite + Unpin>(stream: S, router: axum::Router) {
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .max_buf_size(MAX_FRAME);
    let conn = builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(router));
    let _ = timeout(Duration::from_secs(90), conn).await;
}

pub(super) fn https(dir: &Path) -> Result<TlsAcceptor> {
    let chain = CertificateDer::pem_slice_iter(&fs::read(dir.join("https.pem"))?)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(&read(&dir.join("https.key"))?)?;
    let tls = ServerConfig::builder_with_provider(crypto())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)?;
    Ok(TlsAcceptor::from(Arc::new(tls)))
}

pub(super) async fn serve(dir: PathBuf, relay_dir: Option<&str>, direct: bool) -> Result<()> {
    serve_inner(dir, relay_dir, direct, None, false).await
}

pub(super) async fn serve_managed(
    dir: PathBuf,
    browse_root: Option<PathBuf>,
    desktop_app: bool,
) -> Result<()> {
    serve_inner(dir, None, false, browse_root, desktop_app).await
}

async fn serve_inner(
    dir: PathBuf,
    relay_dir: Option<&str>,
    direct: bool,
    browse_root: Option<PathBuf>,
    desktop_app: bool,
) -> Result<()> {
    let _lock = lock(&dir)?;
    let mut cfg: Config = state::config(&dir)?;
    let network = cfg.network;
    network.validate(cfg.ip)?;
    ensure!(
        direct || relay_dir.is_some() || matches!(network, Network::Lan | Network::Nexus),
        "headless service requires LAN or Nexus"
    );
    let link = match network {
        Network::Tailscale => relay_dir
            .map(|path| relay::Link::load(path, true))
            .transpose()?,
        _ => {
            ensure!(
                relay_dir.is_none(),
                "this network mode manages its own route"
            );
            if network == Network::Nexus {
                Some(relay::Link::managed(&dir, true)?)
            } else {
                None
            }
        }
    };
    cfg.web.prepare()?;
    let port = network::chat_port(&cfg.origin, network)?;
    let auth = Accounts::new(&cfg.origin)?;
    ensure!(
        port != 0 && cfg.workers_port != 0 && port != cfg.workers_port,
        "invalid ports"
    );
    for id in cfg.profiles.keys() {
        name(id)?;
    }
    let accept = (network == Network::Tailscale)
        .then(|| https(&dir))
        .transpose()?;
    let identity = cert(&dir.join("identity.pem"))?;
    ensure!(
        !super::provider::is_provider_identity(&identity)?,
        "wrong agent identity role"
    );
    super::key(&dir)?;
    let db = state::init(&dir)?;
    state::check_peer_keys(&db, &identity)?;
    let host_pin = digest(identity);
    let link_pin = cert(&dir.join("link/identity.pem"))
        .map(digest)
        .unwrap_or_else(|_| host_pin.clone());
    let app = Arc::new(App {
        manager: management::Manager::new(&db, browse_root, desktop_app)?,
        fleet: fleet::Fleet::new(dir.clone(), link_pin),
        host_pin,
        uploads: Arc::new(Semaphore::new(4)),
        dir,
        cfg,
        auth,
        hub: Hub::default(),
        terminals: Default::default(),
        phones: Default::default(),
        attendance: Default::default(),
        live: Mutex::default(),
        agent_changed: std::sync::Condvar::new(),
        parallel_children: Arc::new(Semaphore::new(runs::MAX_RUNS)),
    });
    app.recover(&db)?;
    let clients = if direct {
        let bind = if accept.is_some() {
            app.cfg.ip
        } else {
            Ipv4Addr::LOCALHOST
        };
        Some(TcpListener::bind((bind, port)).await?)
    } else {
        None
    };
    let workers = if network == Network::Lan || (direct && network != Network::Nexus) {
        Some(TcpListener::bind((app.cfg.ip, app.cfg.workers_port)).await?)
    } else {
        None
    };
    let lan = if network == Network::Lan {
        Some(TcpListener::bind((app.cfg.ip, port)).await?)
    } else {
        None
    };
    let incoming = link
        .map(|route| {
            relay::listen(
                route,
                app.hub.relay_leases.clone(),
                app.manager.claimed.clone(),
            )
        })
        .transpose()?;
    if clients.is_some() {
        println!("Open chat: {}", app.cfg.origin);
    }
    let router = super::web::routes()
        .route("/v1/sessions", get(sessions))
        .route("/v1/providers", post(browser_profiles::change))
        .route("/v1/approval-profile", post(super::approvals::choose))
        .route("/v1/lock-turbo", post(lock_turbo))
        .route("/v1/approval-settings", post(super::approvals::save))
        .route("/v1/organize", post(super::chat::change))
        .route("/v1/pending", get(pending))
        .route("/auth", post(accounts::auth))
        .route("/v1/terminal", post(super::terminal::handle))
        .route("/v1/phone", post(super::phones::handle))
        .route("/v1/sync", get(sync))
        .route("/v1/prompt", post(super::prompts::handle))
        .route("/v1/device", post(super::devices::device))
        .route("/v1/command", post(command))
        .route("/v1/image", post(image))
        .route("/v1/events", get(events))
        .route("/v1/discover", get(discover))
        .route("/v1/share", post(share))
        .route("/v1/artifact", get(artifact))
        .layer(DefaultBodyLimit::max(MAX_FRAME))
        .layer(middleware::from_fn_with_state(app.clone(), protect))
        .with_state(app.clone());
    let slots = Arc::new(Semaphore::new(64));
    #[cfg(feature = "remote-worker")]
    let local = workspaces::supervise(&app);
    #[cfg(not(feature = "remote-worker"))]
    let local = std::future::pending::<Result<()>>();
    let monitor = async {
        loop {
            sleep(Duration::from_millis(100)).await;
            app.phones.sweep(&db);
            app.terminals.sweep(&db);
            let live = app
                .live
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect::<Vec<_>>();
            for run in live {
                if run.check(None).is_err() {
                    run.stop()
                }
            }
        }
    };
    let peers = async {
        match workers {
            Some(listener) => {
                app.hub
                    .clone()
                    .listen(app.dir.clone(), listener, network)
                    .await
            }
            None => std::future::pending().await,
        }
    };
    let lan_chat = async {
        match lan {
            Some(listener) => relay::lan(listener, app.dir.join("link"), router.clone()).await,
            None => std::future::pending().await,
        }
    };
    let private = async {
        let Some(clients) = clients else {
            return std::future::pending().await;
        };
        let source = if accept.is_some() {
            Network::Tailscale
        } else {
            Network::Local
        };
        loop {
            let (tcp, addr) = clients.accept().await?;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let std::net::IpAddr::V4(ip) = addr.ip() else {
                continue;
            };
            if source.validate(ip).is_err() {
                continue;
            }
            let accept = accept.clone();
            let router = router.clone();
            tokio::spawn(async move {
                let _slot = slot;
                serve_chat(tcp, accept, router).await;
            });
        }
    };
    let fleet_task = {
        let app = app.clone();
        async move {
            fleet::supervise(app).await;
            std::future::pending::<Result<()>>().await
        }
    };
    let relayed = async {
        let Some(mut incoming) = incoming else {
            return std::future::pending().await;
        };
        while let Some(socket) = incoming.recv().await {
            match socket {
                relay::Incoming::Browser(io, principal, owner, key)
                    if network == Network::Nexus =>
                {
                    let (app, router) = (app.clone(), router.clone());
                    tokio::spawn(async move {
                        let _ = super::hosted::serve(io, app, router, principal, owner, key).await;
                    });
                }
                relay::Incoming::Browser(..) => (),
                relay::Incoming::Fleet(io, pin, route) if network == Network::Nexus => {
                    let app = app.clone();
                    tokio::spawn(async move {
                        if let Err(err) = fleet::serve(app, io, pin, route).await {
                            eprintln!("Fleet peer request failed: {err}");
                        }
                    });
                }
                relay::Incoming::Fleet(..) => (),
                relay::Incoming::Client(io) => {
                    tokio::spawn(serve_chat(io, accept.clone(), router.clone()));
                }
                relay::Incoming::Peer(io) => {
                    let app = app.clone();
                    tokio::spawn(async move {
                        let _ = app.hub.accept(&app.dir, io, false, true).await;
                    });
                }
            }
        }
        bail!("relay listener stopped")
    };
    tokio::select! {
        result=local=>result.context("Workspace supervisor stopped"),
        r=peers=>r,
        r=lan_chat=>r,
        r=private=>r,
        r=relayed=>r,
        r=fleet_task=>r,
        _=monitor=>bail!("monitor stopped")
    }
}

#[derive(Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct Target {
    workspace_id: Option<String>,
    agent: Option<String>,
    choice: Option<String>,
    worker: Option<String>,
    profile: Option<String>,
}
fn select(
    app: &App,
    db: &Connection,
    c: &Client,
    selection: Selection,
    mut target: Target,
) -> Result<SessionId> {
    let agent = target.agent.take();
    if let Some(id) = &agent {
        ensure!(
            *id == c.agent_id(db, &app.host_pin, &app.cfg.origin)?,
            "agent host or account changed"
        );
    }
    if let Selection::Id(id) = selection {
        ensure!(target == Target::default(), "session target is pinned");
        Scope::load(db, c, id, false)?;
        return Ok(id);
    }
    ensure!(state::hosting(db)?, "Chat hosting paused");
    let worker = target.worker.context("select worker")?;
    let profile = target.profile.context("select profile")?;
    // Acquire the writer before taking our snapshot. A queued conversation
    // can append a notice between model discovery and session creation.
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let rights = c.rights(&tx, &worker)?;
    let model = Catalog::new(app, &tx, c)?.get(&rights, &profile);
    let Some(model) = model else {
        // Never confirm whether a hidden selector exists.
        if profile.contains('/') {
            if rights.contains(&format!("model-{profile}")) {
                bail!(Problem::Unavailable);
            }
            bail!(Problem::Revoked);
        }
        bail!("unavailable");
    };
    if let Some(choice) = target.choice {
        ensure!(
            choice == model.choice(agent.as_deref().context("select agent")?),
            Problem::Revoked
        );
    }
    let root = if worker == state::CHAT_ONLY {
        // The reserved route is authorized by Client::rights, never by a
        // physical peer. A missing folder cannot fall back to this route.
        state::CHAT_ONLY.to_owned()
    } else {
        let peer = app.hub.peer(&worker)?;
        tx.query_row(
            "SELECT 1 FROM available_workspaces WHERE name=? AND binding=? AND enabled",
            params![worker, peer.root],
            |_| Ok(()),
        )?;
        peer.root
    };
    ensure!(
        target
            .workspace_id
            .as_ref()
            .map_or(!c.browser, |id| id == &root),
        "workspace changed"
    );
    if matches!(selection, Selection::Latest) {
        let latest: Option<String> = tx
            .query_row(
                "SELECT session FROM scopes WHERE owner=? AND segment=? AND worker=? AND root=?
             AND profile=? AND provider_binding IS ? AND destination=?
             AND NOT EXISTS(SELECT 1 FROM agent_origins WHERE session=scopes.session)
             AND NOT EXISTS(SELECT 1 FROM agent_turns a WHERE a.child_session=scopes.session)
             AND NOT EXISTS(SELECT 1 FROM chat_views v WHERE v.session=scopes.session AND v.actor=scopes.owner AND v.archived)
             ORDER BY rowid DESC LIMIT 1",
                params![
                    c.actor,
                    c.segment,
                    worker,
                    root,
                    profile,
                    model.binding,
                    model.revision
                ],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = latest {
            let id = id.parse()?;
            Scope::load(&tx, c, id, false)?;
            return Ok(id);
        }
    }
    let id = SessionId::random();
    tx.execute(
        "INSERT INTO sessions VALUES(?,?)",
        params![id.to_string(), worker],
    )?;
    tx.execute(
        "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination,provider_binding)
         VALUES(?,?,?,?,?,?,?,?)",
        params![
            id.to_string(),
            c.actor,
            c.segment,
            worker,
            root,
            profile,
            model.revision,
            model.binding
        ],
    )?;
    Scope::load(&tx, c, id, false)?;
    tx.commit()?;
    Ok(id)
}
fn can_inspect(dir: &Path, c: &Client, query: &WorkerQuery) -> Result<()> {
    let db = open(dir)?;
    let set = c.rights(&db, &query.worker)?;
    let binding: String = db.query_row(
        "SELECT binding FROM available_workspaces WHERE name=? AND enabled",
        [&query.worker],
        |r| r.get(0),
    )?;
    ensure!(
        tool_policy::Policy::load(&db, &binding)?.allows("inspect")
            && !query.sections.is_empty()
            && query
                .sections
                .iter()
                .all(|s| set.contains(&state::inspection_permission(*s))),
        "denied"
    );
    Ok(())
}
fn apply(
    app: &Arc<App>,
    db: Connection,
    c: Client,
    target: Target,
    cmd: Command,
    revision: Option<&str>,
    access: Option<hosted::ReviewAccess>,
) -> Result<Reply> {
    ensure!(
        target == Target::default() || matches!(cmd, Command::Open { .. }),
        "unexpected target"
    );
    match cmd {
        Command::Agents { session } => runs::agents(&db, &c, session),
        Command::Open { session, .. } => Ok(Reply::Opened {
            session: select(app, &db, &c, session, target)?,
        }),
        Command::Submit {
            allow_delegation,
            approval_version,
            approval_timeout_seconds,
            tool_call_limit,
            session,
            request,
            text,
        } => runs::submit(
            app,
            c,
            session,
            request,
            runs::Prompt::New(text),
            None,
            runs::TurnOptions {
                allow_delegation,
                reviews: access.map(|a| a.reviews),
                version: approval_version,
                timeout_seconds: approval_timeout_seconds,
                tool_call_limit,
            },
        ),
        Command::Revise {
            allow_delegation,
            session,
            request,
            revision,
            approval_version,
            approval_timeout_seconds,
            tool_call_limit,
        } => runs::submit(
            app,
            c,
            session,
            request,
            runs::Prompt::Revise(revision),
            None,
            runs::TurnOptions {
                allow_delegation,
                reviews: access.map(|a| a.reviews),
                version: approval_version,
                timeout_seconds: approval_timeout_seconds,
                tool_call_limit,
            },
        ),
        Command::Decide {
            session,
            run,
            call,
            approve,
            handoff,
        } => {
            Scope::load(&db, &c, session, true)?;
            let live = app.live.lock().unwrap();
            let active = live
                .get(&session.to_string())
                .filter(|a| a.run == run)
                .context("stale")?;
            if c.browser || revision.is_some() {
                let Some(Reply::Approval { review, .. }) = active.pending(&db, &c) else {
                    bail!("stale")
                };
                ensure!(revision == Some(review.revision.as_str()), "changed review");
            }
            active.decide(db, &c, call, approve, handoff, access)?;
            Ok(Reply::Ready)
        }
        Command::Cancel { session, run } => {
            let scope = Scope::load(&db, &c, session, true)?;
            let live = app.live.lock().unwrap();
            let active = live
                .get(&session.to_string())
                .filter(|a| a.run == run)
                .context("stale")?;
            ensure!(
                active.client.actor == c.actor || scope.owner == c.actor,
                "denied"
            );
            active.stop();
            Ok(Reply::Ready)
        }
        Command::Inspect { query } => {
            can_inspect(&app.dir, &c, &query)?;
            let peer = app.hub.peer(&query.worker)?;
            let (dir, client, q) = (app.dir.clone(), c.clone(), query.clone());
            let reply = peer.call(
                Job::Inspect {
                    query: query.clone(),
                },
                Instant::now() + Duration::from_secs(6),
                move || can_inspect(&dir, &client, &q).is_ok(),
            )?;
            can_inspect(&app.dir, &c, &query)?;
            let Answer::Report { report } = reply else {
                bail!("unavailable")
            };
            ensure!(report.matches(&query), "wrong report");
            Ok(Reply::Metadata { report })
        }
    }
}
// One ordinary, bounded submit line followed by a binary PNG. Never put an
// image, file path or capability in the command protocol or the event store.
async fn image(State(app): State<Arc<App>>, req: Request) -> Response {
    let reviews = req.extensions().get::<hosted::Reviews>().cloned();
    let headers = req.headers();
    let Ok((_, c)) = app.client(headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/octet-stream")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(choice) = headers
        .get("x-symbiote-destination")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() == 64)
        .map(str::to_owned)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(slot) = app.uploads.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let limit = MAX_FRAME + crate::images::MAX_IMAGE;
    let body = match timeout(
        Duration::from_secs(15),
        axum::body::to_bytes(req.into_body(), limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let _slot = slot;
        let mut bytes = body.as_ref();
        let Some(Command::Submit {
            allow_delegation,
            approval_version,
            approval_timeout_seconds,
            tool_call_limit,
            session,
            request,
            text,
        }) = protocol::receive(&mut bytes)?
        else {
            bail!("expected submit");
        };
        let reply = runs::submit(
            &app,
            c,
            session,
            request,
            runs::Prompt::New(text),
            Some((&choice, bytes)),
            runs::TurnOptions {
                allow_delegation,
                reviews,
                version: approval_version,
                timeout_seconds: approval_timeout_seconds,
                tool_call_limit,
            },
        )?;
        let mut data = Vec::new();
        protocol::send(&mut data, &reply)?;
        Ok(data)
    })
    .await;
    match result {
        Ok(Ok(data)) => ([(header::CONTENT_TYPE, "application/json")], data).into_response(),
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

async fn command(
    State(app): State<Arc<App>>,
    reviews: Option<axum::Extension<hosted::Reviews>>,
    confirmed: Option<axum::Extension<hosted::Confirmed>>,
    headers: HeaderMap,
    Query(target): Query<Target>,
    body: Bytes,
) -> Response {
    let Ok((db, c)) = app.client(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(cmd) = decode(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let revision = headers
            .get("x-symbiote-revision")
            .and_then(|v| v.to_str().ok());
        let access = reviews.map(|axum::Extension(reviews)| hosted::ReviewAccess {
            reviews,
            confirmed: confirmed.map(|v| v.0),
        });
        let reply = apply(&app, db, c, target, cmd, revision, access)?;
        let mut data = vec![];
        protocol::send(&mut data, &reply)?;
        Ok::<_, anyhow::Error>(data)
    })
    .await;
    match result {
        Ok(Ok(data)) => ([(header::CONTENT_TYPE, "application/json")], data).into_response(),
        Ok(Err(e)) if e.is::<Problem>() => {
            let problem = e.downcast_ref::<Problem>().unwrap();
            (
                StatusCode::FORBIDDEN,
                [("x-symbiote-provider-status", problem.code())],
            )
                .into_response()
        }
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

#[derive(Deserialize)]
struct CatalogQuery {
    after: Option<String>,
}

async fn discover(
    State(app): State<Arc<App>>,
    Query(query): Query<CatalogQuery>,
    access: Option<axum::Extension<management::Owner>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    // Read provider and worker grants from the same authorization snapshot.
    let db = db
        .unchecked_transaction()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut result = discovery_page(&app, &db, &c, query.after.as_deref())?;
    if app.manager.managed
        && !access.is_some_and(|axum::Extension(owner)| owner.client == c.id && owner.allowed(&db))
    {
        result
            .0
            .as_object_mut()
            .unwrap()
            .remove("provider_settings");
    }
    Ok(result)
}

pub(super) fn check_discovery(app: &App, db: &Connection, c: &Client) -> Result<(), StatusCode> {
    let mut cursor = None;
    loop {
        let page = discovery_page(app, db, c, cursor.as_deref())?;
        let Some(next) = page["next"].as_str() else {
            return Ok(());
        };
        cursor = Some(next.to_owned());
    }
}

fn discovery_page(
    app: &App,
    db: &Connection,
    c: &Client,
    after: Option<&str>,
) -> Result<Json<Value>, StatusCode> {
    let mut catalog = Catalog::new(app, db, c).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let web = app
        .cfg
        .web
        .configured(&app.dir, db, app.manager.managed)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let agent = c
        .agent_id(db, &app.host_pin, &app.cfg.origin)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    // Index only the union of the caller's visible worker/model pairs.
    // Same-named workers, remote providers and direct models are independent.
    let mut providers = BTreeMap::<(String, bool), BTreeMap<String, String>>::new();
    let mut q = db
        .prepare("SELECT name,binding,label,enabled,CASE WHEN directory IS NULL THEN machine END FROM available_workspaces WHERE name>? ORDER BY name")
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut body = json!({"hosting":state::hosting(db).map_err(|_|StatusCode::SERVICE_UNAVAILABLE)?,"actor":c.actor,"segment":c.segment,"workers":[],
        "agent_host":{"origin":app.cfg.origin,"id":agent}, "providers":[]});
    if after.is_none()
        && c.browser
        && app.cfg.browser_providers
        && let Ok(mut settings) = browser_profiles::settings(&app.dir, db, c)
    {
        if !app.manager.managed {
            settings["publications"] = json!(
                browser_profiles::publications(app, db, c)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            );
        }
        settings["web_tools"] = json!(
            tool_policy::WEB
                .into_iter()
                .filter(|name| web.enabled(name))
                .collect::<Vec<_>>()
        );
        body["provider_settings"] = settings;
    }
    let automatic = catalog.owner_selectors().clone();
    if after.is_none() && c.chat_only(db) {
        let rights = c
            .rights(db, state::CHAT_ONLY)
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        let models = automatic
            .iter()
            .filter_map(|id| catalog.get(&rights, id))
            .collect::<Vec<_>>();
        for model in &models {
            providers
                .entry((model.provider.clone(), model.binding.is_none()))
                .or_default()
                .insert(model.selector.clone(), model.choice(&agent));
        }
        // Separate from workers so clients never offer permissions, tools,
        // folder management or collections for this destination.
        body["chat_only"] = json!({"worker":state::CHAT_ONLY,"workspace_id":state::CHAT_ONLY,
            "online":true, "label":"No workspace","tools":[],"sections":[],"models":models});
    }
    let mut workers = vec![];
    if after.is_none() {
        app.phones.discover(db, c, &mut workers);
    }
    let mut remaining = MAX_FRAME.saturating_sub(
        body.to_string().len()
            + json!(workers).to_string().len()
            + providers
                .iter()
                .map(|((name, _), choices)| {
                    json!(name).to_string().len() + json!(choices).to_string().len() + 64
                })
                .sum::<usize>()
            + 96,
    );
    let mut last = String::new();
    let mut next = None;
    for (name, binding, label, enabled, machine) in q
        .query_map([after.unwrap_or("")], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .flatten()
    {
        if let Ok(rights) = c.rights(db, &name) {
            let peer = app
                .hub
                .peer(&name)
                .ok()
                .filter(|p| enabled && p.root == binding);
            let mut selectors: std::collections::BTreeSet<String> = rights
                .iter()
                .filter_map(|p| p.strip_prefix("model-").map(str::to_owned))
                .collect();
            selectors.extend(automatic.iter().cloned());
            let models = selectors
                .iter()
                .filter_map(|id| catalog.get(&rights, id))
                .collect::<Vec<_>>();
            let profiles = models.iter().map(|m| &m.selector).collect::<Vec<_>>();
            let policy = tool_policy::Policy::load(db, &binding)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let mut tools = peer
                .iter()
                .flat_map(|p| p.tools.iter())
                .filter(|t| {
                    policy.allows(t)
                        && rights.contains("read")
                        && match t.as_str() {
                            "terminal" => rights.contains("terminal"),
                            "desktop" => rights.contains("desktop"),
                            "transfer" => rights.contains("transfer") && rights.contains("approve"),
                            "powershell" | "shell" | "sandbox" => {
                                rights
                                    .iter()
                                    .filter_map(|p| p.strip_prefix("model-"))
                                    .any(|model| state::command_access(&rights, t, model).is_some())
                                    || (rights.contains("approve")
                                        && rights.contains("output")
                                        && models.iter().any(|m| {
                                            (m.is_fleet() || m.binding.is_none())
                                                && automatic.contains(&m.selector)
                                                && m.allows_command(t)
                                        }))
                            }
                            "create" | "edit_lines" => {
                                rights.contains("patch")
                                    && rights.contains("output")
                                    && rights.contains("approve")
                            }
                            "test" | "patch" => {
                                rights.contains(*t)
                                    && rights.contains("output")
                                    && rights.contains("approve")
                            }
                            id if id.starts_with("runner:") => {
                                rights.contains("test")
                                    && rights.contains("approve")
                                    && rights.contains("output")
                            }
                            "range" => rights.contains("output"),
                            _ => true,
                        }
                })
                .map(String::as_str)
                .collect::<Vec<_>>();
            if peer.is_some() && rights.contains("read") && rights.contains("output") {
                tools.extend(tool_policy::WEB.into_iter().filter(|name| {
                    policy.allows(name)
                        && web.enabled(name)
                        && rights.contains(*name)
                        && tool_policy::can_approve(&rights, name)
                        && models.iter().any(|m| m.offers_tool(name))
                }));
            }
            let sections = rights
                .iter()
                .filter(|_| policy.allows("inspect"))
                .filter_map(|v| v.strip_prefix("inspect-"))
                .collect::<Vec<_>>();
            let mut item = json!({"worker":name,"workspace_id":binding,"label":label,"machine":machine,"enabled":enabled,"online":peer.is_some(),"profiles":profiles,
                "models":models,"tools":tools,"sections":sections});
            if c.browser {
                item["image"] = json!(rights.contains("image"));
            }
            // Bound the projected provider index as well as the workspace rows.
            // Only expose a cursor for a workspace already visible to this client.
            let size = item.to_string().len()
                + 1
                + models
                    .iter()
                    .map(|m| m.provider.len() + m.selector.len() + m.choice(&agent).len() + 96)
                    .sum::<usize>();
            if size > remaining {
                if after.is_some() && last.is_empty() {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                next = Some(last);
                break;
            }
            remaining -= size;
            for model in &models {
                providers
                    .entry((model.provider.clone(), model.binding.is_none()))
                    .or_default()
                    .insert(model.selector.clone(), model.choice(&agent));
            }
            last = name;
            workers.push(item);
        }
    }
    let providers = providers.into_iter().map(|((name, direct), choices)| {
        json!({"provider": name, "direct": direct, "online": true, "choices": choices})
    }).collect::<Vec<_>>();
    body["workers"] = Value::Array(workers);
    body["providers"] = Value::Array(providers);
    if let Some(cursor) = next {
        body["next"] = json!(cursor);
    }
    if body.to_string().len() > MAX_FRAME {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(Json(body))
}
async fn sessions(
    State(app): State<Arc<App>>,
    reviews: Option<axum::Extension<hosted::Reviews>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    session_list(&app, &db, &c, reviews.as_deref())
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

fn session_list(
    app: &App,
    db: &Connection,
    c: &Client,
    reviews: Option<&hosted::Reviews>,
) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let mut catalog = Catalog::new(app, &tx, c)?;
    let mut q = tx.prepare(
        "SELECT s.session, EXISTS(SELECT 1 FROM runs r WHERE r.session=s.session AND r.finished=0) AS active,
                (SELECT id FROM runs r WHERE r.session=s.session ORDER BY rowid DESC LIMIT 1),
                d.machine
         FROM scopes s LEFT JOIN shares x ON x.session=s.session AND x.actor=?1
         LEFT JOIN agent_destinations d ON d.session=s.session
         WHERE s.segment=?2 AND (s.owner=?1 OR x.actor IS NOT NULL)
         AND NOT EXISTS(SELECT 1 FROM agent_origins WHERE session=s.session)
         AND (?3 OR NOT EXISTS(SELECT 1 FROM chat_views v WHERE v.session=s.session AND v.actor=?1 AND v.archived))
         ORDER BY active DESC, coalesce((SELECT max(rowid) FROM runs r WHERE r.session=s.session),0) DESC,s.rowid DESC LIMIT 256")?;
    let rows = q.query_map(params![c.actor, c.segment, c.browser], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, bool>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut items = Vec::new();
    for row in rows {
        let (id, active, latest, machine) = row?;
        let Ok(scope) = Scope::load(&tx, c, id.parse()?, false) else {
            continue;
        };
        let profile = catalog
            .pinned(&tx, &scope)
            .map_or_else(|| "history only".into(), |m| m.selector);
        let mut item =
            json!({"session":id,"worker":scope.worker,"active":active,"profile":profile});
        let parent = runs::parent(&tx, scope.id)?;
        if let Some(parent) = parent {
            item["parent_session"] = json!(parent);
            if let Some(machine) = machine {
                item["agent_machine"] = json!(machine);
            }
        }
        if c.browser {
            item["owned"] = json!(scope.owner == c.actor);
            item["latest"] = json!(latest);
            item["generation"] = json!(scope.generation);
            // Child submits pin the parent's profile version. Live verification
            // still belongs to the particular session on this connection.
            item["approval"] = super::approvals::current(&tx, c, parent.unwrap_or(scope.id))?
                .map(|s| s.status(scope.id, reviews))
                .unwrap_or(Value::Null);
            // Only derive a preview after all the replay checks above.
            let first = next_event(&tx, scope.id, 0)?.and_then(|e| match e.kind {
                EventKind::User { text, .. } => Some(
                    text.lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .take(70)
                        .collect::<String>(),
                ),
                _ => None,
            });
            item["preview"] = json!(first);
            item["writable"] = json!(Scope::load(&tx, c, scope.id, true).is_ok());
            item["manage"] =
                json!(scope.owner == c.actor && c.rights(&tx, &scope.worker)?.contains("manage"));
            let view = tx.query_row("SELECT title,pinned,archived,collection FROM chat_views WHERE session=? AND actor=?",
                params![id,c.actor], |r| Ok(json!({"title":r.get::<_,Option<String>>(0)?, "pinned":r.get::<_,bool>(1)?,
                    "archived":r.get::<_,bool>(2)?, "collection":r.get::<_,Option<String>>(3)?}))).optional()?;
            if let Some(Value::Object(fields)) = view {
                item.as_object_mut().unwrap().extend(fields);
            }
        }
        items.push(item);
    }
    let mut response = json!({"actor":c.actor,"segment":c.segment,"sessions":items});
    if c.browser {
        super::approvals::add_settings(&tx, c, &mut response)?;
        response["collections"] = json!(super::chat::list(&tx, c)?);
    }
    Ok(response)
}

#[derive(Deserialize)]
struct SessionQuery {
    session: SessionId,
}

async fn lock_turbo(
    reviews: Option<axum::Extension<hosted::Reviews>>,
    Json(q): Json<SessionQuery>,
) -> StatusCode {
    let Some(axum::Extension(reviews)) = reviews else {
        return StatusCode::FORBIDDEN;
    };
    reviews.lock(q.session);
    StatusCode::NO_CONTENT
}

async fn pending(
    State(app): State<Arc<App>>,
    reviews: Option<axum::Extension<hosted::Reviews>>,
    headers: HeaderMap,
    Query(q): Query<SessionQuery>,
) -> Response {
    let Ok((db, c)) = app.client(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        Scope::load(&db, &c, q.session, true)?;
        let active = app
            .live
            .lock()
            .unwrap()
            .get(&q.session.to_string())
            .cloned()
            .context("inactive")?;
        let reply = active.refresh(&db, &c)?;
        Scope::load(&db, &c, q.session, true)?;
        let mut data = Vec::new();
        protocol::send(&mut data, &reply)?;
        Ok(data)
    })
    .await;
    match result {
        Ok(Ok(data)) => {
            let mut response = ([(header::CONTENT_TYPE, "application/json")], data).into_response();
            if let Some(axum::Extension(reviews)) = reviews {
                response.headers_mut().insert(
                    "x-symbiote-review-seconds",
                    reviews.remaining(q.session).as_secs().into(),
                );
            }
            response
        }
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Share {
    session: SessionId,
    actor: String,
    role: String,
}
async fn share(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(req): Json<Share>,
) -> StatusCode {
    let result = (|| -> Result<()> {
        let (db, c) = app.client(&headers)?;
        let scope = Scope::load(&db, &c, req.session, true)?;
        ensure!(
            scope.owner == c.actor
                && c.rights(&db, &scope.worker)?.contains("manage")
                && req.actor != c.actor,
            "denied"
        );
        if req.role == "remove" {
            db.execute(
                "DELETE FROM shares WHERE session=? AND actor=?",
                params![req.session.to_string(), req.actor],
            )?;
        } else {
            scope.sources(&db, &req.actor, &c.segment)?;
            db.execute(
                "INSERT OR REPLACE INTO shares VALUES(?,?,?)",
                params![req.session.to_string(), req.actor, req.role],
            )?;
        }
        Ok(())
    })();
    if result.is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::FORBIDDEN
    }
}

fn next_event(db: &Connection, id: SessionId, after: u64) -> Result<Option<Event>> {
    let data: Option<Vec<u8>> = db
        .query_row(
            "SELECT payload FROM events WHERE session=? AND seq>? ORDER BY seq LIMIT 1",
            params![id.to_string(), i64::try_from(after)?],
            |r| r.get(0),
        )
        .optional()?;
    data.map(|d| decode(&d)).transpose()
}

// The right to read conversation history does not convey the right to
// inspect another actor's file review. Apply the same rule on every feed.
fn visible_event(
    db: &Connection,
    client: &Client,
    scope: &Scope,
    after: u64,
    export: bool,
) -> Result<Option<Event>> {
    let mut event = next_event(db, scope.id, after)?;
    if let Some(Event {
        kind: EventKind::ToolFinished { call, file, .. },
        run,
        ..
    }) = &mut event
        && file.as_ref().is_some_and(|f| f.diff.is_some())
    {
        let rights = client.rights(db, &scope.worker)?;
        let remote_owner = client.nexus_account(db)?
            && client.actor == scope.owner
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_destinations WHERE session=?
                                   AND json_extract(target,'$.client')=?)",
                params![scope.id.to_string(), client.id],
                |r| r.get::<_, bool>(0),
            )?;
        if export
            || (!remote_owner
                && !["output", "approve", "patch"]
                    .iter()
                    .all(|key| rights.contains(*key)))
            || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM approvals WHERE call=? AND run=? AND actor=?)",
                params![call.to_string(), run.to_string(), client.actor],
                |r| r.get::<_, bool>(0),
            )?
        {
            *file = None;
        }
    }
    Ok(event)
}
#[derive(Deserialize)]
struct Artifact {
    session: SessionId,
    sequence: u64,
}
async fn artifact(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(q): Query<Artifact>,
) -> Result<Json<Value>, StatusCode> {
    (|| -> Result<_> {
        let (db, c) = app.client(&headers)?;
        let scope = Scope::load(&db, &c, q.session, false)?;
        ensure!(c.rights(&db, &scope.worker)?.contains("output"), "denied");
        let e = visible_event(
            &db,
            &c,
            &scope,
            q.sequence.checked_sub(1).context("invalid sequence")?,
            false,
        )?
        .context("missing")?;
        ensure!(
            e.sequence == q.sequence && matches!(e.kind, EventKind::ToolFinished { .. }),
            "missing"
        );
        Ok(Json(json!(e)))
    })()
    .map_err(|_| StatusCode::FORBIDDEN)
}
#[derive(Deserialize)]
struct Cursor {
    // Opt-in metadata has a separate cursor. Legacy v1 clients see the
    // original contiguous sequence, including on reconnect and export.
    audit: Option<i64>,
    generation: Option<i64>,
    session: SessionId,
    #[serde(default)]
    after: u64,
    #[serde(default)]
    export: bool,
}
impl Cursor {
    fn matches(&self, scope: &Scope) -> bool {
        self.generation
            .map_or(self.after == 0 || scope.generation == 0, |g| {
                g == scope.generation
            })
    }
}
struct Feed {
    app: Arc<App>,
    client: Client,
    db: Connection,
    cursor: Cursor,
    approval: Option<CallId>,
    ready: bool,
    inspection: state::Rights,
    started: Instant,
}
impl Feed {
    fn audit(&mut self) -> Result<Option<sse::Event>> {
        let Some(after) = self.cursor.audit else {
            return Ok(None);
        };
        if self.cursor.export || !self.client.browser {
            return Ok(None);
        }
        let tx = self.db.unchecked_transaction()?;
        let Some((cursor, record)) =
            super::approvals::next(&tx, &self.client, self.cursor.session, after)?
        else {
            return Ok(None);
        };
        let scope = Scope::load(&tx, &self.client, self.cursor.session, false)?;
        ensure!(self.cursor.matches(&scope), "transcript changed");
        tx.commit()?;
        self.cursor.audit = Some(cursor);
        Ok(Some(
            sse::Event::default().event("audit").json_data(record)?,
        ))
    }
    fn poll(&mut self) -> Result<Option<Reply>> {
        let id = self.cursor.session;
        let tx = self.db.unchecked_transaction()?;
        let scope = Scope::load(&tx, &self.client, id, false)?;
        ensure!(self.cursor.matches(&scope), "transcript changed");
        let event = visible_event(
            &tx,
            &self.client,
            &scope,
            self.cursor.after,
            self.cursor.export,
        )?;
        tx.commit()?;
        if let Some(event) = event {
            self.cursor.after = event.sequence;
            return Ok(Some(Reply::Event(event)));
        }
        if self.cursor.export {
            bail!("end of export")
        }
        if !self.ready {
            self.ready = true;
            return Ok(Some(Reply::Ready));
        }
        let inspection = if self.app.hub.peer(&scope.worker).is_ok() {
            self.client
                .rights(&self.db, &scope.worker)?
                .into_iter()
                .filter(|p| p.starts_with("inspect-"))
                .collect()
        } else {
            state::Rights::new()
        };
        let lost = !self.inspection.is_subset(&inspection);
        self.inspection = inspection;
        if lost {
            return Ok(Some(Reply::MetadataUnavailable));
        }
        let live = self.app.live.lock().unwrap();
        let approval = live
            .get(&id.to_string())
            .and_then(|r| r.pending(&self.db, &self.client));
        if let Some(Reply::Approval { call, .. }) = &approval
            && self.approval != Some(*call)
        {
            self.approval = Some(*call);
            return Ok(approval);
        }
        Ok(None)
    }
}
async fn events(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(mut cursor): Query<Cursor>,
) -> Response {
    let Ok((db, c)) = app.client(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Some(value) = headers.get("last-event-id") {
        let Some(after) = value.to_str().ok().and_then(|s| s.parse().ok()) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        cursor.after = after;
    }
    let Ok(scope) = Scope::load(&db, &c, cursor.session, false) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !cursor.matches(&scope) {
        return StatusCode::CONFLICT.into_response();
    }
    cursor.generation = Some(scope.generation);
    let (target, history_only, problem) = target_label(&app, &db, &c, &scope);
    let feed = Feed {
        app,
        client: c,
        db,
        cursor,
        approval: None,
        ready: false,
        inspection: state::Rights::default(),
        started: Instant::now(),
    };
    let stream = futures_util::stream::unfold(feed, |mut f| async move {
        loop {
            if f.started.elapsed() > Duration::from_secs(60) {
                return None;
            }
            if let Some(record) = f.audit().ok()? {
                return Some((Ok::<_, Infallible>(record), f));
            }
            match f.poll() {
                Err(_) => return None,
                Ok(None) => sleep(Duration::from_millis(100)).await,
                Ok(Some(reply)) => {
                    let mut data = vec![];
                    protocol::send(&mut data, &reply).ok()?;
                    let mut ev =
                        sse::Event::default().data(String::from_utf8(data).ok()?.trim_end());
                    if let Reply::Event(e) = reply {
                        ev = ev.id(e.sequence.to_string())
                    }
                    return Some((Ok::<_, Infallible>(ev), f));
                }
            }
        }
    });
    let mut response = Sse::new(stream)
        .keep_alive(sse::KeepAlive::default().interval(Duration::from_secs(1)))
        .into_response();
    let Ok(target) = target.parse() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    response.headers_mut().insert("x-symbiote-target", target);
    response
        .headers_mut()
        .insert("x-symbiote-generation", scope.generation.into());
    if history_only {
        response.headers_mut().insert(
            "x-symbiote-history-only",
            header::HeaderValue::from_static("1"),
        );
    }
    if let Some(problem) = problem {
        response.headers_mut().insert(
            "x-symbiote-provider-status",
            header::HeaderValue::from_static(problem.code()),
        );
    }
    response
}

fn target_label(
    app: &App,
    db: &Connection,
    c: &Client,
    scope: &Scope,
) -> (String, bool, Option<Problem>) {
    let model = Catalog::new(app, db, c)
        .ok()
        .and_then(|mut catalog| catalog.pinned(db, scope));
    let history_only = model.is_none();
    // Only the owner gets a diagnosis when the target is hidden.
    let problem = if history_only && c.actor == scope.owner && scope.provider_binding.is_some() {
        if c.rights(db, &scope.worker)
            .is_ok_and(|r| scope.permits_model(db, c, &r))
        {
            app.hub
                .providers
                .resolve(db, c, scope)
                .err()
                .and_then(|e| e.downcast::<Problem>().ok())
        } else {
            Some(Problem::Revoked)
        }
    } else {
        None
    };
    let label = model.map_or_else(|| "history only".into(), |m| m.label());
    (
        format!("{} / {} / {} / {}", c.actor, c.segment, scope.worker, label),
        history_only,
        problem,
    )
}

// A mobile poll reads a bounded page from the same cursor as SSE. Actions
// remain hints until the app requests a fresh review from /v1/pending.
async fn sync(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(cursor): Query<Cursor>,
) -> Result<Json<Value>, StatusCode> {
    let (db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    sync_page(&app, &db, &c, cursor)
        .map(Json)
        .map_err(|_| StatusCode::FORBIDDEN)
}

fn sync_page(app: &App, db: &Connection, c: &Client, mut cursor: Cursor) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let scope = Scope::load(&tx, c, cursor.session, false)?;
    if cursor.after > 0 && !cursor.matches(&scope) {
        ensure!(cursor.generation.is_some(), "transcript changed");
        return Ok(json!({"reset":true}));
    }
    let first = cursor.after == 0;
    let mut frames = vec![];
    let mut size = 0;
    let mut more = true;
    for _ in 0..64 {
        let Some(ev) = visible_event(&tx, c, &scope, cursor.after, cursor.export)? else {
            more = false;
            break;
        };
        cursor.after = ev.sequence;
        let mut bytes = vec![];
        protocol::send(&mut bytes, &Reply::Event(ev))?;
        if size > 0 && size + bytes.len() > MAX_FRAME {
            break;
        }
        size += bytes.len();
        frames.push(String::from_utf8(bytes)?);
    }
    tx.commit()?;
    let mut pending = None;
    if !more {
        let mut bytes = vec![];
        protocol::send(&mut bytes, &Reply::Ready)?;
        frames.push(String::from_utf8(bytes)?);
        if let Some(Reply::Approval { call, .. }) = app
            .live
            .lock()
            .unwrap()
            .get(&scope.id.to_string())
            .and_then(|run| run.pending(db, c))
        {
            pending = Some(call);
        }
    }
    let target = first.then(|| target_label(app, db, c, &scope));
    let status = target.as_ref().and_then(|(_, _, p)| p.map(Problem::code));
    let mut page = json!({"target":target.map(|t|t.0),"frames":frames,"more":more,"pending":pending,"generation":scope.generation});
    if let Some(status) = status {
        page["provider_status"] = json!(status);
    }
    Ok(page)
}
