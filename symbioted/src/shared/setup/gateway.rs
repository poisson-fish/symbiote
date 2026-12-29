use super::*;
use rusqlite::{OptionalExtension, params};

fn config(dir: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&read(&dir.join("gateway.json"))?)?)
}

pub(super) fn info(dir: &Path) -> Result<Value> {
    if !dir.join("gateway.json").try_exists()? {
        return Ok(json!({}));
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
    let workers = names("SELECT name FROM workers ORDER BY name")?;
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
    let pending = names("SELECT name FROM accounts WHERE owner AND passkey IS NULL")?;
    Ok(
        json!({"origin":cfg["origin"],"profiles":cfg["profiles"],"accounts":accounts,"workers":workers,"pending":pending,"commands":commands}),
    )
}

fn initialize(dir: &Path, input: &Value) -> Result<Value> {
    let _guard = lock(dir)?;
    let ip: Ipv4Addr = field(input, "ip")?.parse()?;
    tailnet(ip)?;
    let origin = field(input, "origin")?;
    accounts::Accounts::new(origin)?;
    let url = reqwest::Url::parse(origin)?;
    ensure!(
        !matches!(url.port(), Some(0 | 9443)),
        "Choose a different HTTPS port"
    );
    let owner = field(input, "owner")?;
    name(owner)?;
    ensure!(
        !dir.join("gateway.json").try_exists()? && !dir.join("worker.json").try_exists()?,
        "Use a fresh directory"
    );
    api::https(dir)
        .context("Install a matching https.pem and private https.key in the gateway directory")?;
    let leaf = cert(&dir.join("https.pem"))?;
    let host = tokio_rustls::rustls::pki_types::ServerName::try_from(
        url.domain().context("Expected DNS name")?,
    )?;
    webpki::EndEntityCert::try_from(&leaf)?
        .verify_is_valid_for_subject_name(&host)
        .context("The certificate does not match the chat address")?;
    identity(dir, &ip.to_string())?;
    let invite = state::administer(dir, "bootstrap", &[owner])?;
    create(
        &dir.join("gateway.json"),
        &serde_json::to_vec_pretty(&json!({
            "ip":ip,"origin":origin,"workers_port":9443,"profiles":{"mock":{"owner":owner,"daily_runs":100}}
        }))?,
    )?;
    Ok(json!({"invite":invite,"owner":owner}))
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
    // Exercise the runtime's exact private file and endpoint checks before
    // publishing the new entry. No inference or network probe is made.
    let tmp = dir.join(Uuid::new_v4().to_string());
    create(&tmp, &serde_json::to_vec_pretty(&profiles)?)?;
    let validation = crate::agent::profile::ChatCompletions::shared(&tmp, id);
    fs::remove_file(tmp)?;
    validation?;
    cfg["profiles"][id] = json!({"owner":owner,"daily_runs":quota});
    serde_json::from_value::<state::Config>(cfg.clone())?;
    replace(dir, "profiles.json", &profiles)?;
    replace(dir, "gateway.json", &cfg)?;
    Ok(json!({}))
}

fn route(dir: &Path) -> Result<Route> {
    let link = dir.join("link");
    relay::Link::load(link.to_str().context("Invalid path")?, true)?;
    let cfg: Value = serde_json::from_slice(&read(&link.join("link.json"))?)?;
    Ok(Route {
        address: serde_json::from_value(cfg["address"].clone())?,
        relay: URL.encode(cert(&link.join("relay.pem"))?),
        agent: URL.encode(cert(&link.join("identity.pem"))?),
    })
}

fn approve(dir: &Path, input: &Value, preview: bool) -> Result<Value> {
    let (request, check) = decode_code::<WorkerRequest>("worker", input)?;
    let worker = &request.worker;
    name(worker)?;
    ensure!(!worker.starts_with("phone-"), "Reserved worker name");
    let certificate = CertificateDer::from(URL.decode(request.certificate)?);
    let pin = digest(&certificate);
    let link = pem(&request.link)?;
    let link_pin = digest(URL.decode(&request.link)?);
    ensure!(pin != link_pin, "Use separate worker and link identities");
    if preview {
        return Ok(json!({"worker":worker,"check":check}));
    }
    ensure!(input["check"] == check, "Verify the request on the worker");
    let cfg: state::Config = serde_json::from_value(config(dir)?)?;
    let mut db = state::init(dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let invite = state::token();
    let expires = now() + 600_000;
    let prior: Option<(String, bool)> = tx
        .query_row(
            "SELECT fingerprint,invite IS NOT NULL FROM workers WHERE name=?",
            [worker],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((old, pending)) = prior {
        ensure!(
            pending && old == pin,
            "Already paired or name in use. Choose another worker name"
        );
        tx.execute(
            "UPDATE workers SET invite=?,expires=? WHERE name=?",
            params![digest(&invite), expires as i64, worker],
        )?;
    } else {
        let der = state::checked_identity(&tx, dir, certificate, &pin, false)?;
        tx.execute(
            "INSERT INTO workers(name,fingerprint,cert,invite,expires) VALUES(?,?,?,?,?)",
            params![worker, pin, der.as_ref(), digest(&invite), expires as i64],
        )?;
    }
    let route = if input["relay"] == true {
        let settings = route(dir)?;
        let tmp = dir.join(Uuid::new_v4().to_string());
        create(&tmp, link.as_bytes())?;
        let result = relay::cli(
            &dir.join("link"),
            "setup-peer",
            &["peer", tmp.to_str().context("Invalid path")?, &link_pin],
        );
        fs::remove_file(tmp)?;
        result?;
        Some(settings)
    } else {
        None
    };
    let value = encode(
        "approval",
        &Approval {
            request: check,
            certificate: URL.encode(cert(&dir.join("identity.pem"))?),
            gateway: SocketAddrV4::new(cfg.ip, cfg.workers_port),
            expires,
            invite,
            route,
        },
    )?;
    tx.commit()?;
    Ok(value)
}

fn access(dir: &Path, input: &Value) -> Result<Value> {
    let worker = field(input, "worker")?;
    let model = field(input, "model")?;
    let actor = field(input, "actor")?;
    let segment = field(input, "segment")?;
    name(model)?;
    let cfg: state::Config = serde_json::from_value(config(dir)?)?;
    let profile = cfg
        .profiles
        .get(model)
        .context("Choose an available profile")?;
    ensure!(
        profile.owner.as_deref().is_none_or(|o| o == actor),
        "Choose a profile belonging to this account"
    );
    state::init(dir)?.query_row("SELECT 1 FROM workers WHERE name=?", [worker], |_| Ok(()))?;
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
        "profile" => add_profile(dir, input),
        "approve" | "preview" => approve(dir, input, op == "preview"),
        "grant" => access(dir, input),
        "relay" => {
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
