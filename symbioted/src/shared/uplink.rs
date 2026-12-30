//! Outbound mutual TLS for private roles. Check the pinned gateway before
//! opening a WebSocket or sending any enrollment material.
use super::*;
use std::{net::SocketAddrV4, sync::Arc};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{ClientConfig, RootCertStore},
};

pub(super) fn client(dir: &Path, pin: &str) -> Result<ClientConfig> {
    let gateway = cert(&dir.join("gateway.pem"))?;
    ensure!(digest(&gateway) == pin, "gateway fingerprint mismatch");
    let mut roots = RootCertStore::empty();
    roots.add(gateway)?;
    Ok(ClientConfig::builder_with_provider(crypto())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![cert(&dir.join("identity.pem"))?], key(dir)?)?)
}

use relay::Transport;

pub(super) async fn dial(
    addr: SocketAddrV4,
    pin: &str,
    cfg: ClientConfig,
    role: &str,
    relay: Option<&relay::Link>,
) -> Result<WebSocketStream<TlsStream<Box<dyn Transport>>>> {
    ensure!(
        private_ip(*addr.ip()) && addr.port() != 0,
        "expected private gateway address and port"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        let tcp: Box<dyn Transport> = match relay {
            Some(link) => Box::new(link.dial().await.context("relay unavailable")?),
            None => {
                let tcp = TcpStream::connect(addr).await?;
                tcp.set_nodelay(true)?;
                Box::new(tcp)
            }
        };
        handshake(addr, pin, cfg, role, tcp).await
    })
    .await?
}

pub(super) async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    addr: SocketAddrV4,
    pin: &str,
    cfg: ClientConfig,
    role: &str,
    tcp: S,
) -> Result<WebSocketStream<TlsStream<S>>> {
    let tls = TlsConnector::from(Arc::new(cfg))
        .connect((*addr.ip()).into(), tcp)
        .await?;
    let peer = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|v| v.first())
        .context("no server certificate")?;
    ensure!(digest(peer) == pin, "wrong gateway");
    let (ws, _) = tokio_tungstenite::client_async_with_config(
        format!("wss://{addr}/{role}"),
        tls,
        ws_limits(),
    )
    .await?;
    Ok(ws)
}

pub(super) fn invitation(path: &Path) -> Result<Option<String>> {
    if path.try_exists()? {
        Ok(Some(String::from_utf8(read(path)?)?.trim().to_owned()))
    } else {
        Ok(None)
    }
}
