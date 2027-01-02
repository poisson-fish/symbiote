//! The folder binding is immutable. Paths and service directories never enter discovery.
use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

#[cfg(feature = "remote-worker")]
mod folders;
#[cfg(feature = "remote-worker")]
pub(super) use folders::{NewWorkspace, create_and_attach, create_and_attach_checked};

#[cfg(feature = "remote-worker")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Permissions {
    pub patch: bool,
    pub test: bool,
    pub execution: Option<String>,
}

#[cfg(feature = "remote-worker")]
impl Permissions {
    fn execution(&self) -> &str {
        self.execution.as_deref().unwrap_or("disabled")
    }
}

#[cfg(feature = "remote-worker")]
fn validate_permissions(patch: bool, test: bool, execution: &str) -> Result<()> {
    ensure!(
        matches!(execution, "disabled" | "sandbox" | "host"),
        "Invalid command mode"
    );
    if cfg!(windows) {
        ensure!(
            !patch && !test,
            "Patch and isolated Linux tests are unavailable on Windows"
        );
    }
    Ok(())
}

#[cfg(feature = "remote-worker")]
fn check_overlap(dir: &Path, db: &Connection, path: &Path) -> Result<()> {
    for existing in local_policies(dir, db)? {
        let other = Path::new(
            existing["workspace"]
                .as_str()
                .context("Invalid workspace")?,
        );
        ensure!(
            !path.starts_with(other) && !other.starts_with(path),
            "Overlapping workspaces"
        );
    }
    Ok(())
}

pub(super) fn local_policies(dir: &Path, db: &Connection) -> Result<Vec<Value>> {
    let mut stmt=db.prepare("SELECT directory,enabled,binding,label FROM workspaces WHERE directory IS NOT NULL ORDER BY label")?;
    let mut rows = stmt.query([])?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        let mut policy: Value = serde_json::from_slice(&read(
            &dir.join(row.get::<_, String>(0)?).join("worker.json"),
        )?)?;
        policy["enabled"] = json!(row.get::<_, bool>(1)?);
        policy["id"] = json!(row.get::<_, String>(2)?);
        policy["label"] = json!(row.get::<_, String>(3)?);
        items.push(policy);
    }
    Ok(items)
}

#[cfg(feature = "remote-worker")]
pub(super) fn attach(
    dir: &Path,
    db: &mut Connection,
    folder: &Path,
    requested: Option<&str>,
    label_override: Option<&str>,
    sandbox: bool,
) -> Result<String> {
    ensure!(
        folder.is_absolute() && folder.is_dir(),
        "Select a directory"
    );
    let path = folder.canonicalize()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let permissions = Permissions {
        execution: sandbox.then(|| "sandbox".into()),
        ..Default::default()
    };
    register(
        dir,
        tx,
        &path,
        requested,
        label_override,
        &permissions,
        None,
    )
}

#[cfg(feature = "remote-worker")]
fn register(
    dir: &Path,
    tx: rusqlite::Transaction<'_>,
    path: &Path,
    requested: Option<&str>,
    label_override: Option<&str>,
    permissions: &Permissions,
    expected_root: Option<&str>,
) -> Result<String> {
    use rusqlite::OptionalExtension;
    let cfg = state::config(dir)?;
    let id = Uuid::new_v4().simple().to_string();
    let directory = format!("workspace-{id}");
    let worker = requested
        .map(str::to_owned)
        .unwrap_or_else(|| format!("ws-{id}"));
    name(&worker)?;
    ensure!(!worker.starts_with("phone-"), "Reserved name");
    let label = label_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(requested)
        .or_else(|| path.file_name()?.to_str())
        .unwrap_or("Workspace");
    let label = display_label(label)?;
    let policy = json!({
        "worker":worker,"workspace":path,"network":cfg.network,
        "gateway":format!("{}:{}",cfg.ip,cfg.workers_port),
        "fingerprint":digest(cert(&dir.join("identity.pem"))?),
        "patch": permissions.patch, "test": permissions.test,
        "execution": permissions.execution(), "approval":"ask"
    });
    let local = private_dir(&dir.join(&directory))?;
    let result = (|| {
        let data = serde_json::to_vec_pretty(&policy)?;
        let root = node::local_root(&local, &data)?;
        if let Some(expected) = expected_root {
            ensure!(root == expected, "New folder moved before attachment");
        } else if let Some((old, binding)) = tx
            .query_row(
                "SELECT name,binding FROM workspaces WHERE root=? AND directory IS NOT NULL",
                [&root],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            ensure!(
                requested.is_none_or(|s| s == old),
                "Folder already registered"
            );
            return Ok(binding);
        }
        if expected_root.is_none() {
            check_overlap(dir, &tx, path)?;
        }
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM grants WHERE worker=?)",
                [&worker],
                |r| r.get::<_, bool>(0)
            )?,
            "Name already granted"
        );
        identity(&local, &worker)?;
        create(
            &local.join("gateway.pem"),
            &read(&dir.join("identity.pem"))?,
        )?;
        create(&local.join("worker.json"), &data)?;
        let der = cert(&local.join("identity.pem"))?;
        let pin = digest(&der);
        let der = state::checked_identity(&tx, dir, der, &pin, false)?;
        tx.execute(
            "INSERT INTO workers(name,fingerprint,cert) VALUES(?,?,?)",
            params![worker, pin, der.as_ref()],
        )?;
        tx.execute("INSERT INTO workspaces(name,machine,binding,root,label,directory) VALUES(?1,?1,?2,?3,?4,?5)",params![worker,id,root,label,directory])?;
        grant_owner(&tx, &worker)?;
        grant_actions(
            &tx,
            &worker,
            permissions.patch,
            permissions.test,
            permissions.execution(),
            &[],
        )?;
        tx.commit()?;
        Ok(id.clone())
    })();
    if result.as_ref().ok() != Some(&id) {
        // This directory was allocated for this attempt, never the selected folder.
        let _ = std::fs::remove_dir_all(local);
    }
    result
}

#[cfg(feature = "remote-worker")]
#[allow(clippy::too_many_arguments)]
pub(super) fn update_policy(
    dir: &Path,
    db: &mut Connection,
    binding: &str,
    patch: bool,
    test: bool,
    execution: &str,
    approval: ApprovalMode,
    sections: &[crate::metadata::Section],
    tools: Option<&tool_policy::Policy>,
) -> Result<()> {
    validate_permissions(patch, test, execution)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (worker, directory): (String, String) = tx.query_row(
        "SELECT name,directory FROM workspaces WHERE binding=? AND directory IS NOT NULL",
        [binding],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let local = private_dir(&dir.join(&directory))?;
    let mut policy: Value = serde_json::from_slice(&read(&local.join("worker.json"))?)?;
    policy["patch"] = json!(patch);
    policy["test"] = json!(test);
    policy["execution"] = json!(execution);
    policy["approval"] = json!(approval);
    policy["sections"] = json!(sections);
    let data = serde_json::to_vec_pretty(&policy)?;
    node::local_root(&local, &data)?;
    if let Some(tools) = tools {
        tools.save(&tx, binding, &worker)?;
    }
    grant_actions(&tx, &worker, patch, test, execution, sections)?;
    setup::replace(&local, "worker.json", &policy)?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "remote-worker")]
fn grant_actions(
    tx: &Connection,
    worker: &str,
    patch: bool,
    test: bool,
    execution: &str,
    sections: &[crate::metadata::Section],
) -> Result<()> {
    let owner: String = tx.query_row("SELECT name FROM accounts WHERE owner", [], |r| r.get(0))?;
    // Preserve existing web access when removing the last local action that
    // needed general approval, including for previously CLI-configured keys.
    let rights = state::rights(tx, &owner, "lab", worker)?;
    let web_output =
        rights.contains("output") && tool_policy::WEB.iter().any(|tool| rights.contains(*tool));
    if web_output && rights.contains("approve") {
        tx.execute(
            "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'approve-web')",
            params![owner, worker],
        )?;
    }
    // Refresh owner's workspace tool, diagnostic and command grants cleanly.
    tx.execute(
        "DELETE FROM grants WHERE actor=? AND segment='lab' AND worker=?
         AND (permission IN ('patch','test','approve','output')
              OR permission LIKE 'inspect-%'
              OR instr(permission,':')>0)",
        params![owner, worker],
    )?;
    if patch || test || execution != "disabled" {
        for right in ["approve", "output"] {
            tx.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
                params![owner, worker, right],
            )?;
        }
    } else if web_output {
        tx.execute(
            "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'output')",
            params![owner, worker],
        )?;
    }
    if patch {
        tx.execute(
            "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'patch')",
            params![owner, worker],
        )?;
    }
    if test {
        tx.execute(
            "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,'test')",
            params![owner, worker],
        )?;
    }
    for section in sections {
        let perm = format!("inspect-{section:?}").to_ascii_lowercase();
        tx.execute(
            "INSERT OR IGNORE INTO grants VALUES(?,'lab',?,?)",
            params![owner, worker, perm],
        )?;
    }
    // Owner command access is computed at use time from the live worker
    // policy and the chosen provider. Saving either never assigns the other.
    Ok(())
}

#[cfg(feature = "remote-worker")]
pub(super) async fn supervise(app: &api::App) -> Result<()> {
    use std::collections::HashMap;
    use tokio::sync::watch;
    let mut changes = app.manager.changes.subscribe();
    let mut tasks = futures_util::stream::FuturesUnordered::new();
    let mut running = HashMap::<String, (String, watch::Sender<bool>)>::new();
    let db = state::open(&app.dir)?;
    loop {
        changes.borrow_and_update();
        let wanted_dirs: Vec<String> = db
            .prepare("SELECT directory FROM workspaces WHERE directory IS NOT NULL AND enabled")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let mut wanted = HashMap::new();
        for key in wanted_dirs {
            let hash = read(&app.dir.join(&key).join("worker.json"))
                .map(digest)
                .unwrap_or_default();
            wanted.insert(key, hash);
        }
        for (key, (hash, stop)) in &running {
            if wanted.get(key) != Some(hash) {
                stop.send_replace(true);
            }
        }
        for (key, hash) in wanted {
            if running.contains_key(&key) {
                continue;
            }
            let (stop, mut signal) = watch::channel(false);
            running.insert(key.clone(), (hash, stop));
            tasks.push(async move {
                if let Err(err)=node::local(&app.dir,&key,&app.hub,&mut signal).await{
                    eprintln!("Workspace offline: {err}");
                    tokio::select!{_=signal.changed()=>(),_=tokio::time::sleep(Duration::from_secs(5))=>()}
                }
                key
            });
        }
        tokio::select! {
            _=changes.changed()=>(),
            Some(key)=tasks.next(),if !tasks.is_empty()=>{running.remove(&key);}
        }
    }
}

pub(super) fn grant_owner(db: &Connection, worker: &str) -> Result<()> {
    for right in ["member", "discover", "read", "history", "model-mock"] {
        db.execute(
            "INSERT INTO grants SELECT name,'lab',?,? FROM accounts WHERE owner",
            params![worker, right],
        )?;
    }
    Ok(())
}
