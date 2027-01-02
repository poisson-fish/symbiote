//! Nexus-managed agent mode. All configuration runs through the owner's
//! encrypted Nexus browser session with no local setup server required.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
#[cfg(feature = "remote-worker")]
use std::sync::Mutex;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::watch;

const MARKER: &str = "managed-owner";
const LEGACY_MARKER: &str = "desktop-owner";
const CLAIM_WINDOW: u64 = 3_600_000;

fn helper() -> Result<PathBuf> {
    let binary = std::env::current_exe()?;
    Ok(binary.with_file_name(if cfg!(windows) {
        "symbiote-desktop.exe"
    } else {
        "symbiote-desktop"
    }))
}

fn hostname() -> String {
    sysinfo::System::host_name()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.chars().count() <= 64)
        .unwrap_or_else(|| "Symbiote Agent".to_owned())
}

// One-command startup for both CLI (`symbioted up`) and optional desktop app.
// Fresh state initializes automatically and prints a single-use Nexus register URL.
pub(super) fn up(dir: &Path, root: Option<PathBuf>, desktop_app: bool) -> Result<()> {
    if desktop_app && std::env::var_os("SYMBIOTE_DESKTOP_PIPE").is_some() {
        std::thread::spawn(|| {
            use std::io::Read;
            let _ = std::io::stdin().read_exact(&mut [0u8]);
            std::process::exit(0);
        });
    }
    let _start = lock(&private_dir(&dir.join("setup"))?)?;
    if desktop_app {
        ensure!(
            helper()?.is_file(),
            "Desktop app is missing its permission helper"
        );
    }
    if let Some(ref browse_root) = root {
        ensure!(
            browse_root.is_dir(),
            "Browse root must be an existing directory"
        );
    }
    let link = private_dir(&dir.join("link"))?;
    let fresh = !dir.join("gateway.json").try_exists()?;
    if fresh {
        ensure!(
            !dir.join("shared.sqlite3").try_exists()?
                && !dir.join("worker.json").try_exists()?
                && !dir.join("browser.json").try_exists()?,
            "Existing installation requires recovery"
        );
        relay::ensure_identity(&link)?;
        setup::gateway::initialize(
            dir,
            &json!({"network":"nexus","owner":"owner","browser_providers":true}),
        )?;
    }
    let guard = lock(dir)?;
    let cfg: state::Config = state::config(dir)?;
    ensure!(
        cfg.network == Network::Nexus,
        "Use a fresh directory or Nexus relay mode for `symbioted up`"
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
        tx.execute("INSERT INTO settings VALUES('claim-unclaimed','1')", [])?;
    } else if !enabled(&tx)? {
        // Upgrade an existing Nexus-mode installation into Nexus-managed mode.
        tx.execute(
            "INSERT OR IGNORE INTO settings SELECT ?,uid FROM accounts WHERE owner",
            [MARKER],
        )?;
        let linked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM nexus_access)", [], |r| {
            r.get(0)
        })?;
        if !linked {
            tx.execute(
                "INSERT OR IGNORE INTO settings VALUES('claim-unclaimed','1')",
                [],
            )?;
        }
    }
    ensure!(enabled(&tx)?, "Owner account missing from agent state");
    browser_profiles::migrate_owner_access(&tx)?;
    let pending = unclaimed(&tx)?;
    let claim_secret = if pending {
        let secret = state::token();
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('claim-secret',?)",
            [digest(&secret)],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('claim-until',?)",
            [(now() + CLAIM_WINDOW).to_string()],
        )?;
        Some(secret)
    } else {
        None
    };
    tx.commit()?;
    let origin = relay::nexus_origin()?;
    let url = if let Some(secret) = claim_secret {
        let certificate = URL_SAFE_NO_PAD.encode(cert(&link.join("identity.pem"))?);
        format!("{origin}/#connect=gateway.{certificate}.{secret}")
    } else {
        let principal: Option<String> = db
            .query_row(
                "SELECT principal FROM nexus_access n JOIN settings s ON s.value=n.uid
                 WHERE s.name IN (?,?) AND n.origin=?",
                params![MARKER, LEGACY_MARKER, origin],
                |r| r.get(0),
            )
            .optional()?;
        match principal.as_deref().and_then(|p| p.rsplit_once('/')) {
            Some((route, _)) => format!("{origin}/#chat={route}"),
            None => format!("{origin}/"),
        }
    };
    drop(db);
    if pending {
        println!(
            "Symbiote agent started ({})\nRegister this agent in Nexus:\n  {url}\nWaiting for Nexus registration...",
            dir.display()
        );
    } else {
        println!(
            "Symbiote agent running ({})\nOpen in Nexus:\n  {url}",
            dir.display()
        );
    }
    if desktop_app && (pending || std::env::var_os("SYMBIOTE_BACKGROUND").is_none()) {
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
    runtime()?.block_on(api::serve_managed(dir.to_owned(), root, desktop_app))
}

pub(super) fn enabled(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings s JOIN accounts a ON a.uid=s.value
         WHERE s.name IN (?,?) AND a.owner)",
        params![MARKER, LEGACY_MARKER],
        |r| r.get(0),
    )?)
}

pub(super) fn unclaimed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE name IN ('claim-unclaimed','desktop-unclaimed'))",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn pending(db: &Connection) -> Result<bool> {
    Ok(enabled(db)?
        && unclaimed(db)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings
             WHERE name IN ('claim-until','desktop-until') AND CAST(value AS INTEGER)>?)",
            [now() as i64],
            |r| r.get::<_, bool>(0),
        )?)
}

pub(super) fn require_verified(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE name='require-verified' AND value='on')",
        [],
        |r| r.get(0),
    )?)
}

// Bind opt-ins to the exact linked Nexus owner. Replacing the mapping (even
// with the same account) produces a fresh client and starts with both off.
pub(super) struct AgentAccess {
    pub client: state::Client,
    pub scope: String,
    pub inspection: bool,
    pub sessions: bool,
}

pub(super) fn agent_access(db: &Connection) -> Result<Option<AgentAccess>> {
    if !enabled(db)? || unclaimed(db)? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT c.id,c.actor,n.principal,
            EXISTS(SELECT 1 FROM settings WHERE name='agent-inspection' AND value=c.id),
            EXISTS(SELECT 1 FROM settings WHERE name='remote-agents' AND value=c.id)
         FROM nexus_access n JOIN accounts a ON n.uid=a.uid JOIN clients c ON c.id=n.client
         WHERE a.owner AND a.name=c.actor AND c.label='nexus-account' AND c.segment IS NULL
           AND n.origin=? AND c.expires>?",
            params![relay::nexus_origin()?, now() as i64],
            |r| {
                Ok(AgentAccess {
                    client: state::Client {
                        id: r.get(0)?,
                        actor: r.get(1)?,
                        segment: "lab".into(),
                        browser: true,
                    },
                    scope: r.get(2)?,
                    inspection: r.get(3)?,
                    sessions: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn set_agent_access(db: &mut Connection, owner: &Owner, key: &str, enabled: bool) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    owner.check(&tx)?;
    if enabled {
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES(?,?)",
            params![key, owner.client],
        )?;
    } else {
        tx.execute("DELETE FROM settings WHERE name=?", [key])?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) struct Manager {
    pub managed: bool,
    pub native_picker: bool,
    pub claimed: Arc<AtomicBool>,
    pub browse_root: Option<PathBuf>,
    pub changes: watch::Sender<u64>,
    writer: tokio::sync::Mutex<()>,
    #[cfg(feature = "remote-worker")]
    prompt: Arc<Mutex<()>>,
}

impl Manager {
    pub fn new(db: &Connection, browse_root: Option<PathBuf>, desktop_app: bool) -> Result<Self> {
        let managed = enabled(db)?;
        // Resolve the configured root once. A new symlink at the same path
        // must not move the boundary between browsing and confirmation.
        let browse_root = match browse_root {
            Some(root) => Some(root.canonicalize()?),
            None => std::env::var_os("SYMBIOTE_PICKER_ROOT")
                .map(PathBuf::from)
                .or_else(std::env::home_dir)
                .and_then(|root| root.canonicalize().ok()),
        };
        let is_claimed = !unclaimed(db)?;
        let native_picker = desktop_app && helper().is_ok_and(|p| p.is_file());
        Ok(Self {
            managed,
            native_picker,
            claimed: Arc::new(AtomicBool::new(is_claimed)),
            browse_root,
            changes: watch::channel(0).0,
            writer: Default::default(),
            #[cfg(feature = "remote-worker")]
            prompt: Default::default(),
        })
    }

    pub fn changed(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    #[cfg(feature = "remote-worker")]
    async fn native_folder(&self) -> Result<String> {
        ensure!(self.native_picker, "Native folder picker unavailable");
        let prompt = self.prompt.clone();
        let mut task = tokio::task::spawn_blocking(move || -> Result<String> {
            let _lock = prompt
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Folder picker already open"))?;
            let reply = std::process::Command::new(helper()?)
                .args(["folder", "00000000"])
                .output()?;
            ensure!(
                reply.status.success() && reply.stdout.len() <= 8192,
                "Folder selection cancelled"
            );
            let value = String::from_utf8(reply.stdout)?;
            Ok(value.strip_suffix('\n').unwrap_or(&value).to_owned())
        });
        tokio::time::timeout(Duration::from_secs(100), &mut task).await??
    }
}

pub(super) fn activate(app: &api::App, scope: &str, claim_secret: &str) -> Result<()> {
    let mut db = state::open(&app.dir)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(
        pending(&tx)?,
        "Registration expired. Restart `symbioted up` for a new link."
    );
    let expected: String = tx
        .query_row(
            "SELECT value FROM settings WHERE name='claim-secret'",
            [],
            |r| r.get(0),
        )
        .context("Missing registration secret")?;
    let actual = digest(claim_secret);
    let matches = actual.len() == expected.len()
        && actual
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    ensure!(
        claim_secret.len() == 64 && matches,
        "Invalid registration link"
    );
    let origin = relay::nexus_origin()?;
    let actor: String = tx.query_row("SELECT name FROM accounts WHERE owner", [], |r| r.get(0))?;
    ensure!(
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM nexus_access)", [], |r| {
            r.get::<_, bool>(0)
        })?,
        "Already linked"
    );
    hosted::set_access(&tx, &origin, &actor, scope)?;
    tx.execute(
        "DELETE FROM settings WHERE name IN ('claim-unclaimed','claim-secret','claim-until','desktop-unclaimed','desktop-until')",
        [],
    )?;
    tx.commit()?;
    app.manager.claimed.store(true, Ordering::Relaxed);
    app.fleet.refresh();
    println!("Linked to Nexus.");
    Ok(())
}

#[derive(Clone)]
pub(super) struct Owner {
    pub until: u64,
    pub client: String,
    pub scope: String,
    pub actor: String,
    pub verified: bool,
}

impl Owner {
    pub(super) fn check(&self, db: &Connection) -> Result<()> {
        ensure!(
            self.until > now() && enabled(db)?
                && (!require_verified(db)? || self.verified)
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM nexus_access n JOIN clients c ON n.client=c.id JOIN accounts a ON n.uid=a.uid
                     WHERE n.client=? AND n.origin=? AND n.principal=? AND c.actor=? AND a.name=c.actor AND a.owner
                     AND c.label='nexus-account' AND c.expires>?)",
                    params![self.client, relay::nexus_origin()?, self.scope, self.actor, now() as i64],
                    |r| r.get::<_, bool>(0)
                )?,
            "Management access denied"
        );
        Ok(())
    }

    pub fn allowed(&self, db: &Connection) -> bool {
        self.check(db).is_ok()
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Describe {},
    ListDirectories {
        folder: Option<String>,
        offset: Option<usize>,
    },
    #[cfg(feature = "remote-worker")]
    AttachFolder {
        path: String,
        label: Option<String>,
    },
    #[cfg(feature = "remote-worker")]
    CreateWorkspace(workspaces::NewWorkspace),
    #[cfg(feature = "remote-worker")]
    ChooseFolder {},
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
    Security {
        require_verified: bool,
    },
    AllowAgentInspection {
        enabled: bool,
    },
    AllowRemoteAgents {
        enabled: bool,
    },
    Workspace {
        id: String,
        enabled: bool,
    },
    WorkspaceTools {
        id: String,
        tools: tool_policy::Policy,
    },
    WebTools {
        change: egress::Change,
    },
    #[cfg(feature = "remote-worker")]
    WorkspacePolicy {
        id: String,
        tools: Option<tool_policy::Policy>,
        patch: bool,
        test: bool,
        execution: String,
        approval: ApprovalMode,
        sections: Vec<crate::metadata::Section>,
    },
    Member {
        id: String,
        account: Uuid,
        enabled: bool,
        #[serde(default)]
        models: Option<Vec<String>>,
        #[serde(default)]
        patch: Option<bool>,
        #[serde(default)]
        test: Option<bool>,
        #[serde(default)]
        execution: Option<String>,
        #[serde(default)]
        approval: Option<ApprovalMode>,
        #[serde(default)]
        sections: Option<Vec<crate::metadata::Section>>,
    },
    Provider {
        segment: String,
        change: browser_profiles::Change,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    operation: Action,
    revision: Option<u64>,
}

impl Command {
    pub fn requires_confirmation(&self) -> bool {
        !matches!(
            self.operation,
            Action::Describe {} | Action::ListDirectories { .. }
        )
    }
}

fn resolve(db: &Connection, id: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT name FROM available_workspaces WHERE binding=?",
        [id],
        |r| r.get(0),
    )?)
}

fn cleanup(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM clients WHERE actor IN (SELECT a.name FROM accounts a JOIN managed_members m USING(uid)
         WHERE NOT EXISTS(SELECT 1 FROM grants WHERE actor=a.name))",
        [],
    )?;
    Ok(())
}

#[cfg(feature = "remote-worker")]
fn detach(app: &api::App, db: &mut Connection, owner: &Owner, id: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    owner.check(&tx)?;
    let (worker, directory): (String, String) = tx.query_row(
        "SELECT name,directory FROM workspaces WHERE binding=? AND NOT enabled AND directory IS NOT NULL",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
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

pub(super) fn browse_base(app: &api::App) -> Result<PathBuf> {
    let root = app
        .manager
        .browse_root
        .as_ref()
        .context("No browsable root directory configured")?;
    ensure!(
        root.is_dir() && root.canonicalize()? == *root,
        "Browse root moved"
    );
    Ok(root.clone())
}

#[cfg(feature = "remote-worker")]
fn validate_attach_path(base: &Path, state: &Path, target: &Path) -> Result<PathBuf> {
    let base = base.canonicalize()?;
    let state = state.canonicalize()?;
    let resolved = target.canonicalize()?;
    ensure!(
        resolved.starts_with(&base)
            && !resolved.starts_with(&state)
            && !state.starts_with(&resolved),
        "Choose a folder inside the agent browse root and outside agent state"
    );
    let rel = resolved.strip_prefix(&base)?;
    for part in rel.components() {
        let std::path::Component::Normal(part) = part else {
            bail!("Invalid directory")
        };
        ensure!(
            part.to_str().is_some_and(crate::worker::permitted),
            "Protected directories cannot be attached remotely"
        );
    }
    Ok(resolved)
}

pub(super) fn browse_directory(base: &Path, state: &Path, relative: &str) -> Result<PathBuf> {
    let mut current = base.to_path_buf();
    for part in Path::new(relative).components() {
        let std::path::Component::Normal(part) = part else {
            bail!("Invalid directory")
        };
        let name = part.to_str().context("Invalid directory")?;
        ensure!(
            !name.starts_with('.') && !name.chars().any(char::is_control),
            "Hidden directory"
        );
        #[cfg(feature = "remote-worker")]
        ensure!(crate::worker::permitted(name), "Protected directory");
        current.push(part);
        ensure!(
            fs::symlink_metadata(&current)?.is_dir(),
            "Invalid directory"
        );
    }
    ensure!(
        current.canonicalize()? == current
            && current.starts_with(base)
            && !current.starts_with(state),
        "Private directory"
    );
    Ok(current)
}

fn list_directories(app: &api::App, folder: Option<&str>, offset: usize) -> Result<Value> {
    let base = browse_base(app)?;
    let state = app.dir.canonicalize()?;
    let current = browse_directory(&base, &state, folder.unwrap_or_default())?;
    let mut children = Vec::new();
    for item in fs::read_dir(&current)?.flatten() {
        if let Ok(name) = item.file_name().into_string()
            && !name.starts_with('.')
            && !name.chars().any(char::is_control)
            && item.file_type().is_ok_and(|t| t.is_dir())
            && !item.path().starts_with(&state)
        {
            #[cfg(feature = "remote-worker")]
            if !crate::worker::permitted(&name) {
                continue;
            }
            children.push(name);
        }
    }
    children.sort();
    let relative = current.strip_prefix(&base)?;
    let entries = children
        .iter()
        .skip(offset)
        .take(100)
        .map(|name| json!({"name": name, "folder": relative.join(name)}))
        .collect::<Vec<_>>();
    Ok(json!({
        "path": current,
        "parent": relative.parent(),
        "folder": relative,
        "entries": entries,
        "more": offset.saturating_add(entries.len()) < children.len()
    }))
}

fn member_entry(db: &Connection, worker: &str, actor: &str, account: &str) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT permission FROM grants WHERE actor=? AND segment='lab' AND worker=? ORDER BY permission",
    )?;
    let perms: Vec<String> = stmt
        .query_map(params![actor, worker], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let models: Vec<String> = perms
        .iter()
        .filter_map(|p| p.strip_prefix("model-").map(str::to_owned))
        .collect();
    let sections: Vec<String> = perms
        .iter()
        .filter_map(|p| p.strip_prefix("inspect-").map(str::to_owned))
        .collect();
    let mut execution = "disabled";
    let mut approval = ApprovalMode::Ask;
    for p in &perms {
        if let Some((_, kind, mode)) = state::command_grant(p) {
            execution = kind;
            approval = mode;
            break;
        }
    }
    Ok(json!({
        "account": account,
        "models": models,
        "patch": perms.iter().any(|p| p == "patch"),
        "test": perms.iter().any(|p| p == "test"),
        "execution": execution,
        "approval": approval,
        "sections": sections
    }))
}

fn describe(app: &api::App, db: &Connection) -> Result<Value> {
    let mut grants = db.prepare(
        "SELECT m.account, a.name FROM managed_members m JOIN accounts a USING(uid)
         JOIN grants g ON g.actor=a.name JOIN nexus_access n ON n.uid=m.uid
         WHERE g.worker=? AND g.segment='lab' AND g.permission='member' ORDER BY m.account",
    )?;
    let mut workspaces = vec![];
    let mut stmt = db.prepare(
        "SELECT name,binding,label,enabled,directory,machine FROM available_workspaces ORDER BY label COLLATE NOCASE,name",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let worker: String = row.get(0)?;
        let binding: String = row.get(1)?;
        let directory: Option<String> = row.get(4)?;
        let local = directory.is_some();
        let member_rows: Vec<(String, String)> = grants
            .query_map([&worker], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut members = Vec::with_capacity(member_rows.len());
        let mut member_ids = Vec::with_capacity(member_rows.len());
        for (account, actor) in member_rows {
            member_ids.push(account.clone());
            members.push(member_entry(db, &worker, &actor, &account)?);
        }
        let mut path_str: Option<String> = None;
        let mut policy_json = json!({
            "patch": false,
            "test": false,
            "execution": "disabled",
            "approval": "ask",
            "sections": []
        });
        if let Some(dir_name) = &directory
            && let Ok(bytes) = read(&app.dir.join(dir_name).join("worker.json"))
            && let Ok(raw) = serde_json::from_slice::<Value>(&bytes)
        {
            path_str = raw["workspace"].as_str().map(str::to_owned);
            policy_json = json!({
                "patch": raw["patch"].as_bool().unwrap_or(false),
                "test": raw["test"].as_bool().unwrap_or(false),
                "execution": raw["execution"].as_str().unwrap_or("disabled"),
                "approval": raw["approval"].as_str().unwrap_or("ask"),
                "sections": raw["sections"].as_array().cloned().unwrap_or_default()
            });
        }
        workspaces.push(json!({
            "id": binding,
            "worker": worker,
            "label": row.get::<_, String>(2)?,
            "path": path_str,
            "enabled": row.get::<_, bool>(3)?,
            "local": local,
            "machine": (!local).then(|| row.get::<_, String>(5)).transpose()?,
            "online": if local { app.hub.connected(&worker) } else { app.hub.peer(&worker).is_ok() },
            "policy": policy_json,
            "tools": tool_policy::Policy::load(db, &binding)?,
            "capabilities": app.hub.peer(&worker).ok().filter(|p| p.root == binding).map(|p| p.tools),
            "members": member_ids,
            "member_grants": members
        }));
    }
    let agents = agent_access(db)?;
    let root = browse_base(app)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned));
    Ok(json!({
        "revision": *app.manager.changes.borrow(),
        "hostname": hostname(),
        "platform": std::env::consts::OS,
        "root": root,
        "native_picker": app.manager.native_picker,
        "workspaces": workspaces,
        "web_tools": app.cfg.web.describe(&app.dir, db)?,
        "hosting": state::hosting(db)?,
        "require_verified": require_verified(db)?,
        "allow_agent_inspection": agents.as_ref().is_some_and(|a| a.inspection),
        "allow_remote_agents": agents.as_ref().is_some_and(|a| a.sessions),
        "share_providers": browser_profiles::has_fleet_profiles(db)?,
        "combined": cfg!(feature = "remote-worker"),
        "fleet_models": app.fleet.authorized()
    }))
}

#[allow(clippy::too_many_arguments)]
fn member(
    db: &mut Connection,
    owner: &Owner,
    account: Uuid,
    enable: bool,
    worker: &str,
    models: Option<Vec<String>>,
    patch: bool,
    test: bool,
    execution: &str,
    approval: ApprovalMode,
    sections: &[crate::metadata::Section],
) -> Result<()> {
    let (base, admin) = owner.scope.rsplit_once('/').context("Bad owner")?;
    ensure!(admin != account.to_string(), "Owner cannot be reassigned");
    ensure!(
        matches!(execution, "disabled" | "sandbox" | "host"),
        "Invalid command mode"
    );
    let principal = format!("{base}/{account}");
    let account = account.to_string();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    owner.check(&tx)?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT a.uid,a.name FROM managed_members m JOIN accounts a ON a.uid=m.uid WHERE m.account=? AND NOT a.owner",
            [&account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if enable {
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
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM nexus_access n JOIN accounts a USING(uid) WHERE a.name=? AND n.principal=?)",
            params![actor, principal],
            |r| r.get::<_, bool>(0),
        )? {
            hosted::set_access(&tx, &relay::nexus_origin()?, &actor, &principal)?;
        }
        tx.execute(
            "DELETE FROM grants WHERE actor=? AND worker=? AND segment='lab'",
            params![actor, worker],
        )?;
        for right in ["member", "discover", "read", "history"] {
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                params![actor, worker, right],
            )?;
        }
        let chosen = models.unwrap_or_else(|| vec!["mock".into()]);
        let mode = match approval {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Task => "task",
            ApprovalMode::Unattended => "unattended",
        };
        for model_id in &chosen {
            if let Some((prefix, rest)) = model_id.split_once('/') {
                name(prefix)?;
                name(rest)?;
            } else {
                name(model_id)?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                params![actor, worker, format!("model-{model_id}")],
            )?;
            if execution != "disabled" {
                tx.execute(
                    "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                    params![actor, worker, format!("{mode}-{execution}:{model_id}")],
                )?;
            }
        }
        if patch || test || execution != "disabled" {
            for extra in ["approve", "output"] {
                tx.execute(
                    "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                    params![actor, worker, extra],
                )?;
            }
        }
        if patch {
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'patch')",
                params![actor, worker],
            )?;
        }
        if test {
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'test')",
                params![actor, worker],
            )?;
        }
        for section in sections {
            let perm = format!("inspect-{section:?}").to_ascii_lowercase();
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                params![actor, worker, perm],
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
    cmd: Command,
    confirmed: Option<hosted::Confirmed>,
) -> Result<Value> {
    let manager = &app.manager;
    let db = state::open(&app.dir)?;
    owner.check(&db)?;
    match cmd.operation {
        Action::Describe {} => return describe(app, &db),
        Action::ListDirectories { folder, offset } => {
            return list_directories(app, folder.as_deref(), offset.unwrap_or(0));
        }
        _ => (),
    }
    drop(db);
    ensure!(confirmed.is_some(), "Confirm this change with Nexus");
    let _guard = manager.writer.try_lock().context("Settings busy")?;
    ensure!(
        cmd.revision == Some(*manager.changes.borrow()),
        "Stale settings"
    );
    #[cfg(feature = "remote-worker")]
    let native_selection = if matches!(cmd.operation, Action::ChooseFolder {}) {
        let selected = manager.native_folder().await?;
        ensure!(Path::new(&selected).is_absolute(), "No folder selected");
        Some(selected)
    } else {
        None
    };
    let mut db = state::open(&app.dir)?;
    owner.check(&db)?;
    #[cfg(feature = "remote-worker")]
    let mut created = None;
    match cmd.operation {
        Action::Describe {} | Action::ListDirectories { .. } => unreachable!(),
        #[cfg(feature = "remote-worker")]
        Action::AttachFolder { path, label } => {
            let base = browse_base(app)?;
            let resolved = validate_attach_path(&base, &app.dir, Path::new(&path))?;
            workspaces::attach(&app.dir, &mut db, &resolved, None, label.as_deref(), false)?;
        }
        #[cfg(feature = "remote-worker")]
        Action::CreateWorkspace(request) => {
            created = Some(workspaces::create_and_attach(
                &app.dir,
                &mut db,
                &browse_base(app)?,
                &request,
            )?);
        }
        #[cfg(feature = "remote-worker")]
        Action::ChooseFolder {} => {
            workspaces::attach(
                &app.dir,
                &mut db,
                Path::new(&native_selection.context("No selection")?),
                None,
                None,
                false,
            )?;
        }
        #[cfg(feature = "remote-worker")]
        Action::Detach { id } => detach(app, &mut db, owner, &id)?,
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
        Action::WorkspaceTools { id, tools } => {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let worker = resolve(&tx, &id)?;
            tools.save(&tx, &id, &worker)?;
            tx.commit()?;
        }
        Action::WebTools { change } => app.cfg.web.change(&app.dir, &mut db, change)?,
        #[cfg(feature = "remote-worker")]
        Action::WorkspacePolicy {
            id,
            tools,
            patch,
            test,
            execution,
            approval,
            sections,
        } => {
            workspaces::update_policy(
                &app.dir,
                &mut db,
                &id,
                patch,
                test,
                &execution,
                approval,
                &sections,
                tools.as_ref(),
            )?;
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
        Action::AllowAgentInspection { enabled } => {
            set_agent_access(&mut db, owner, "agent-inspection", enabled)?;
        }
        Action::AllowRemoteAgents { enabled } => {
            set_agent_access(&mut db, owner, "remote-agents", enabled)?;
        }
        Action::Security { require_verified } => {
            if require_verified {
                ensure!(
                    owner.verified,
                    "Sign in with a passkey, linked provider or authenticator before requiring verified sign-in"
                );
            }
            db.execute(
                "INSERT OR REPLACE INTO settings VALUES('require-verified',?)",
                [if require_verified { "on" } else { "off" }],
            )?;
        }
        Action::Member {
            account,
            enabled,
            id,
            models,
            patch,
            test,
            execution,
            approval,
            sections,
        } => {
            let worker = resolve(&db, &id)?;
            member(
                &mut db,
                owner,
                account,
                enabled,
                &worker,
                models,
                patch.unwrap_or(false),
                test.unwrap_or(false),
                execution.as_deref().unwrap_or("disabled"),
                approval.unwrap_or_default(),
                sections.as_deref().unwrap_or(&[]),
            )?;
        }
        Action::Provider { segment, change } => {
            name(&segment)?;
            let client = state::Client {
                id: owner.client.clone(),
                actor: owner.actor.clone(),
                segment,
                browser: true,
            };
            browser_profiles::managed_change(app, &mut db, &client, change, |tx| owner.check(tx))?;
            app.fleet.refresh();
        }
    }
    manager.changed();
    if owner.allowed(&db) {
        #[cfg(feature = "remote-worker")]
        if let Some(id) = created {
            let mut settings = describe(app, &db)?;
            settings["created_workspace"] = json!(id);
            return Ok(settings);
        }
        describe(app, &db)
    } else {
        Ok(json!({"revoked": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn management_only_exempts_read_operations() -> Result<()> {
        let needs_proof = |operation| -> Result<bool> {
            Ok(
                serde_json::from_value::<Command>(json!({"operation": operation,"revision":0}))?
                    .requires_confirmation(),
            )
        };
        assert!(!needs_proof(json!({"action":"describe"}))?);
        assert!(!needs_proof(json!({"action":"list_directories"}))?);
        for action in ["allow_agent_inspection", "allow_remote_agents"] {
            for enabled in [false, true] {
                assert!(needs_proof(json!({"action":action,"enabled":enabled}))?);
            }
        }
        assert!(needs_proof(
            json!({"action":"security","require_verified":false})
        )?);
        assert!(needs_proof(
            json!({"action":"workspace","id":"ws","enabled":true})
        )?);
        assert!(needs_proof(json!({"action":"workspace_tools","id":"ws",
            "tools":{"enabled":true,"disabled":[],"web":[]}}))?);
        assert!(needs_proof(
            json!({"action":"member","id":"ws","account":Uuid::new_v4(),
            "enabled":true,"execution":"host","approval":"unattended"})
        )?);
        #[cfg(feature = "remote-worker")]
        assert!(needs_proof(
            json!({"action":"workspace_policy","id":"ws","patch":true,
            "test":false,"execution":"host","approval":"unattended","sections":[]})
        )?);
        #[cfg(feature = "remote-worker")]
        {
            assert!(needs_proof(
                json!({"action":"create_workspace","parent":"","name":"demo"})
            )?);
            assert!(needs_proof(
                json!({"action":"create_workspace","parent":"Projects","name":"demo",
                "permissions":{"patch":true,"execution":"host"}})
            )?);
            assert!(
                needs_proof(
                    json!({"action":"create_workspace","parent":"","name":"demo",
                "permissions":{"unattended":true}})
                )
                .is_err()
            );
        }
        assert!(needs_proof(json!({"action":"describe","execution":"host"})).is_err());
        Ok(())
    }

    #[test]
    fn managed_owner_controls_members_and_respects_verification_override() -> Result<()> {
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
        let client: String = db.query_row("SELECT client FROM nexus_access", [], |r| r.get(0))?;
        let owner = Owner {
            until: now() + 60_000,
            actor: "alex".into(),
            verified: false,
            scope: scope.clone(),
            client: client.clone(),
        };
        assert!(owner.allowed(&db));
        let access = || -> Result<_> {
            let current = agent_access(&state::open(&dir)?)?.unwrap();
            Ok((current.inspection, current.sessions))
        };
        assert_eq!(access()?, (false, false));
        set_agent_access(&mut db, &owner, "remote-agents", true)?;
        assert_eq!(access()?, (false, true));
        set_agent_access(&mut db, &owner, "agent-inspection", true)?;
        assert_eq!(access()?, (true, true));
        set_agent_access(&mut db, &owner, "remote-agents", false)?;
        assert_eq!(access()?, (true, false));
        assert!(
            !Owner {
                until: now(),
                ..owner.clone()
            }
            .allowed(&db)
        );
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES('require-verified','on')",
            [],
        )?;
        assert!(!owner.allowed(&db));
        assert!(set_agent_access(&mut db, &owner, "remote-agents", true).is_err());
        assert_eq!(access()?, (true, false));
        let verified_owner = Owner {
            verified: true,
            ..owner.clone()
        };
        assert!(verified_owner.allowed(&db));
        let other = Owner {
            scope: format!("{team}/{}/{account}", Uuid::new_v4()),
            ..verified_owner.clone()
        };
        assert!(!other.allowed(&db));
        let id = Uuid::new_v4();
        assert!(
            member(
                &mut db,
                &verified_owner,
                account,
                true,
                "project",
                None,
                false,
                false,
                "disabled",
                ApprovalMode::Ask,
                &[],
            )
            .is_err()
        );
        member(
            &mut db,
            &verified_owner,
            id,
            true,
            "project",
            Some(vec!["mock".into(), "web-claude".into()]),
            true,
            false,
            "sandbox",
            ApprovalMode::Task,
            &[crate::metadata::Section::System],
        )?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM grants WHERE worker='project'",
            [],
            |r| r.get(0),
        )?;
        assert!(count >= 9);
        member(
            &mut db,
            &verified_owner,
            id,
            false,
            "project",
            None,
            false,
            false,
            "disabled",
            ApprovalMode::Ask,
            &[],
        )?;
        let left: i64 = db.query_row(
            "SELECT count(*) FROM grants WHERE worker='project'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(left, 0);
        db.execute("DELETE FROM clients WHERE id=?", [&client])?;
        assert!(!verified_owner.allowed(&db));
        assert!(agent_access(&db)?.is_none());
        hosted::set_access(&db, &relay::nexus_origin()?, "alex", &scope)?;
        assert_eq!(access()?, (false, false));
        Ok(())
    }

    #[cfg(feature = "remote-worker")]
    #[test]
    fn attach_path_rejects_hidden_directories_state_and_symlink_escapes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().join("home");
        let state = base.join(".symbiote");
        let ssh = base.join(".ssh");
        let cfg = base.join(".config").join("nested");
        let project = base.join("projects").join("app");
        let outside = temp.path().join("outside");
        for dir in [&base, &state, &ssh, &cfg, &project, &outside] {
            fs::create_dir_all(dir)?;
        }
        assert_eq!(
            validate_attach_path(&base, &state, &project)?,
            project.canonicalize()?
        );
        assert!(validate_attach_path(&base, &state, &ssh).is_err());
        assert!(validate_attach_path(&base, &state, &cfg).is_err());
        assert!(validate_attach_path(&base, &state, &state).is_err());
        assert!(validate_attach_path(&base, &state, &base).is_err());
        assert!(validate_attach_path(&base, &state, &outside).is_err());
        #[cfg(unix)]
        {
            let link_hidden = base.join("innocent-hidden");
            std::os::unix::fs::symlink(&ssh, &link_hidden)?;
            assert!(validate_attach_path(&base, &state, &link_hidden).is_err());
            let link_outside = base.join("innocent-outside");
            std::os::unix::fs::symlink(&outside, &link_outside)?;
            assert!(validate_attach_path(&base, &state, &link_outside).is_err());
        }
        Ok(())
    }
}
