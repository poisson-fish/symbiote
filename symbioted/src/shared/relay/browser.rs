//! A paired desktop presents the gateway's exact loopback origin locally.
//! Only an authenticated customer stream ever carries HTTP off the machine.
use super::*;
use tokio::{net::TcpListener, sync::Semaphore};

pub(in crate::shared) async fn lan(
    listener: TcpListener,
    dir: PathBuf,
    router: axum::Router,
) -> Result<()> {
    let changes = registry::monitor(&dir)?;
    let slots = Arc::new(Semaphore::new(32));
    loop {
        let (tcp, addr) = listener.accept().await?;
        let std::net::IpAddr::V4(ip) = addr.ip() else {
            continue;
        };
        if !ip.is_private() {
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (dir, changes, router) = (dir.clone(), changes.clone(), router.clone());
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(Ok((stream, mut grant))) =
                timeout(SETUP, registry::accept(&dir, tcp, changes, DEVICE)).await
            else {
                return;
            };
            if grant.role == registry::Role::Client {
                tokio::select! {
                    biased;
                    _ = grant.revoked() => (),
                    _ = api::serve_http(stream, router) => (),
                }
            }
        });
    }
}

enum Route {
    Nexus(Link),
    Lan(SocketAddrV4, Destination),
}

impl Route {
    async fn connect(&self) -> Result<Box<dyn Transport>> {
        match self {
            Self::Nexus(link) => Ok(Box::new(link.dial().await?)),
            Self::Lan(address, agent) => {
                let tcp = TcpStream::connect(address).await?;
                tcp.set_nodelay(true)?;
                Ok(Box::new(agent.connect(tcp).await?))
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::shared) struct Browser {
    pub network: Network,
    pub origin: String,
    pub ip: Ipv4Addr,
    pub agent: String,
}

impl Browser {
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&read(&dir.join("browser.json"))?)?)
    }

    pub fn validate(&self) -> Result<u16> {
        ensure!(
            matches!(self.network, Network::Lan | Network::Nexus),
            "expected LAN or Nexus"
        );
        self.network.validate(self.ip)?;
        let port = network::chat_port(&self.origin, self.network)?;
        ensure!(
            self.origin == network::browser_origin(&self.agent, port)?,
            "chat origin does not match gateway identity"
        );
        Ok(port)
    }

    pub async fn serve(self, dir: &Path) -> Result<()> {
        let _guard = lock(dir)?;
        let port = self.validate()?;
        let route = Arc::new(match self.network {
            Network::Nexus => {
                let link = Link::managed(dir, false)?;
                ensure!(
                    link.agent.as_ref().is_some_and(|a| a.pin == self.agent),
                    "wrong gateway"
                );
                Route::Nexus(link)
            }
            Network::Lan => Route::Lan(
                SocketAddrV4::new(self.ip, port),
                Destination::load(&dir.join("link"), "agent.pem", self.agent, DEVICE)?,
            ),
            _ => bail!("unsupported browser route"),
        });
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        println!("Open chat on this computer: {}", self.origin);
        let slots = Arc::new(Semaphore::new(16));
        loop {
            let (mut local, addr) = listener.accept().await?;
            if !addr.ip().is_loopback() {
                continue;
            }
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let route = route.clone();
            tokio::spawn(async move {
                let _slot = slot;
                if let Ok(Ok(mut remote)) = timeout(SETUP, route.connect()).await {
                    let _ = timeout(
                        Duration::from_secs(100),
                        tokio::io::copy_bidirectional(&mut local, &mut remote),
                    )
                    .await;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paired_gateway_cannot_choose_another_gateways_chat_origin() -> Result<()> {
        let mut browser = Browser {
            network: Network::Nexus,
            ip: Ipv4Addr::LOCALHOST,
            origin: network::browser_origin(&"a".repeat(64), 12345)?,
            agent: "b".repeat(64),
        };
        assert!(browser.validate().is_err());
        browser.origin = network::browser_origin(&browser.agent, 12345)?;
        assert_eq!(browser.validate()?, 12345);
        browser.network = Network::Lan;
        assert!(browser.validate().is_err());
        browser.ip = "192.168.0.2".parse()?;
        assert_eq!(browser.validate()?, 12345);
        Ok(())
    }
}
