//! One outbound agent socket. The customer's local registry and inner TLS
//! handshake independently authenticate every assigned stream.
use super::{
    registry::{self, Role},
    *,
};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use tokio::{io::DuplexStream, sync::mpsc, task::JoinSet, time::sleep};

pub(crate) enum Incoming {
    Browser(DuplexStream, Option<String>, Option<u64>, Option<String>),
    Fleet(DuplexStream, String, FleetRoute),
    Client(DuplexStream),
    Peer(DuplexStream),
}

pub(crate) fn listen(
    route: Link,
    leases: Arc<hub::LeaseMetrics>,
    claimed: Arc<AtomicBool>,
) -> Result<mpsc::Receiver<Incoming>> {
    let dir = route.dir.clone();
    let guard = lock(&dir)?;
    let changes = registry::monitor(&dir)?;
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        let _guard = guard;
        let publish = async {
            let mut last = Vec::new();
            loop {
                if let Ok(bytes) = serde_json::to_vec(leases.as_ref())
                    && bytes != last
                    && registry::replace(&dir, "leases.json", leases.as_ref()).is_ok()
                {
                    last = bytes;
                }
                sleep(Duration::from_secs(1)).await;
            }
        };
        let connect = async {
            let mut retry = presence::Backoff::default();
            loop {
                let _ = host(&route, &dir, &tx, &changes, &leases, &mut retry).await;
                if claimed.load(Relaxed) {
                    eprintln!("Relay disconnected. Check enrollment and connectivity. Retrying.");
                    sleep(retry.next()).await;
                } else {
                    sleep(Duration::from_secs(2)).await;
                }
            }
        };
        tokio::select! {
            _ = tx.closed() => (),
            _ = publish => (),
            _ = connect => (),
        }
    });
    Ok(rx)
}

async fn host(
    route: &Link,
    dir: &Path,
    tx: &mpsc::Sender<Incoming>,
    changes: &registry::Changes,
    leases: &hub::LeaseMetrics,
    retry: &mut presence::Backoff,
) -> Result<()> {
    let interval = route.presence_seconds.interval();
    let (activity, mut conn) = timeout(SETUP, async {
        let outer = route.open(&[HOST, interval.as_secs() as u8]).await?;
        let (activity, io) = mux::Activity::track(outer);
        let conn = mux::server().handshake(io).await?;
        Ok::<_, anyhow::Error>((activity, conn))
    })
    .await??;
    eprintln!("Gateway relay connected.");
    let ping = conn.ping_pong().context("missing ping handle")?;
    let probes = probe(&activity, interval, ping, leases);
    tokio::pin!(probes);
    *retry = presence::Backoff::default();
    // Dropping the connection aborts all associated handshakes and pipes.
    let mut streams = JoinSet::new();
    loop {
        tokio::select! {
            result = &mut probes => return result,
            Some(_) = streams.join_next() => (),
            request = conn.accept() => {
                let (request, mut reply) = request.context("relay closed")??;
                if streams.len() >= mux::LIMIT {
                    reply.send_reset(h2::Reason::REFUSED_STREAM);
                    continue;
                }
                // Read only the authenticated managed relay's metadata, never
                // an identity supplied inside the client's byte stream.
                let owner = request.headers().get("symbiote-owner-until")
                    .and_then(|h|h.to_str().ok()).and_then(|s|s.parse().ok());
                let principal = request.headers().get("symbiote-account-v2")
                    .and_then(|h|h.to_str().ok()).map(str::to_owned);
                let confirm_key = request.headers().get("symbiote-confirm-key")
                    .and_then(|h| h.to_str().ok())
                    .filter(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_owned);
                let fleet = request.headers().get("symbiote-fleet")
                    .and_then(|h|h.to_str().ok()).and_then(FleetRoute::parse)
                    .filter(|_| matches!(route.via, Via::Nexus));
                if let Ok((stream, pin)) = mux::Stream::accept(request, reply) {
                    let (dir, changes, tx) = (dir.to_owned(), changes.clone(), tx.clone());
                    let browser = pin == mux::BROWSER && matches!(route.via, Via::Nexus);
                    streams.spawn(async move {
                        if browser {
                            let (mut pipe, socket) = tokio::io::duplex(MAX_FRAME);
                            if tx.try_send(Incoming::Browser(socket,principal,owner,confirm_key)).is_ok() {
                                let mut stream = stream;
                                let _ = tokio::io::copy_bidirectional(&mut stream, &mut pipe).await;
                            }
                            return;
                        }
                        if let Some(role) = fleet {
                            let (mut pipe, socket) = tokio::io::duplex(MAX_FRAME);
                            if tx.try_send(Incoming::Fleet(socket, pin, role)).is_ok() {
                                let mut stream = stream;
                                let _ = tokio::io::copy_bidirectional(&mut stream, &mut pipe).await;
                            }
                            return;
                        }
                        let _ = serve_stream(&dir, changes, tx, stream, pin).await;
                    });
                }
            }
        }
    }
}

async fn probe(
    activity: &mux::Activity,
    interval: Duration,
    mut ping: h2::PingPong,
    leases: &hub::LeaseMetrics,
) -> Result<()> {
    loop {
        activity.quiet(interval).await;
        timeout(presence::GRACE, ping.ping(h2::Ping::opaque())).await??;
        leases.agent_probes.fetch_add(1, Relaxed);
    }
}

async fn serve_stream(
    dir: &Path,
    changes: registry::Changes,
    tx: mpsc::Sender<Incoming>,
    stream: mux::Stream,
    pin: String,
) -> Result<()> {
    let (mut tunnel, mut grant) =
        timeout(SETUP, registry::accept(dir, stream, changes, DEVICE)).await??;
    ensure!(grant.pin == pin, "assignment mismatch");
    let (mut pipe, socket) = tokio::io::duplex(MAX_FRAME);
    let incoming = match grant.role {
        Role::Client => Incoming::Client(socket),
        Role::Peer => Incoming::Peer(socket),
        _ => bail!("invalid application role"),
    };
    // Closing just this pipe triggers normal hub cleanup and reconciliation.
    tokio::select! {
        biased;
        _ = grant.revoked() => (),
        _ = async {
            if tx.try_send(incoming).is_ok() {
                let _ = tokio::io::copy_bidirectional(&mut tunnel, &mut pipe).await;
            }
        } => (),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_quiet_agent_probes_and_expires_a_silent_relay() -> Result<()> {
        let (agent, relay) = tokio::io::duplex(MAX_FRAME);
        let (activity, agent) = mux::Activity::track(agent);
        let (mut conn, (_sender, mut driver)) = tokio::try_join!(
            mux::server().handshake::<_, bytes::Bytes>(agent),
            mux::client().handshake::<_, bytes::Bytes>(relay)
        )?;
        let ping = conn.ping_pong().unwrap();
        let interval = Cadence::relay_default().interval();
        let leases = hub::LeaseMetrics::default();
        let start = tokio::time::Instant::now();
        let probe = probe(&activity, interval, ping, &leases);
        tokio::pin!(probe);
        // After the first reply keep the transport open but stop driving
        // the relay to simulate silent loss.
        tokio::select! {
            _ = &mut driver => panic!("connection closed"),
            _ = conn.accept() => panic!("unexpected assignment"),
            _ = &mut probe => panic!("early probe failure"),
            _ = sleep(interval + TICK) => (),
        }
        assert_eq!(leases.agent_probes.load(Relaxed), 1);
        tokio::select! {
            _ = conn.accept() => panic!("unexpected assignment"),
            result = &mut probe => assert!(result.is_err()),
        }
        assert_eq!(start.elapsed(), 2 * interval + presence::GRACE);
        Ok(())
    }

    #[tokio::test]
    async fn each_assignment_must_match_its_inner_device_gateway_and_role() -> Result<()> {
        let root = tempfile::tempdir()?;
        let agent = private_dir(&root.path().join("agent"))?;
        let west = private_dir(&root.path().join("west"))?;
        let peer = private_dir(&root.path().join("peer"))?;
        let client = private_dir(&root.path().join("client"))?;
        let unknown = private_dir(&root.path().join("unknown"))?;
        for dir in [&agent, &west, &peer, &client, &unknown] {
            identity(dir, DEVICE)?;
        }
        let pin = |dir: &Path| -> Result<String> { Ok(digest(cert(&dir.join("identity.pem"))?)) };
        for (dir, role) in [(&peer, "peer"), (&client, "client")] {
            registry::admin(
                &agent,
                "relay-allow",
                &[role, dir.join("identity.pem").to_str().unwrap(), &pin(dir)?],
            )?;
        }
        let (sender, mut incoming) = mux::fixture().await?;
        let (tx, mut app) = mpsc::channel(4);
        let changes = registry::monitor(&agent)?;
        let mut tasks = JoinSet::new();
        timeout(SETUP, async {
            // A cooperating relay can claim a different device or route a
            // west-bound request here. Neither may yield an application pipe.
            for (device, destination, claimed) in [
                (&peer, &agent, &client),
                (&client, &west, &client),
                (&unknown, &agent, &unknown),
                (&peer, &agent, &peer),
                (&client, &agent, &client),
            ] {
                fs::copy(destination.join("identity.pem"), device.join("agent.pem"))?;
                let target = Destination::load(device, "agent.pem", pin(destination)?, DEVICE)?;
                let io = mux::Stream::open(sender.clone(), &pin(claimed)?).await?;
                let (stream, assigned) = incoming.recv().await.unwrap();
                let (dir, changes, tx) = (agent.clone(), changes.clone(), tx.clone());
                tasks.spawn(async move { serve_stream(&dir, changes, tx, stream, assigned).await });
                let channel = target.connect(io).await;
                if device != claimed || destination != &agent || device == &unknown {
                    assert!(tasks.join_next().await.unwrap()?.is_err());
                    assert!(app.try_recv().is_err());
                    continue;
                }
                let mut channel = channel?;
                let mut socket = match app.recv().await.unwrap() {
                    Incoming::Peer(socket) if device == &peer => socket,
                    Incoming::Client(socket) if device == &client => socket,
                    _ => panic!("incorrect application channel"),
                };
                channel.write_u8(42).await?;
                channel.flush().await?;
                assert_eq!(socket.read_u8().await?, 42);
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}
