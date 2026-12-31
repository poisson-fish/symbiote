//! Opt-in shared transport. Nothing here is started by local IPC.
#[cfg(feature = "gateway")]
mod accounts;
#[cfg(feature = "gateway")]
mod api;
#[cfg(feature = "gateway")]
pub(crate) mod approval_profiles;
#[cfg(feature = "gateway")]
mod approvals;
#[cfg(feature = "gateway")]
mod browser;
#[cfg(feature = "gateway")]
mod browser_profiles;
#[cfg(feature = "gateway")]
mod chat;
#[cfg(feature = "gateway")]
pub(crate) mod chatgpt;
#[cfg(feature = "gateway")]
mod devices;
#[cfg(feature = "gateway")]
mod egress;
#[cfg(feature = "gateway")]
mod fleet;
#[cfg(feature = "gateway")]
mod hosted;
#[cfg(feature = "gateway")]
mod hub;
#[cfg(feature = "gateway")]
mod management;
#[cfg(feature = "gateway")]
mod models;
mod network;
#[cfg(feature = "remote-worker")]
mod node;
#[cfg(feature = "gateway")]
mod phones;
#[cfg(feature = "gateway")]
mod workspaces;
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
use network::Network;
#[cfg(feature = "gateway")]
pub use network::local_origin;
pub use network::private_ip;
mod presence;
#[cfg(feature = "gateway")]
mod prompts;
#[cfg(any(feature = "gateway", feature = "remote-provider"))]
mod provider;
mod relay;
#[cfg(any(feature = "gateway", feature = "remote-provider"))]
mod replay;
#[cfg(feature = "gateway")]
mod runs;
#[cfg(feature = "gateway")]
mod setup;
#[cfg(feature = "gateway")]
mod state;
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
mod stream;
#[cfg(feature = "gateway")]
mod terminal;
#[cfg(feature = "gateway")]
mod tool_policy;
#[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
mod uplink;
#[cfg(feature = "gateway")]
mod web;

use crate::protocol::{self, MAX_FRAME};
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
use crate::{
    metadata::{Report, WorkerQuery},
    protocol::{Review, Tool, ToolResult},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use presence::{Cadence, Presence};
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
use serde::Deserialize;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(unix)]
use std::{
    fs::{DirBuilder, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
#[cfg(windows)]
pub(crate) use symbiote_windows::private_dir;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use uuid::Uuid;

const LEASE: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(250);

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn name(s: &str) -> Result<()> {
    ensure!(
        (1..=48).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid name"
    );
    Ok(())
}
#[cfg(feature = "gateway")]
fn display_label(s: &str) -> Result<&str> {
    let s = s.trim();
    ensure!((1..=80).contains(&s.chars().count()) && !s.chars().any(|c| c.is_control()
        || matches!(c, '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')), "invalid name");
    Ok(s)
}

fn tailnet(ip: Ipv4Addr) -> Result<()> {
    let [a, b, ..] = ip.octets();
    ensure!(
        a == 100 && (64..128).contains(&b),
        "expected a Tailscale IPv4 address"
    );
    Ok(())
}
#[cfg(unix)]
pub(crate) fn private_dir(dir: &Path) -> Result<PathBuf> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let m = fs::symlink_metadata(dir)?;
    ensure!(
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o077 == 0,
        "expected owner-only directory"
    );
    Ok(dir.canonicalize()?)
}
fn read(path: &Path) -> Result<Vec<u8>> {
    read_bounded(path, MAX_FRAME)
}
fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    #[cfg(windows)]
    let f = symbiote_windows::read_private(path)?;
    #[cfg(unix)]
    let f = File::from(rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )?);
    #[cfg(unix)]
    let m = f.metadata()?;
    #[cfg(unix)]
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o077 == 0,
        "expected private regular file"
    );
    let mut data = vec![];
    f.take(limit as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= limit, "oversize file");
    Ok(data)
}
fn create(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    #[cfg(windows)]
    let mut f = symbiote_windows::write_private(path, true)?;
    f.write_all(data)?;
    f.sync_all()?;
    #[cfg(unix)]
    File::open(path.parent().context("missing directory")?)?.sync_all()?;
    Ok(())
}
pub(crate) fn open_lock_file(path: &Path) -> Result<File> {
    #[cfg(unix)]
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    #[cfg(windows)]
    let f = symbiote_windows::write_private(path, false)?;
    Ok(f)
}
fn lock(dir: &Path) -> Result<File> {
    let f = open_lock_file(&dir.join("daemon.lock"))?;
    f.try_lock().context("daemon already running")?;
    Ok(f)
}
// The wire field is a u32. A collision can only refuse an independent
// deployment. This is a same-account warning, never an authorization check.
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
fn local_account_id() -> Result<u32> {
    #[cfg(unix)]
    return Ok(rustix::process::geteuid().as_raw());
    #[cfg(windows)]
    {
        let hash = Sha256::digest(symbiote_windows::current_sid()?);
        Ok(u32::from_le_bytes(hash[..4].try_into().unwrap()) | (1 << 31))
    }
}

fn key(dir: &Path) -> Result<PrivateKeyDer<'static>> {
    Ok(PrivateKeyDer::from_pem_slice(&read(
        &dir.join("identity.key"),
    )?)?)
}
fn cert(path: &Path) -> Result<CertificateDer<'static>> {
    Ok(CertificateDer::from_pem_slice(&fs::read(path)?)?)
}
// Reserved certificate role marker. The TLS identity is always the pinned leaf.
const PROVIDER_ROLE: &str = "provider.symbiote.invalid";

fn create_identity(dir: &Path, host: &str) -> Result<String> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(vec![host.to_owned()])?;
    // A shared issuer name makes all self-signed peers candidates for every
    // handshake. Give each new identity a distinct, opaque subject. The SAN
    // and exact certificate pin remain the identities used by the protocol.
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, Uuid::new_v4().to_string());
    let cert = params.self_signed(&key)?;
    create(&dir.join("identity.key"), key.serialize_pem().as_bytes())?;
    create(&dir.join("identity.pem"), cert.pem().as_bytes())?;
    Ok(digest(cert.der()))
}

fn identity(dir: &Path, host: &str) -> Result<()> {
    println!("{}", create_identity(dir, host)?);
    Ok(())
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalMode {
    #[default]
    Ask,
    Task,
    Unattended,
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
impl ApprovalMode {
    fn ask(&self) -> bool {
        *self == Self::Ask
    }
    fn policy(self) -> &'static str {
        match self {
            Self::Ask => "command-ask",
            Self::Task => "command-task",
            Self::Unattended => "command-unattended",
        }
    }
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
fn command_kind(tool: &str) -> Option<&'static str> {
    match tool {
        "shell" | "powershell" => Some("host"),
        "sandbox" => Some("sandbox"),
        _ => None,
    }
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Action {
    actor: String,
    client: String,
    segment: String,
    worker: String,
    session: Uuid,
    run: Uuid,
    call: Uuid,
    tool: Tool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_prompt: bool,
    #[serde(default, skip_serializing_if = "ApprovalMode::ask")]
    approval: ApprovalMode,
    policy: String,
    expires: u64,
}

#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Job {
    Terminal {
        grant: stream::Terminal,
    },
    FileInfo {
        path: String,
        destination: bool,
    },
    Export {
        path: String,
        revision: String,
        expires: u64,
    },
    Import {
        path: String,
        revision: String,
        expires: u64,
        call: Uuid,
        data: String,
    },
    Desktop {
        actor: String,
        call: Uuid,
        expires: u64,
        request: protocol::device::Desktop,
    },
    Inspect {
        query: WorkerQuery,
    },
    Review {
        action: Action,
    },
    Execute {
        action: Action,
        review: Option<Review>,
    },
    Lookup {
        call: Uuid,
    },
}
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Answer {
    Closed,
    FileInfo { revision: String, bytes: u64 },
    Data { data: String },
    Desktop { jpeg: Option<String> },
    Denied,
    Unknown,
    Absent,
    Result { result: ToolResult },
    Review { review: Review },
    Report { report: Box<Report> },
}
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceOffer {
    name: String,
    label: String,
    root: String,
    tools: Vec<String>,
    #[serde(default, skip_serializing_if = "ApprovalMode::ask")]
    approval: ApprovalMode,
    policy: String,
}
#[cfg(any(feature = "gateway", feature = "remote-worker"))]
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Packet {
    Hello {
        worker: String,
        presence_seconds: Cadence,
        invite: Option<String>,
        workspace_count: usize,
        unavailable: Vec<String>,
    },
    Workspace {
        offer: WorkspaceOffer,
    },
    Welcome {
        local_uid: Option<u32>,
    },
    Beat,
    Start {
        workspace: String,
        id: Uuid,
        job: Box<Job>,
    },
    Input {
        id: Uuid,
        text: String,
    },
    Output {
        id: Uuid,
        text: String,
    },
    Renew {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    Done {
        id: Uuid,
        answer: Answer,
    },
}

fn ws_limits() -> Option<WebSocketConfig> {
    Some(
        WebSocketConfig::default()
            .max_frame_size(Some(MAX_FRAME))
            .max_message_size(Some(MAX_FRAME)),
    )
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    msg: &impl Serialize,
) -> Result<()> {
    send_sized(ws, msg).await.map(drop)
}
async fn send_sized<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    msg: &impl Serialize,
) -> Result<usize> {
    let mut data = vec![];
    protocol::send(&mut data, msg)?;
    let size = data.len();
    tokio::time::timeout(LEASE, ws.send(Message::Binary(data.into()))).await??;
    Ok(size)
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let mut data = bytes;
    let value = protocol::receive(&mut data)?.context("empty frame")?;
    ensure!(data.is_empty(), "trailing data");
    Ok(value)
}
async fn receive<S: AsyncRead + AsyncWrite + Unpin, T: DeserializeOwned>(
    ws: &mut WebSocketStream<S>,
) -> Result<T> {
    Ok(receive_sized(ws).await?.0)
}
async fn receive_sized<S: AsyncRead + AsyncWrite + Unpin, T: DeserializeOwned>(
    ws: &mut WebSocketStream<S>,
) -> Result<(T, usize)> {
    let Message::Binary(bytes) = ws.next().await.context("closed")?? else {
        bail!("expected binary frame")
    };
    Ok((decode(&bytes)?, bytes.len()))
}

#[cfg(feature = "gateway")]
pub fn up(args: &[std::ffi::OsString]) -> Result<()> {
    let mut state_dir: Option<PathBuf> = None;
    let mut root_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_str().context("invalid argument")?;
        match arg {
            "--dir" => {
                i += 1;
                let value = args.get(i).context("missing --dir path")?;
                state_dir = Some(PathBuf::from(value));
            }
            "--root" => {
                i += 1;
                let value = args.get(i).context("missing --root path")?;
                root_dir = Some(PathBuf::from(value));
            }
            flag if flag.starts_with('-') => bail!("unknown option: {flag}"),
            path if state_dir.is_none() => state_dir = Some(PathBuf::from(path)),
            extra => bail!("unexpected argument: {extra}"),
        }
        i += 1;
    }
    let dir = match state_dir {
        Some(path) => path,
        None => std::env::home_dir()
            .context("could not locate home directory; pass a state directory")?
            .join(".symbiote"),
    };
    let dir = private_dir(&dir)?;
    #[cfg(windows)]
    let _pinned = symbiote_windows::pin(&dir)?;
    management::up(&dir, root_dir, false)
}

pub fn cli(args: &[std::ffi::OsString]) -> Result<()> {
    let args = args
        .iter()
        .map(|s| s.to_str().context("invalid argument"))
        .collect::<Result<Vec<_>>>()?;
    let [cmd, dir, rest @ ..] = args.as_slice() else {
        bail!("expected shared COMMAND PRIVATE_DIR [ARGS] (see docs/gateway.md)")
    };
    let dir = private_dir(Path::new(dir))?;
    #[cfg(windows)]
    let _pinned = symbiote_windows::pin(&dir)?;
    match (*cmd, rest) {
        #[cfg(feature = "gateway")]
        ("up", []) => management::up(&dir, None, false),
        #[cfg(feature = "gateway")]
        ("up", ["--root", root]) => management::up(&dir, Some(PathBuf::from(root)), false),
        #[cfg(feature = "gateway")]
        ("setup-client", []) => setup::run(&dir, setup::Role::Client),
        #[cfg(feature = "gateway")]
        ("browse", []) => runtime()?.block_on(relay::Browser::load(&dir)?.serve(&dir)),
        #[cfg(feature = "gateway")]
        ("desktop", []) => management::up(&dir, None, true),
        #[cfg(feature = "gateway")]
        ("setup-gateway", []) => setup::run(&dir, setup::Role::Gateway),
        (cmd, rest) if cmd.starts_with("relay-") => relay::cli(&dir, cmd, rest),
        ("identity", [host]) => {
            ensure!(
                !host.eq_ignore_ascii_case(PROVIDER_ROLE),
                "reserved provider identity"
            );
            identity(&dir, host)
        }
        #[cfg(feature = "remote-provider")]
        ("provider-identity", []) => identity(&dir, PROVIDER_ROLE),
        #[cfg(feature = "remote-provider")]
        ("connect-provider", [] | [_] | ["--relay", _] | [_, "--relay", _]) => {
            let (args, relay) = relay::options(rest)?;
            runtime()?.block_on(provider::outbound::connect(
                &dir,
                args.first().copied(),
                relay,
            ))
        }
        #[cfg(not(feature = "remote-provider"))]
        ("provider-identity" | "connect-provider", _) => {
            bail!("enable the remote-provider feature")
        }
        #[cfg(feature = "remote-worker")]
        ("consent", []) => node::consent(&dir),
        #[cfg(feature = "remote-worker")]
        ("connect", [] | ["--relay", _]) => {
            let (_, relay) = relay::options(rest)?;
            runtime()?.block_on(node::connect(&dir, relay))
        }
        #[cfg(feature = "gateway")]
        ("serve", []) => runtime()?.block_on(api::serve(dir, None, true)),
        #[cfg(feature = "gateway")]
        ("serve", ["--headless"]) => runtime()?.block_on(api::serve(dir, None, false)),
        #[cfg(feature = "gateway")]
        ("serve", [mode @ ("--relay" | "--relay-only"), path]) => {
            runtime()?.block_on(api::serve(dir, Some(path), *mode == "--relay"))
        }
        #[cfg(feature = "gateway")]
        _ => state::admin(&dir, cmd, rest),
        #[cfg(not(feature = "gateway"))]
        _ => bail!("unknown or disabled shared command (see docs/gateway.md)"),
    }
}
fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?)
}

// Use the same lightweight TLS provider as the existing model adapter.
// rustls deprecates this provider for lack of post-quantum key exchange.
#[allow(deprecated)]
fn crypto() -> std::sync::Arc<tokio_rustls::rustls::crypto::CryptoProvider> {
    tokio_rustls::rustls::crypto::ring::default_provider().into()
}
