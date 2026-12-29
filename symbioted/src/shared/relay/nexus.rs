//! The HTTPS edge supplies the current coordinator certificate on each
//! upgrade. Customer key pins are always obtained from local pairing.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::Empty;
use hyper::{Request, StatusCode, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;

pub(in crate::shared) fn origin() -> Result<String> {
    let value =
        std::env::var("SYMBIOTE_NEXUS_ORIGIN").unwrap_or_else(|_| "https://symbiote.nexus".into());
    let authority = value
        .strip_prefix("https://")
        .context("expected HTTPS Nexus origin")?;
    let addr = authority.parse::<hyper::http::uri::Authority>()?;
    ensure!(
        !addr.host().is_empty()
            && addr
                .host()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
            && (authority == addr.host()
                || addr
                    .port_u16()
                    .is_some_and(|p| p != 0 && authority == format!("{}:{p}", addr.host()))),
        "invalid Nexus origin"
    );
    Ok(value)
}

pub(super) async fn open(dir: &Path) -> Result<Outer> {
    let url = origin()?.parse::<hyper::Uri>()?;
    let authority = url.authority().context("missing Nexus host")?;
    let host = authority.host();
    let mut roots = RootCertStore::empty();
    if let Some(path) = std::env::var_os("SYMBIOTE_NEXUS_CA") {
        ensure!(
            std::env::var_os("SYMBIOTE_NEXUS_ORIGIN").is_some(),
            "custom CA requires an explicit Nexus origin"
        );
        roots.add(cert(Path::new(&path))?)?;
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let mut config = ClientConfig::builder_with_provider(crypto())
        .with_protocol_versions(&[&TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tcp = TcpStream::connect((host, authority.port_u16().unwrap_or(443))).await?;
    tcp.set_nodelay(true)?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(host.to_owned())?, tcp)
        .await?;
    let (mut sender, conn) = http1::Builder::new()
        .max_buf_size(16384)
        .handshake(TokioIo::new(tls))
        .await?;
    tokio::spawn(conn.with_upgrades());
    let response = sender
        .send_request(
            Request::get("/v1/relay")
                .header(header::HOST, authority.as_str())
                .header(header::CONNECTION, "Upgrade")
                .header(header::UPGRADE, "symbiote-relay")
                .body(Empty::<Bytes>::new())?,
        )
        .await?;
    ensure!(
        response.status() == StatusCode::SWITCHING_PROTOCOLS
            && response
                .headers()
                .get(header::UPGRADE)
                .is_some_and(|v| v == "symbiote-relay"),
        "Nexus relay unavailable"
    );
    let der = STANDARD.decode(
        response
            .headers()
            .get("symbiote-relay-cert")
            .context("missing coordinator certificate")?
            .as_bytes(),
    )?;
    ensure!(der.len() <= 4096, "oversize coordinator certificate");
    let destination = Destination::new(dir, CertificateDer::from(der), COORDINATOR)?;
    let stream: Box<dyn Transport> = Box::new(TokioIo::new(hyper::upgrade::on(response).await?));
    destination.connect(stream).await
}
