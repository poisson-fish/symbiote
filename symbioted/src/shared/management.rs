//! Opt-in desktop mode. All gateway operations share the browser's inner TLS
//! session. No loopback HTTP server, configurable executable, path or raw RPC.
use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

const MARKER: &str = "desktop-owner";
const WINDOW: u64 = 600_000;

fn helper() -> Result<PathBuf> {
    let binary = std::env::current_exe()?;
    Ok(binary.with_file_name(if cfg!(windows) {
        "symbiote-desktop.exe"
    } else {
        "symbiote-desktop"
    }))
}

// The helper is bundled with the daemon and owned by the device user. It
// opens the web UI and handles only OS confirmation and folder selection.
pub(super) fn desktop(dir: &Path) -> Result<()> {
    if std::env::var_os("SYMBIOTE_DESKTOP_PIPE").is_some() {
        // The launcher exclusively owns the write end. No periodic heartbeat.
        std::thread::spawn(|| {
            use std::io::Read;
            let _ = std::io::stdin().read_exact(&mut [0u8]);
            std::process::exit(0);
        });
    }
    let _start = lock(&private_dir(&dir.join("setup"))?)?;
    ensure!(
        helper()?.is_file(),
        "Desktop app is missing its permission helper"
    );
    let link = private_dir(&dir.join("link"))?;
    let fresh = !dir.join("gateway.json").try_exists()?;
    if fresh {
        ensure!(
            !dir.join("shared.sqlite3").try_exists()?
                && !dir.join("worker.json").try_exists()?
                && !dir.join("browser.json").try_exists()?,
            "Existing installation requires recovery"
        );
        if !link.join("identity.pem").try_exists()? {
            relay::cli(&link, "relay-identity", &[])?;
        }
        setup::gateway::initialize(
            dir,
            &json!({"network":"nexus","owner":"owner","browser_providers":true}),
        )?;
    }
    let guard = lock(dir)?;
    let cfg: state::Config = state::config(dir)?;
    ensure!(
        cfg.network == Network::Nexus,
        "Keep the original network mode"
    );
    let mut db = state::init(dir)?;
    let tx = db.transaction()?;
    if fresh {
        let mut managed: Value = serde_json::from_slice(&read(&dir.join("gateway.json"))?)?;
        managed["profiles"]["mock"]["owner"] = Value::Null;
        setup::replace(dir, "gateway.json", &managed)?;
        tx.execute(
            "UPDATE accounts SET invite=NULL,expiry=NULL WHERE owner",
            [],
        )?;
        tx.execute(
            "INSERT INTO settings SELECT ?,uid FROM accounts WHERE owner",
            [MARKER],
        )?;
        tx.execute("INSERT INTO settings VALUES('desktop-unclaimed','1')", [])?;
    }
    ensure!(
        enabled(&tx)?,
        "Use a fresh desktop installation or upgrade from the original computer"
    );
    let pending = unclaimed(&tx)?;
    if pending {
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('desktop-until',?)",
            [(now() + WINDOW).to_string()],
        )?;
    }
    tx.commit()?;
    let origin = relay::nexus_origin()?;
    let url = if pending {
        let certificate = URL_SAFE_NO_PAD.encode(cert(&link.join("identity.pem"))?);
        format!("{origin}/#connect=gateway.{certificate}")
    } else {
        let principal: Option<String> = db
            .query_row(
                "SELECT principal FROM nexus_access n JOIN settings s ON s.value=n.uid
             WHERE s.name=? AND n.origin=?",
                params![MARKER, origin],
                |r| r.get(0),
            )
            .optional()?;
        match principal.as_deref().and_then(|p| p.rsplit_once('/')) {
            Some((route, _)) => format!("{origin}/#chat={route}"),
            None => format!("{origin}/"),
        }
    };
    drop(db);
    if pending || std::env::var_os("SYMBIOTE_BACKGROUND").is_none() {
        ensure!(
            std::process::Command::new(helper()?)
                .args(["open", &url])
                .stdin(std::process::Stdio::null())
                .status()?
                .success(),
            "Could not open Nexus"
        );
    }
    drop(guard);
    drop(_start);
    runtime()?.block_on(api::serve(dir.to_owned(), None, false))
}

fn enabled(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM settings s JOIN accounts a ON a.uid=s.value WHERE s.name=? AND a.owner)",[MARKER],|r|r.get(0))?)
}
pub(super) fn unclaimed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE name='desktop-unclaimed')",
        [],
        |r| r.get(0),
    )?)
}
pub(super) fn pending(db: &Connection) -> Result<bool> {
    Ok(enabled(db)? && unclaimed(db)? && db.query_row("SELECT EXISTS(SELECT 1 FROM settings WHERE name='desktop-until' AND CAST(value AS INTEGER)>?)",[now() as i64],|r|r.get::<_,bool>(0))?)
}

pub(super) struct Manager {
    pub desktop: bool,
    pub changes: watch::Sender<u64>,
    writer: tokio::sync::Mutex<()>,
    prompt: Arc<Mutex<Option<std::time::Instant>>>,
}
impl Manager {
    pub fn new(db: &Connection) -> Result<Self> {
        Ok(Self {
            desktop: db.query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE name=?)",
                [MARKER],
                |r| r.get(0),
            )?,
            changes: watch::channel(0).0,
            writer: Default::default(),
            prompt: Default::default(),
        })
    }
    pub fn changed(&self) {
        self.changes.send_modify(|v| *v += 1);
    }
    async fn ask(&self, action: &'static str, code: String) -> Result<String> {
        let prompt = self.prompt.clone();
        let mut task = tokio::task::spawn_blocking(move || -> Result<String> {
            let mut previous = prompt
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Approval in progress"))?;
            if action == "trust" {
                ensure!(
                    previous.is_none_or(|t| t.elapsed() >= Duration::from_secs(3)),
                    "Wait before asking again"
                );
                *previous = Some(std::time::Instant::now());
            }
            let reply = std::process::Command::new(helper()?)
                .args([action, &code])
                .output()?;
            ensure!(
                reply.status.success() && reply.stdout.len() <= 8192,
                "Permission declined"
            );
            let value = String::from_utf8(reply.stdout)?;
            if action == "trust" && value.trim() == "allow" {
                *previous = None;
            }
            // Strip only the helper's record separator. A path can end in a newline.
            Ok(value.strip_suffix('\n').unwrap_or(&value).to_owned())
        });
        tokio::time::timeout(Duration::from_secs(100), &mut task).await??
    }
}

// A domain-separated signature on the TLS exporter is never a chat proof.
// The key is checked against the live owner grant at each use.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    public: String,
    signature: String,
}
impl Proof {
    pub fn verify(&self, challenge: &[u8]) -> Result<String> {
        let public = STANDARD.decode(&self.public)?;
        let data = [b"Symbiote management v1\0".as_slice(), challenge].concat();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, &public)
            .verify(&data, &STANDARD.decode(&self.signature)?)
            .map_err(|_| anyhow::anyhow!("Invalid management proof"))?;
        Ok(digest(public))
    }
}
fn add_key(db: &Connection, client: &str, key: &str) -> Result<()> {
    ensure!(
        db.query_row("SELECT count(*) FROM management_keys", [], |r| r
            .get::<_, i64>(0))?
            < 32,
        "Too many browsers"
    );
    db.execute(
        "INSERT INTO management_keys VALUES(?,?,?)",
        params![client, key, now() as i64],
    )?;
    Ok(())
}
pub(super) async fn activate(app: &api::App, scope: &str, key: &str, fresh: u64) -> Result<()> {
    ensure!(
        fresh >= now() && pending(&state::open(&app.dir)?)?,
        "Reopen the desktop app or sign in again"
    );
    ensure!(
        app.manager.ask("trust", key[..8].to_owned()).await? == "allow",
        "Declined"
    );
    let mut db = state::open(&app.dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(fresh >= now() && pending(&tx)?, "Approval expired");
    let origin = relay::nexus_origin()?;
    let actor: String = tx.query_row("SELECT name FROM accounts WHERE owner", [], |r| r.get(0))?;
    ensure!(
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM nexus_access)", [], |r| r
            .get::<_, bool>(0))?,
        "Already linked"
    );
    hosted::set_access(&tx, &origin, &actor, scope)?;
    let client: String = tx.query_row(
        "SELECT client FROM nexus_access WHERE principal=?",
        [scope],
        |r| r.get(0),
    )?;
    add_key(&tx, &client, key)?;
    tx.execute(
        "DELETE FROM settings WHERE name IN ('desktop-unclaimed','desktop-until')",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

#[derive(Clone)]
pub(super) struct Owner {
    pub client: String,
    pub scope: String,
    pub actor: String,
    pub fresh: u64,
}
impl Owner {
    fn check(&self, db: &Connection, key: Option<&str>) -> Result<()> {
        ensure!(enabled(db)? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM nexus_access n JOIN clients c ON n.client=c.id JOIN accounts a ON n.uid=a.uid
         WHERE n.client=? AND n.origin=? AND n.principal=? AND c.actor=? AND a.name=c.actor AND a.owner
         AND c.label='nexus-account' AND c.expires>? AND (?6 IS NULL OR EXISTS(
         SELECT 1 FROM management_keys k WHERE k.client=c.id AND k.fingerprint=?6)))",
            params![self.client,relay::nexus_origin()?,self.scope,self.actor,now() as i64,key],|r|r.get::<_,bool>(0))?,"Management not approved");
        Ok(())
    }
    pub fn allowed(&self, db: &Connection, key: &str) -> bool {
        self.check(db, Some(key)).is_ok()
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Describe {},
    Trust {},
    Revoke {
        fingerprint: String,
    },
    #[cfg(feature = "remote-worker")]
    ChooseFolder {},
    Pair {
        code: String,
        check: Option<String>,
        publish: bool,
    },
    #[cfg(feature = "remote-worker")]
    Detach {
        id: String,
    },
    Rename {
        id: String,
        label: String,
    },
    Hosting {
        enabled: bool,
    },
    Workspace {
        id: String,
        enabled: bool,
    },
    Member {
        id: String,
        account: Uuid,
        enabled: bool,
    },
    Provider {
        segment: String,
        change: browser_profiles::Change,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    proof: Proof,
    operation: Action,
    revision: Option<u64>,
}
fn resolve(db: &Connection, id: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT name FROM available_workspaces WHERE binding=?",
        [id],
        |r| r.get(0),
    )?)
}

fn cleanup(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM clients WHERE actor IN (SELECT a.name FROM accounts a JOIN managed_members m USING(uid)
        WHERE NOT EXISTS(SELECT 1 FROM grants WHERE actor=a.name))",[])?;
    Ok(())
}

#[cfg(feature = "remote-worker")]
fn detach(app: &api::App, db: &mut Connection, owner: &Owner, key: &str, id: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    owner.check(&tx, Some(key))?;
    let (worker,directory):(String,String)=tx.query_row("SELECT name,directory FROM workspaces WHERE binding=? AND NOT enabled AND directory IS NOT NULL",[id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(!app.hub.connected(&worker), "Wait until paused");
    let local = app.dir.join(directory);
    let _guard = lock(&local)?;
    tx.execute("DELETE FROM workers WHERE name=?", [worker])?;
    cleanup(&tx)?;
    tx.commit()?;
    drop(_guard);
    std::fs::rename(local, private_dir(&app.dir.join("retired"))?.join(id))?;
    Ok(())
}

fn describe(app: &api::App, db: &Connection, owner: &Owner, key: &str) -> Result<Value> {
    let keys = db
        .prepare(
            "SELECT fingerprint,approved FROM management_keys WHERE client=? ORDER BY approved",
        )?
        .query_map([&owner.client], |r| {
            Ok(json!({"id":r.get::<_,String>(0)?,"approved":r.get::<_,i64>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut grants = db.prepare(
        "SELECT m.account FROM managed_members m JOIN accounts a USING(uid)
      JOIN grants g ON g.actor=a.name JOIN nexus_access n ON n.uid=m.uid
      WHERE g.worker=? AND g.segment='lab' AND g.permission='member' ORDER BY m.account",
    )?;
    let mut workspaces = vec![];
    let mut stmt=db.prepare("SELECT name,binding,label,enabled,directory IS NOT NULL,machine FROM available_workspaces ORDER BY label COLLATE NOCASE,name")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let worker: String = row.get(0)?;
        let members = grants
            .query_map([&worker], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let local: bool = row.get(4)?;
        workspaces.push(json!({"id":row.get::<_,String>(1)?,"worker":worker,"label":row.get::<_,String>(2)?,
         "enabled":row.get::<_,bool>(3)?,"local":local,"machine":(!local).then(||row.get::<_,String>(5)).transpose()?,
         "online":if local{app.hub.connected(&worker)}else{app.hub.peer(&worker).is_ok()},"members":members}));
    }
    Ok(
        json!({"revision":*app.manager.changes.borrow(),"keys":keys,"current":key,"workspaces":workspaces,
       "hosting":state::hosting(db)?,"combined":cfg!(feature="remote-worker"),"fresh":owner.fresh>=now()}),
    )
}

// Dedicated identities only. Never replace an existing user's grant. This
// limited role grants read-only demo access and no paid inference.
fn member(
    db: &mut Connection,
    owner: &Owner,
    key: &str,
    account: Uuid,
    enable: bool,
    worker: &str,
) -> Result<()> {
    let (base, admin) = owner.scope.rsplit_once('/').context("Bad owner")?;
    ensure!(admin != account.to_string(), "Owner cannot be reassigned");
    let principal = format!("{base}/{account}");
    let account = account.to_string();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    owner.check(&tx, Some(key))?;
    let row:Option<(String,String)>=tx.query_row("SELECT a.uid,a.name FROM managed_members m JOIN accounts a ON a.uid=m.uid WHERE m.account=? AND NOT a.owner",[&account],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if enable {
        ensure!(owner.fresh >= now(), "Recent verification required");
        let actor = if let Some((_, actor)) = row {
            actor
        } else {
            let id = Uuid::new_v4();
            let actor = format!("member-{}", id.simple());
            tx.execute(
                "INSERT INTO accounts(name,uid,owner) VALUES(?,?,0)",
                params![actor, id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO managed_members VALUES(?,?)",
                params![id.to_string(), account],
            )?;
            actor
        };
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM nexus_access n JOIN accounts a USING(uid) WHERE a.name=? AND n.principal=?)",params![actor,principal],|r|r.get::<_,bool>(0))?{
            hosted::set_access(&tx, &relay::nexus_origin()?, &actor, &principal)?;
        }
        for right in ["member", "discover", "read", "history", "model-mock"] {
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                params![actor, worker, right],
            )?;
        }
    } else {
        let (uid, actor) = row.context("Unknown member")?;
        tx.execute("DELETE FROM browser_invites WHERE uid=?", [&uid])?;
        tx.execute(
            "DELETE FROM grants WHERE actor=? AND worker=? AND segment='lab'",
            params![actor, worker],
        )?;
        cleanup(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) async fn execute(
    app: &api::App,
    owner: &Owner,
    challenge: &[u8],
    cmd: Command,
) -> Result<Value> {
    let key = cmd.proof.verify(challenge)?;
    let manager = &app.manager;
    let trust = matches!(cmd.operation, Action::Trust {});
    let check = |db: &Connection| owner.check(db, (!trust).then_some(key.as_str()));
    let db = state::open(&app.dir)?;
    check(&db)?;
    if matches!(cmd.operation, Action::Describe {}) {
        return describe(app, &db, owner, &key);
    }
    drop(db);
    let _guard = manager.writer.try_lock().context("Settings busy")?;
    if trust {
        ensure!(
            owner.fresh >= now()
                && manager.ask("trust", key[..8].to_owned()).await? == "allow"
                && owner.fresh >= now(),
            "Approval expired"
        );
    } else {
        ensure!(
            cmd.revision == Some(*manager.changes.borrow()),
            "Stale settings"
        );
    }
    #[cfg(feature = "remote-worker")]
    let selection = if matches!(cmd.operation, Action::ChooseFolder {}) {
        let selected = manager.ask("folder", key[..8].to_owned()).await?;
        ensure!(Path::new(&selected).is_absolute(), "No folder selected");
        Some(selected)
    } else {
        None
    };
    let mut db = state::open(&app.dir)?;
    check(&db)?;
    let mut pairing = None;
    match cmd.operation {
        Action::Describe {} => unreachable!(),
        Action::Pair {
            code,
            check,
            publish,
        } => {
            ensure!(
                owner.fresh >= now() && code.starts_with("sym1-worker-") && code.len() <= 12000,
                "Confirm a fresh machine request"
            );
            let preview = check.is_none();
            let result = setup::gateway::approve(
                &app.dir,
                &json!({"code":code,"check":check,"publish":publish}),
                preview,
            )?;
            if preview {
                let mut data = describe(app, &db, owner, &key)?;
                data["pairing"] = result;
                return Ok(data);
            }
            pairing = Some(result);
        }
        Action::Trust {} => add_key(&db, &owner.client, &key)?,
        Action::Revoke { fingerprint } => {
            ensure!(
                db.execute(
                    "DELETE FROM management_keys WHERE client=? AND fingerprint=?",
                    params![owner.client, fingerprint]
                )? == 1,
                "Unknown browser"
            );
        }
        #[cfg(feature = "remote-worker")]
        Action::ChooseFolder {} => {
            workspaces::attach(
                &app.dir,
                &mut db,
                Path::new(&selection.context("No selection")?),
                None,
                false,
            )?;
        }
        #[cfg(feature = "remote-worker")]
        Action::Detach { id } => detach(app, &mut db, owner, &key, &id)?,
        Action::Workspace { id, enabled } => {
            ensure!(
                db.execute(
                    "UPDATE workspaces SET enabled=? WHERE binding=?",
                    params![enabled, id]
                )? == 1,
                "Unknown workspace"
            );
            app.hub.enable(&id, enabled);
        }
        Action::Rename { id, label } => {
            ensure!(
                db.execute(
                    "UPDATE workspaces SET label=? WHERE binding=?",
                    params![display_label(&label)?, id]
                )? == 1,
                "Unknown workspace"
            );
        }
        Action::Hosting { enabled } => {
            db.execute(
                "INSERT OR REPLACE INTO settings VALUES('hosting',?)",
                [if enabled { "on" } else { "off" }],
            )?;
        }
        Action::Member {
            account,
            enabled,
            id,
        } => {
            let worker = resolve(&db, &id)?;
            member(&mut db, owner, &key, account, enabled, &worker)?;
        }
        Action::Provider { segment, change } => {
            name(&segment)?;
            let client = state::Client {
                id: owner.client.clone(),
                actor: owner.actor.clone(),
                segment,
                browser: true,
            };
            browser_profiles::managed_change(app, &mut db, &client, change, |tx| check(tx))?;
        }
    }
    manager.changed();
    if owner.allowed(&db, &key) {
        let mut data = describe(app, &db, owner, &key)?;
        if let Some(result) = pairing {
            data["pairing"] = result;
        }
        Ok(data)
    } else {
        Ok(json!({"revoked":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn management_proofs_are_distinct_and_session_bound() {
        use ring::signature::{self, KeyPair};
        let rng = ring::rand::SystemRandom::new();
        let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
        let der = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let key = signature::EcdsaKeyPair::from_pkcs8(alg, der.as_ref(), &rng).unwrap();
        let proof = |data| Proof {
            public: STANDARD.encode(key.public_key().as_ref()),
            signature: STANDARD.encode(key.sign(&rng, data).unwrap().as_ref()),
        };
        assert!(proof(b"chat").verify(b"chat").is_err());
        let management = proof(b"Symbiote management v1\0chat");
        assert!(management.verify(b"chat").is_ok());
        assert!(management.verify(b"another session").is_err());
        for op in [
            json!({"action":"choose_folder","path":"/"}),
            json!({"action":"worker","enabled":true,"execution":"host"}),
            json!({"action":"shell","command":"whoami"}),
        ] {
            assert!(serde_json::from_value::<Action>(op).is_err());
        }
    }

    #[test]
    fn only_approved_owner_keys_can_share_a_project() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        state::administer(&dir, "bootstrap", &["alex"])?;
        let mut db = state::init(&dir)?;
        db.execute(
            "INSERT INTO settings SELECT ?,uid FROM accounts WHERE owner",
            [MARKER],
        )?;
        let team = Uuid::new_v4();
        let gateway = Uuid::new_v4();
        let account = Uuid::new_v4();
        let scope = format!("{team}/{gateway}/{account}");
        hosted::set_access(&db, &relay::nexus_origin()?, "alex", &scope)?;
        let owner = Owner {
            actor: "alex".into(),
            fresh: now() + 60_000,
            scope,
            client: db.query_row("SELECT client FROM nexus_access", [], |r| r.get(0))?,
        };
        assert!(!owner.allowed(&db, "browser"));
        add_key(&db, &owner.client, "browser")?;
        assert!(owner.allowed(&db, "browser"));
        assert!(!owner.allowed(&db, "other"));
        let other = Owner {
            scope: format!("{team}/{}/{account}", Uuid::new_v4()),
            ..owner.clone()
        };
        assert!(!other.allowed(&db, "browser"));
        let id = Uuid::new_v4();
        let stale = Owner {
            fresh: 0,
            ..owner.clone()
        };
        assert!(member(&mut db, &stale, "browser", id, true, "project").is_err());
        assert!(member(&mut db, &owner, "browser", account, true, "project").is_err());
        member(&mut db, &owner, "browser", id, true, "project")?;
        let count = |db: &Connection| {
            db.query_row(
                "SELECT count(*) FROM grants WHERE worker='project'",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        assert_eq!(count(&db)?, 5);
        let linked_client =
            |db: &Connection| {
                db.query_row(
            "SELECT client FROM nexus_access JOIN managed_members USING(uid) WHERE account=?",
            [id.to_string()],|r|r.get::<_,String>(0))
            };
        let original = linked_client(&db)?;
        member(&mut db, &owner, "browser", id, true, "second")?;
        member(&mut db, &stale, "browser", id, false, "project")?;
        assert_eq!(count(&db)?, 0);
        assert_eq!(linked_client(&db)?, original);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM grants WHERE worker='second'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            5
        );
        member(&mut db, &stale, "browser", id, false, "second")?;
        assert!(linked_client(&db).optional()?.is_none());
        db.execute("DELETE FROM clients WHERE id=?", [&owner.client])?;
        assert!(!owner.allowed(&db, "browser"));
        assert_eq!(
            db.query_row("SELECT count(*) FROM management_keys", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
