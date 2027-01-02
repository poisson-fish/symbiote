// Owner opt-in. Browser profiles cannot name a local file, change a file
// profile or grant worker access. The key goes only to its original URL.
use super::{api::App, state::Client, *};
use crate::agent::profile::{ChatCompletions, read_credential};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn presets() -> Value {
    json!([
        ["OpenAI", "https://api.openai.com/v1"],
        [
            "Google Gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
        ],
        [
            "Anthropic Claude · Messages",
            "https://api.anthropic.com/v1/messages"
        ],
        [
            "Anthropic Claude · compatibility API",
            "https://api.anthropic.com/v1"
        ],
        ["OpenRouter", "https://openrouter.ai/api/v1"],
        ["Groq", "https://api.groq.com/openai/v1"],
        ["Mistral", "https://api.mistral.ai/v1"],
        ["Ollama", "http://127.0.0.1:11434/v1"],
        ["LM Studio", "http://127.0.0.1:1234/v1"]
    ])
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RunLimits {
    // A cumulative spending limit is optional and independent of context.
    tokens: Option<u32>,
    // Older dashboards always submitted steps=8, even when untouched.
    // Preserve other overrides. A new explicit model_calls=8 remains a cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<std::num::NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_calls: Option<std::num::NonZeroU32>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    endpoint: String,
    destination: String,
    model: String,
    context_tokens: u32,
    #[serde(rename = "reply_tokens", skip_serializing)]
    _legacy_reply_tokens: Option<u32>,
    daily_runs: u32,
    max_concurrent_requests: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_limits: Option<RunLimits>,
    #[serde(default)]
    read: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    grep: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    create: Option<bool>,
    #[serde(default)]
    patch: bool,
    #[serde(default)]
    test: bool,
    #[serde(default)]
    sandbox: bool,
    #[serde(default)]
    host: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_system: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_gpus: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_network: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fetch_page: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    browser: Option<bool>,
    #[serde(default)]
    usage: bool,
    #[serde(default)]
    command_approval: ApprovalMode,
    #[serde(default)]
    share_fleet: bool,
}

impl Spec {
    fn build(&self, dir: &Path, id: &str, key: Option<&str>) -> Result<ChatCompletions> {
        ensure!(
            matches!(self.destination.as_str(), "local" | "hosted")
                && self.daily_runs > 0
                && (2..=1_000_000).contains(&self.context_tokens),
            "Check the destination and limits"
        );
        let run_tokens = self.run_limits.as_ref().and_then(|r| r.tokens);
        let steps = self
            .run_limits
            .as_ref()
            .and_then(|r| r.model_calls.or_else(|| r.steps.filter(|n| n.get() != 8)));
        ensure!(
            run_tokens.is_none_or(|n| n >= 2),
            "Run budget must include space for input"
        );
        let mut features = vec![];
        if self.read {
            features.push("read");
        }
        if self.grep == Some(true) {
            features.push("grep");
        }
        if self.patch {
            features.push("patch");
        }
        if self.create == Some(true) {
            features.push("create");
        }
        if self.test {
            features.push("test");
        }
        if self.sandbox {
            features.push("sandbox");
        }
        if self.host {
            features.push("host");
        }
        for (enabled, feature) in [
            (self.worker_system, "worker_system"),
            (self.worker_gpus, "worker_gpus"),
            (self.worker_network, "worker_network"),
            (self.web_search, "web_search"),
            (self.fetch_page, "fetch_page"),
            (self.browser, "browser"),
        ] {
            if enabled == Some(true) {
                features.push(feature);
            }
        }
        let workspace_data = !features.is_empty();
        if self.usage {
            features.push("usage");
        }
        let mut profile = json!({
            "endpoint": self.endpoint, "destination": self.destination, "model": self.model,
            "context_tokens": self.context_tokens, "features": features,
            "max_concurrent_requests": self.max_concurrent_requests.unwrap_or(0),
            "outbound": if workspace_data { "workspace" } else { "prompt_only" },
            "limits": {"run_tokens":run_tokens,"steps":steps}
        });
        if let Some(key) = key {
            profile["secret_file"] = json!(dir.join(Uuid::parse_str(key)?.to_string()));
        }
        let mut model = ChatCompletions::managed(id, profile)?;
        let dir = dir.to_owned();
        let id = id.to_owned();
        model.schedule(&dir.join("shared.sqlite3"), move || {
            let raw: String = state::open(&dir)?.query_row(
                "SELECT config FROM browser_profiles WHERE id=?",
                [&id],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str::<Spec>(&raw)?
                .max_concurrent_requests
                .unwrap_or(0))
        });
        Ok(model)
    }
}

pub(super) struct SharedProfile {
    pub id: String,
    pub profile: crate::protocol::provider::PublicProfile,
    pub limits: crate::agent::Limits,
    pub revision: String,
    pub daily_runs: u32,
    pub command_approval: ApprovalMode,
}

pub(super) fn shared_for_fleet(dir: &Path, db: &Connection) -> Result<Vec<SharedProfile>> {
    use crate::agent::Provider;
    let mut stmt =
        db.prepare("SELECT id,config,key_id,binding FROM browser_profiles ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let raw: String = row.get(1)?;
        let key: Option<String> = row.get(2)?;
        let binding: String = row.get(3)?;
        let Ok(spec) = serde_json::from_str::<Spec>(&raw) else {
            continue;
        };
        if !spec.share_fleet {
            continue;
        }
        let Ok(model) = spec.build(dir, &id, key.as_deref()) else {
            continue;
        };
        let revision = digest(serde_json::to_vec(&(binding, model.scope()))?);
        let limits = model.limits();
        items.push(SharedProfile {
            id,
            profile: model.profile,
            limits,
            revision,
            daily_runs: spec.daily_runs,
            command_approval: spec.command_approval,
        });
    }
    Ok(items)
}

pub(super) fn resolve_fleet(
    dir: &Path,
    db: &Connection,
    id: &str,
) -> Result<(ChatCompletions, u32, String)> {
    use crate::agent::Provider;
    let (raw, key, binding): (String, Option<String>, String) = db.query_row(
        "SELECT config,key_id,binding FROM browser_profiles WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let spec: Spec = serde_json::from_str(&raw)?;
    ensure!(spec.share_fleet, "profile not shared with fleet");
    let model = spec.build(dir, id, key.as_deref())?;
    let revision = digest(serde_json::to_vec(&(binding, model.scope()))?);
    Ok((model, spec.daily_runs, revision))
}

pub(super) fn has_fleet_profiles(db: &Connection) -> Result<bool> {
    let mut stmt = db.prepare("SELECT config FROM browser_profiles")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        if serde_json::from_str::<Spec>(&raw).is_ok_and(|s| s.share_fleet) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn owner_profile_ids(db: &Connection, c: &Client) -> Result<Vec<String>> {
    let managed = management::enabled(db)?;
    let mut stmt = db.prepare(
        "SELECT b.id, b.config FROM browser_profiles b
         JOIN accounts a ON a.uid = b.uid
         WHERE a.owner AND a.name = ?1 AND b.segment = ?2
         ORDER BY b.id",
    )?;
    let mut rows = stmt.query(params![c.actor, c.segment])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let raw: String = row.get(1)?;
        if managed || serde_json::from_str::<Spec>(&raw).is_ok_and(|s| s.share_fleet) {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(super) fn owner_approval(db: &Connection, c: &Client, id: &str) -> Option<ApprovalMode> {
    let raw: String = db
        .query_row(
            "SELECT b.config FROM browser_profiles b
             JOIN accounts a ON a.uid = b.uid
             WHERE a.owner AND a.name = ?1 AND b.segment = ?2 AND b.id = ?3",
            params![c.actor, c.segment, id],
            |r| r.get(0),
        )
        .ok()?;
    let spec: Spec = serde_json::from_str(&raw).ok()?;
    (spec.share_fleet || management::enabled(db).ok()?).then_some(spec.command_approval)
}

// Retire only the owner's old browser profile assignments. Preserve member
// grants, folder identities, provider revisions and every session pin.
pub(super) fn migrate_owner_access(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        INSERT OR IGNORE INTO settings(name,value)
        SELECT 'machine-providers', CASE WHEN EXISTS(SELECT 1 FROM browser_profiles)
            THEN 'upgraded' ELSE 'new' END;
        DELETE FROM grants WHERE EXISTS (
            SELECT 1 FROM browser_profiles b JOIN accounts a ON a.uid=b.uid
            WHERE a.owner AND a.name=grants.actor AND b.segment=grants.segment
            AND (grants.permission='model-'||b.id
              OR substr(grants.permission,instr(grants.permission,':'))=':'||b.id)
        );",
    )?;
    Ok(())
}

// Keep each in-flight request tied to the settings and key it started
// with. The session itself may survive limit changes and key rotations.
pub(super) fn run_policy(
    db: &Connection,
    client: &Client,
    id: &str,
) -> Result<(String, ApprovalMode, bool)> {
    let (binding, key, raw): (String, Option<String>, String) = db.query_row(
        "SELECT binding,key_id,config FROM browser_profiles WHERE segment=? AND id=?",
        params![client.segment, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut spec: Spec = serde_json::from_str(&raw)?;
    // Editor revisions still change on every save. Live runs only need to
    // stop for changes to the binding, credentials or execution policy.
    spec.max_concurrent_requests = None;
    // Older stored specs omit unchecked boxes and empty spending limits.
    // The editor submits those defaults when changing only concurrency.
    for opt in [
        &mut spec.grep,
        &mut spec.create,
        &mut spec.worker_system,
        &mut spec.worker_gpus,
        &mut spec.worker_network,
        &mut spec.web_search,
        &mut spec.fetch_page,
        &mut spec.browser,
    ] {
        opt.get_or_insert(false);
    }
    if let Some(limits) = &mut spec.run_limits {
        limits.model_calls = limits
            .model_calls
            .or_else(|| limits.steps.filter(|n| n.get() != 8));
        limits.steps = None;
        if limits.model_calls.is_none() && limits.tokens.is_none() {
            spec.run_limits = None;
        }
    }
    let version = digest(serde_json::to_vec(&(binding, key, &spec))?);
    Ok((version, spec.command_approval, spec.share_fleet))
}

#[cfg(test)]
fn version(db: &Connection, client: &Client, id: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT version FROM browser_profiles WHERE segment=? AND id=?",
        params![client.segment, id],
        |r| r.get(0),
    )?)
}

pub(super) fn resolve(
    dir: &Path,
    db: &Connection,
    client: &Client,
    id: &str,
) -> Result<(ChatCompletions, u32, String)> {
    let (raw, key, binding): (String, Option<String>, String) = db.query_row(
        "SELECT config,key_id,binding FROM browser_profiles WHERE segment=? AND id=?",
        params![client.segment, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let spec: Spec = serde_json::from_str(&raw)?;
    Ok((
        spec.build(dir, id, key.as_deref())?,
        spec.daily_runs,
        binding,
    ))
}

fn owner(db: &Connection, c: &Client) -> Result<String> {
    ensure!(c.browser, "Browser required");
    c.valid(db)?;
    Ok(db.query_row(
        "SELECT uid FROM accounts WHERE owner AND name=?",
        [&c.actor],
        |r| r.get(0),
    )?)
}

// Retire grants and private credentials with the old account identity.
// Only delete UUID-named keys after the recovery transaction commits.
pub(super) fn forget(db: &Connection, actor: &str) -> Result<Vec<Uuid>> {
    db.execute(
        "DELETE FROM grants WHERE actor=?1 AND EXISTS (
            SELECT 1 FROM browser_profiles b JOIN accounts a ON a.uid=b.uid
            WHERE a.name=?1 AND b.segment=grants.segment AND grants.permission='model-'||b.id)",
        [actor],
    )?;
    let mut stmt = db.prepare(
        "DELETE FROM browser_profiles WHERE uid=(SELECT uid FROM accounts WHERE name=?) RETURNING key_id",
    )?;
    let mut keys = Vec::new();
    let mut rows = stmt.query([actor])?;
    while let Some(row) = rows.next()? {
        if let Some(key) = row.get::<_, Option<String>>(0)? {
            keys.push(Uuid::parse_str(&key)?);
        }
    }
    Ok(keys)
}

pub(super) fn settings(dir: &Path, db: &Connection, c: &Client) -> Result<Value> {
    let uid = owner(db, c)?;
    let managed = management::enabled(db)?;
    let mut q = db.prepare("SELECT id,config,key_id,version FROM browser_profiles WHERE uid=? AND segment=? ORDER BY id")?;
    let mut items = vec![];
    let mut grants = db.prepare(
        "SELECT w.binding FROM grants g JOIN available_workspaces w ON w.name=g.worker WHERE actor=? AND segment=? AND permission=? ORDER BY worker",
    )?;
    let mut rows = q.query(params![uid, c.segment])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let mut spec: Spec = serde_json::from_str(&row.get::<_, String>(1)?)?;
        spec.max_concurrent_requests.get_or_insert(0);
        let workers = if managed {
            vec![]
        } else {
            grants
                .query_map(params![c.actor, c.segment, format!("model-{id}")], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let key: Option<String> = row.get(2)?;
        let mut profile = json!({"id":id, "spec":spec, "workers":workers, "has_key":key.is_some(), "version":row.get::<_,String>(3)?});
        // Only the owner sees this flag. Never send file names, bytes or OS errors.
        if let Some(key) = key
            && !Uuid::parse_str(&key)
                .is_ok_and(|id| read_credential(&dir.join(id.to_string()), None).is_ok())
        {
            profile["credential_error"] = json!(true);
        }
        items.push(profile);
    }
    let upgraded = managed && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE name='machine-providers' AND value='upgraded')",
        [], |r| r.get::<_,bool>(0))?;
    Ok(
        json!({"presets":presets(),"profiles":items,"machine_wide":managed,"upgraded":upgraded,"run_limits":true,"context_replies":true,"account_tool_limit":true,"file_tools":true,"worker_context":true,"local_web_tools":true}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    id: String,
    version: Option<String>,
    spec: Option<Spec>,
    workers: Option<Vec<String>>,
    key: Option<String>,
    #[serde(default)]
    remove: bool,
}

// Grants reference the exact advertised model revision and folder bindings
// shown to the owner. The chat host never handles the publisher's key.
pub(super) fn publications(app: &App, db: &Connection, c: &Client) -> Result<Vec<Value>> {
    owner(db, c)?;
    let agent = c.agent_id(db, &app.host_pin, &app.cfg.origin)?;
    let mut rows = vec![];
    for model in app.hub.providers.authorized(db, c)? {
        let ids=db.prepare("SELECT w.binding FROM grants g JOIN available_workspaces w ON w.name=g.worker WHERE actor=? AND segment=? AND permission=? ORDER BY w.binding")?
          .query_map(params![c.actor,c.segment,format!("model-{}",model.selector)],|r|r.get::<_,String>(0))?
          .collect::<rusqlite::Result<Vec<_>>>()?;
        let version = digest(serde_json::to_vec(&(model.choice(&agent), &ids))?);
        rows.push(json!({"model":model,"version":version,"workspaces":ids}));
    }
    Ok(rows)
}
fn assign(
    app: &App,
    db: &mut Connection,
    c: &Client,
    input: Change,
    check: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(
        input.key.is_none() && input.spec.is_none() && !input.remove,
        "Invalid publication"
    );
    let version = input.version.context("Missing version")?;
    ensure!(
        publications(app, &tx, c)?
            .iter()
            .any(|row| row["model"]["selector"] == input.id && row["version"] == version),
        "Model or permissions changed"
    );
    let permission = format!("model-{}", input.id);
    tx.execute(
        "DELETE FROM grants WHERE actor=? AND segment=? AND permission=?",
        params![c.actor, c.segment, permission],
    )?;
    for id in input.workers.context("Select workspaces")? {
        let worker: String = tx.query_row(
            "SELECT name FROM available_workspaces WHERE binding=?",
            [id],
            |r| r.get(0),
        )?;
        let rights = c.rights(&tx, &worker)?;
        ensure!(
            rights.contains("read") && rights.contains("history"),
            "Workspace unavailable"
        );
        tx.execute(
            "INSERT INTO grants VALUES(?,?,?,?)",
            params![c.actor, c.segment, worker, permission],
        )?;
    }
    check(&tx)?;
    api::check_discovery(app, &tx, c).map_err(|_| anyhow::anyhow!("Discovery unavailable"))?;
    tx.commit()?;
    Ok(())
}

pub(super) async fn change(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(input): Json<Change>,
) -> Result<StatusCode, StatusCode> {
    if app.manager.managed || !app.cfg.browser_providers {
        return Err(StatusCode::FORBIDDEN);
    }
    let (mut db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if !c.browser || app.cfg.profiles.contains_key(&input.id) || input.id == "mock" {
        return Err(StatusCode::FORBIDDEN);
    }
    if input.id.contains('/') {
        assign(&app, &mut db, &c, input, |_| Ok(())).map_err(|_| StatusCode::BAD_REQUEST)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    // Reject a change that would put the owner's discovery response over
    // the transport limit. Otherwise the editor itself becomes unreachable.
    apply_checked(&app.dir, &mut db, &c, input, |tx| {
        api::check_discovery(&app, tx, &c)
            .map(drop)
            .map_err(|_| anyhow::anyhow!("Discovery unavailable"))
    })
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn managed_change(
    app: &App,
    db: &mut Connection,
    client: &Client,
    input: Change,
    check: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    ensure!(
        app.manager.managed
            && app.cfg.browser_providers
            && !app.cfg.profiles.contains_key(&input.id),
        "Provider changes disabled"
    );
    // A client offering a folder allowlist expects narrower access. Never
    // silently reinterpret that save as machine-wide.
    ensure!(
        input.workers.is_none(),
        "Update the dashboard to manage providers"
    );
    apply_checked(&app.dir, db, client, input, |tx| {
        check(tx)?;
        api::check_discovery(app, tx, client)
            .map(drop)
            .map_err(|_| anyhow::anyhow!("Discovery unavailable"))
    })
}

fn apply_checked(
    dir: &Path,
    db: &mut Connection,
    c: &Client,
    input: Change,
    check: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    let id = input.id;
    name(&id)?;
    ensure!(
        id.starts_with("web-") && id.len() > 4,
        "Invalid browser profile"
    );
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let uid = owner(&tx, c)?;
    let existing = tx
        .query_row(
            "SELECT config,key_id,version FROM browser_profiles WHERE id=? AND uid=? AND segment=?",
            params![id, uid, c.segment],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    ensure!(
        existing.as_ref().map(|x| &x.2) == input.version.as_ref(),
        "Profile changed"
    );
    let old_key = existing.as_ref().and_then(|x| x.1.as_deref());
    let permission = format!("model-{id}");
    if existing.is_none() {
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM browser_profiles", [], |r| r.get(0))?;
        ensure!(count < 32 && !tx.query_row("SELECT EXISTS(SELECT 1 FROM grants WHERE permission=? OR substr(permission,instr(permission,':'))=?)",
            params![permission,format!(":{id}")], |r|r.get::<_,bool>(0))?, "Name reserved or limit reached");
    }
    tx.execute(
        "DELETE FROM grants WHERE actor=? AND segment=? AND (permission=? OR substr(permission,instr(permission,':'))=?)",
        params![c.actor, c.segment, permission, format!(":{id}")],
    )?;
    let mut new_key = None;
    if input.remove {
        ensure!(existing.is_some(), "Unknown profile");
        tx.execute(
            "DELETE FROM grants WHERE segment=? AND (permission=? OR substr(permission,instr(permission,':'))=?)",
            params![c.segment, permission, format!(":{id}")],
        )?;
        tx.execute("DELETE FROM browser_profiles WHERE id=?", [&id])?;
    } else {
        let mut spec = input.spec.context("Missing configuration")?;
        let workers = if management::enabled(&tx)? {
            Vec::new()
        } else {
            input.workers.context("Select workspaces")?
        };
        ensure!(workers.len() <= 256, "Select workspaces");
        let mode = match spec.command_approval {
            ApprovalMode::Ask => "ask",
            ApprovalMode::Task => "task",
            ApprovalMode::Unattended => "unattended",
        };
        for binding in workers {
            let worker: String = tx.query_row(
                "SELECT name FROM available_workspaces WHERE binding=?",
                [binding],
                |r| r.get(0),
            )?;
            let rights = c.rights(&tx, &worker)?;
            ensure!(
                rights.contains("read") && rights.contains("history"),
                "Workspace unavailable"
            );
            tx.execute(
                "INSERT INTO grants VALUES(?,?,?,?)",
                params![c.actor, c.segment, worker, permission],
            )?;
            if spec.sandbox || spec.host {
                for extra in ["approve", "output"] {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants VALUES(?,?,?,?)",
                        params![c.actor, c.segment, worker, extra],
                    )?;
                }
                if spec.sandbox {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants VALUES(?,?,?,?)",
                        params![c.actor, c.segment, worker, format!("{mode}-sandbox:{id}")],
                    )?;
                }
                if spec.host {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants VALUES(?,?,?,?)",
                        params![c.actor, c.segment, worker, format!("{mode}-host:{id}")],
                    )?;
                }
            }
        }
        if let Some((raw, _, _)) = &existing {
            let old: Spec = serde_json::from_str(raw)?;
            // An older dashboard cannot edit independent limits. Preserve
            // them on key rotation or changes to unrelated options.
            spec.max_concurrent_requests =
                spec.max_concurrent_requests.or(old.max_concurrent_requests);
            spec.grep = spec.grep.or(old.grep.filter(|_| spec.read));
            spec.create = spec.create.or(old.create.filter(|_| spec.patch));
            spec.worker_system = spec.worker_system.or(old.worker_system);
            spec.worker_gpus = spec.worker_gpus.or(old.worker_gpus);
            spec.worker_network = spec.worker_network.or(old.worker_network);
            spec.web_search = spec.web_search.or(old.web_search);
            spec.fetch_page = spec.fetch_page.or(old.fetch_page);
            spec.browser = spec.browser.or(old.browser);
            if spec.run_limits.is_none() {
                spec.run_limits = old.run_limits;
            }
            ensure!(
                old.endpoint == spec.endpoint && old.destination == spec.destination,
                "Use a new profile for a new endpoint"
            );
        }
        spec.max_concurrent_requests.get_or_insert(0);
        // Validate fully before writing any credential. Never deserialize
        // credential paths, trust anchors or arbitrary tool features here.
        spec.build(dir, &id, None)?;
        if let Some(key) = input.key.as_ref() {
            ensure!(
                !key.is_empty() && key.len() <= 4096 && key.bytes().all(|c| c.is_ascii_graphic()),
                "Invalid key"
            );
            new_key = Some(Uuid::new_v4().to_string());
        }
        let key_id = new_key.as_deref().or(old_key);
        let raw = serde_json::to_string(&spec)?;
        let version = Uuid::new_v4().to_string();
        if existing.is_some() {
            tx.execute(
                "UPDATE browser_profiles SET config=?,key_id=?,version=? WHERE id=?",
                params![raw, key_id, version, id],
            )?;
        } else {
            tx.execute("INSERT INTO browser_profiles(id,uid,segment,config,key_id,version,binding) VALUES(?,?,?,?,?,?,?)",
                params![id,uid,c.segment,raw,key_id,version,Uuid::new_v4().to_string()])?;
        }
        if let (Some(key), Some(file)) = (input.key, &new_key) {
            create(&dir.join(file), key.as_bytes())?;
        }
        // Verify the persisted profile and credential file resolve cleanly before commit.
        if let Err(e) = spec.build(dir, &id, key_id) {
            if let Some(file) = new_key {
                let _ = fs::remove_file(dir.join(file));
            }
            return Err(e);
        }
    }
    let checked = if input.remove { Ok(()) } else { check(&tx) };
    if let Err(e) = checked.and_then(|()| Ok(tx.commit()?)) {
        if let Some(file) = new_key {
            let _ = fs::remove_file(dir.join(file));
        }
        return Err(e);
    }
    if (input.remove || new_key.is_some())
        && let Some(file) = old_key
    {
        // The change has committed. Cleanup must not report a failed save
        // or suppress the inventory notification to other browsers.
        match Uuid::parse_str(file) {
            Ok(key) => {
                if let Err(err) = fs::remove_file(dir.join(key.to_string()))
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!(
                        "Provider saved but retired key cleanup failed: {}",
                        err.kind()
                    );
                }
            }
            Err(_) => eprintln!("Provider saved but retired key reference was invalid"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(dir: &Path, db: &mut Connection, c: &Client, input: Change) -> Result<()> {
        apply_checked(dir, db, c, input, |_| Ok(()))
    }

    #[test]
    fn worker_details_and_reviewed_search_are_separate_opt_ins() -> Result<()> {
        use crate::agent::Provider;
        use crate::metadata::Section;
        use crate::protocol::{ToolRequest, ToolResult, Tools};
        struct Gateway(bool);
        impl Tools for Gateway {
            fn gateway_tool(&self, name: &str) -> bool {
                self.0 && name == "web_search"
            }
            fn execute(&self, _: &ToolRequest) -> ToolResult {
                panic!("unexpected dispatch")
            }
        }
        let mut spec: Spec = serde_json::from_value(json!({
            "endpoint":"https://model.example/v1","destination":"hosted","model":"demo",
            "daily_runs":7,"reply_tokens":512,"context_tokens":8192
        }))?;
        let build = |s: &Spec| s.build(Path::new("."), "web-demo", None);
        let original = build(&spec)?;
        assert!(original.worker_sections().is_empty());
        assert!(original.tools(&Gateway(true)).is_empty());
        spec.worker_gpus = Some(true);
        spec.worker_system = Some(true);
        let info = build(&spec)?;
        assert_eq!(info.worker_sections(), [Section::System, Section::Gpus]);
        assert_ne!(info.scope(), original.scope());
        assert!(info.tools(&Gateway(true)).is_empty());
        spec.worker_network = Some(true);
        spec.web_search = Some(true);
        spec.fetch_page = Some(true);
        let web = build(&spec)?;
        assert_ne!(info.scope(), web.scope());
        assert!(web.worker_sections().contains(&Section::Network));
        assert_eq!(web.tools(&Gateway(true)), ["web_search"]);
        assert!(web.tools(&Gateway(false)).is_empty());
        spec.destination = "local".into();
        spec.endpoint = "http://127.0.0.1:8080/v1".into();
        let local_web = build(&spec)?;
        assert_eq!(local_web.tools(&Gateway(true)), ["web_search"]);
        assert!(local_web.tools(&Gateway(false)).is_empty());
        Ok(())
    }

    #[test]
    fn expanded_file_tools_require_both_grants_and_worker_support() -> Result<()> {
        use crate::protocol::{Effect, ToolRequest, ToolResult, Tools};
        struct Fixture(bool);
        impl Tools for Fixture {
            fn execute(&self, _: &ToolRequest) -> ToolResult {
                ToolResult::Denied
            }
            fn supports(&self, _: Effect) -> bool {
                true
            }
            fn file_tool(&self, _: &str) -> bool {
                self.0
            }
        }
        let mut spec: Spec = serde_json::from_value(json!({
            "endpoint":"http://127.0.0.1:11434/v1","destination":"local","model":"test",
            "context_tokens":8192,"reply_tokens":512,"daily_runs":2,"read":true,"patch":true
        }))?;
        let build = |s: &Spec| s.build(Path::new("."), "web-local", None);
        let old = build(&spec)?.profile.tools(Some(&Fixture(true)));
        assert!(!old.contains(&"grep") && !old.contains(&"create"));
        spec.grep = Some(true);
        spec.create = Some(true);
        let model = build(&spec)?;
        assert!(old.contains(&"edit_lines"));
        assert_eq!(
            model.profile.tools(Some(&Fixture(false))),
            ["list", "read", "search", "patch"]
        );
        let names = model.profile.tools(Some(&Fixture(true)));
        assert!(names.contains(&"grep") && names.contains(&"create"));
        spec.read = false;
        assert!(build(&spec).is_err());
        spec.read = true;
        spec.patch = false;
        assert!(build(&spec).is_err());
        Ok(())
    }

    #[test]
    fn managed_run_limits_are_independent_and_backwards_compatible() -> Result<()> {
        use crate::agent::Provider;
        let mut spec: Spec = serde_json::from_value(json!({
            "endpoint":"http://127.0.0.1:11434/v1","destination":"local","model":"test",
            "context_tokens":8192,"reply_tokens":512,"daily_runs":2
        }))?;
        let build = |s: &Spec| s.build(Path::new("."), "web-local", None);
        let original = build(&spec)?;
        assert_eq!(original.limits().run_tokens, None);
        assert_eq!(original.limits().legacy_reply_tokens, None);
        let current = serde_json::to_value(&spec)?;
        assert!(current.get("reply_tokens").is_none());
        assert_eq!(
            build(&serde_json::from_value(current)?)?.limits(),
            original.limits()
        );
        assert_eq!(original.limits().steps, None);
        spec.run_limits = Some(serde_json::from_value(json!({"steps":8}))?);
        assert_eq!(build(&spec)?.limits().steps, None);
        for n in [1, 8, 33, 500] {
            spec.run_limits = Some(serde_json::from_value(json!({"model_calls":n}))?);
            assert_eq!(build(&spec)?.limits().steps.unwrap().get(), n);
        }
        spec.run_limits = Some(serde_json::from_value(json!({"tokens":48000,"steps":20}))?);
        let edited = build(&spec)?;
        assert_eq!(edited.limits().context_tokens, 8192);
        assert_eq!(edited.limits().run_tokens, Some(48_000));
        assert_eq!(edited.limits().steps.unwrap().get(), 20);
        assert_eq!(edited.scope(), original.scope());
        assert!(serde_json::from_value::<RunLimits>(json!({"steps":0})).is_err());
        assert!(serde_json::from_value::<RunLimits>(json!({"model_calls":0})).is_err());
        for tokens in [1, 1_000_001] {
            spec.run_limits = Some(serde_json::from_value(json!({"tokens":tokens}))?);
            assert!(build(&spec).is_err());
        }
        Ok(())
    }

    #[test]
    fn editing_is_owner_only_versioned_and_cannot_retarget_a_key() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        state::administer(dir, "bootstrap", &["ari"])?;
        state::administer(dir, "invite", &["sam"])?;
        let mut db = state::init(dir)?;
        let browser = |actor: &str| Client {
            id: actor.into(),
            browser: true,
            actor: actor.into(),
            segment: "lab".into(),
        };
        let ari = browser("ari");
        let sam = browser("sam");
        db.execute(
            "INSERT INTO workers(name,fingerprint,cert) VALUES('dev','pin',x'00')",
            [],
        )?;
        db.execute(
            "INSERT INTO workspaces(name,machine,root,label,binding) VALUES('dev','dev','root','Dev','dev-folder')",
            [],
        )?;
        for actor in ["ari", "sam"] {
            db.execute(
                "INSERT INTO clients VALUES(?1,?1,?1,'nexus-account',NULL,?2)",
                params![actor, i64::MAX],
            )?;
            state::admin(
                dir,
                "grant",
                &[actor, "lab", "dev", "member,discover,read,history"],
            )?;
        }
        let mut input = json!({"id":"web-local","workers":["dev-folder"],"key":"fixture-private-key",
            "spec":{"endpoint":"http://127.0.0.1:11434/v1","destination":"local",
            "model":"model-one","usage":false,"read":false,"reply_tokens":512,
            "daily_runs":7,"context_tokens":8192}});
        let change = |v: &Value| serde_json::from_value::<Change>(v.clone()).unwrap();
        assert!(apply(dir, &mut db, &sam, change(&input)).is_err());
        assert!(settings(dir, &db, &sam).is_err());
        let mut terminal = ari.clone();
        terminal.browser = false;
        assert!(apply(dir, &mut db, &terminal, change(&input)).is_err());
        input["spec"]["secret_file"] = json!("/private/config");
        assert!(serde_json::from_value::<Change>(input.clone()).is_err());
        input["spec"].as_object_mut().unwrap().remove("secret_file");
        input["workers"] = json!(["ungranted"]);
        assert!(apply(dir, &mut db, &ari, change(&input)).is_err());
        input["workers"] = json!(["dev-folder"]);
        let mut written = None;
        assert!(
            apply_checked(dir, &mut db, &ari, change(&input), |tx| {
                written = Some(
                    tx.query_row("SELECT key_id FROM browser_profiles", [], |r| {
                        r.get::<_, String>(0)
                    })?,
                );
                bail!("Response too large")
            })
            .is_err()
        );
        assert!(!dir.join(written.unwrap()).exists());
        assert!(!ari.rights(&db, "dev")?.contains("model-web-local"));
        apply(dir, &mut db, &ari, change(&input))?;
        assert!(apply(dir, &mut db, &ari, change(&input)).is_err());
        let info = settings(dir, &db, &ari)?;
        assert!(!info.to_string().contains("fixture-private-key"));
        assert_eq!(info["profiles"][0]["has_key"], true);
        assert!(resolve(dir, &db, &ari, "web-local").is_ok());
        let prior = version(&db, &ari, "web-local")?;
        let (live, quota, binding) = resolve(dir, &db, &ari, "web-local")?;
        assert_eq!(quota, 7);
        let policy = run_policy(&db, &ari, "web-local")?;
        let mut resize = input.clone();
        resize["version"] = json!(prior);
        resize["key"] = Value::Null;
        resize["spec"]["max_concurrent_requests"] = json!(33);
        assert!(apply(dir, &mut db, &ari, change(&resize)).is_err());
        resize["spec"]["max_concurrent_requests"] = json!(32);
        resize["spec"]["run_limits"] = json!({"tokens":null});
        resize["spec"]["worker_network"] = json!(false);
        apply(dir, &mut db, &ari, change(&resize))?;
        assert_eq!(crate::agent::Provider::max_concurrent_requests(&live), 32);
        assert_eq!(run_policy(&db, &ari, "web-local")?, policy);
        assert_ne!(version(&db, &ari, "web-local")?, prior);
        let info = settings(dir, &db, &ari)?;
        let key_file = |db: &Connection| -> Result<PathBuf> {
            Ok(dir.join(
                db.query_row("SELECT key_id FROM browser_profiles", [], |r| {
                    r.get::<_, String>(0)
                })?,
            ))
        };
        let key = key_file(&db)?;
        assert_eq!(read(&key)?, b"fixture-private-key");
        input["version"] = info["profiles"][0]["version"].clone();
        input["key"] = Value::Null;
        input["spec"]["endpoint"] = json!("https://other.example/v1");
        input["spec"]["destination"] = json!("hosted");
        assert!(apply(dir, &mut db, &ari, change(&input)).is_err());
        assert!(ari.rights(&db, "dev")?.contains("model-web-local"));
        input["spec"] = info["profiles"][0]["spec"].clone();
        input["key"] = json!("rotated");
        apply(dir, &mut db, &ari, change(&input))?;
        assert!(!key.exists());
        let key = key_file(&db)?;
        input["version"] = json!(version(&db, &ari, "web-local")?);
        // A lost credential must be repairable even though the database
        // still records a key and cleanup will find no previous file.
        assert!(info["profiles"][0].get("credential_error").is_none());
        fs::remove_file(&key)?;
        let broken = settings(dir, &db, &ari)?;
        assert_eq!(broken["profiles"][0]["credential_error"], true);
        assert_eq!(broken["profiles"][0]["workers"], json!(["dev-folder"]));
        assert!(
            !broken
                .to_string()
                .contains(key.file_name().unwrap().to_str().unwrap())
        );
        assert!(resolve(dir, &db, &ari, "web-local").is_err());
        input["key"] = json!("replaced");
        apply(dir, &mut db, &ari, change(&input))?;
        assert!(!key.exists());
        let key = key_file(&db)?;
        assert_eq!(read(&key)?, b"replaced");
        assert_ne!(version(&db, &ari, "web-local")?, prior);
        assert_eq!(resolve(dir, &db, &ari, "web-local")?.2, binding);
        assert!(apply(dir, &mut db, &ari, change(&input)).is_err());
        let repaired = settings(dir, &db, &ari)?;
        assert!(repaired["profiles"][0].get("credential_error").is_none());
        let version = repaired["profiles"][0]["version"].clone();
        apply(
            dir,
            &mut db,
            &ari,
            change(&json!({"id":"web-local","version":version,"remove":true})),
        )?;
        assert!(!key.exists());
        assert!(!ari.rights(&db, "dev")?.contains("model-web-local"));
        input["version"] = Value::Null;
        apply(dir, &mut db, &ari, change(&input))?;
        assert_ne!(resolve(dir, &db, &ari, "web-local")?.2, binding);
        let retired = key_file(&db)?;
        state::administer(dir, "recover", &["ari"])?;
        assert!(!retired.exists());
        assert_eq!(
            db.query_row("SELECT count(*) FROM browser_profiles", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert!(resolve(dir, &db, &ari, "web-local").is_err());
        Ok(())
    }

    #[test]
    fn managed_upgrade_makes_private_profiles_local_to_the_owner_without_changing_fleet_sharing()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        state::administer(dir, "bootstrap", &["ari"])?;
        state::administer(dir, "invite", &["sam"])?;
        let mut db = state::init(dir)?;
        let browser = |actor: &str| Client {
            id: actor.into(),
            browser: true,
            actor: actor.into(),
            segment: "lab".into(),
        };
        let ari = browser("ari");
        let sam = browser("sam");
        for actor in ["ari", "sam"] {
            db.execute(
                "INSERT INTO clients VALUES(?1,?1,?1,'nexus-account',NULL,?2)",
                params![actor, i64::MAX],
            )?;
        }
        let make = |id: &str, share_fleet: bool, approval: &str| {
            serde_json::from_value::<Change>(json!({
                "id": id,
                "workers": [],
                "spec": {
                    "endpoint": "http://127.0.0.1:11434/v1",
                    "destination": "local",
                    "model": "qwen",
                    "usage": false,
                    "read": true,
                    "host": true,
                    "command_approval": approval,
                    "share_fleet": share_fleet,
                    "reply_tokens": 512,
                    "daily_runs": 10,
                    "context_tokens": 8192
                }
            }))
            .unwrap()
        };
        apply(dir, &mut db, &ari, make("web-private", false, "ask"))?;
        apply(dir, &mut db, &ari, make("web-shared", true, "task"))?;

        assert_eq!(
            owner_profile_ids(&db, &ari)?,
            vec!["web-shared".to_string()]
        );
        assert!(owner_profile_ids(&db, &sam)?.is_empty());

        assert_eq!(owner_approval(&db, &sam, "web-shared"), None);
        assert_eq!(
            owner_approval(&db, &ari, "web-shared"),
            Some(ApprovalMode::Task)
        );
        assert_eq!(owner_approval(&db, &ari, "web-private"), None);

        // Upgrading a managed agent retires only owner assignments. Private
        // credentials, session pins and member choices must survive unchanged.
        let before = resolve(dir, &db, &ari, "web-private")?.2;
        db.execute_batch(
            "
            INSERT INTO settings SELECT 'managed-owner',uid FROM accounts WHERE owner;
            INSERT INTO grants VALUES ('ari','lab','project','model-web-private'),
                ('ari','lab','project','unattended-host:web-private'),
                ('ari','lab','project','patch'),
                ('sam','lab','project','model-web-private'),
                ('sam','lab','project','ask-host:web-private');",
        )?;
        migrate_owner_access(&db)?;
        migrate_owner_access(&db)?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM grants WHERE actor='ari'", [], |r| r
                .get::<_, i64>(
                0
            ))?,
            1
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM grants WHERE actor='sam'", [], |r| r
                .get::<_, i64>(
                0
            ))?,
            2
        );
        assert_eq!(resolve(dir, &db, &ari, "web-private")?.2, before);
        assert_eq!(owner_profile_ids(&db, &ari)?, ["web-private", "web-shared"]);
        assert_eq!(
            owner_approval(&db, &ari, "web-private"),
            Some(ApprovalMode::Ask)
        );
        assert_eq!(owner_approval(&db, &sam, "web-private"), None);
        assert!(owner_profile_ids(&db, &sam)?.is_empty());
        let info = settings(dir, &db, &ari)?;
        assert_eq!(info["machine_wide"], true);
        assert_eq!(info["upgraded"], true);
        assert_eq!(shared_for_fleet(dir, &db)?.len(), 1);
        let mut new = make("web-after", false, "task");
        new.workers = None;
        apply(dir, &mut db, &ari, new)?;
        assert_eq!(
            owner_approval(&db, &ari, "web-after"),
            Some(ApprovalMode::Task)
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM grants WHERE permission LIKE '%web-after'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let rights = ari.rights(&db, state::CHAT_ONLY)?;
        assert!(
            !rights.contains("read") && !rights.contains("approve") && !rights.contains("output")
        );
        assert!(sam.rights(&db, state::CHAT_ONLY).is_err());
        assert!(name(state::CHAT_ONLY).is_err());
        assert!(ari.rights(&db, "missing").is_err());
        let mut other = ari.clone();
        other.segment = "other".into();
        assert!(other.rights(&db, state::CHAT_ONLY).is_err());
        assert!(owner_profile_ids(&db, &other)?.is_empty());
        Ok(())
    }
}
