//! Local administration is deliberately absent from the network router.
use super::*;
use crate::protocol::SessionId;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default)]
    pub network: Network,
    pub ip: Ipv4Addr,
    pub origin: String,
    pub workers_port: u16,
    #[serde(default)]
    pub browser_providers: bool,
    #[serde(default)]
    pub web: super::egress::Web,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    #[serde(deserialize_with = "Option::deserialize")]
    pub owner: Option<String>,
    pub daily_runs: u32,
    #[serde(default)]
    pub max_concurrent_requests: u8,
    #[serde(default)]
    pub chatgpt_model: Option<String>,
}

pub(super) fn open(dir: &Path) -> Result<Connection> {
    let db = crate::store::open_database(&dir.join("shared.sqlite3"))?;
    db.busy_timeout(Duration::from_millis(500))?;
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    Ok(db)
}
pub(super) fn config(dir: &Path) -> Result<Config> {
    Ok(serde_json::from_value(config_value(dir)?)?)
}
pub(super) fn config_value(dir: &Path) -> Result<serde_json::Value> {
    let mut cfg: serde_json::Value = serde_json::from_slice(&read(&dir.join("gateway.json"))?)?;
    if cfg.get("local_worker").is_some() {
        // Commit the catalog import before removing its source flag.
        init(dir)?;
        cfg.as_object_mut().unwrap().remove("local_worker");
        setup::replace(dir, "gateway.json", &cfg)?;
    }
    Ok(cfg)
}
pub(super) fn init(dir: &Path) -> Result<Connection> {
    let mut db = open(dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(include_str!("../schema.sql"))?;
    if !tx.table_exists(None, "nexus_access")? {
        tx.execute_batch("DROP VIEW IF EXISTS registered_accounts")?;
    }
    let upgrade =
        tx.table_exists(None, "workers")? && tx.column_exists(None, "workers", "workspace")?;
    tx.execute_batch(include_str!("shared.sql"))?;
    if upgrade {
        tx.execute_batch(
            "INSERT INTO workspaces(name,machine,binding,root,label)
            SELECT name,name,binding,workspace,name FROM workers WHERE workspace IS NOT NULL;
            ALTER TABLE workers DROP COLUMN workspace;",
        )?;
        if tx.table_exists(None, "chat_workspaces")? {
            tx.execute_batch(
                "INSERT INTO collections SELECT * FROM chat_workspaces;
                ALTER TABLE chat_views RENAME TO old_views;",
            )?;
            tx.execute_batch(include_str!("shared.sql"))?;
            tx.execute_batch(
                "INSERT INTO chat_views SELECT * FROM old_views;
                DROP TABLE old_views; DROP TABLE chat_workspaces;",
            )?;
        }
        let local = dir.join("local-worker/worker.json");
        if local.try_exists()? {
            let policy: serde_json::Value = serde_json::from_slice(&read(&local)?)?;
            let cfg: serde_json::Value = serde_json::from_slice(&read(&dir.join("gateway.json"))?)?;
            tx.execute(
                "UPDATE workspaces SET directory='local-worker',enabled=? WHERE name=?",
                params![
                    cfg["local_worker"].as_bool().unwrap_or(false),
                    policy["worker"].as_str().context("invalid local worker")?
                ],
            )?;
        }
    }
    if !tx.column_exists(None, "scopes", "provider_binding")? {
        // The original destination digest and prompt scope remain valid.
        tx.execute("ALTER TABLE scopes ADD COLUMN provider_binding TEXT", [])?;
    }
    if !tx.column_exists(None, "scopes", "generation")? {
        tx.execute(
            "ALTER TABLE scopes ADD COLUMN generation INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    tx.commit()?;
    Ok(db)
}

pub(super) fn hosting(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM settings WHERE name='hosting' AND value='off')",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn registered_uid(db: &Connection, account: &str) -> Result<String> {
    db.query_row(
        "SELECT uid FROM registered_accounts WHERE name=?",
        [account],
        |r| r.get(0),
    )
    .context("expected a registered account")
}

// Run inside the same immediate transaction as enrollment or rotation. A new
// certificate around an already approved key is not a separate role or key.
pub(super) fn checked_identity(
    db: &Connection,
    dir: &Path,
    der: CertificateDer<'static>,
    pin: &str,
    is_provider: bool,
) -> Result<CertificateDer<'static>> {
    ensure!(digest(&der) == pin, "fingerprint mismatch");
    ensure!(
        provider::is_provider_identity(&der)? == is_provider,
        "wrong identity role"
    );
    let host = dir.join("identity.pem");
    if host.try_exists()? {
        let agent = cert(&host)?;
        ensure!(
            webpki::EndEntityCert::try_from(&agent)?.subject_public_key_info()
                != webpki::EndEntityCert::try_from(&der)?.subject_public_key_info(),
            "agent identity cannot be enrolled as a peer"
        );
    }
    check_peer_keys(db, &der)?;
    Ok(der)
}

pub(super) fn check_peer_keys(db: &Connection, der: &CertificateDer<'_>) -> Result<()> {
    let key = webpki::EndEntityCert::try_from(der)?.subject_public_key_info();
    let mut all = db.prepare("SELECT cert FROM workers UNION ALL SELECT cert FROM providers")?;
    for row in all.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
        let other = CertificateDer::from(row?);
        ensure!(
            webpki::EndEntityCert::try_from(&other)?.subject_public_key_info() != key,
            "key already enrolled"
        );
    }
    Ok(())
}

// A command grant is specific to a model and execution boundary. Replacing
// one atomically prevents a stale unattended grant surviving a downgrade.
pub(super) fn command_grant(permission: &str) -> Option<(&str, &str, ApprovalMode)> {
    let (mode, profile) = permission.split_once(':')?;
    let (mode, kind) = mode.split_once('-')?;
    if !matches!(kind, "host" | "sandbox")
        || !profile.split_once('/').map_or_else(
            || name(profile).is_ok(),
            |(device, id)| name(device).is_ok() && name(id).is_ok(),
        )
    {
        return None;
    }
    let approval = match mode {
        "ask" => ApprovalMode::Ask,
        "task" => ApprovalMode::Task,
        "unattended" => ApprovalMode::Unattended,
        _ => return None,
    };
    Some((profile, kind, approval))
}

pub(super) fn command_access(rights: &Rights, tool: &str, profile: &str) -> Option<ApprovalMode> {
    let kind = command_kind(tool)?;
    if !rights.contains("approve")
        || !rights.contains("output")
        || !rights.contains(&format!("model-{profile}"))
    {
        return None;
    }
    rights
        .iter()
        .filter_map(|p| command_grant(p))
        .find_map(|(model, boundary, mode)| (profile == model && kind == boundary).then_some(mode))
}

fn clear_commands(
    db: &Connection,
    actor: &str,
    segment: &str,
    worker: &str,
    profile: &str,
) -> Result<()> {
    db.execute("DELETE FROM grants WHERE actor=? AND segment=? AND worker=? AND substr(permission,instr(permission,':'))=?",
        params![actor,segment,worker,format!(":{profile}")])?;
    Ok(())
}

pub(super) fn admin(dir: &Path, cmd: &str, rest: &[&str]) -> Result<()> {
    if let Some(secret) = administer(dir, cmd, rest)? {
        println!("{secret}");
    }
    Ok(())
}

pub(super) fn administer(dir: &Path, cmd: &str, rest: &[&str]) -> Result<Option<String>> {
    let mut db = init(dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let secret = token();
    let expiry = now() as i64 + 600_000;
    let mut print_secret = false;
    let mut removed_keys = Vec::new();
    match (cmd, rest) {
        ("bootstrap" | "invite" | "recover", [account]) => {
            name(account)?;
            let count: i64 = tx.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))?;
            ensure!(
                (count == 0) == (cmd == "bootstrap"),
                "bootstrap the first owner exactly once"
            );
            if cmd == "recover" {
                tx.execute("DELETE FROM clients WHERE actor=?", [account])?;
                removed_keys = browser_profiles::forget(&tx, account)?;
                tx.execute(
                    "DELETE FROM provider_grants WHERE uid=(SELECT uid FROM accounts WHERE name=?)",
                    [account],
                )?;
                let changed=tx.execute(
                    "UPDATE accounts SET passkey=NULL,credential=NULL,uid=?,invite=?,expiry=? WHERE name=?",
                    params![Uuid::new_v4().to_string(), digest(&secret), expiry, account])?;
                ensure!(changed == 1, "unknown account");
            } else {
                tx.execute(
                    "INSERT INTO accounts(name,uid,owner,invite,expiry) VALUES(?,?,?,?,?)",
                    params![
                        account,
                        Uuid::new_v4().to_string(),
                        cmd == "bootstrap",
                        digest(&secret),
                        expiry
                    ],
                )?;
            }
            print_secret = true;
        }
        ("account-id", [account]) => {
            println!("{}", registered_uid(&tx, account)?);
        }
        ("grant-provider" | "revoke-provider", [provider, account]) => {
            let uid = registered_uid(&tx, account)?;
            let sql = if cmd == "grant-provider" {
                "INSERT OR IGNORE INTO provider_grants(provider,uid) VALUES(?,?)"
            } else {
                "DELETE FROM provider_grants WHERE provider=? AND uid=?"
            };
            tx.execute(sql, params![provider, uid])?;
        }
        ("clients", []) => {
            let mut q = tx.prepare(
                "SELECT id,actor,label,coalesce(segment,'browser') FROM clients WHERE expires>?",
            )?;
            let mut rows = q.query([now() as i64])?;
            while let Some(r) = rows.next()? {
                println!(
                    "{} {} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?
                );
            }
        }
        ("revoke-client", [id]) => ensure!(
            tx.execute("DELETE FROM clients WHERE id=?", [id])? == 1,
            "unknown client"
        ),
        ("grant" | "revoke", [actor, segment, worker, permissions]) => {
            name(segment)?;
            name(worker)?;
            for p in permissions.split(',') {
                if cmd == "grant"
                    && let Some(profile) = p.strip_prefix("no-commands:")
                {
                    name(profile)?;
                    clear_commands(&tx, actor, segment, worker, profile)?;
                    continue;
                }
                let command = command_grant(p);
                if cmd == "grant"
                    && let Some((profile, _, _)) = command
                {
                    clear_commands(&tx, actor, segment, worker, profile)?;
                }
                ensure!(
                    command.is_some()
                        || matches!(
                            p,
                            "member"
                                | "manage"
                                | "web_search"
                                | "worker-context"
                                | "fetch_page"
                                | "browser"
                                | "transfer"
                                | "desktop"
                                | "image"
                                | "phone-file"
                                | "terminal"
                                | "discover"
                                | "read"
                                | "patch"
                                | "test"
                                | "approve"
                                | "history"
                                | "output"
                        )
                        || p.strip_prefix("inspect-")
                            .is_some_and(|s| s.parse::<crate::metadata::Section>().is_ok())
                        || p.strip_prefix("model-").is_some_and(|s| {
                            s.split_once('/').map_or_else(
                                || name(s).is_ok(),
                                |(device, profile)| name(device).is_ok() && name(profile).is_ok(),
                            )
                        }),
                    "invalid permission"
                );
                let sql = if cmd == "grant" {
                    "INSERT OR IGNORE INTO grants VALUES(?,?,?,?)"
                } else {
                    "DELETE FROM grants WHERE actor=? AND segment=? AND worker=? AND permission=?"
                };
                tx.execute(sql, params![actor, segment, worker, p])?;
                if cmd == "revoke" && p == "approve" {
                    tx.execute(sql, params![actor, segment, worker, "approve-web"])?;
                }
            }
        }
        ("enroll-provider" | "rotate-provider", [provider, pem, pin]) => {
            name(provider)?;
            let der = checked_identity(&tx, dir, cert(Path::new(pem))?, pin, true)?;
            if cmd == "rotate-provider" {
                let changed = tx.execute(
                    "UPDATE providers SET fingerprint=?,cert=?,invite=?,expires=?,
                     binding=lower(hex(randomblob(16))) WHERE name=?",
                    params![pin, der.as_ref(), digest(&secret), expiry, provider],
                )?;
                ensure!(changed == 1, "unknown provider");
            } else {
                tx.execute(
                    "INSERT INTO providers(name,fingerprint,cert,invite,expires) VALUES(?,?,?,?,?)",
                    params![provider, pin, der.as_ref(), digest(&secret), expiry],
                )?;
            }
            print_secret = true;
        }
        ("unpair-provider", [provider]) => {
            ensure!(
                tx.execute("DELETE FROM providers WHERE name=?", [provider])? == 1,
                "unknown provider"
            );
        }
        ("enroll" | "rotate", [worker, pem, pin]) => {
            name(worker)?;
            ensure!(!worker.starts_with("phone-"), "reserved phone identity");
            let der = checked_identity(&tx, dir, cert(Path::new(pem))?, pin, false)?;
            if cmd == "rotate" {
                let changed = tx.execute(
                    "UPDATE workers SET fingerprint=?,cert=?,invite=?,expires=?
                     WHERE name=? AND fingerprint<>?",
                    params![pin, der.as_ref(), digest(&secret), expiry, worker, pin],
                )?;
                ensure!(changed == 1, "expected existing worker and new key");
            } else {
                tx.execute(
                    "INSERT INTO workers(name,fingerprint,cert,invite,expires) VALUES(?,?,?,?,?)",
                    params![worker, pin, der.as_ref(), digest(&secret), expiry],
                )?;
            }
            print_secret = true;
        }
        ("unpair", [worker]) => {
            tx.execute("DELETE FROM workers WHERE name=?", [worker])?;
            tx.execute("DELETE FROM grants WHERE worker=?", [worker])?;
        }
        ("outcomes", []) => {
            let mut q =
                tx.prepare("SELECT call,worker,status FROM calls ORDER BY time_ms DESC LIMIT 100")?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                println!(
                    "{} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?
                );
            }
        }
        _ => bail!("unknown shared command or arguments (see docs/gateway.md)"),
    }
    tx.commit()?;
    for file in removed_keys {
        if fs::remove_file(dir.join(file.to_string())).is_err() {
            eprintln!("Could not remove retired browser provider key {file}");
        }
    }
    Ok(print_secret.then_some(secret))
}

// Outside the worker name alphabet. This scope has no catalog row, path,
// worker connection, grants or sharing, even after folders are attached.
pub(super) const CHAT_ONLY: &str = "@chat";

#[derive(Clone)]
pub(super) struct Client {
    pub id: String,
    pub browser: bool,
    pub actor: String,
    pub segment: String,
}
impl Client {
    // Stable across re-pairing, distinct even for equal account names on
    // different hosts. Never expose the account UUID or the server key.
    pub fn agent_id(&self, db: &Connection, pin: &str, origin: &str) -> Result<String> {
        self.valid(db)?;
        Ok(digest(serde_json::to_vec(&(
            pin,
            origin,
            registered_uid(db, &self.actor)?,
            &self.segment,
        ))?))
    }

    pub fn from_token(db: &Connection, secret: &str) -> Result<Self> {
        let sql = "SELECT id,actor,segment FROM clients WHERE digest=? AND expires>? AND segment IS NOT NULL";
        Ok(
            db.query_row(sql, params![digest(secret), now() as i64], |r| {
                Ok(Self {
                    browser: false,
                    id: r.get(0)?,
                    actor: r.get(1)?,
                    segment: r.get(2)?,
                })
            })?,
        )
    }
    pub fn valid(&self, db: &Connection) -> Result<()> {
        db.query_row(
            "SELECT 1 FROM clients WHERE id=? AND actor=? AND segment IS ? AND expires>?",
            params![
                self.id,
                self.actor,
                (!self.browser).then_some(&self.segment),
                now() as i64
            ],
            |_| Ok(()),
        )?;
        Ok(())
    }
    pub fn machine_owner(&self, db: &Connection) -> bool {
        management::enabled(db).unwrap_or(false) && fleet::is_owner(db, self)
    }

    // Look up the authenticated client, never a flag from a chat request.
    pub fn nexus_account(&self, db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT label='nexus-account' AND segment IS NULL FROM clients
             WHERE id=? AND actor=? AND expires>?",
            params![self.id, self.actor, now() as i64],
            |r| r.get(0),
        )?)
    }

    pub fn chat_only(&self, db: &Connection) -> bool {
        self.browser && self.segment == "lab" && self.machine_owner(db)
    }

    pub fn rights(&self, db: &Connection, worker: &str) -> Result<Rights> {
        self.valid(db)?;
        if worker == CHAT_ONLY {
            ensure!(self.chat_only(db), "unavailable");
            return Ok(Rights::from(["history".into(), "chat".into()]));
        }
        rights(db, &self.actor, &self.segment, worker)
    }
}
pub(super) type Rights = BTreeSet<String>;
pub(super) fn rights(db: &Connection, actor: &str, segment: &str, worker: &str) -> Result<Rights> {
    let mut q =
        db.prepare("SELECT permission FROM grants WHERE actor=? AND segment=? AND worker=?")?;
    let set = q
        .query_map(params![actor, segment, worker], |r| r.get(0))?
        .collect::<rusqlite::Result<Rights>>()?;
    ensure!(
        set.contains("member") && set.contains("discover"),
        "unavailable"
    );
    Ok(set)
}

#[derive(Clone)]
pub(super) struct Scope {
    pub id: SessionId,
    pub generation: i64,
    pub owner: String,
    pub worker: String,
    pub root: String,
    pub profile: String,
    pub provider_binding: Option<String>,
    pub destination: String,
    pub outputs: bool,
}
impl Scope {
    pub fn record_context(
        &self,
        db: &mut Connection,
        c: &Client,
        query: &WorkerQuery,
    ) -> Result<()> {
        ensure!(query.worker == self.worker, "wrong worker");
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for section in &query.sections {
            tx.execute(
                "INSERT OR IGNORE INTO worker_context_sources VALUES(?,?)",
                params![self.id.to_string(), inspection_permission(*section)],
            )?;
        }
        // A contributor must not be able to lock the owner out of a chat.
        let rights = self.sources(&tx, &c.actor, &c.segment)?;
        ensure!(
            self.provider_binding.is_none() || rights.contains("worker-context"),
            "worker context revoked"
        );
        if c.actor != self.owner {
            self.sources(&tx, &self.owner, &c.segment)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load(db: &Connection, c: &Client, id: SessionId, write: bool) -> Result<Self> {
        let scope = db.query_row(
            "SELECT owner,worker,root,profile,destination,outputs,provider_binding,generation
             FROM scopes WHERE session=? AND segment=?",
            params![id.to_string(), c.segment],
            |r| {
                Ok(Self {
                    id,
                    owner: r.get(0)?,
                    worker: r.get(1)?,
                    root: r.get(2)?,
                    profile: r.get(3)?,
                    destination: r.get(4)?,
                    outputs: r.get(5)?,
                    provider_binding: r.get(6)?,
                    generation: r.get(7)?,
                })
            },
        )?;
        if scope.owner != c.actor {
            let role: Option<String> = db
                .query_row(
                    "SELECT role FROM shares WHERE session=? AND actor=?",
                    params![id.to_string(), c.actor],
                    |r| r.get(0),
                )
                .optional()?;
            ensure!(
                matches!(role.as_deref(), Some("contribute")) || (!write && role.is_some()),
                "private"
            );
        }
        c.valid(db)?;
        if scope.worker == CHAT_ONLY {
            ensure!(
                scope.owner == c.actor && scope.root == CHAT_ONLY && c.chat_only(db),
                "private"
            );
            ensure!(!write || hosting(db)?, "Chat hosting paused");
            return Ok(scope);
        }
        scope.sources(db, &c.actor, &c.segment)?;
        if write {
            ensure!(hosting(db)?, "Chat hosting paused");
            db.query_row(
                "SELECT 1 FROM workspaces WHERE binding=? AND enabled",
                [&scope.root],
                |_| Ok(()),
            )?;
        }
        Ok(scope)
    }
    // The provider also rechecks its enrollment, audience and pinned revision.
    pub fn permits_model(&self, db: &Connection, c: &Client, rights: &Rights) -> bool {
        if self.provider_binding.is_some()
            && !rights.contains("worker-context")
            && !db
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM worker_context_sources WHERE session=?)",
                    [self.id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap_or(false)
        {
            return false;
        }
        rights.contains(&format!("model-{}", self.profile))
            || if let Some(binding) = &self.provider_binding {
                c.machine_owner(db)
                    || (self.profile.starts_with("fleet-")
                        && binding.starts_with("fleet-")
                        && fleet::is_owner(db, c))
            } else {
                browser_profiles::owner_approval(db, c, &self.profile).is_some()
            }
    }
    pub fn sources(&self, db: &Connection, actor: &str, segment: &str) -> Result<Rights> {
        let set = rights(db, actor, segment, &self.worker)?;
        ensure!(
            set.contains("read")
                && set.contains("history")
                && (!self.outputs || set.contains("output")),
            "source unavailable"
        );
        db.query_row(
            "SELECT 1 FROM available_workspaces WHERE name=?1 AND binding=?2
             AND (NOT EXISTS (SELECT 1 FROM agent_sources WHERE session=?3)
                  OR EXISTS (SELECT 1 FROM accounts WHERE name=?4 AND owner))
             AND NOT EXISTS (
                SELECT 1 FROM worker_context_sources s WHERE s.session=?3 AND NOT EXISTS (
                    SELECT 1 FROM grants WHERE actor=?4 AND segment=?5 AND worker=?1 AND permission=s.permission
                )
             )",
            params![self.worker, self.root, self.id.to_string(), actor, segment],
            |_| Ok(()),
        )?;
        Ok(set)
    }
}

pub(super) fn inspection_permission(section: crate::metadata::Section) -> String {
    format!("inspect-{section:?}").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_context_restricts_future_readers_and_model_calls() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        let mut db = init(dir)?;
        let id = SessionId::random();
        db.execute_batch(
            "INSERT INTO accounts(name,uid,owner) VALUES('ari','owner',1),('sam','guest',0);
             INSERT INTO clients VALUES('cli','credential','ari','cli','lab',9223372036854775807);
             INSERT INTO workers(name,fingerprint,cert) VALUES('alpha','pin',X'00');
             INSERT INTO workspaces(name,machine,binding,root,label) VALUES('alpha','alpha','binding','root','Alpha');"
        )?;
        db.execute("INSERT INTO sessions VALUES(?,'alpha')", [id.to_string()])?;
        db.execute("INSERT INTO scopes(session,owner,segment,worker,root,profile,destination,provider_binding)
            VALUES(?,'ari','lab','alpha','binding','device/chat','dest','paired')", [id.to_string()])?;
        for actor in ["ari", "sam"] {
            admin(
                dir,
                "grant",
                &[
                    actor,
                    "lab",
                    "alpha",
                    "member,discover,read,history,model-device/chat",
                ],
            )?;
        }
        let c = Client {
            actor: "ari".into(),
            id: "cli".into(),
            segment: "lab".into(),
            browser: false,
        };
        let scope = Scope::load(&db, &c, id, true)?;
        let query = WorkerQuery {
            worker: "alpha".into(),
            sections: [crate::metadata::Section::Network].into(),
        };
        assert!(scope.record_context(&mut db, &c, &query).is_err());
        assert!(scope.sources(&db, "sam", "lab").is_ok());
        db.execute("INSERT INTO agent_sources VALUES(?)", [id.to_string()])?;
        assert!(scope.sources(&db, "sam", "lab").is_err());
        assert!(scope.sources(&db, "ari", "lab").is_ok());
        db.execute(
            "DELETE FROM agent_sources WHERE session=?",
            [id.to_string()],
        )?;
        admin(
            dir,
            "grant",
            &["ari", "lab", "alpha", "inspect-network,worker-context"],
        )?;
        scope.record_context(&mut db, &c, &query)?;
        assert!(scope.sources(&db, "sam", "lab").is_err());
        let allowed =
            || Ok::<_, anyhow::Error>(scope.permits_model(&db, &c, &c.rights(&db, "alpha")?));
        assert!(allowed()?);
        admin(dir, "revoke", &["ari", "lab", "alpha", "worker-context"])?;
        assert!(!allowed()?);
        admin(dir, "revoke", &["ari", "lab", "alpha", "inspect-network"])?;
        assert!(Scope::load(&db, &c, id, false).is_err());
        Ok(())
    }

    #[test]
    fn upgrading_direct_scopes_preserves_history_and_prompt_key_inputs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        let id = SessionId::random();
        let db = open(dir)?;
        db.execute_batch(include_str!("../schema.sql"))?;
        db.execute_batch(
            "CREATE TABLE scopes (
                session TEXT PRIMARY KEY REFERENCES sessions(id), owner TEXT NOT NULL,
                segment TEXT NOT NULL, worker TEXT NOT NULL, root TEXT NOT NULL,
                profile TEXT NOT NULL, destination TEXT NOT NULL, outputs INTEGER NOT NULL DEFAULT 0
             );",
        )?;
        db.execute("INSERT INTO sessions VALUES(?,'alpha')", [id.to_string()])?;
        let digest = digest(b"[null,\"\"]");
        db.execute(
            "INSERT INTO scopes VALUES(?,'ari','lab','alpha','workspace','mock',?,1)",
            params![id.to_string(), digest],
        )?;
        db.execute("INSERT INTO events VALUES(?,1,X'0123')", [id.to_string()])?;
        drop(db);
        init(dir)?;
        let db = init(dir)?;
        db.execute_batch(
            "INSERT INTO accounts(name,uid,owner) VALUES('ari','uid',1);
             INSERT INTO clients VALUES('cli','credential','ari','cli','lab',9223372036854775807);
             INSERT INTO workers(name,fingerprint,cert,binding) VALUES('alpha','pin',X'00','enrollment');
             INSERT INTO workspaces(name,machine,binding,root,label) VALUES('alpha','alpha','workspace','root','Alpha');",
        )?;
        let c = Client {
            actor: "ari".into(),
            id: "cli".into(),
            segment: "lab".into(),
            browser: false,
        };
        admin(
            dir,
            "grant",
            &[
                "ari",
                "lab",
                "alpha",
                "member,discover,read,history,model-mock",
            ],
        )?;
        assert!(Scope::load(&db, &c, id, false).is_err());
        admin(dir, "grant", &["ari", "lab", "alpha", "output"])?;
        let scope = Scope::load(&db, &c, id, true)?;
        assert!(scope.outputs && scope.provider_binding.is_none());
        assert_eq!(scope.root, "workspace");
        assert_eq!(scope.profile, "mock");
        assert_eq!(scope.destination, digest);
        let payload: Vec<u8> = db.query_row(
            "SELECT payload FROM events WHERE session=? AND seq=1",
            [id.to_string()],
            |row| row.get(0),
        )?;
        assert_eq!(payload, [1, 35]);
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn upgrade_keeps_workspace_bindings_and_personal_collections_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = &temp.path().canonicalize()?;
    private_dir(&dir.join("local-worker"))?;
    create(
        &dir.join("local-worker/worker.json"),
        br#"{"worker":"project"}"#,
    )?;
    create(&dir.join("gateway.json"),br#"{"ip":"127.0.0.1","origin":"https://localhost","workers_port":1025,"local_worker":false}"#)?;
    let db = init(dir)?;
    db.execute_batch("
        DROP TABLE chat_views;
        DROP TABLE collections;
        DROP VIEW available_workspaces;
        DROP TABLE workspaces;
        ALTER TABLE workers ADD COLUMN workspace TEXT;
        CREATE TABLE chat_workspaces(id TEXT PRIMARY KEY,actor TEXT REFERENCES accounts(name),segment TEXT,
            worker TEXT REFERENCES workers(name) ON DELETE CASCADE,root TEXT,label TEXT);
        CREATE TABLE chat_views(session TEXT REFERENCES scopes(session),actor TEXT,title TEXT,
            workspace TEXT REFERENCES chat_workspaces(id) ON DELETE SET NULL,pinned INTEGER,archived INTEGER);
        INSERT INTO accounts(name,uid,owner) VALUES('alex','uid',1);
        INSERT INTO workers(name,fingerprint,cert,binding,workspace) VALUES('project','pin',X'00','binding','digest');
        INSERT INTO grants VALUES('alex','lab','project','history');
        INSERT INTO sessions VALUES('session','project');
        INSERT INTO scopes(session,owner,segment,worker,root,profile,destination) VALUES('session','alex','lab','project','binding','mock','dest');
        INSERT INTO chat_workspaces VALUES('one','alex','lab','project','binding','A'),('two','alex','lab','project','binding','B');
        INSERT INTO chat_views VALUES('session','alex','Personal title','one',1,0);
    ")?;
    drop(db);
    config(dir)?;
    let db = init(dir)?;
    assert!(!db.column_exists(None, "workers", "workspace")?);
    assert!(!db.table_exists(None, "chat_workspaces")?);
    assert!(
        serde_json::from_slice::<serde_json::Value>(&read(&dir.join("gateway.json"))?)?
            .get("local_worker")
            .is_none()
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM collections", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM scopes s JOIN chat_views v USING(session)
        JOIN collections c ON c.id=v.collection JOIN workspaces w ON s.worker=w.name AND s.root=w.binding
        JOIN grants g ON g.worker=w.name AND g.actor=v.actor WHERE c.label='A' AND v.pinned AND v.title='Personal title'
        AND w.directory='local-worker' AND NOT w.enabled AND w.root='digest' AND g.permission='history')",[],|r|r.get::<_,bool>(0))?);
    Ok(())
}
