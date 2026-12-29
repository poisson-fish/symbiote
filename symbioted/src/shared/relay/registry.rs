//! Two separate, locally administered sets. A coordinator routes Device to
//! Agent. Only the customer agent can authorize Client or Peer access.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::BTreeMap;
use tokio::sync::watch;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, server::WebPkiClientVerifier},
    server::TlsStream,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Agent,
    Device { agent: String },
    Client,
    Peer,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    role: Role,
    certificate: String,
    // A remove/re-add within one monitor interval still ends the old grant.
    grant: Uuid,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Registry(BTreeMap<String, Entry>);

pub(super) type Changes = watch::Receiver<Registry>;

// The coordinator stores hundreds of certificate pins locally. This cap
// also bounds the atomic metrics file, independently of wire frame sizes.
const MAX_RELAY_FILE: usize = 512 * 1024;

impl Registry {
    fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("registry.json");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let bytes = read_bounded(&path, MAX_RELAY_FILE)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

pub(super) fn replace(dir: &Path, file: &str, value: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(value)?;
    ensure!(data.len() <= MAX_RELAY_FILE, "relay file too large");
    let tmp = dir.join(Uuid::new_v4().to_string());
    create(&tmp, &data)?;
    fs::rename(tmp, dir.join(file))?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn admin(dir: &Path, cmd: &str, rest: &[&str]) -> Result<()> {
    let _lock = lock(&private_dir(&dir.join("admin"))?)?;
    let mut records = Registry::load(dir)?;
    let (role, pem, pin) = match (cmd, rest) {
        ("relay-register", [pem, pin]) => (Role::Agent, pem, pin),
        ("relay-register", [pem, pin, agent]) => {
            ensure!(
                records.0.get(*agent).is_some_and(|a| a.role == Role::Agent),
                "unknown agent"
            );
            (
                Role::Device {
                    agent: agent.to_string(),
                },
                pem,
                pin,
            )
        }
        ("relay-allow" | "setup-peer", ["client", pem, pin]) => (Role::Client, pem, pin),
        ("relay-allow" | "setup-peer", ["peer", pem, pin]) => (Role::Peer, pem, pin),
        ("relay-revoke", [pin]) => {
            ensure!(records.0.remove(*pin).is_some(), "unknown device");
            records
                .0
                .retain(|_, entry| !matches!(&entry.role, Role::Device {agent} if agent == pin));
            return replace(dir, "registry.json", &records);
        }
        ("relay-list", []) => {
            for (pin, entry) in records.0 {
                println!("{pin} {}", serde_json::to_string(&entry.role)?);
            }
            return Ok(());
        }
        _ => bail!("unknown relay command or arguments (see docs/relay.md)"),
    };
    let local = cert(&dir.join("identity.pem"))?;
    let expected = if cmd == "relay-register" {
        COORDINATOR
    } else {
        DEVICE
    };
    ensure!(has_name(&local, expected)?, "wrong registry");
    let der = cert(Path::new(pem))?;
    ensure!(
        digest(&der) == *pin && has_name(&der, DEVICE)?,
        "wrong device identity"
    );
    // A still-pending setup invitation can be refreshed with the same link.
    if cmd == "setup-peer" && records.0.get(*pin).is_some_and(|e| e.role == role) {
        return Ok(());
    }
    let public = webpki::EndEntityCert::try_from(&der)?.subject_public_key_info();
    ensure!(
        webpki::EndEntityCert::try_from(&local)?.subject_public_key_info() != public,
        "own key"
    );
    for entry in records.0.values() {
        let other = CertificateDer::from(STANDARD.decode(&entry.certificate)?);
        ensure!(
            webpki::EndEntityCert::try_from(&other)?.subject_public_key_info() != public,
            "duplicate key"
        );
    }
    records.0.insert(
        pin.to_string(),
        Entry {
            role,
            certificate: STANDARD.encode(der),
            grant: Uuid::new_v4(),
        },
    );
    replace(dir, "registry.json", &records)
}

fn has_name(der: &CertificateDer<'_>, name: &str) -> Result<bool> {
    Ok(webpki::EndEntityCert::try_from(der)?
        .valid_dns_names()
        .any(|v| v == name))
}

pub(super) fn monitor(dir: &Path) -> Result<Changes> {
    let (tx, rx) = watch::channel(Registry::load(dir)?);
    let dir = dir.to_owned();
    tokio::spawn(async move {
        while !tx.is_closed() {
            tokio::time::sleep(TICK).await;
            // Fail closed on missing, corrupt or newly insecure state.
            let next = Registry::load(&dir).unwrap_or_default();
            if next != *tx.borrow() {
                tx.send_replace(next);
            }
        }
    });
    Ok(rx)
}

pub(super) struct Grant {
    pub pin: String,
    pub role: Role,
    generation: Uuid,
    changes: Changes,
}

impl Grant {
    pub async fn revoked(&mut self) {
        loop {
            if !self
                .changes
                .borrow_and_update()
                .0
                .get(&self.pin)
                .is_some_and(|e| e.grant == self.generation && e.role == self.role)
                || self.changes.changed().await.is_err()
            {
                return;
            }
        }
    }
}

pub(super) async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
    dir: &Path,
    stream: S,
    changes: Changes,
    name: &'static str,
) -> Result<(TlsStream<S>, Grant)> {
    let mut roots = RootCertStore::empty();
    for entry in changes.borrow().0.values() {
        roots.add(STANDARD.decode(&entry.certificate)?.into())?;
    }
    // Every link presents a single configured identity. Sending all issuer
    // names on each handshake would make reconnect cost scale with the fleet.
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), crypto())
        .clear_root_hint_subjects()
        .build()?;
    let mut cfg = ServerConfig::builder_with_provider(crypto())
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert(&dir.join("identity.pem"))?], key(dir)?)?;
    cfg.alpn_protocols = vec![name.as_bytes().to_vec()];
    cfg.send_tls13_tickets = 0;
    let stream = TlsAcceptor::from(Arc::new(cfg)).accept(stream).await?;
    let tls = stream.get_ref().1;
    ensure!(
        tls.alpn_protocol() == Some(name.as_bytes()),
        "unexpected transport"
    );
    let pin = digest(
        tls.peer_certificates()
            .and_then(|v| v.first())
            .context("missing certificate")?,
    );
    // Verifying a chain to a trust anchor alone would allow other leaves.
    let entry = changes
        .borrow()
        .0
        .get(&pin)
        .context("device not registered")?
        .clone();
    Ok((
        stream,
        Grant {
            pin,
            role: entry.role,
            generation: entry.grant,
            changes,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn larger_registries_keep_private_file_and_message_limits_separate() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = private_dir(&tmp.path().join("relay"))?;
        let path = dir.join("registry.json");
        let mut records = Registry::default();
        for index in 0..400 {
            records.0.insert(
                format!("{index:064x}"),
                Entry {
                    role: Role::Agent,
                    certificate: "a".repeat(600),
                    grant: Uuid::new_v4(),
                },
            );
        }
        replace(&dir, "registry.json", &records)?;
        assert!(read(&path).is_err());
        assert!(Registry::load(&dir)? == records);
        assert!(replace(&dir, "registry.json", &"a".repeat(MAX_RELAY_FILE)).is_err());
        assert!(Registry::load(&dir)? == records);
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        #[cfg(windows)]
        fs::hard_link(&path, dir.join("alias"))?;
        assert!(Registry::load(&dir).is_err());
        Ok(())
    }
}
