//! The relay opens one HTTP/2 request per device on the outbound agent
//! connection. Managed browser streams can also identify the authenticated
//! account. DATA carries a fresh inner TLS session.
use super::*;
use bytes::Bytes;
use h2::{RecvStream, SendStream};
use hyper::http::{Request, Response};
use std::{
    io,
    pin::Pin,
    sync::Mutex,
    task::{Context as TaskContext, Poll, ready},
};
use tokio::{io::ReadBuf, time::Instant};
use tokio_util::io::InspectReader;

pub(super) const LIMIT: usize = 64;
const WINDOW: u32 = 64 * 1024;
const FRAME: usize = 16 * 1024;
const PATH: &str = "/link";
pub(super) const BROWSER: &str = "browser-v1";
// The authenticated coordinator assigns this role before the inner TLS
// handshake. A request body can never change which service accepts it.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FleetRoute {
    Provider,
    Inspection,
    Session,
}

#[allow(dead_code)]
impl FleetRoute {
    pub(crate) fn header(self) -> &'static str {
        match self {
            Self::Provider => "1",
            Self::Inspection => "inspection",
            Self::Session => "session",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        [Self::Provider, Self::Inspection, Self::Session]
            .into_iter()
            .find(|r| r.header() == value)
    }
}

const PIN: &str = "symbiote-device";

pub(super) type Sender = h2::client::SendRequest<Bytes>;

pub(super) fn client() -> h2::client::Builder {
    let mut b = h2::client::Builder::new();
    b.enable_push(false)
        .initial_max_send_streams(LIMIT)
        .initial_window_size(WINDOW)
        .initial_connection_window_size(WINDOW * LIMIT as u32)
        .max_send_buffer_size(WINDOW as usize)
        .max_header_list_size(1024);
    b
}

pub(super) fn server() -> h2::server::Builder {
    let mut b = h2::server::Builder::new();
    b.max_concurrent_streams(LIMIT as u32)
        .initial_window_size(WINDOW)
        .initial_connection_window_size(WINDOW * LIMIT as u32)
        .max_send_buffer_size(WINDOW as usize)
        .max_header_list_size(1024);
    b
}

// Observe authenticated outer traffic only. The activity of another stream
// must never reset an individual role's presence, deadline or execution lease.
#[derive(Clone)]
pub(super) struct Activity(Arc<Mutex<Instant>>);

impl Activity {
    pub fn track<T: AsyncRead + AsyncWrite + Unpin>(
        io: T,
    ) -> (Self, impl AsyncRead + AsyncWrite + Unpin) {
        let last = Arc::new(Mutex::new(Instant::now()));
        let activity = Self(last.clone());
        (
            activity,
            InspectReader::new(io, move |data| {
                if !data.is_empty() {
                    *last.lock().unwrap() = Instant::now();
                }
            }),
        )
    }

    pub async fn quiet(&self, period: Duration) {
        loop {
            let due = *self.0.lock().unwrap() + period;
            if Instant::now() >= due {
                return;
            }
            tokio::time::sleep_until(due).await;
        }
    }
}

pub(super) struct Stream {
    recv: RecvStream,
    send: SendStream<Bytes>,
    pending: Bytes,
    finished: bool,
}

impl Stream {
    fn new(recv: RecvStream, send: SendStream<Bytes>) -> Self {
        Self {
            recv,
            send,
            pending: Bytes::new(),
            finished: false,
        }
    }

    pub async fn open(sender: Sender, pin: &str) -> Result<Self> {
        Self::open_inner(sender, pin, None, None, None, None).await
    }

    #[allow(dead_code)]
    pub(super) async fn open_fleet(sender: Sender, pin: &str, route: FleetRoute) -> Result<Self> {
        Self::open_inner(sender, pin, None, None, None, Some(route)).await
    }

    #[allow(dead_code)]
    pub(super) async fn open_as(
        sender: Sender,
        pin: &str,
        principal: Option<&str>,
        owner_until: Option<i64>,
        confirm_key: &str,
    ) -> Result<Self> {
        Self::open_inner(sender, pin, principal, owner_until, Some(confirm_key), None).await
    }

    async fn open_inner(
        sender: Sender,
        pin: &str,
        principal: Option<&str>,
        owner_until: Option<i64>,
        confirm_key: Option<&str>,
        fleet: Option<FleetRoute>,
    ) -> Result<Self> {
        let mut request = Request::post("https://device.symbiote.invalid/link").header(PIN, pin);
        if let Some(route) = fleet {
            ensure!(pin != BROWSER, "unexpected fleet browser pin");
            request = request.header("symbiote-fleet", route.header());
        }
        if let Some(value) = principal {
            ensure!(pin == BROWSER, "unexpected browser principal");
            // Older agents must not interpret this as a session-only grant.
            request = request.header("symbiote-account-v2", value);
            if let Some(key) = confirm_key {
                let mut value = hyper::http::HeaderValue::from_str(key)?;
                value.set_sensitive(true);
                request = request.header("symbiote-confirm-key", value);
            }
            if let Some(until) = owner_until {
                request = request.header("symbiote-owner-until", until);
            }
        }
        let request = request.body(())?;
        let (reply, send) = sender.ready().await?.send_request(request, false)?;
        let reply = reply.await?;
        ensure!(reply.status() == 200, "assignment refused");
        Ok(Self::new(reply.into_body(), send))
    }

    pub fn accept(
        request: Request<RecvStream>,
        mut reply: h2::server::SendResponse<Bytes>,
    ) -> Result<(Self, String)> {
        ensure!(
            request.method() == "POST" && request.uri().path() == PATH,
            "unexpected assignment"
        );
        let pin = request
            .headers()
            .get(PIN)
            .context("missing pin")?
            .to_str()?;
        ensure!(
            pin == BROWSER || (pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid pin"
        );
        let pin = pin.to_owned();
        let send = reply.send_response(Response::new(()), false)?;
        Ok((Self::new(request.into_body(), send), pin))
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        while self.pending.is_empty() {
            let Some(data) = ready!(self.recv.poll_data(cx)) else {
                return Poll::Ready(Ok(()));
            };
            self.pending = data.map_err(io::Error::other)?;
        }
        let n = self.pending.len().min(buf.remaining());
        // Return window credit only for bytes consumed by the reader.
        self.recv
            .flow_control()
            .release_capacity(n)
            .map_err(io::Error::other)?;
        buf.put_slice(&self.pending.split_to(n));
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        // send_data without a reservation can buffer an unbounded amount.
        let wanted = buf.len().min(FRAME);
        self.send.reserve_capacity(wanted);
        if self.send.capacity() == 0 {
            ready!(self.send.poll_capacity(cx))
                .ok_or(io::ErrorKind::BrokenPipe)?
                .map_err(io::Error::other)?;
        }
        let n = wanted.min(self.send.capacity());
        self.send
            .send_data(Bytes::copy_from_slice(&buf[..n]), false)
            .map_err(io::Error::other)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        // The connection driver owns all accepted DATA and its socket flush.
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        if !self.finished {
            self.send
                .send_data(Bytes::new(), true)
                .map_err(io::Error::other)?;
            self.finished = true;
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
pub(super) async fn fixture() -> Result<(Sender, tokio::sync::mpsc::Receiver<(Stream, String)>)> {
    let (relay, agent) = tokio::io::duplex(FRAME);
    let (tx, rx) = tokio::sync::mpsc::channel(LIMIT);
    tokio::spawn(async move {
        let mut conn = server().handshake(agent).await.unwrap();
        while let Some(Ok((request, reply))) = conn.accept().await {
            // A queued opener may already have been cancelled at the limit.
            if let Ok(stream) = Stream::accept(request, reply) {
                tx.try_send(stream).unwrap();
            }
        }
    });
    let (sender, conn) = client().handshake(relay).await?;
    tokio::spawn(conn);
    Ok((sender, rx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stalled_stream_has_bounded_credit_and_does_not_block_reset_or_data() -> Result<()> {
        let (sender, mut incoming) = fixture().await?;
        let pin = "a".repeat(64);
        let mut held = Vec::new();
        for _ in 0..LIMIT {
            let stream = Stream::open(sender.clone(), &pin).await?;
            let (peer, _) = incoming.recv().await.unwrap();
            held.push((stream, peer));
        }
        assert!(
            timeout(TICK, Stream::open(sender.clone(), &pin))
                .await
                .is_err()
        );
        let (mut stalled, mut reader) = held.pop().unwrap();
        let (cancelled, mut cancelled_peer) = held.pop().unwrap();
        let (mut live, mut agent) = held.pop().unwrap();
        stalled.write_all(&vec![1; WINDOW as usize]).await?;
        assert!(timeout(TICK, stalled.write_u8(2)).await.is_err());
        drop(cancelled);
        assert!(timeout(TICK, cancelled_peer.read_u8()).await?.is_err());
        let replacement = timeout(TICK, Stream::open(sender, &pin)).await??;
        let (other, _) = incoming.recv().await.unwrap();
        timeout(TICK, async {
            live.write_all(b"active").await?;
            let mut buf = [0; 6];
            agent.read_exact(&mut buf).await?;
            assert_eq!(&buf, b"active");
            agent.write_u8(3).await?;
            assert_eq!(live.read_u8().await?, 3);
            let mut data = vec![0; WINDOW as usize];
            reader.read_exact(&mut data).await?;
            assert!(data.iter().all(|&v| v == 1));
            stalled.write_u8(2).await?;
            assert_eq!(reader.read_u8().await?, 2);
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        drop((replacement, other));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn authenticated_input_defers_the_shared_silence_timer() -> Result<()> {
        let (mut remote, local) = tokio::io::duplex(1);
        let (activity, mut io) = Activity::track(local);
        let window = Cadence::relay_default().interval() + presence::GRACE;
        let start = Instant::now();
        let traffic = async {
            tokio::time::sleep(window - TICK).await;
            remote.write_u8(1).await?;
            io.read_u8().await
        };
        let ((), result) = tokio::join!(activity.quiet(window), traffic);
        result?;
        assert_eq!(start.elapsed(), 2 * window - TICK);
        Ok(())
    }
}
