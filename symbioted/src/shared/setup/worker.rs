use super::*;

pub(super) fn info(dir: &Path) -> Result<Value> {
    let path = dir.join("worker.json");
    if !path.try_exists()? {
        return Ok(json!({}));
    }
    let policy: Value = serde_json::from_slice(&read(&path)?)?;
    let workspaces = node::folders(dir)?
        .into_iter()
        .map(|p| -> Result<Value> { Ok(serde_json::from_slice(&read(&p.join("worker.json"))?)?) })
        .collect::<Result<Vec<_>>>()?;
    let publisher = dir.join("publisher");
    let published = if publisher.join("profiles.json").try_exists()? {
        let data: Value = serde_json::from_slice(&read(&publisher.join("profiles.json"))?)?;
        data.as_object()
            .context("Invalid models")?
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    Ok(
        json!({"publishing":publisher.join("provider.json").try_exists()?,"published":published,"workspaces":workspaces,"policy":policy,"pending":dir.join("invite").try_exists()?}),
    )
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
    let publisher = private_dir(&dir.join("publisher"))?;
    if !publisher.join("identity.pem").try_exists()? {
        identity(&publisher, PROVIDER_ROLE)?;
    }
    key(&publisher)?;
    encode(
        "worker",
        &WorkerRequest {
            add_publisher: dir.join("worker.json").try_exists()?
                && !dir.join("invite").try_exists()?,
            provider: URL.encode(cert(&publisher.join("identity.pem"))?),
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
    if op == "publish" || op == "unpublish" {
        return publish(dir, input, op == "unpublish");
    }
    if op == "add_folder" {
        return Ok(
            json!({"id":node::add_folder(dir,field(input,"label")?,Path::new(field(input,"workspace")?))?}),
        );
    }
    if op == "remove_folder" {
        node::remove_folder(dir, field(input, "id")?)?;
        return Ok(json!({}));
    }
    if op == "policy" {
        let target = node::folder_state(dir, field(input, "id")?)?;
        let current: Value = serde_json::from_slice(&read(&target.join("worker.json"))?)?;
        ensure!(current["worker"] == input["id"], "Workspace changed");
        let updated = policy(&target, input, current)?;
        replace(&target, "worker.json", &updated)?;
        return Ok(json!({}));
    }
    let _guard = lock(dir)?;
    let worker = field(input, "worker")?;
    let request = request(dir, worker)?;
    if op == "request" {
        ensure!(
            !path.try_exists()?
                || dir.join("invite").try_exists()?
                || !dir.join("publisher/provider.json").try_exists()?,
            "Publishing already configured"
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
            (dir.join("invite").try_exists()? || reply.provider_account.is_some())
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
        configure_publisher(dir, worker, &reply, &certificate, &pin)?;
        if dir.join("invite").try_exists()? {
            replace_invite(dir, &reply.invite)?;
        }
        return Ok(json!({}));
    }
    let mut value =
        json!({"network":reply.network,"worker":worker,"gateway":reply.gateway,"fingerprint":pin});
    if input["models_only"] == true {
        ensure!(
            reply.provider_account.is_some(),
            "The chat host must approve model publishing"
        );
    } else {
        value["workspace"] = json!(field(input, "workspace")?);
        value["label"] = json!(display_label(field(input, "label")?)?);
        value = policy(dir, input, value)?;
    }
    configure_publisher(dir, worker, &reply, &certificate, &pin)?;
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

fn configure_publisher(
    dir: &Path,
    worker: &str,
    reply: &Approval,
    certificate: &str,
    issuer: &str,
) -> Result<()> {
    let publisher = private_dir(&dir.join("publisher"))?;
    let policy = publisher.join("provider.json");
    let Some(uid) = reply.provider_account else {
        if policy.try_exists()? {
            fs::remove_file(policy)?;
        }
        return Ok(());
    };
    let gateway = publisher.join("gateway.pem");
    if !gateway.try_exists()? {
        create(&gateway, certificate.as_bytes())?;
    }
    uplink::client(&publisher, issuer)?;
    if policy.try_exists()? {
        let saved: Value = serde_json::from_slice(&read(&policy)?)?;
        ensure!(
            saved["provider"] == worker
                && saved["gateway"] == json!(reply.gateway)
                && saved["grants"][0]["account"] == json!(uid)
                && saved["grants"][0]["issuer"] == issuer,
            "Publishing identity changed"
        );
        return Ok(());
    }
    replace(
        &publisher,
        "provider.json",
        &json!({
            "enabled":false,"gateway":reply.gateway,"provider":worker,"grants":[{"account":uid,"issuer":issuer,"profiles":{}}],"profiles":{}
        }),
    )
}

// Only a local setup session can write provider credentials. The host gets
// public model metadata and an account grant, never a secret or private URL.
fn publish(dir: &Path, input: &Value, remove: bool) -> Result<Value> {
    let _guard = lock(dir)?;
    let publisher = private_dir(&dir.join("publisher"))?;
    let _provider = lock(&publisher)?;
    let mut policy: Value = serde_json::from_slice(
        &read(&publisher.join("provider.json"))
            .context("Ask the chat host to approve model publishing when pairing")?,
    )?;
    let id = field(input, "id")?;
    name(id)?;
    let file = publisher.join("profiles.json");
    let mut profiles: Value = if file.try_exists()? {
        serde_json::from_slice(&read(&file)?)?
    } else {
        json!({})
    };
    if remove {
        let old = profiles
            .as_object_mut()
            .context("Invalid profiles")?
            .remove(id)
            .context("Unknown model")?;
        policy["profiles"]
            .as_object_mut()
            .context("Invalid grants")?
            .remove(id);
        policy["grants"][0]["profiles"]
            .as_object_mut()
            .context("Invalid owner")?
            .remove(id);
        policy["enabled"] = json!(!policy["profiles"].as_object().unwrap().is_empty());
        replace(&publisher, "provider.json", &policy)?;
        replace(&publisher, "profiles.json", &profiles)?;
        if let Some(secret) = old["secret_file"].as_str() {
            let path = Path::new(secret);
            if path.parent() == Some(publisher.as_path())
                && path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| Uuid::parse_str(s).is_ok())
            {
                fs::remove_file(path)?;
            }
        }
        return Ok(json!({}));
    }
    ensure!(
        profiles.get(id).is_none() && profiles.as_object().is_some_and(|m| m.len() < 32),
        "Choose a unique profile name"
    );
    let destination = field(input, "destination")?;
    ensure!(
        matches!(destination, "local" | "hosted"),
        "Choose a model destination"
    );
    let read_access = input["read"] == true;
    let mut profile = json!({"model":field(input,"model")?,"endpoint":field(input,"endpoint")?,
        "destination":destination,"context_tokens":8192,"outbound":if read_access{"workspace"}else{"prompt_only"},
        "features":if read_access{vec!["read"]}else{vec![]}});
    let secret = publisher.join(Uuid::new_v4().to_string());
    if let Some(key) = input["key"].as_str().filter(|k| !k.is_empty()) {
        ensure!(
            key.len() <= 4096 && key.bytes().all(|b| b.is_ascii_graphic()),
            "Invalid API key"
        );
        create(&secret, key.as_bytes())?;
        profile["secret_file"] = json!(secret);
    }
    profiles[id] = profile;
    let tmp = publisher.join(Uuid::new_v4().to_string());
    create(&tmp, &serde_json::to_vec(&profiles)?)?;
    let validated = crate::agent::profile::ChatCompletions::shared(&tmp, id);
    fs::remove_file(tmp)?;
    if validated.is_err() {
        if secret.try_exists()? {
            fs::remove_file(secret)?;
        }
        bail!("Check model, key and endpoint");
    }
    policy["enabled"] = json!(true);
    policy["profiles"][id] =
        json!({"owner":policy["grants"][0]["account"],"billing_owner":policy["provider"]});
    policy["grants"][0]["profiles"][id] = json!(["lab"]);
    replace(&publisher, "profiles.json", &profiles)?;
    replace(&publisher, "provider.json", &policy)?;
    Ok(json!({}))
}
