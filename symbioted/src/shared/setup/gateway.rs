use super::*;
use rusqlite::params;

fn config(dir: &Path) -> Result<Value> {
    state::config_value(dir)
}

pub(super) fn info(dir: &Path) -> Result<Value> {
    if !dir.join("gateway.json").try_exists()? {
        let interfaces = sysinfo::Networks::new_with_refreshed_list();
        let mut lan = Vec::new();
        for (name, data) in &interfaces {
            for addr in data.ip_networks() {
                if let std::net::IpAddr::V4(ip) = addr.addr
                    && ip.is_private()
                {
                    lan.push(json!({"name":name,"ip":ip}));
                }
            }
        }
        return Ok(json!({"lan":lan}));
    }
    let cfg = config(dir)?;
    let db = state::init(dir)?;
    let names = |sql: &str| -> Result<Vec<String>> {
        Ok(db
            .prepare(sql)?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let accounts = names("SELECT name FROM accounts ORDER BY owner DESC,name")?;
    let targets = db.prepare(
        "SELECT name,label,CASE WHEN directory IS NULL THEN machine END FROM workspaces
        UNION SELECT name,name,name FROM workers WHERE invite IS NOT NULL ORDER BY 2,1")?
        .query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"label":r.get::<_,String>(1)?,"machine":r.get::<_,Option<String>>(2)?})))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let local = workspaces::local_policies(dir, &db)?;
    let mut commands = Vec::new();
    let mut q = db.prepare(
        "SELECT actor,segment,worker,permission FROM grants WHERE instr(permission,':')>0",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let permission = r.get::<_, String>(3)?;
        if let Some((model, execution, approval)) = state::command_grant(&permission) {
            commands.push(json!({"model":model,"execution":execution,"approval":approval,
            "actor":r.get::<_,String>(0)?,"segment":r.get::<_,String>(1)?,"worker":r.get::<_,String>(2)?}));
        }
    }
    let access = db.prepare("SELECT a.name,n.principal FROM nexus_access n JOIN accounts a ON n.uid=a.uid WHERE n.origin=?")?
        .query_map([relay::nexus_origin()?], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
        .collect::<rusqlite::Result<std::collections::HashMap<_,_>>>()?;
    let pending = names("SELECT name FROM accounts WHERE owner AND passkey IS NULL")?;
    Ok(
        json!({"combined":cfg!(feature="remote-worker"), "workspaces":local,
            "chatgpt":chatgpt::info(dir), "presets":browser_profiles::presets(), "browser_providers":cfg["browser_providers"], "access":access,"network":cfg["network"],"origin":cfg["origin"],"profiles":cfg["profiles"],"accounts":accounts,"targets":targets,"pending":pending,"commands":commands}),
    )
}

pub(in crate::shared) fn initialize(dir: &Path, input: &Value) -> Result<Value> {
    let _guard = lock(dir)?;
    let network: Network = match input.get("network") {
        Some(value) => serde_json::from_value(value.clone()).context("Choose a networking mode")?,
        None if input.get("ip").is_some() => Network::Tailscale,
        None => Network::Nexus,
    };
    let ip = match network {
        Network::Local | Network::Nexus => {
            ensure!(
                input.get("ip").is_none() && input.get("origin").is_none(),
                "The local address is automatic"
            );
            Ipv4Addr::LOCALHOST
        }
        Network::Lan | Network::Tailscale => field(input, "ip")?.parse()?,
    };
    network.validate(ip)?;
    let agent = digest(cert(&dir.join("link/identity.pem"))?);
    let origin = if network == Network::Tailscale {
        field(input, "origin")?.to_owned()
    } else {
        ensure!(
            input.get("origin").is_none(),
            "Chat uses an automatic localhost address"
        );
        let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        network::browser_origin(&agent, port)?
    };
    let port = network::chat_port(&origin, network)?;
    ensure!(port != 9443, "Choose a different chat port");
    accounts::Accounts::new(&origin)?;
    let owner = field(input, "owner")?;
    name(owner)?;
    ensure!(
        !dir.join("gateway.json").try_exists()? && !dir.join("worker.json").try_exists()?,
        "Use a fresh directory"
    );
    if network == Network::Tailscale {
        let url = reqwest::Url::parse(&origin)?;
        api::https(dir).context(
            "Install a matching https.pem and private https.key in the gateway directory",
        )?;
        let leaf = cert(&dir.join("https.pem"))?;
        let host = tokio_rustls::rustls::pki_types::ServerName::try_from(
            url.domain().context("Expected DNS name")?,
        )?;
        webpki::EndEntityCert::try_from(&leaf)?
            .verify_is_valid_for_subject_name(&host)
            .context("The certificate does not match the chat address")?;
    }
    if network == Network::Nexus {
        save_nexus(dir, &agent, true)?;
    }
    create_identity(dir, &ip.to_string())?;
    let invite = state::administer(dir, "bootstrap", &[owner])?;
    create(
        &dir.join("gateway.json"),
        &serde_json::to_vec_pretty(&json!({
            "network":network,"ip":ip,"origin":origin,"browser_providers":input["browser_providers"] == true,"workers_port":9443,"profiles":{"mock":{"owner":owner,"daily_runs":100}}
        }))?,
    )?;
    Ok(json!({"invite":invite,"owner":owner}))
}

#[cfg(feature = "remote-worker")]
fn local_workspace(dir: &Path, input: &Value) -> Result<Value> {
    let _guard = lock(dir)?;
    let mut db = state::init(dir)?;
    let worker = field(input, "worker")?;
    name(worker)?;
    if let Some(enabled) = input["enabled"].as_bool() {
        ensure!(
            db.execute(
                "UPDATE workspaces SET enabled=? WHERE name=? AND directory IS NOT NULL",
                params![enabled, worker]
            )? == 1,
            "Unknown workspace"
        );
        return Ok(json!({}));
    }
    let folder = Path::new(field(input, "workspace")?);
    let id = workspaces::attach(
        dir,
        &mut db,
        folder,
        Some(worker),
        None,
        input["sandbox"] == true,
    )?;
    Ok(json!({"id":id}))
}

fn add_profile(dir: &Path, input: &Value) -> Result<Value> {
    let _guard = lock(dir).context("Stop the gateway before adding a profile")?;
    let id = field(input, "id")?;
    name(id)?;
    let mut cfg = config(dir)?;
    let file = dir.join("profiles.json");
    let mut profiles: Value = if file.try_exists()? {
        serde_json::from_slice(&read(&file)?)?
    } else {
        json!({})
    };
    ensure!(
        profiles.is_object()
            && id != "mock"
            && !id.starts_with("web-")
            && profiles.get(id).is_none()
            && cfg["profiles"].get(id).is_none(),
        "Choose a new profile name"
    );
    let owner = field(input, "owner")?;
    state::init(dir)?.query_row("SELECT 1 FROM accounts WHERE name=?", [owner], |_| Ok(()))?;
    let quota = input["daily_runs"]
        .as_u64()
        .filter(|n| (1..=u32::MAX as u64).contains(n))
        .context("Invalid daily limit")?;
    profiles[id] = input["profile"].clone();
    #[cfg(feature = "remote-worker")]
    for policy in workspaces::local_policies(dir, &state::init(dir)?)? {
        let path = Path::new(field(&policy, "workspace")?).canonicalize()?;
        for key in ["secret_file", "ca_file"] {
            if let Some(file) = profiles[id][key].as_str() {
                node::outside(&path, Path::new(file))?;
            }
        }
    }
    let mut saved_key = None;
    if let Some(key) = input.get("key").and_then(Value::as_str) {
        ensure!(
            !key.is_empty()
                && key.len() <= 4096
                && key.bytes().all(|b| b.is_ascii_graphic())
                && profiles[id].is_object()
                && profiles[id].get("secret_file").is_none(),
            "Provide one API key or a file path"
        );
        let path = dir.join(Uuid::new_v4().to_string());
        create(&path, key.as_bytes())?;
        profiles[id]["secret_file"] = json!(path);
        saved_key = Some(path);
    }
    // Exercise the runtime's exact private file and endpoint checks before
    // publishing the new entry. No inference or network probe is made.
    let tmp = dir.join(Uuid::new_v4().to_string());
    create(&tmp, &serde_json::to_vec_pretty(&profiles)?)?;
    let validation = crate::agent::profile::ChatCompletions::shared(&tmp, id);
    fs::remove_file(tmp)?;
    if let Err(error) = validation {
        if let Some(path) = saved_key {
            fs::remove_file(path)?;
        }
        return Err(error);
    }
    cfg["profiles"][id] = json!({"owner":owner,"daily_runs":quota});
    serde_json::from_value::<state::Config>(cfg.clone())?;
    replace(dir, "profiles.json", &profiles)?;
    replace(dir, "gateway.json", &cfg)?;
    Ok(json!({}))
}

pub(super) fn allow_link(dir: &Path, role: &str, link: &str, pin: &str) -> Result<()> {
    let tmp = dir.join(Uuid::new_v4().to_string());
    create(&tmp, link.as_bytes())?;
    let result = relay::cli(
        &dir.join("link"),
        "setup-peer",
        &[role, tmp.to_str().context("Invalid path")?, pin],
    );
    fs::remove_file(tmp)?;
    result
}

pub(in crate::shared) fn approve(dir: &Path, input: &Value, preview: bool) -> Result<Value> {
    if field(input, "code")?.trim().starts_with("sym1-client-") {
        return client::approve(dir, input, preview);
    }
    bail!(
        "Worker-only pairing has been retired. Run `symbioted up` on each machine to join Nexus directly."
    )
}

fn access(dir: &Path, input: &Value) -> Result<Value> {
    let worker = field(input, "worker")?;
    let model = field(input, "model")?;
    let actor = field(input, "actor")?;
    let segment = field(input, "segment")?;
    name(model)?;
    let cfg = state::config(dir)?;
    let profile = cfg
        .profiles
        .get(model)
        .context("Choose an available profile")?;
    ensure!(
        profile.owner.as_deref().is_none_or(|o| o == actor),
        "Choose a profile belonging to this account"
    );
    state::init(dir)?.query_row(
        "SELECT 1 FROM workspaces WHERE name=?1 UNION SELECT 1 FROM workers WHERE name=?1 AND invite IS NOT NULL",
        [worker],
        |_| Ok(()),
    )?;
    let mut rights = format!("member,discover,read,history,model-{model}");
    if let Some(execution) = input.get("execution") {
        if execution == "disabled" {
            rights.push_str(&format!(",no-commands:{model}"));
        } else {
            let boundary = field(input, "execution")?;
            let approval = field(input, "approval")?;
            let permission = format!("{approval}-{boundary}:{model}");
            ensure!(
                state::command_grant(&permission)
                    .is_some_and(|(id, kind, _)| id == model && kind == boundary),
                "Invalid command permission"
            );
            let profiles: Value = serde_json::from_slice(&read(&dir.join("profiles.json"))?)?;
            ensure!(
                profiles[model]["features"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|v| v == boundary)),
                "Choose a model profile with the matching command feature"
            );
            rights.push_str(&format!(",approve,output,{permission}"));
        }
    }
    state::admin(dir, "grant", &[actor, segment, worker, &rights])?;
    Ok(json!({}))
}

pub(super) fn command(dir: &Path, op: &str, input: &Value) -> Result<Value> {
    ensure!(
        !dir.join("worker.json").try_exists()?,
        "Use a separate gateway directory"
    );
    match op {
        "initialize" => initialize(dir, input),
        "invite" => {
            // Only refresh an unclaimed owner's invite. Never reset a passkey.
            let actor = field(input, "owner")?;
            let invite = state::token();
            ensure!(state::init(dir)?.execute("UPDATE accounts SET invite=?,expiry=? WHERE name=? AND owner AND passkey IS NULL",params![digest(&invite),now() as i64+600_000,actor])?==1,"Owner already registered");
            Ok(json!({"invite":invite,"owner":actor}))
        }
        "access" => super::super::hosted::access(
            dir,
            field(input, "actor")?,
            input["principal"]
                .as_str()
                .context("Expected chat access ID")?,
        ),
        "browser" => super::super::hosted::invite(dir, field(input, "actor")?),
        #[cfg(feature = "remote-worker")]
        "local_workspace" => local_workspace(dir, input),
        "browser_providers" => {
            let _guard =
                lock(dir).context("Stop the gateway before changing provider management")?;
            let mut cfg = config(dir)?;
            cfg["browser_providers"] = json!(input["enabled"].as_bool().context("Select access")?);
            replace(dir, "gateway.json", &cfg)?;
            Ok(json!({}))
        }
        "chatgpt_profile" => {
            let _guard = lock(dir).context("Stop the gateway before changing your plan model")?;
            let model = field(input, "model")?;
            let mut cfg = config(dir)?;
            ensure!(
                cfg["profiles"].get("chatgpt").is_none()
                    || cfg["profiles"]["chatgpt"]["chatgpt_model"].is_string(),
                "The chatgpt name is already in use"
            );
            let (owner, uid): (String, String) = state::open(dir)?.query_row(
                "SELECT name,uid FROM accounts WHERE owner",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            chatgpt::binding(dir, &uid)?;
            crate::agent::profile::ChatCompletions::chatgpt(dir, &uid, model)?;
            let quota = input["daily_runs"]
                .as_u64()
                .filter(|n| (1..=u32::MAX as u64).contains(n))
                .context("Invalid daily limit")?;
            let limit = input
                .get("max_concurrent_requests")
                .or_else(|| cfg["profiles"]["chatgpt"].get("max_concurrent_requests"))
                .map_or(Some(0), Value::as_u64)
                .filter(|n| *n <= 32)
                .context("Maximum concurrent requests must be 0–32")?;
            cfg["profiles"]["chatgpt"] = json!({"owner":owner,"daily_runs":quota,"chatgpt_model":model, "max_concurrent_requests":limit});
            replace(dir, "gateway.json", &cfg)?;
            Ok(json!({"owner":owner}))
        }
        "profile" => add_profile(dir, input),
        "approve" | "preview" => approve(dir, input, op == "preview"),
        "grant" => access(dir, input),
        "relay" => {
            let cfg = state::config(dir)?;
            ensure!(
                cfg.network == Network::Tailscale,
                "This network mode manages its own route"
            );
            let der = CertificateDer::from_pem_slice(field(input, "pem")?.as_bytes())?;
            ensure!(
                digest(&der) == field(input, "pin")?.to_ascii_lowercase(),
                "Relay fingerprint mismatch"
            );
            let agent = cert(&dir.join("link").join("identity.pem"))?;
            save_route(
                dir,
                &Route {
                    address: field(input, "address")?.parse()?,
                    relay: URL.encode(der),
                    agent: URL.encode(agent),
                },
                true,
            )?;
            Ok(json!({}))
        }
        _ => bail!("Unknown setup action"),
    }
}
