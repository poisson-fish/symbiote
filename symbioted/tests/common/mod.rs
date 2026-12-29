// A bidirectional stream for exercising the gateway's generic Read/Write API.
// The short-lived loopback listener exists only in the Windows test harness.
#[cfg(windows)]
pub use std::net::TcpStream as Stream;
#[cfg(unix)]
pub use std::os::unix::net::UnixStream as Stream;

pub fn pair() -> std::io::Result<(Stream, Stream)> {
    #[cfg(unix)]
    return Stream::pair();
    #[cfg(windows)]
    {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let client = Stream::connect(listener.local_addr()?)?;
        let (server, peer) = listener.accept()?;
        assert_eq!(peer, client.local_addr()?);
        client.set_nodelay(true)?;
        server.set_nodelay(true)?;
        Ok((client, server))
    }
}
