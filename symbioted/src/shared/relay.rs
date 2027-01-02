//! Private pilot. The coordinator authenticates the outer links and assigns
//! each device a stream on its gateway connection. Only customer endpoints
//! terminate inner mTLS. No routing decision grants application access.
use super::*;
use serde::Deserialize;
use std::{net::SocketAddrV4, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName, version::TLS13},
};
#[cfg(feature = "gateway")]
mod agent;
#[cfg(feature = "gateway")]
mod browser;
#[cfg(feature = "gateway")]
pub(super) use browser::{Browser, lan};
#[cfg(feature = "gateway")]
mod coordinator;
#[cfg(feature = "gateway")]
mod mux;
#[cfg(feature = "gateway")]
pub(super) use mux::FleetRoute;
mod nexus;
#[cfg(feature = "gateway")]
pub(super) use nexus::origin as nexus_origin;
#[cfg(feature = "gateway")]
mod registry;
#[cfg(all(test, feature = "gateway"))]
mod tests;
#[cfg(feature = "gateway")]
pub(super) use agent::{Incoming, listen};

const COORDINATOR: &str = "relay.symbiote.invalid";
const DEVICE: &str = "device.symbiote.invalid";
const SETUP: Duration = Duration::from_secs(5);
const DISCOVER: u8 = 1;
// Operations 2, 3 and 6 used one gateway socket per device. Never fall
// back silently to an earlier transport on a failed assignment.
const DIAL: u8 = 7;
const MEMBER_DIAL: u8 = 9;
#[cfg(feature = "gateway")]
const PEER_DIAL: u8 = 10;
#[cfg(feature = "gateway")]
const FLEET_LIST: u8 = 11;
#[cfg(feature = "gateway")]
const AGENT_ACCESS: u8 = 12;
#[cfg(feature = "gateway")]
const SESSION_DIAL: u8 = 13;
#[cfg(feature = "gateway")]
const INSPECT_DIAL: u8 = 14;
#[cfg(feature = "gateway")]
const HOST: u8 = 8;
const READY: u8 = 5;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    address: Option<SocketAddrV4>,
    relay: Option<String>,
    #[serde(default)]
    nexus: bool,
    agent: String,
    #[serde(default)]
    member_grant: bool,
    #[serde(default = "Cadence::relay_default")]
    presence_seconds: Cadence,
}

pub(super) fn private_address(address: SocketAddrV4) -> Result<()> {
    ensure!(
        address.port() != 0 && private_ip(*address.ip()),
        "expected private relay IPv4 address and port"
    );
    Ok(())
}

pub(super) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
type Outer = TlsStream<Box<dyn Transport>>;
pub(super) type Tunnel = TlsStream<Outer>;

struct Destination {
    connector: TlsConnector,
    pin: String,
    name: &'static str,
}

impl Destination {
    fn load(dir: &Path, file: &str, pin: String, name: &'static str) -> Result<Self> {
        let server = cert(&dir.join(file))?;
        ensure!(digest(&server) == pin, "relay route fingerprint mismatch");
        Self::new(dir, server, name)
    }

    fn new(dir: &Path, server: CertificateDer<'static>, name: &'static str) -> Result<Self> {
        let pin = digest(&server);
        let mut roots = RootCertStore::empty();
        roots.add(server)?;
        let mut cfg = ClientConfig::builder_with_provider(crypto())
            .with_protocol_versions(&[&TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![cert(&dir.join("identity.pem"))?], key(dir)?)?;
        cfg.alpn_protocols = vec![name.as_bytes().to_vec()];
        cfg.resumption = tokio_rustls::rustls::client::Resumption::disabled();
        Ok(Self {
            connector: TlsConnector::from(Arc::new(cfg)),
            pin,
            name,
        })
    }

    async fn connect<S: AsyncRead + AsyncWrite + Unpin>(&self, io: S) -> Result<TlsStream<S>> {
        let stream = self
            .connector
            .connect(ServerName::try_from(self.name)?, io)
            .await?;
        let tls = stream.get_ref().1;
        ensure!(
            tls.alpn_protocol() == Some(self.name.as_bytes())
                && tls
                    .peer_certificates()
                    .and_then(|v| v.first())
                    .is_some_and(|c| digest(c) == self.pin),
            "unexpected relay peer"
        );
        Ok(stream)
    }
}

#[cfg(any(feature = "remote-worker", feature = "remote-provider"))]
pub(super) fn options<'a>(args: &'a [&'a str]) -> Result<(&'a [&'a str], Option<Link>)> {
    match args {
        [rest @ .., "--relay", path] => Ok((rest, Some(Link::load(path, false)?))),
        ["--relay"] => bail!("missing relay directory"),
        _ => Ok((args, None)),
    }
}

enum Via {
    Nexus,
    Private(SocketAddrV4, Destination),
}

pub(super) struct Link {
    pub(super) presence_seconds: Cadence,
    pub(super) dir: PathBuf,
    grant_file: Option<PathBuf>,
    via: Via,
    agent: Option<Destination>,
}

impl Link {
    #[cfg(any(feature = "gateway", feature = "remote-worker"))]
    pub(super) fn managed(dir: &Path, hosting: bool) -> Result<Self> {
        let link = Self::load(
            dir.join("link")
                .to_str()
                .context("invalid link directory")?,
            hosting,
        )?;
        ensure!(matches!(link.via, Via::Nexus), "expected a Nexus link");
        Ok(link)
    }

    pub(super) fn load(dir: &str, hosting: bool) -> Result<Self> {
        let dir = private_dir(Path::new(dir))?;
        let route: Route =
            serde_json::from_slice(&read(&dir.join("link.json"))?).context("invalid link.json")?;

        ensure!(
            !hosting || !route.member_grant,
            "grants require an initiating link"
        );
        let own = digest(cert(&dir.join("identity.pem"))?);
        ensure!(hosting == (route.agent == own), "wrong link identity");
        let via = match (route.nexus, route.address, route.relay) {
            (true, None, None) => {
                nexus::origin()?;
                key(&dir)?;
                Via::Nexus
            }
            (false, Some(addr), Some(pin)) => {
                private_address(addr)?;
                ensure!(pin != own && pin != route.agent, "wrong relay identity");
                Via::Private(
                    addr,
                    Destination::load(&dir, "relay.pem", pin, COORDINATOR)?,
                )
            }
            _ => bail!("choose either Nexus or a pinned private relay"),
        };
        let agent = if hosting {
            None
        } else {
            Some(Destination::load(&dir, "agent.pem", route.agent, DEVICE)?)
        };
        Ok(Self {
            grant_file: route.member_grant.then(|| dir.join("member.grant")),
            presence_seconds: route.presence_seconds,
            dir,
            via,
            agent,
        })
    }

    async fn open(&self, operation: &[u8]) -> Result<Outer> {
        let mut outer = match &self.via {
            Via::Nexus => nexus::open(&self.dir).await?,
            Via::Private(address, relay) => {
                let stream = TcpStream::connect(address).await?;
                stream.set_nodelay(true)?;
                let stream: Box<dyn Transport> = Box::new(stream);
                relay.connect(stream).await?
            }
        };
        outer.write_all(operation).await?;
        outer.flush().await?;
        Ok(outer)
    }

    async fn discover(&self) -> Result<()> {
        let agent = self.agent.as_ref().context("expected a device link")?;
        let mut outer = self.open(&[DISCOVER]).await?;
        let mut assigned = [0; 64];
        outer.read_exact(&mut assigned).await?;
        ensure!(assigned == agent.pin.as_bytes(), "unapproved relay route");
        let online = match outer.read_u8().await? {
            0 => false,
            1 => true,
            _ => bail!("invalid presence"),
        };
        println!("{}", serde_json::json!({"agent":agent.pin,"online":online}));
        Ok(())
    }

    pub(super) async fn dial(&self) -> Result<Tunnel> {
        let agent = self.agent.as_ref().context("expected a device link")?;
        // Read a fresh one-use credential for each initiated stream. Never
        // retry an expired, refused or missing grant as a shared connection.
        let mut outer = if let Some(path) = &self.grant_file {
            let token = read_bounded(path, 64)?;
            ensure!(
                token.len() == 64 && token.iter().all(u8::is_ascii_hexdigit),
                "invalid member grant"
            );
            let mut op = [MEMBER_DIAL; 65];
            op[1..].copy_from_slice(&token);
            self.open(&op).await?
        } else {
            self.open(&[DIAL]).await?
        };
        ensure!(outer.read_u8().await? == READY, "agent unavailable");
        agent.connect(outer).await
    }

    #[cfg(feature = "gateway")]
    pub(super) async fn fleet(&self) -> Result<Vec<fleet::Peer>> {
        ensure!(matches!(self.via, Via::Nexus), "fleet requires Nexus");
        let mut outer = self.open(&[FLEET_LIST]).await?;
        let mut len_buf = [0u8; 4];
        outer.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        ensure!(len <= 512 * 1024, "fleet list too large");
        let mut body = vec![0u8; len];
        outer.read_exact(&mut body).await?;
        Ok(serde_json::from_slice(&body)?)
    }

    #[cfg(feature = "gateway")]
    pub(super) async fn publish_agents(&self, scope: &str, flags: u8) -> Result<()> {
        ensure!(
            matches!(self.via, Via::Nexus) && scope.len() == 110,
            "invalid Nexus scope"
        );
        let mut op = vec![AGENT_ACCESS];
        op.extend_from_slice(scope.as_bytes());
        op.push(flags);
        let mut outer = self.open(&op).await?;
        ensure!(
            outer.read_u8().await? == READY,
            "agent settings unavailable"
        );
        Ok(())
    }

    #[cfg(feature = "gateway")]
    pub(super) async fn dial_peer(
        &self,
        target: Uuid,
        cert: CertificateDer<'static>,
    ) -> Result<Tunnel> {
        self.dial_fleet(target, cert, FleetRoute::Provider).await
    }

    #[cfg(feature = "gateway")]
    pub(super) async fn dial_fleet(
        &self,
        target: Uuid,
        cert: CertificateDer<'static>,
        route: FleetRoute,
    ) -> Result<Tunnel> {
        ensure!(matches!(self.via, Via::Nexus), "peer dial requires Nexus");
        let destination = Destination::new(&self.dir, cert, DEVICE)?;
        let mut op = [0u8; 17];
        op[0] = match route {
            FleetRoute::Provider => PEER_DIAL,
            FleetRoute::Session => SESSION_DIAL,
            FleetRoute::Inspection => INSPECT_DIAL,
        };
        op[1..].copy_from_slice(target.as_bytes());
        let mut outer = self.open(&op).await?;
        ensure!(outer.read_u8().await? == READY, "peer agent unavailable");
        destination.connect(outer).await
    }
}

// Terminal HTTPS (including the original hostname and credentials) passes
// through a private local socket. No TCP proxy or destination argument.
#[cfg(all(feature = "gateway", unix))]
async fn terminal(dir: &Path, link: Link) -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    use tokio::{net::UnixListener, sync::Semaphore};
    let _lock = lock(dir)?;
    let path = dir.join("client.sock");
    if let Ok(meta) = fs::symlink_metadata(&path) {
        ensure!(meta.file_type().is_socket(), "expected socket");
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(path)?;
    let link = Arc::new(link);
    let slots = Arc::new(Semaphore::new(16));
    loop {
        let (mut client, _) = listener.accept().await?;
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let link = link.clone();
        tokio::spawn(async move {
            let _slot = slot;
            if let Ok(Ok(mut remote)) = timeout(SETUP, link.dial()).await {
                let _ = timeout(
                    Duration::from_secs(100),
                    tokio::io::copy_bidirectional(&mut client, &mut remote),
                )
                .await;
            }
        });
    }
}

#[cfg(feature = "gateway")]
pub(super) fn ensure_identity(dir: &Path) -> Result<()> {
    if !dir.join("identity.pem").try_exists()? {
        create_identity(dir, DEVICE)?;
    }
    Ok(())
}

pub(super) fn cli(dir: &Path, cmd: &str, rest: &[&str]) -> Result<()> {
    match (cmd, rest) {
        ("relay-identity", []) => identity(dir, DEVICE),
        ("relay-discover", []) => {
            let link = Link::load(dir.to_str().context("invalid path")?, false)?;
            runtime()?.block_on(async { timeout(SETUP, link.discover()).await? })
        }
        #[cfg(all(feature = "gateway", windows))]
        ("relay-client", []) => bail!("relay-client requires a Unix terminal socket"),
        #[cfg(all(feature = "gateway", unix))]
        ("relay-client", []) => {
            let link = Link::load(dir.to_str().context("invalid path")?, false)?;
            runtime()?.block_on(terminal(dir, link))
        }
        #[cfg(feature = "gateway")]
        ("relay-init", []) => identity(dir, COORDINATOR),
        #[cfg(feature = "gateway")]
        ("relay-serve", [address]) => {
            let address = address.parse()?;
            private_address(address)?;
            runtime()?.block_on(coordinator::serve(dir, address))
        }
        #[cfg(feature = "gateway")]
        _ => registry::admin(dir, cmd, rest),
        #[cfg(not(feature = "gateway"))]
        _ => bail!("unknown or disabled relay command (see docs/relay.md)"),
    }
}
