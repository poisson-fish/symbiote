//! A paired terminal translates HTTPS commands and an authenticated SSE
//! cursor into bounded protocol frames over private, anonymous pipes.
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use reqwest::{
    Url,
    blocking::{Client, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, PipeWriter, Read, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use symbioted::protocol::{self, Command, MAX_FRAME, Reply, Selection, SessionId, device::*};

pub mod hosts;

fn private_output(path: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    return Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?);
    #[cfg(windows)]
    return symbiote_windows::write_private(path, true);
}

#[derive(Args)]
pub struct Pair {
    #[arg(long)]
    origin: String,
    /// Defaults to loopback for the local chat address.
    #[arg(long, default_value = "127.0.0.1")]
    ip: Ipv4Addr,
    #[arg(long)]
    segment: String,
    #[arg(long)]
    label: String,
    #[arg(long)]
    client: PathBuf,
    /// Force HTTPS through a private relay-client socket on Unix.
    #[arg(long)]
    relay_socket: Option<PathBuf>,
    /// An optional PEM trust anchor for a private HTTPS issuer.
    #[arg(long)]
    ca: Option<PathBuf>,
}
#[derive(Args)]
pub struct Options {
    /// Use one paired terminal credential directly.
    #[arg(long, required_unless_present = "store", conflicts_with = "store")]
    client: Option<PathBuf>,
    /// Use the private directory managed by 'symbiote hosts'.
    #[arg(long)]
    store: Option<PathBuf>,
    /// Override the preferred agent, or locate a session first opened elsewhere.
    #[arg(long, requires = "store")]
    host: Option<String>,
    /// List authorized devices, profile selectors and public destinations.
    #[arg(long,conflicts_with_all=["session","new","worker","provider"])]
    list: bool,
    /// Select a worker on the chosen host for a new or latest chat.
    #[arg(long)]
    worker: Option<String>,
    /// A direct profile NAME or an enrolled provider's DEVICE/NAME.
    #[arg(long, conflicts_with = "session")]
    provider: Option<String>,
    /// Reopen an existing chat on its original agent and model.
    #[arg(long,conflicts_with_all=["new","worker"])]
    session: Option<SessionId>,
    /// Start fresh instead of opening the latest matching chat.
    #[arg(long)]
    new: bool,
}
#[derive(Args)]
pub struct Image {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    session: SessionId,
    /// Confirm the exact provider choice from shared --list.
    #[arg(long)]
    choice: String,
    /// Static RGB or RGBA PNG. Read the accompanying prompt from stdin.
    #[arg(long)]
    png: PathBuf,
}

pub fn image(opts: Image) -> Result<()> {
    use symbioted::images::{MAX_IMAGE, compress};
    ensure!(
        opts.choice.len() == 64 && opts.choice.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid choice"
    );
    let conn = Connection::load(&opts.client)?;
    ensure!(
        opts.png.symlink_metadata()?.is_file(),
        "expected a regular PNG file"
    );
    let mut original = vec![];
    fs::File::open(opts.png)?
        .take(MAX_IMAGE as u64 + 1)
        .read_to_end(&mut original)?;
    let png = compress(original)?;
    let mut text = String::new();
    std::io::stdin()
        .take(protocol::MAX_PROMPT as u64 + 1)
        .read_to_string(&mut text)?;
    ensure!(
        !text.trim().is_empty() && text.len() <= protocol::MAX_PROMPT,
        "invalid prompt"
    );
    let mut body = Vec::new();
    protocol::send(
        &mut body,
        &Command::Submit {
            allow_delegation: false,
            approval_version: None,
            tool_call_limit: None,
            approval_timeout_seconds: None,
            session: opts.session,
            request: uuid::Uuid::new_v4().into(),
            text,
        },
    )?;
    body.extend_from_slice(&png);
    let result = conn
        .http
        .post(format!("{}/v1/image", conn.origin))
        .bearer_auth(&conn.token)
        .header("content-type", "application/octet-stream")
        .header("x-symbiote-destination", opts.choice)
        .timeout(Duration::from_secs(20))
        .body(body)
        .send()
        .context("Submission uncertain. Check the session before trying again.")?;
    let reply = limited(result)?;
    ensure!(
        matches!(
            protocol::receive(&mut reply.as_slice())?,
            Some(Reply::Ready)
        ),
        "check the session before continuing"
    );
    println!("Image submitted. Follow the run in the shared session.");
    Ok(())
}

#[derive(Args)]
pub struct Share {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    session: SessionId,
    #[arg(long)]
    actor: String,
    #[arg(long, value_parser=["view","contribute","remove"])]
    role: String,
}

pub fn share(opts: Share) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    let response = conn
        .http
        .post(format!("{}/v1/share", conn.origin))
        .bearer_auth(&conn.token)
        .json(&json!({"actor":opts.actor,"role":opts.role,"session":opts.session}))
        .timeout(Duration::from_secs(10))
        .send()?;
    ensure!(
        response.status() == reqwest::StatusCode::NO_CONTENT,
        "session or grant unavailable"
    );
    println!("Session access updated.");
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    origin: String,
    ip: Ipv4Addr,
    ca: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_socket: Option<PathBuf>,
    token: String,
}
#[derive(Clone)]
struct Connection {
    http: Client,
    origin: String,
    token: String,
    route: String,
}

fn http(
    origin: &str,
    ip: Ipv4Addr,
    ca: Option<&str>,
    relay_socket: Option<&Path>,
) -> Result<Client> {
    let url = Url::parse(origin)?;
    ensure!(
        symbioted::shared::private_ip(ip)
            && url.port() != Some(0)
            && url.origin().ascii_serialization() == origin
            && (url.scheme() == "https"
                || (symbioted::shared::local_origin(&url) && ip.is_loopback() && ca.is_none())),
        "expected HTTPS on a private network or HTTP on localhost"
    );
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .resolve(
            url.domain().context("DNS origin required")?,
            (ip, url.port_or_known_default().context("port")?).into(),
        );
    if let Some(socket) = relay_socket {
        ensure!(socket.is_absolute(), "expected absolute relay socket path");
        #[cfg(unix)]
        {
            builder = builder.unix_socket(socket.to_owned());
        }
        #[cfg(not(unix))]
        bail!("relay terminal requires Unix");
    }
    if let Some(pem) = ca {
        builder = builder
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes())?);
    }
    Ok(builder.build()?)
}
fn limited(mut res: Response) -> Result<Vec<u8>> {
    ensure!(res.status().is_success(), "gateway refused request");
    let mut bytes = vec![];
    Read::by_ref(&mut res)
        .take(MAX_FRAME as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_FRAME, "oversize reply");
    Ok(bytes)
}
pub fn pair(p: Pair) -> Result<()> {
    let ca = p.ca.map(fs::read_to_string).transpose()?;
    let http = http(&p.origin, p.ip, ca.as_deref(), p.relay_socket.as_deref())?;
    let auth = |body: Value| -> Result<Value> {
        Ok(serde_json::from_slice(&limited(
            http.post(format!("{}/auth", p.origin))
                .json(&body)
                .timeout(Duration::from_secs(6))
                .send()?,
        )?)?)
    };
    ensure!(!p.client.try_exists()?, "client file already exists");
    let secret = format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let request = auth(
        json!({"op":"pair","proof":format!("{:x}",Sha256::digest(&secret)),"label":p.label,"segment":p.segment}),
    )?;
    let code = request["code"].as_str().context("missing code")?;
    ensure!(code.bytes().all(|b| b.is_ascii_hexdigit()), "invalid code");
    println!(
        "Open {} and confirm {} in {} with code {code}",
        p.origin, p.label, p.segment
    );
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(120) {
        thread::sleep(Duration::from_secs(1));
        let reply = auth(json!({"op":"claim","code":code,"secret":secret}))?;
        if let Some(token) = reply["token"].as_str() {
            let credential = Credential {
                origin: p.origin,
                ip: p.ip,
                relay_socket: p.relay_socket,
                ca,
                token: token.into(),
            };
            let mut file = private_output(&p.client)?;
            file.write_all(&serde_json::to_vec(&credential)?)?;
            file.sync_all()?;
            println!(
                "Paired as {} with client {}",
                reply["actor"], reply["client"]
            );
            return Ok(());
        }
    }
    bail!("pairing expired")
}
fn private_input(path: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    let file = {
        let file = File::from(rustix::fs::open(
            path,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )?);
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.mode() & 0o077 == 0
                && meta.uid() == rustix::process::geteuid().as_raw(),
            "expected private file"
        );
        file
    };
    #[cfg(windows)]
    let file = symbiote_windows::read_private(path)?;
    ensure!(
        file.metadata()?.len() <= MAX_FRAME as u64,
        "oversize private file"
    );
    Ok(file)
}

impl Connection {
    fn load(path: &Path) -> Result<Self> {
        let c: Credential = serde_json::from_reader(private_input(path)?.take(MAX_FRAME as u64))?;
        let route = match &c.relay_socket {
            Some(socket) => serde_json::to_vec(&(&c.origin, c.ip, &c.ca, socket))?,
            None => serde_json::to_vec(&(&c.origin, c.ip, &c.ca))?,
        };
        Ok(Self {
            route: format!("{:x}", Sha256::digest(route)),
            http: http(&c.origin, c.ip, c.ca.as_deref(), c.relay_socket.as_deref())?,
            origin: c.origin,
            token: c.token,
        })
    }
    fn discover(&self) -> Result<Value> {
        let page = |after: Option<&str>| -> Result<Value> {
            let mut request = self.http.get(format!("{}/v1/discover", self.origin));
            if let Some(cursor) = after {
                request = request.query(&[("after", cursor)]);
            }
            let bytes = limited(
                request
                    .bearer_auth(&self.token)
                    .timeout(Duration::from_secs(10))
                    .send()?,
            )?;
            Ok(serde_json::from_slice(&bytes)?)
        };
        let mut data = page(None)?;
        while let Some(cursor) = data["next"].as_str() {
            let mut more = page(Some(cursor))?;
            ensure!(
                data["agent_host"] == more["agent_host"]
                    && more["next"].as_str().is_none_or(|n| n > cursor),
                "Invalid workspace list"
            );
            for key in ["workers", "providers"] {
                data[key]
                    .as_array_mut()
                    .context("Missing list")?
                    .append(more[key].as_array_mut().context("Missing list")?);
            }
            data["next"] = more["next"].take();
        }
        data.as_object_mut()
            .context("Invalid inventory")?
            .remove("next");
        Ok(data)
    }
    fn command(&self, cmd: &Command, target: &[(&str, &str)]) -> Result<Reply> {
        let mut data = vec![];
        protocol::send(&mut data, cmd)?;
        let res = self
            .http
            .post(format!("{}/v1/command", self.origin))
            .query(target)
            .bearer_auth(&self.token)
            .body(data)
            .timeout(Duration::from_secs(10))
            .send()?;
        if res.status() == reqwest::StatusCode::FORBIDDEN
            && let Some(message) = provider_status(&res)
        {
            if matches!(cmd, Command::Open { .. }) {
                bail!("{message}");
            }
            return Ok(Reply::Error {
                message: message.into(),
            });
        }
        protocol::receive(&mut limited(res)?.as_slice())?.context("empty reply")
    }
    fn events(&self, id: SessionId, after: u64, generation: Option<u64>) -> Result<Response> {
        let res = self
            .http
            .get(format!(
                "{}/v1/events?session={id}&after={after}",
                self.origin
            ))
            .query(&[("generation", generation)])
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(70))
            .send()?;
        ensure!(res.status().is_success(), "stream unavailable");
        Ok(res)
    }
    fn stream(
        &self,
        id: SessionId,
        mut response: Response,
        out: &Mutex<Option<PipeWriter>>,
        seen: &Mutex<Instant>,
    ) -> Result<()> {
        let (scope, _) = target(&response)?;
        let scope = scope.map(str::to_owned);
        let generation = response
            .headers()
            .get("x-symbiote-generation")
            .map(|value| value.to_str()?.parse().map_err(anyhow::Error::from))
            .transpose()?;
        let mut cursor = 0;
        let mut ready = false;
        let mut last_call = None;
        loop {
            let mut reader = BufReader::new(response);
            let mut line = String::new();
            loop {
                line.clear();
                if Read::by_ref(&mut reader)
                    .take((MAX_FRAME + 16) as u64)
                    .read_line(&mut line)?
                    == 0
                {
                    break;
                }
                *seen.lock().unwrap() = Instant::now();
                ensure!(line.ends_with('\n'), "truncated event");
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let reply: Reply =
                    protocol::receive(&mut data.trim_start().as_bytes())?.context("empty event")?;
                match &reply {
                    Reply::Event(event) => {
                        ensure!(
                            event.sequence == cursor + 1 && event.session == id,
                            "wrong event"
                        );
                        cursor += 1;
                    }
                    Reply::MetadataUnavailable => {}
                    Reply::Ready if ready => continue,
                    Reply::Ready => ready = true,
                    Reply::Approval { call, .. } if last_call == Some(*call) => continue,
                    Reply::Approval { call, .. } => last_call = Some(*call),
                    _ => bail!("invalid stream"),
                }
                protocol::send(out.lock().unwrap().as_ref().context("closed")?, &reply)?;
            }
            response = self.events(id, cursor, generation)?;
            let (current, destination) = target(&response)?;
            ensure!(current == scope, "session scope changed");
            protocol::send(
                out.lock().unwrap().as_ref().context("closed")?,
                &destination,
            )?;
        }
    }
}

fn provider_status(response: &Response) -> Option<&'static str> {
    match response
        .headers()
        .get("x-symbiote-provider-status")?
        .to_str()
        .ok()?
    {
        "revoked" => Some("Provider access revoked or profile changed"),
        "unavailable" => Some("Provider unavailable"),
        _ => None,
    }
}

fn target(response: &Response) -> Result<([&str; 3], Reply)> {
    let label = response
        .headers()
        .get("x-symbiote-target")
        .context("missing target")?
        .to_str()?;
    let mut parts = label.splitn(4, " / ");
    let mut field = || {
        parts
            .next()
            .filter(|s| !s.is_empty())
            .context("invalid target")
    };
    let scope = [field()?, field()?, field()?];
    let history_only = response.headers().contains_key("x-symbiote-history-only");
    let mut label = field()?.to_owned();
    if history_only && let Some(status) = provider_status(response) {
        label.push_str(" / ");
        label.push_str(status);
    }
    // Use the actual pinned HTTPS route. A long host name must wrap with
    // the destination instead of clipping the status on the title line.
    label.push_str("\n Agent      ");
    label.push_str(&response.url().origin().ascii_serialization());
    Ok((
        scope,
        Reply::Destination {
            label,
            history_only,
        },
    ))
}

pub fn run(opts: Options) -> Result<()> {
    let store = opts.store.as_deref().map(hosts::Store::open).transpose()?;
    let host = store
        .as_ref()
        .map(|s| s.select(opts.host.as_deref(), opts.session))
        .transpose()?;
    let conn = match &host {
        Some(h) => h.connect()?,
        None => Connection::load(opts.client.as_deref().context("select a client")?)?,
    };
    if opts.list {
        let data = conn.discover()?;
        if let Some(h) = &host {
            h.verify(&data)?;
        }
        println!("{}", serde_json::to_string_pretty(&data)?);
        return Ok(());
    }
    let session = if opts.new {
        Selection::New
    } else {
        opts.session.map_or(Selection::Latest, Selection::Id)
    };
    let mut selection = vec![];
    if let Some(h) = &host {
        selection.push(("agent", h.id.as_str()));
    }
    if opts.session.is_none() {
        selection.push((
            "worker",
            opts.worker
                .as_deref()
                .context("select --worker or --session")?,
        ));
        let selector = if let Some(value) = &opts.provider {
            value.as_str()
        } else if let Some(preference) = host.as_ref().and_then(|h| h.provider.as_ref()) {
            selection.push(("choice", preference.pin.as_str()));
            preference.selector.as_str()
        } else {
            "mock"
        };
        selection.push(("profile", selector));
    }
    let Reply::Opened { session } =
        conn.command(&Command::Open { session, after: 0 }, &selection)?
    else {
        bail!("open failed")
    };
    ensure!(
        opts.session.is_none_or(|id| id == session),
        "session changed"
    );
    if let (Some(store), Some(host)) = (&store, &host) {
        store.remember(session, &host.id)?;
    }
    let response = conn.events(session, 0, None)?;
    let ([actor, segment, worker], destination) = target(&response)?;
    let owner = format!("{actor} / {segment}");
    let worker = PathBuf::from(worker);
    let (commands, client) = std::io::pipe()?;
    let (responses, bridge) = std::io::pipe()?;
    protocol::send(&bridge, &destination)?;
    let mut input = BufReader::new(commands);
    let output = Arc::new(Mutex::new(Some(bridge)));
    // SSE sends a keepalive every second. Clear the terminal on a silent
    // network partition as well as when the gateway closes the stream.
    let seen = Arc::new(Mutex::new(Instant::now()));
    let deadline = seen.clone();
    let shutdown = output.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            if deadline.lock().unwrap().elapsed() > Duration::from_secs(5) {
                shutdown.lock().unwrap().take();
                break;
            }
        }
    });
    let stream = conn.clone();
    let out = output.clone();
    thread::spawn(move || {
        let _ = stream.stream(session, response, &out, &seen);
        out.lock().unwrap().take();
    });
    thread::spawn(move || {
        while let Ok(Some(cmd)) = protocol::receive(&mut input) {
            let reply = match conn.command(&cmd, &[]) {
                Ok(Reply::Ready) => continue,
                Ok(reply) => reply,
                Err(_) if matches!(cmd, Command::Inspect { .. }) => Reply::MetadataUnavailable,
                Err(_) => Reply::Error {
                    message: "Shared request unavailable or expired".into(),
                },
            };
            let guard = output.lock().unwrap();
            let Some(pipe) = guard.as_ref() else { break };
            if protocol::send(pipe, &reply).is_err() {
                break;
            }
        }
    });
    crate::tui::run(
        &client,
        BufReader::new(responses),
        &worker,
        session,
        Some(owner),
    )
}

impl Connection {
    fn device(&self, command: DeviceCommand) -> Result<DeviceReply> {
        let response = self
            .http
            .post(format!("{}/v1/device", self.origin))
            .bearer_auth(&self.token)
            .json(&command)
            .timeout(Duration::from_secs(32))
            .send()?;
        Ok(serde_json::from_slice(&limited(response)?)?)
    }
}
#[derive(Args)]
pub struct Transfer {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    session: SessionId,
    /// The session's worker.
    #[arg(long)]
    source: String,
    /// A relative path on the source worker.
    #[arg(long)]
    path: String,
    /// A different worker in the same segment.
    #[arg(long)]
    destination: String,
    /// A new relative path. Existing files are never replaced.
    #[arg(long)]
    new_path: String,
}

pub fn transfer(opts: Transfer) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    let request = CopyFile {
        session: opts.session,
        source: opts.source,
        path: opts.path,
        destination: opts.destination,
        new_path: opts.new_path,
    };
    let DeviceReply::Preview { quote } = conn.device(DeviceCommand::Preview {
        request: request.clone(),
    })?
    else {
        bail!("no transfer preview")
    };
    ensure!(quote.request == request, "changed request");
    println!(
        "Copy once via the gateway as {} in {}\n  From  {} / {}\n  To    {} / {}\n  Size  {} bytes\n  Create only. Never overwrite.\n  Source revision  {}\nType COPY to approve this transfer within 60 seconds.",
        quote.actor.escape_default(),
        quote.segment.escape_default(),
        request.source.escape_default(),
        request.path.escape_default(),
        request.destination.escape_default(),
        request.new_path.escape_default(),
        quote.bytes,
        quote.source_revision.escape_default()
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let approve = line.trim() == "COPY";
    ensure!(
        matches!(
            conn.device(DeviceCommand::Decide { quote, approve })
                .context("Transfer unconfirmed. Check destination before retrying.")?,
            DeviceReply::Done
        ),
        "invalid reply"
    );
    println!(
        "{}",
        if approve {
            "File copied."
        } else {
            "Transfer denied."
        }
    );
    Ok(())
}

#[derive(Args)]
pub struct Attend {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    worker: String,
    /// New, private JPEG output path.
    #[arg(long, conflicts_with = "x", required_unless_present = "x")]
    capture: Option<PathBuf>,
    /// Single click on the main display, measured from its top left in points.
    #[arg(long, requires = "y")]
    x: Option<u16>,
    #[arg(long, requires = "x")]
    y: Option<u16>,
}

pub fn desktop(opts: Attend) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    let request = match (opts.x, opts.y, &opts.capture) {
        (Some(x), Some(y), None) => Desktop::Click { x, y },
        (None, None, Some(path)) if !path.try_exists()? => Desktop::Capture,
        _ => bail!("choose --capture NEW_FILE or --x X --y Y"),
    };
    let call = uuid::Uuid::new_v4();
    let lease = conn.clone();
    let (stop, rx) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        while matches!(
            rx.recv_timeout(Duration::from_millis(400)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            if lease.device(DeviceCommand::Attend { call }).is_err() {
                break;
            }
        }
    });
    println!(
        "Awaiting a one-time local decision on {}. Press Ctrl+C to disconnect.",
        opts.worker.escape_default()
    );
    let result = conn.device(DeviceCommand::Desktop {
        worker: opts.worker,
        call,
        request,
    });
    drop(stop);
    match (
        result.context("No confirmed result. Check the target before retrying.")?,
        opts.capture,
    ) {
        (DeviceReply::Screen { jpeg }, Some(path)) => {
            use base64::{Engine, engine::general_purpose::STANDARD};
            let bytes = STANDARD.decode(jpeg)?;
            ensure!(
                bytes.starts_with(&[0xff, 0xd8]) && bytes.len() <= 36000,
                "invalid capture"
            );
            let mut file = private_output(&path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            println!("Capture saved.");
        }
        (DeviceReply::Done, None) => println!("Click completed."),
        _ => bail!("unexpected reply"),
    }
    Ok(())
}

#[derive(Args)]
pub struct Prompt {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    session: SessionId,
    #[command(subcommand)]
    action: PromptAction,
}
#[derive(clap::Subcommand, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum PromptAction {
    Show,
    History {
        #[arg(long)]
        before: Option<i64>,
    },
    Compare {
        revision: i64,
    },
    Profile {
        text: String,
    },
    Off,
    Review,
    Auto {
        #[arg(long, required = true)]
        confirm: bool,
    },
    Accept {
        id: uuid::Uuid,
    },
    Reject {
        id: uuid::Uuid,
    },
    Rollback {
        revision: i64,
    },
    Reset,
}
pub fn prompt(opts: Prompt) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    let data = conn.post(
        "prompt",
        json!({"session":opts.session,"action":opts.action}),
    )?;
    // Indent diff lines so text in an owner profile cannot become a CLI label.
    let current = &data["current"];
    println!(
        "{} / {} / {}   revision {}   mode {}",
        data["actor"], data["worker"], data["model"], current["revision"], current["mode"]
    );
    for (title, field) in [("Owner profile", "profile"), ("Addendum", "addendum")] {
        if let Some(value) = current[field].as_str().filter(|s| !s.is_empty()) {
            println!("{title}");
            print_indented(value);
        }
    }
    if let Some(reviews) = data["pending"].as_array() {
        println!("Pending proposals  {}", reviews.len());
        for r in reviews {
            println!("Proposal {}", r["id"]);
            print_indented(r["reason"].as_str().context("missing reason")?);
            print_indented(r["diff"].as_str().context("missing diff")?);
        }
    }
    if let Some(history) = data["history"].as_array() {
        for r in history {
            println!(
                "Revision {}   {}   {} ms UTC",
                r["revision"], r["mode"], r["time_ms"]
            );
            print_indented(r["reason"].as_str().context("missing reason")?);
        }
    }
    if let Some(past) = data.get("comparison") {
        for field in ["profile", "addendum"] {
            println!("{field} compared with revision {}", past["revision"]);
            print_indented(past[field].as_str().context("missing comparison")?);
        }
    }
    Ok(())
}
fn display_text(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if (ch.is_control() && ch != '\n' && ch != '\t')
            || matches!(ch,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            out.extend(ch.escape_unicode())
        } else {
            out.push(ch)
        }
    }
    out
}

fn print_indented(text: &str) {
    for line in display_text(text).lines() {
        println!("    {line}")
    }
}

impl Connection {
    fn post(&self, endpoint: &str, request: Value) -> Result<Value> {
        let response = self
            .http
            .post(format!("{}/v1/{endpoint}", self.origin))
            .bearer_auth(&self.token)
            .json(&request)
            .timeout(Duration::from_secs(10))
            .send()?;
        Ok(serde_json::from_slice(&limited(response)?)?)
    }
}

#[derive(Args)]
pub struct PhoneFile {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    worker: String,
    /// Create a new private file. Never display untrusted terminal controls.
    #[arg(long)]
    output: PathBuf,
}
pub fn phone_file(opts: PhoneFile) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    ensure!(!opts.output.try_exists()?, "output exists");
    let data = conn.post("phone", json!({"op":"read","worker":opts.worker}))?;
    let text = data["text"]
        .as_str()
        .filter(|s| s.len() <= 8192)
        .context("invalid file")?;
    let mut out = private_output(&opts.output)?;
    out.write_all(text.as_bytes())?;
    out.sync_all()?;
    println!("Saved {} bytes.", text.len());
    Ok(())
}

#[derive(Args)]
pub struct Terminal {
    #[arg(long)]
    client: PathBuf,
    #[arg(long)]
    worker: String,
    /// Hard lifetime, including consent time.
    #[arg(long,default_value_t=120,value_parser=clap::value_parser!(u64).range(1..=120))]
    seconds: u64,
}
pub fn terminal(opts: Terminal) -> Result<()> {
    let conn = Connection::load(&opts.client)?;
    let send = |v| conn.post("terminal", v);
    let preview = send(json!({"op":"preview","worker":opts.worker,"seconds":opts.seconds}))?;
    let grant = &preview["grant"];
    ensure!(grant["worker"] == opts.worker, "target changed");
    let call: uuid::Uuid = serde_json::from_value(grant["call"].clone())?;
    println!(
        "Interactive shell as {} / {} on {}\nWorkspace {}\nRead-only /src, private /build, no host network. {} s including consent, 16 KiB input, 64 KiB output.\nType TERMINAL to consent. Type /stop to end the session.",
        grant["actor"], grant["segment"], grant["worker"], preview["workspace"], opts.seconds
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let stop = || send(json!({"op":"stop","call":call}));
    if line.trim() != "TERMINAL" {
        stop()?;
        return Ok(());
    }
    let started = send(json!({"op":"begin","call":call,"consent":"TERMINAL"}))?;
    ensure!(started["started"] == true, "could not start");
    println!(
        "Waiting for local consent on {}. The worker owner can run symbioted shared consent PRIVATE_DIR.",
        opts.worker.escape_default()
    );
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        loop {
            let mut line = String::new();
            if !matches!(
                Read::by_ref(&mut stdin).take(2049).read_line(&mut line),
                Ok(1..=2048)
            ) || line.trim() == "/stop"
                || tx.send(line).is_err()
            {
                break;
            }
        }
    });
    let exchanges = (|| -> Result<()> {
        let mut total = 0;
        for sequence in 0u64.. {
            let input = match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(s) => s,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => String::new(),
                Err(_) => break,
            };
            total += input.len();
            ensure!(total <= 16384, "input limit");
            let reply =
                send(json!({"op":"exchange","call":call,"sequence":sequence,"input":input}))?;
            let text = reply["output"].as_str().context("invalid output")?;
            print!("{}", display_text(text));
            std::io::stdout().flush()?;
            if reply["closed"] == true {
                break;
            }
        }
        Ok(())
    })();
    let _ = stop();
    println!("\nTerminal closed.");
    exchanges.context("Terminal unavailable, expired or disconnected")
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn terminal_http_stays_on_loopback_and_https_requires_private_routes() {
        let build = |origin: &str, ip: &str| http(origin, ip.parse().unwrap(), None, None);
        for ip in ["10.3.2.1", "100.64.0.42", "127.0.0.1"] {
            assert!(build("https://gateway.example:8443", ip).is_ok());
            assert!(build("http://gateway.example:8443", ip).is_err());
        }
        assert!(build("http://sym-chat.localhost:8765", "127.0.0.1").is_ok());
        assert!(build("http://sym-chat.localhost:8765", "192.168.1.1").is_err());
        assert!(build("http://localhost:8080/path", "127.0.0.1").is_err());
        assert!(build("https://gateway.example", "8.8.8.8").is_err());
        assert!(build("https://gateway.example", "0.0.0.0").is_err());
    }
}
