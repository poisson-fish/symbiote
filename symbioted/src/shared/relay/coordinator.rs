//! Bounded rendezvous. No target names, addresses or ports come from the
//! wire. The authenticated device's registry entry selects its sole agent.
use super::{
    registry::{self, Grant, Role},
    *,
};
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{
        Mutex,
        atomic::{
            AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::ReadBuf,
    net::TcpListener,
    sync::{Semaphore, mpsc},
    task::JoinSet,
};
use tokio_rustls::server::TlsStream;

// 100 gateways, two devices each and room for terminal or replacement sockets.
const SOCKET_LIMIT: usize = 512;
type Socket = TlsStream<Meter>;
enum Operation {
    Discover,
    Dial,
    Host(Cadence),
}

struct Caller {
    stream: Socket,
    grant: Grant,
    _slot: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Default)]
struct State {
    hosts: Mutex<HashMap<String, mpsc::Sender<Caller>>>,
    stats: Arc<Stats>,
}

#[derive(Default)]
struct Bytes {
    inbound: AtomicU64,
    outbound: AtomicU64,
}

impl Bytes {
    fn snapshot(&self) -> (u64, u64) {
        // For forwarded bytes, observe the read preceding each published write.
        let sent = self.outbound.load(Acquire);
        (self.inbound.load(Relaxed), sent)
    }
}

#[derive(Default)]
struct Stats {
    connections: AtomicU64,
    disconnects: AtomicU64,
    registrations: AtomicU64,
    live: Mutex<HashMap<u64, Live>>,
    discovery_queries: AtomicU64,
    circuits: AtomicU64,
    setup: Bytes,
    idle: Bytes,
    traffic: Bytes,
    relayed: Bytes,
}

struct Live {
    bytes: Arc<Bytes>,
    previous: (u64, u64),
}

// The serial is local to this process. It is neither an on-wire stream ID
// nor a user identity. A stream exiting on any path retires its live sample.
struct Circuit<'a> {
    stats: &'a Stats,
    serial: u64,
    bytes: Arc<Bytes>,
}

impl Drop for Circuit<'_> {
    fn drop(&mut self) {
        self.stats.live.lock().unwrap().remove(&self.serial);
    }
}

impl Stats {
    fn circuit(&self) -> Circuit<'_> {
        let serial = self.circuits.fetch_add(1, Relaxed) + 1;
        let bytes = Arc::new(Bytes::default());
        self.live.lock().unwrap().insert(
            serial,
            Live {
                bytes: bytes.clone(),
                previous: (0, 0),
            },
        );
        Circuit {
            stats: self,
            serial,
            bytes,
        }
    }

    fn streams(&self) -> serde_json::Value {
        let mut live = self.live.lock().unwrap();
        let mut streams = serde_json::Map::new();
        for (serial, entry) in live.iter_mut() {
            let (inbound, outbound) = entry.bytes.snapshot();
            streams.insert(
                serial.to_string(),
                serde_json::json!({
                    "inbound_bytes": inbound,
                    "outbound_bytes": outbound,
                    "inbound_delta": inbound - entry.previous.0,
                    "outbound_delta": outbound - entry.previous.1,
                }),
            );
            entry.previous = (inbound, outbound);
        }
        streams.into()
    }

    // Derive aggregate byte counts from the same samples as the directional
    // fields. Stream bytes are inside outer TLS, never another socket bucket.
    fn snapshot(&self) -> serde_json::Value {
        let (setup_in, setup_out) = self.setup.snapshot();
        let (idle_in, idle_out) = self.idle.snapshot();
        let (traffic_in, traffic_out) = self.traffic.snapshot();
        let (relayed_in, relayed_out) = self.relayed.snapshot();
        serde_json::json!({
            "connections": self.connections,
            "disconnects": self.disconnects,
            "registrations": self.registrations,
            "streams": self.streams(),
            "discovery_queries": self.discovery_queries,
            "circuits": self.circuits,
            "inbound_bytes": setup_in + idle_in + traffic_in,
            "outbound_bytes": setup_out + idle_out + traffic_out,
            "setup_inbound_bytes": setup_in,
            "setup_outbound_bytes": setup_out,
            "setup_bytes": setup_in + setup_out,
            "idle_inbound_bytes": idle_in,
            "idle_outbound_bytes": idle_out,
            "idle_bytes": idle_in + idle_out,
            "traffic_inbound_bytes": traffic_in,
            "traffic_outbound_bytes": traffic_out,
            "traffic_bytes": traffic_in + traffic_out,
            "relayed_inbound_bytes": relayed_in,
            "relayed_outbound_bytes": relayed_out,
            "relayed_bytes": relayed_out,
        })
    }
}

// Count TCP payload (including outer TLS overhead) without inspecting it.
// A shared connection may carry several streams and control frames in
// one record. Its socket counts are never charged to a particular stream.
enum Bucket {
    Setup,
    Host(Arc<Semaphore>),
    Traffic,
}

struct Meter {
    socket: TcpStream,
    stats: Arc<Stats>,
    bucket: Bucket,
}

impl Meter {
    fn counts(&self) -> &Bytes {
        match &self.bucket {
            Bucket::Setup => &self.stats.setup,
            Bucket::Host(slots) if slots.available_permits() == mux::LIMIT => &self.stats.idle,
            _ => &self.stats.traffic,
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        // Include failed handshakes, revocation, timeout and EOF alike.
        self.stats.disconnects.fetch_add(1, Relaxed);
    }
}

impl AsyncRead for Meter {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.socket).poll_read(cx, buf);
        let n = buf.filled().len() - before;
        if n != 0 {
            self.counts().inbound.fetch_add(n as u64, Relaxed);
        }
        result
    }
}
impl AsyncWrite for Meter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.socket).poll_write(cx, data);
        if let Poll::Ready(Ok(n)) = result {
            self.counts().outbound.fetch_add(n as u64, Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

pub(super) async fn serve(dir: &Path, address: SocketAddrV4) -> Result<()> {
    let _lock = lock(dir)?;
    let changes = registry::monitor(dir)?;
    let listener = TcpListener::bind(address).await?;
    let slots = Arc::new(Semaphore::new(SOCKET_LIMIT));
    let state = Arc::new(State::default());
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = sample.tick() => {
                registry::replace(dir, "metrics.json", &state.stats.snapshot())?;
                state.hosts.lock().unwrap().retain(|_, tx| !tx.is_closed());
            }
            result = listener.accept() => {
                let (socket, _) = result?;
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                socket.set_nodelay(true)?;
                state.stats.connections.fetch_add(1, Relaxed);
                let meter = Meter { socket, stats: state.stats.clone(), bucket: Bucket::Setup };
                let (dir, state, changes) = (dir.to_owned(), state.clone(), changes.clone());
                tokio::spawn(async move {
                    let setup = async {
                        let (mut stream, grant) = registry::accept(&dir, meter, changes, COORDINATOR).await?;
                        let op = match stream.read_u8().await? {
                            DISCOVER => Operation::Discover,
                            DIAL => Operation::Dial,
                            HOST => Operation::Host(Cadence::try_from(stream.read_u8().await?)?),
                            _ => bail!("unknown operation"),
                        };
                        Ok::<_, anyhow::Error>((op, Caller {stream, grant, _slot: slot}))
                    };
                    if let Ok(Ok((op, caller))) = timeout(SETUP, setup).await {
                        // Peer input, certificate errors and stream contents never enter logs.
                        let _ = state.route(op, caller).await;
                    }
                });
            }
        }
    }
}

impl State {
    fn destination(&self, agent: &str) -> Option<mpsc::Sender<Caller>> {
        self.hosts
            .lock()
            .unwrap()
            .get(agent)
            .filter(|tx| !tx.is_closed())
            .cloned()
    }

    async fn route(&self, op: Operation, mut caller: Caller) -> Result<()> {
        match (op, &caller.grant.role) {
            (Operation::Discover, Role::Device { agent }) => {
                self.stats.discovery_queries.fetch_add(1, Relaxed);
                let online = self.destination(agent).is_some();
                timeout(SETUP, async {
                    caller.stream.write_all(agent.as_bytes()).await?;
                    caller.stream.write_u8(u8::from(online)).await?;
                    caller.stream.shutdown().await
                })
                .await??;
            }
            (Operation::Dial, Role::Device { agent }) => {
                self.destination(agent)
                    .context("offline")?
                    .try_send(caller)
                    .map_err(|_| anyhow::anyhow!("gateway unavailable"))?;
            }
            (Operation::Host(cadence), Role::Agent) => {
                let pin = caller.grant.pin.clone();
                tokio::select! {
                    biased;
                    _ = caller.grant.revoked() => (),
                    result = self.host(caller.stream, &pin, cadence) => result?,
                }
            }
            _ => bail!("operation unavailable"),
        }
        Ok(())
    }

    async fn host(&self, mut socket: Socket, pin: &str, cadence: Cadence) -> Result<()> {
        let slots = Arc::new(Semaphore::new(mux::LIMIT));
        socket.get_mut().0.bucket = Bucket::Host(slots.clone());
        let (activity, io) = mux::Activity::track(socket);
        let (sender, mut connection) = timeout(SETUP, mux::client().handshake(io)).await??;
        let (tx, mut rx) = mpsc::channel(8);
        {
            let mut hosts = self.hosts.lock().unwrap();
            ensure!(
                hosts.get(pin).is_none_or(|old| old.is_closed()),
                "duplicate agent"
            );
            hosts.insert(pin.to_owned(), tx);
        }
        self.stats.registrations.fetch_add(1, Relaxed);
        // This task owns every child on this connection. Losing the host
        // retires the whole set, never carrying assignments across reconnects.
        let mut streams = JoinSet::new();
        loop {
            tokio::select! {
                _ = activity.quiet(cadence.interval() + presence::GRACE) => bail!("stale agent"),
                result = &mut connection => return Ok(result?),
                Some(_) = streams.join_next() => (),
                Some(mut caller) = rx.recv() => {
                    let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                    let (stats, sender) = (self.stats.clone(), sender.clone());
                    streams.spawn(async move {
                        let pin = caller.grant.pin.clone();
                        let _slot = slot;
                        tokio::select! {
                            biased;
                            _ = caller.grant.revoked() => (),
                            _ = stats.pair(sender, &pin, caller.stream) => (),
                        }
                    });
                }
            }
        }
    }
}

impl Stats {
    async fn pair(&self, sender: mux::Sender, pin: &str, mut device: Socket) -> Result<()> {
        let stream = timeout(SETUP, async {
            let stream = mux::Stream::open(sender, pin).await?;
            device.write_u8(READY).await?;
            device.flush().await?;
            Ok::<_, anyhow::Error>(stream)
        })
        .await??;
        device.get_mut().0.bucket = Bucket::Traffic;
        self.circuit().bridge(stream, device).await
    }
}

impl Circuit<'_> {
    async fn bridge(
        &self,
        stream: mux::Stream,
        device: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<()> {
        let (ar, aw) = tokio::io::split(stream);
        let (cr, cw) = tokio::io::split(device);
        tokio::select! {
            result = self.forward(ar, cw) => result,
            result = self.forward(cr, aw) => result,
        }
    }

    async fn forward(
        &self,
        mut input: impl AsyncRead + Unpin,
        mut output: impl AsyncWrite + Unpin,
    ) -> Result<()> {
        let mut buffer = vec![0; 16384];
        loop {
            let n = timeout(Cadence::stream_timeout(), input.read(&mut buffer)).await??;
            if n == 0 {
                return Ok(());
            }
            self.stats.relayed.inbound.fetch_add(n as u64, Relaxed);
            self.bytes.inbound.fetch_add(n as u64, Relaxed);
            // Account for every accepted prefix even if a later write fails,
            // times out, or is cancelled by EOF in the opposite direction.
            timeout(SETUP, async {
                let mut remaining = &buffer[..n];
                while !remaining.is_empty() {
                    let written = output.write(remaining).await?;
                    ensure!(written != 0, "relay write stalled");
                    self.stats
                        .relayed
                        .outbound
                        .fetch_add(written as u64, Release);
                    self.bytes.outbound.fetch_add(written as u64, Release);
                    remaining = &remaining[written..];
                }
                output.flush().await?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn forwarding_survives_quiet_probes_but_bounds_silent_streams() -> Result<()> {
        let stats = Stats::default();
        let circuit = stats.circuit();
        let (mut peer, reader) = tokio::io::duplex(1);
        let (writer, mut agent) = tokio::io::duplex(1);
        let interval = Cadence::relay_default().interval();
        let check = async {
            for byte in [1, 2] {
                tokio::time::sleep(interval).await;
                peer.write_u8(byte).await?;
                assert_eq!(agent.read_u8().await?, byte);
            }
            Ok::<_, anyhow::Error>(())
        };
        let copy = circuit.forward(reader, writer);
        tokio::pin!(copy);
        tokio::select! {
            result = &mut copy => panic!("premature close: {result:?}"),
            result = check => result?,
        }
        let last = tokio::time::Instant::now();
        assert!(copy.await.unwrap_err().is::<tokio::time::error::Elapsed>());
        assert_eq!(last.elapsed(), Cadence::stream_timeout());
        Ok(())
    }

    #[tokio::test]
    async fn interleaved_owners_get_only_their_stream_deltas() -> Result<()> {
        let (sender, mut incoming) = mux::fixture().await?;
        let stats = Stats::default();
        let a = stats.circuit();
        let b = stats.circuit();
        // These labels exist only in the fixture. No owner claim comes
        // from the peer and no device pin is exported in the sample.
        let alice = a.serial.to_string();
        let bob = b.serial.to_string();
        let (mut one, left) = tokio::io::duplex(1024);
        let (mut two, right) = tokio::io::duplex(1024);
        let first = mux::Stream::open(sender.clone(), &"a".repeat(64)).await?;
        let second = mux::Stream::open(sender, &"b".repeat(64)).await?;
        let (mut agent_a, pin_a) = incoming.recv().await.unwrap();
        let (mut agent_b, pin_b) = incoming.recv().await.unwrap();
        assert_eq!(pin_a, "a".repeat(64));
        assert_eq!(pin_b, "b".repeat(64));

        let exchange = async {
            one.write_all(&[1; 1000]).await?;
            two.write_all(&[2; 600]).await?;
            let mut buf = [0; 1000];
            agent_b.read_exact(&mut buf[..600]).await?;
            assert_eq!(buf[..600], [2; 600]);
            agent_a.read_exact(&mut buf).await?;
            assert_eq!(buf, [1; 1000]);
            let first = stats.snapshot();
            assert_eq!(first["streams"][&alice]["inbound_delta"], 1000);
            assert_eq!(first["streams"][&bob]["outbound_delta"], 600);
            assert!(!first.to_string().contains(&pin_a));
            agent_b.write_all(&[3; 80]).await?;
            agent_a.write_all(&[4; 200]).await?;
            one.read_exact(&mut buf[..200]).await?;
            assert_eq!(buf[..200], [4; 200]);
            two.read_exact(&mut buf[..80]).await?;
            assert_eq!(buf[..80], [3; 80]);
            let second = stats.snapshot();
            for direction in ["inbound", "outbound"] {
                let delta = format!("{direction}_delta");
                assert_eq!(second["streams"][&alice][&delta], 200);
                assert_eq!(second["streams"][&bob][&delta], 80);
                assert_eq!(second[format!("relayed_{direction}_bytes")], 1880);
                assert_eq!(second[format!("{direction}_bytes")], 0);
            }
            assert_eq!(stats.snapshot()["streams"][&alice]["inbound_delta"], 0);
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            _ = a.bridge(first, left) => panic!("lost first stream"),
            _ = b.bridge(second, right) => panic!("lost second stream"),
            result = timeout(SETUP, exchange) => result??,
        }
        drop(b);
        let sample = stats.snapshot();
        assert!(sample["streams"].get(&bob).is_none());
        assert_eq!(sample["streams"][&alice]["inbound_bytes"], 1200);
        assert_eq!(sample["relayed_bytes"], 1880);
        Ok(())
    }

    #[tokio::test]
    async fn both_legs_count_once_and_exclude_socket_overhead() -> Result<()> {
        let stats = Stats::default();
        let circuit = stats.circuit();
        let request = [0; 1000];
        let reply = [1; 200];
        let (a, b) = tokio::join!(
            circuit.forward(&request[..], tokio::io::sink()),
            circuit.forward(&reply[..], tokio::io::sink())
        );
        a?;
        b?;
        let sample = stats.snapshot();
        assert_eq!(sample["relayed_inbound_bytes"], 1200);
        assert_eq!(sample["relayed_outbound_bytes"], 1200);
        assert_eq!(sample["relayed_bytes"], 1200);
        assert_eq!(sample["inbound_bytes"], 0);
        assert_eq!(sample["outbound_bytes"], 0);
        Ok(())
    }

    #[tokio::test]
    async fn failed_streams_keep_their_successful_prefixes() -> Result<()> {
        let stats = Stats::default();
        let alice = stats.circuit();
        alice.forward(&[1; 1000][..], tokio::io::sink()).await?;
        alice.forward(&[2; 200][..], tokio::io::sink()).await?;
        let bob = stats.circuit();
        let shared = stats.circuit();
        // Fixed-capacity writers accept only a prefix before returning zero.
        for (owner, input, capacity) in [(&bob, 600, 500), (&shared, 100, 80)] {
            let mut space = vec![0; capacity];
            let output = std::io::Cursor::new(space.as_mut_slice());
            assert!(owner.forward(&vec![1; input][..], output).await.is_err());
            assert_eq!(space, vec![1; capacity]);
        }
        let sample = stats.snapshot();
        for (owner, received, sent) in [(&alice, 1200, 1200), (&bob, 600, 500), (&shared, 100, 80)]
        {
            let stream = &sample["streams"][owner.serial.to_string()];
            assert_eq!(stream["inbound_delta"], received);
            assert_eq!(stream["outbound_delta"], sent);
        }
        assert_eq!(sample["relayed_inbound_bytes"], 1900);
        assert_eq!(sample["relayed_outbound_bytes"], 1780);
        assert_eq!(sample["relayed_bytes"], 1780);
        Ok(())
    }
}
