//! Pair a browser transport only. A link gives no worker or account privileges.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request: String,
    network: Network,
    ip: Ipv4Addr,
    origin: String,
    agent: String,
}

pub(super) fn info(dir: &Path) -> Result<Value> {
    if dir.join("browser.json").try_exists()? {
        let browser = relay::Browser::load(dir)?;
        browser.validate()?;
        Ok(json!({"origin":browser.origin,"network":browser.network}))
    } else {
        encode("client", &URL.encode(cert(&dir.join("link/identity.pem"))?))
    }
}

pub(super) fn command(dir: &Path, op: &str, input: &Value) -> Result<Value> {
    let _guard = lock(dir)?;
    ensure!(!dir.join("browser.json").try_exists()?, "Already paired");
    let (reply, check) = decode_code::<Reply>("chat", input)?;
    ensure!(
        info(dir)?["check"] == reply.request,
        "Approval belongs to a different client"
    );
    let browser = relay::Browser {
        network: reply.network,
        ip: reply.ip,
        origin: reply.origin,
        agent: digest(URL.decode(&reply.agent)?),
    };
    browser.validate()?;
    let agent = pem(&reply.agent)?;
    if op == "preview" {
        return Ok(json!({"check":check, "gateway":browser.origin, "network":browser.network}));
    }
    ensure!(
        op == "accept" && input["check"] == check,
        "Verify the approval on the gateway"
    );
    create(&dir.join("link/agent.pem"), agent.as_bytes())?;
    if browser.network == Network::Nexus {
        save_nexus(dir, &browser.agent, false)?;
    }
    create(
        &dir.join("browser.json"),
        &serde_json::to_vec_pretty(&browser)?,
    )?;
    Ok(json!({}))
}

pub(super) fn approve(dir: &Path, input: &Value, preview: bool) -> Result<Value> {
    let cfg: state::Config = serde_json::from_slice(&read(&dir.join("gateway.json"))?)?;
    ensure!(
        matches!(cfg.network, Network::Lan | Network::Nexus),
        "Chat clients require LAN or Nexus mode"
    );
    let (encoded, check) = decode_code::<String>("client", input)?;
    let link = pem(&encoded)?;
    let pin = digest(URL.decode(encoded)?);
    if preview {
        return Ok(json!({"client":true,"check":check}));
    }
    ensure!(input["check"] == check, "Verify the request on the client");
    gateway::allow_link(dir, "client", &link, &pin)?;
    encode(
        "chat",
        &Reply {
            request: check,
            network: cfg.network,
            ip: cfg.ip,
            origin: cfg.origin,
            agent: URL.encode(cert(&dir.join("link/identity.pem"))?),
        },
    )
}
