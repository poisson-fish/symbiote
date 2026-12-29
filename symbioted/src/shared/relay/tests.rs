use super::*;

#[test]
fn private_pilot_rejects_public_wildcard_and_unbound_addresses() {
    for addr in ["0.0.0.0:9443", "192.0.2.1:9443", "127.0.0.1:0"] {
        assert!(private_address(addr.parse().unwrap()).is_err());
    }
    for addr in ["10.1.2.3:9443", "100.64.0.42:7443", "127.0.0.1:7443"] {
        assert!(private_address(addr.parse().unwrap()).is_ok());
    }
}

// The coordinator terminates outer TLS. Reproduce its exact view of each
// direction, including the handshake, with in-memory pipes. No capture
// option exists in the shipping relay.
async fn observe(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
) -> std::io::Result<Vec<u8>> {
    let mut observed = Vec::new();
    let mut bytes = [0; 4096];
    loop {
        let n = from.read(&mut bytes).await?;
        if n == 0 {
            return Ok(observed);
        }
        observed.extend_from_slice(&bytes[..n]);
        to.write_all(&bytes[..n]).await?;
    }
}

#[tokio::test]
async fn relay_sees_only_tls_records_and_cannot_assign_a_new_agent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let agent = private_dir(&root.path().join("agent"))?;
    let client = private_dir(&root.path().join("client"))?;
    let other = private_dir(&root.path().join("other"))?;
    for dir in [&agent, &client, &other] {
        identity(dir, DEVICE)?;
    }
    let client_pem = client.join("identity.pem");
    let pin = digest(cert(&client_pem)?);
    for dir in [&agent, &other] {
        registry::admin(
            dir,
            "relay-allow",
            &["client", client_pem.to_str().unwrap(), &pin],
        )?;
    }
    let pem = agent.join("identity.pem");
    fs::copy(&pem, client.join("agent.pem"))?;
    let destination = Destination::load(&client, "agent.pem", digest(cert(&pem)?), DEVICE)?;
    let changes = registry::monitor(&agent)?;
    let (device, incoming) = tokio::io::duplex(MAX_FRAME);
    let (sender, mut streams) = mux::fixture().await?;
    let outgoing = mux::Stream::open(sender, &pin).await?;
    let (host, assigned) = streams.recv().await.context("assignment failed")?;
    assert_eq!(assigned, pin);
    let (a, b) = tokio::io::split(incoming);
    let (c, d) = tokio::io::split(outgoing);
    let forward = tokio::spawn(observe(a, d));
    let reverse = tokio::spawn(observe(c, b));
    let request = b"private prompt, token and approval";
    let response = b"private file and model response";
    timeout(SETUP, async {
        let (client, server) = tokio::join!(
            destination.connect(device),
            registry::accept(&agent, host, changes, DEVICE)
        );
        let mut client = client?;
        let (mut server, grant) = server?;
        assert_eq!(grant.pin, pin);
        client.write_all(request).await?;
        client.flush().await?;
        let mut clear = [0; 128];
        server.read_exact(&mut clear[..request.len()]).await?;
        assert_eq!(&clear[..request.len()], request);
        server.write_all(response).await?;
        server.flush().await?;
        client.read_exact(&mut clear[..response.len()]).await?;
        assert_eq!(&clear[..response.len()], response);
        client.shutdown().await?;
        assert_eq!(server.read(&mut clear).await?, 0);
        server.shutdown().await?;
        assert_eq!(client.read(&mut clear).await?, 0);
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    for bytes in [forward.await??, reverse.await??] {
        assert_eq!(bytes[0], 22); // TLS handshake
        for marker in [request.as_slice(), response.as_slice()] {
            assert!(!bytes.windows(marker.len()).any(|w| w == marker));
        }
    }
    // The substitute has a valid device certificate and accepts this client.
    // It still cannot authenticate as the pinned customer agent.
    let (device, host) = tokio::io::duplex(MAX_FRAME);
    let changes = registry::monitor(&other)?;
    let (result, _) = tokio::join!(
        destination.connect(device),
        registry::accept(&other, host, changes, DEVICE)
    );
    assert!(result.is_err());
    Ok(())
}

#[test]
fn relayed_routes_default_to_four_minutes_and_allow_shorter_overrides() -> Result<()> {
    let mut route = serde_json::json!({
        "address": "127.0.0.1:7443", "relay": "relay", "agent": "agent"
    });
    let default: Route = serde_json::from_value(route.clone())?;
    assert_eq!(
        default.presence_seconds.interval(),
        Duration::from_secs(240)
    );
    for seconds in [5, 60, 90, 180, 240] {
        route["presence_seconds"] = seconds.into();
        let link: Route = serde_json::from_value(route.clone())?;
        assert_eq!(link.presence_seconds.interval().as_secs(), seconds);
        assert!(link.presence_seconds.interval() + presence::GRACE < Cadence::stream_timeout());
    }
    route["presence_seconds"] = 241.into();
    assert!(serde_json::from_value::<Route>(route).is_err());
    Ok(())
}
