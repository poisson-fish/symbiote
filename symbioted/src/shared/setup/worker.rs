use super::*;

pub(super) fn info(dir: &Path) -> Result<Value> {
    let path = dir.join("worker.json");
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let policy: Value = serde_json::from_slice(&read(&path)?)?;
    Ok(json!({"policy":policy,"pending":dir.join("invite").try_exists()?}))
}

fn policy(dir: &Path, input: &Value, mut policy: Value) -> Result<Value> {
    for key in ["patch", "test", "independent"] {
        policy[key] = json!(input[key].as_bool().context("Check worker permissions")?);
    }
    for (key, default) in [("execution", "disabled"), ("approval", "ask")] {
        policy[key] = input.get(key).cloned().unwrap_or(json!(default));
    }
    if cfg!(windows) {
        ensure!(
            policy["patch"] == false && policy["test"] == false,
            "The patch and Linux test tools are unavailable on Windows"
        );
    }
    policy["sections"] = json!(
        input["sections"]
            .as_array()
            .context("Check inspection sections")?
    );
    node::validate_setup(dir, &serde_json::to_vec(&policy)?)?;
    Ok(policy)
}

fn request(dir: &Path, worker: &str) -> Result<Value> {
    name(worker)?;
    ensure!(!worker.starts_with("phone-"), "Reserved worker name");
    if !dir.join("identity.pem").try_exists()? {
        identity(dir, worker)?;
    }
    key(dir)?;
    encode(
        "worker",
        &WorkerRequest {
            worker: worker.into(),
            certificate: URL.encode(cert(&dir.join("identity.pem"))?),
            link: URL.encode(cert(&dir.join("link").join("identity.pem"))?),
        },
    )
}

pub(super) fn command(dir: &Path, op: &str, input: &Value) -> Result<Value> {
    ensure!(
        !dir.join("gateway.json").try_exists()?,
        "Use a separate worker directory"
    );
    let path = dir.join("worker.json");
    if op == "policy" {
        let current = serde_json::from_slice(&read(&path)?)?;
        let updated = policy(dir, input, current)?;
        replace(dir, "worker.json", &updated)?;
        return Ok(json!({}));
    }
    let _guard = lock(dir)?;
    let worker = field(input, "worker")?;
    let request = request(dir, worker)?;
    if op == "request" {
        ensure!(
            !path.try_exists()? || dir.join("invite").try_exists()?,
            "Use a new directory for a new workspace"
        );
        return Ok(request);
    }
    let (reply, check) = decode_code::<Approval>("approval", input)?;
    ensure!(
        reply.request == request["check"],
        "Approval belongs to a different worker"
    );
    ensure!(
        reply.expires > now()
            && reply.invite.len() == 64
            && reply.invite.bytes().all(|c| c.is_ascii_hexdigit()),
        "Expired or invalid invitation"
    );
    ensure!(reply.gateway.port() != 0, "Missing gateway port");
    reply.network.validate(*reply.gateway.ip())?;
    ensure!(
        (reply.network == Network::Nexus) == reply.nexus_agent.is_some()
            && (reply.route.is_none() || reply.network == Network::Tailscale),
        "Invalid gateway route"
    );
    if let Some(agent) = &reply.nexus_agent {
        pem(agent)?;
    }
    let certificate = pem(&reply.certificate)?;
    let pin = digest(URL.decode(&reply.certificate)?);
    if op == "preview" {
        return Ok(
            json!({"check":check,"gateway":reply.gateway,"network":reply.network,"relay":reply.route.is_some() || reply.nexus_agent.is_some()}),
        );
    }
    ensure!(
        op == "accept" && input["check"] == check,
        "Verify the approval on the gateway"
    );
    if path.try_exists()? {
        let saved: Value = serde_json::from_slice(&read(&path)?)?;
        ensure!(
            dir.join("invite").try_exists()?
                && saved["fingerprint"] == pin
                && saved["worker"] == worker
                && saved["gateway"] == json!(reply.gateway)
                && saved.get("network").cloned().unwrap_or(json!("tailscale"))
                    == json!(reply.network),
            "Already paired. Use a fresh directory for a different gateway or workspace"
        );
        if let Some(agent) = &reply.nexus_agent {
            ensure!(
                URL.encode(cert(&dir.join("link/agent.pem"))?) == *agent,
                "Gateway link changed"
            );
        }
        replace_invite(dir, &reply.invite)?;
        return Ok(json!({}));
    }
    let value = policy(
        dir,
        input,
        json!({
            "network":reply.network,"worker":worker,"gateway":reply.gateway,"fingerprint":pin,"workspace":field(input,"workspace")?
        }),
    )?;
    if let Some(agent) = reply.nexus_agent {
        create(&dir.join("link/agent.pem"), pem(&agent)?.as_bytes())?;
        save_nexus(dir, &digest(URL.decode(agent)?), false)?;
    }
    if let Some(route) = reply.route {
        save_route(dir, &route, false)?;
    }
    create(&dir.join("gateway.pem"), certificate.as_bytes())?;
    uplink::client(dir, &pin)?;
    create(&dir.join("invite"), reply.invite.as_bytes())?;
    create(&path, &serde_json::to_vec_pretty(&value)?)?;
    Ok(json!({}))
}

fn replace_invite(dir: &Path, invitation: &str) -> Result<()> {
    let tmp = dir.join(Uuid::new_v4().to_string());
    create(&tmp, invitation.as_bytes())?;
    fs::rename(tmp, dir.join("invite"))?;
    Ok(())
}
