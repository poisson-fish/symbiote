//! The folder binding is immutable. Paths and service directories never enter discovery.
use super::*;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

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
    sandbox: bool,
) -> Result<String> {
    use rusqlite::OptionalExtension;
    ensure!(
        folder.is_absolute() && folder.is_dir(),
        "Select a directory"
    );
    let cfg = state::config(dir)?;
    let path = folder.canonicalize()?;
    let id = Uuid::new_v4().simple().to_string();
    let directory = format!("workspace-{id}");
    let worker = requested
        .map(str::to_owned)
        .unwrap_or_else(|| format!("ws-{id}"));
    name(&worker)?;
    ensure!(!worker.starts_with("phone-"), "Reserved name");
    let label = requested
        .or_else(|| path.file_name()?.to_str())
        .unwrap_or("Workspace");
    let label = display_label(label)?;
    let policy = json!({
        "worker":worker,"workspace":path,"network":cfg.network,
        "gateway":format!("{}:{}",cfg.ip,cfg.workers_port),
        "fingerprint":digest(cert(&dir.join("identity.pem"))?),
        "execution":if sandbox {"sandbox"} else {"disabled"},"approval":"ask"
    });
    let local = private_dir(&dir.join(&directory))?;
    let result = (|| {
        let data = serde_json::to_vec_pretty(&policy)?;
        let root = node::local_root(&local, &data)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((old, binding)) = tx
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
        for existing in local_policies(dir, &tx)? {
            let other = Path::new(
                existing["workspace"]
                    .as_str()
                    .context("Invalid workspace")?,
            );
            ensure!(
                !path.starts_with(other) && !other.starts_with(&path),
                "Overlapping workspaces"
            );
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
pub(super) async fn supervise(app: &api::App) -> Result<()> {
    use std::collections::{HashMap, HashSet};
    use tokio::sync::watch;
    let mut changes = app.manager.changes.subscribe();
    let mut tasks = futures_util::stream::FuturesUnordered::new();
    let mut running = HashMap::<String, watch::Sender<bool>>::new();
    let db = state::open(&app.dir)?;
    loop {
        changes.borrow_and_update();
        let wanted = db
            .prepare("SELECT directory FROM workspaces WHERE directory IS NOT NULL AND enabled")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        for (key, stop) in &running {
            if !wanted.contains(key) {
                stop.send_replace(true);
            }
        }
        for key in wanted {
            if running.contains_key(&key) {
                continue;
            }
            let (stop, mut signal) = watch::channel(false);
            running.insert(key.clone(), stop);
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
