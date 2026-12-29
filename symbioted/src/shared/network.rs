//! Network selection is explicit in new state. A missing field in an older
//! gateway, policy or pairing code always retains the Tailscale restriction.
use super::*;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Network {
    Local,
    Lan,
    Nexus,
    #[default]
    Tailscale,
}

impl Network {
    pub(super) fn validate(self, ip: Ipv4Addr) -> Result<()> {
        match self {
            Self::Local | Self::Nexus => ensure!(ip == Ipv4Addr::LOCALHOST, "expected loopback"),
            Self::Lan => ensure!(ip.is_private(), "expected a private LAN IPv4 address"),
            Self::Tailscale => tailnet(ip)?,
        }
        Ok(())
    }
}

pub fn private_ip(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || Network::Lan.validate(ip).is_ok() || Network::Tailscale.validate(ip).is_ok()
}

#[cfg(feature = "gateway")]
pub fn local_origin(url: &reqwest::Url) -> bool {
    url.scheme() == "http"
        && url.domain().is_some_and(|host| {
            host == "localhost"
                || host.strip_suffix(".localhost").is_some_and(|s| {
                    !s.is_empty()
                        && s.len() <= 63
                        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
        })
}

#[cfg(feature = "gateway")]
// Bind the browser's cookie and passkey namespace to a specific approved
// gateway. A different paired gateway cannot claim the same localhost name.
pub(super) fn browser_origin(agent: &str, port: u16) -> Result<String> {
    ensure!(
        agent.len() == 64 && agent.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid gateway fingerprint"
    );
    Ok(format!("http://sym-{}.localhost:{port}", &agent[..32]))
}

#[cfg(feature = "gateway")]
pub(super) fn chat_port(origin: &str, network: Network) -> Result<u16> {
    let url = reqwest::Url::parse(origin)?;
    let port = url.port_or_known_default().context("missing chat port")?;
    ensure!(
        port != 0 && url.origin().ascii_serialization() == origin && url.domain().is_some(),
        "expected canonical chat origin"
    );
    if network == Network::Tailscale {
        ensure!(url.scheme() == "https", "expected HTTPS origin");
    } else {
        ensure!(local_origin(&url), "expected localhost chat origin");
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_ranges_do_not_overlap_or_admit_public_peers() {
        for (ip, modes) in [
            ("127.0.0.1", vec![Network::Local, Network::Nexus]),
            ("10.0.0.3", vec![Network::Lan]),
            ("172.31.255.1", vec![Network::Lan]),
            ("192.168.2.1", vec![Network::Lan]),
            ("100.127.0.1", vec![Network::Tailscale]),
            ("100.128.0.1", vec![]),
            ("172.32.0.1", vec![]),
            ("0.0.0.0", vec![]),
            ("169.254.1.1", vec![]),
            ("224.0.0.1", vec![]),
            ("8.8.8.8", vec![]),
        ] {
            for mode in [
                Network::Local,
                Network::Nexus,
                Network::Lan,
                Network::Tailscale,
            ] {
                assert_eq!(
                    mode.validate(ip.parse().unwrap()).is_ok(),
                    modes.contains(&mode),
                    "{ip} {mode:?}"
                );
            }
        }
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn cleartext_chat_never_uses_a_network_origin() {
        for origin in [
            "http://localhost.example",
            "http://10.2.3.4",
            "http://a.localhost:0",
            "http://user@localhost",
            "http://localhost/path",
            "https://example.com",
        ] {
            assert!(chat_port(origin, Network::Nexus).is_err());
        }
        assert!(chat_port("http://localhost:8080", Network::Tailscale).is_err());
        assert_eq!(
            chat_port("http://sym-test.localhost:8123", Network::Lan).unwrap(),
            8123
        );
    }
}
