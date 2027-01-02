//! Personal session policy and the non-actionable side of the chat stream.
use super::{
    api::App,
    approval_profiles::*,
    state::{Client, Scope},
    *,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use protocol::{RunId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Profile {
    Preset(Preset),
    Custom(Custom),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Restricted,
    ReadOnly,
    Unrestricted,
    Turbo,
}

impl Profile {
    pub fn rule(&self, name: &str) -> Rule {
        use Rule::*;
        let read = crate::protocol::AGENT_TOOLS.contains(&name)
            || matches!(name, "list" | "read" | "search" | "grep" | "range");
        match self {
            Self::Preset(Preset::ReadOnly) => {
                if read {
                    Auto
                } else {
                    Block
                }
            }
            Self::Preset(Preset::Restricted) => {
                if read {
                    Auto
                } else {
                    Ask
                }
            }
            Self::Preset(Preset::Unrestricted) => Configured,
            Self::Preset(Preset::Turbo) => Auto,
            Self::Custom(p) => match name {
                _ if read => p.rules.reads,
                "patch" | "create" | "edit_lines" => p.rules.files,
                "test" => p.rules.tests,
                "sandbox" => p.rules.sandbox,
                "powershell" | "shell" => p.rules.host,
                "web_search" => p.rules.search,
                "fetch_page" | "browser" => p.rules.web,
                "edit_prompt" => p.rules.preferences,
                _ => Block,
            },
        }
    }
}

pub(super) fn settings(db: &Connection, c: &Client) -> Result<Settings> {
    let raw: Option<String> = db.query_row(
        "SELECT settings FROM approval_settings WHERE uid=(SELECT uid FROM accounts WHERE name=?)",
        [&c.actor], |r| r.get(0),
    ).optional()?;
    Ok(raw
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}

pub fn add_settings(db: &Connection, c: &Client, response: &mut Value) -> Result<()> {
    response["approval_settings"] = json!(settings(db, c)?);
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Select {
    session: SessionId,
    expected: i64,
    profile: Profile,
    // Older dashboards only ask to save the profile. Their confirmation
    // must never silently start automatic execution.
    #[serde(default)]
    unlock_turbo: bool,
}

impl Select {
    // A session's selection follows its actor to other clients, including
    // independently paired ones that can honor automatic approvals.
    pub(super) fn requires_confirmation(&self) -> bool {
        match &self.profile {
            Profile::Preset(Preset::ReadOnly | Preset::Restricted) => false,
            Profile::Preset(_) => true,
            Profile::Custom(custom) => {
                let r = &custom.rules;
                [
                    r.files,
                    r.tests,
                    r.sandbox,
                    r.host,
                    r.search,
                    r.web,
                    r.preferences,
                ]
                .iter()
                .any(|rule| !matches!(rule, Rule::Block | Rule::Ask))
            }
        }
    }
}

#[derive(Serialize)]
pub(super) struct Selection {
    version: i64,
    profile: Profile,
}

impl Selection {
    pub(super) fn status(&self, id: SessionId, reviews: Option<&hosted::Reviews>) -> Value {
        let mut value = json!(self);
        if self.profile == Profile::Preset(Preset::Turbo)
            && let Some(grant) = reviews.and_then(|r| r.turbo(id, self.version))
        {
            value["turbo_ms"] = json!(grant.remaining().as_millis() as u64);
        }
        value
    }
}

pub fn current(db: &Connection, c: &Client, id: SessionId) -> Result<Option<Selection>> {
    let row = db
        .query_row(
            "SELECT id,profile FROM session_profiles
        WHERE session=? AND uid=(SELECT uid FROM accounts WHERE name=?) ORDER BY id DESC LIMIT 1",
            params![id.to_string(), c.actor],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    row.map(|(version, p)| {
        Ok(Selection {
            version,
            profile: serde_json::from_str(&p)?,
        })
    })
    .transpose()
}

fn select(db: &Connection, c: &Client, change: Select) -> Result<Selection> {
    let id = change.session;
    let scope = Scope::load(db, c, id, true)?;
    ensure!(
        runs::parent(db, id)?.is_none(),
        "inherited approval profile"
    );
    ensure!(
        scope.worker != state::CHAT_ONLY
            && scope.permits_model(db, c, &c.rights(db, &scope.worker)?),
        "unavailable"
    );
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE session=? AND finished=0)",
            [id.to_string()],
            |r| r.get::<_, bool>(0)
        )?,
        "busy"
    );
    if let Profile::Custom(p) = &change.profile {
        ensure!(p.valid(), "invalid profile")
    }
    let previous = current(db, c, id)?;
    ensure!(
        previous.as_ref().map_or(0, |s| s.version) == change.expected,
        "profile changed"
    );
    if let Some(s) = &previous
        && s.profile == change.profile
    {
        return Ok(previous.unwrap());
    }
    db.execute(
        "INSERT INTO session_profiles(session,uid,actor,profile,previous,time_ms,after_seq)
        SELECT ?1,uid,name,?3,?4,?5,coalesce((SELECT max(seq) FROM events WHERE session=?1),0)
        FROM accounts WHERE name=?2",
        params![
            id.to_string(),
            c.actor,
            serde_json::to_string(&change.profile)?,
            previous
                .map(|s| serde_json::to_string(&s.profile))
                .transpose()?,
            now() as i64
        ],
    )?;
    Ok(Selection {
        version: db.last_insert_rowid(),
        profile: change.profile,
    })
}

fn update<T>(
    app: &App,
    headers: &HeaderMap,
    f: impl FnOnce(&Connection, &Client) -> Result<T>,
) -> Result<Json<T>, StatusCode> {
    let (mut db, c) = app.client(headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if !c.browser {
        return Err(StatusCode::FORBIDDEN);
    }
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    c.valid(&tx).map_err(|_| StatusCode::UNAUTHORIZED)?;
    let value = f(&tx, &c).map_err(|_| StatusCode::CONFLICT)?;
    tx.commit().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(value))
}

pub(super) async fn choose(
    State(app): State<Arc<App>>,
    confirmed: Option<axum::Extension<hosted::Confirmed>>,
    reviews: Option<axum::Extension<hosted::Reviews>>,
    policy: Option<axum::Extension<tokio::sync::watch::Receiver<u64>>>,
    headers: HeaderMap,
    Json(data): Json<Select>,
) -> Result<Json<Value>, StatusCode> {
    let session = data.session;
    let unlock = data.unlock_turbo;
    let reviews = reviews.as_deref();
    let Json(selection) = update(&app, &headers, |db, c| {
        if unlock {
            ensure!(
                data.profile == Profile::Preset(Preset::Turbo)
                    && c.nexus_account(db)?
                    && reviews.is_some()
                    && policy
                        .as_ref()
                        .is_some_and(|p| !p.has_changed().unwrap_or(true)),
                "Turbo unavailable"
            );
        }
        if data.requires_confirmation() && c.nexus_account(db)? {
            ensure!(
                confirmed.is_some(),
                "Confirm this approval profile with Nexus"
            );
        }
        select(db, c, data)
    })?;
    // Only the committed selection may authorize subsequent runs.
    if let Some(reviews) = reviews {
        if unlock {
            reviews.unlock(
                session,
                selection.version,
                confirmed.ok_or(StatusCode::FORBIDDEN)?.0,
                policy.ok_or(StatusCode::FORBIDDEN)?.0,
            );
        } else {
            reviews.lock(session);
        }
    }
    Ok(Json(selection.status(session, reviews)))
}

pub(super) async fn save(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(data): Json<Save>,
) -> Result<Json<Settings>, StatusCode> {
    update(&app, &headers, |db, c| {
        let next = data
            .checked(&settings(db, c)?)
            .context("invalid settings")?;
        db.execute(
            "INSERT OR REPLACE INTO approval_settings(uid,settings)
             SELECT uid,? FROM accounts WHERE name=?",
            params![serde_json::to_string(&next)?, c.actor],
        )?;
        Ok(next)
    })
}

// Called inside the same immediate transaction that admits a run. Clients
// without a selector retain configured behavior until a selection is made.
pub fn pin(
    db: &Connection,
    c: &Client,
    id: SessionId,
    run: RunId,
    expected: Option<i64>,
) -> Result<Option<Profile>> {
    let selected = current(db, c, id)?;
    if let Some(v) = expected {
        ensure!(
            selected.as_ref().is_some_and(|s| s.version == v),
            "approval profile changed"
        )
    }
    // A legacy or chat-only turn has no approval profile to display.
    let Some(Selection { profile, .. }) = selected else {
        return Ok(None);
    };
    db.execute(
        "INSERT INTO run_profiles VALUES(?,?)",
        params![run.to_string(), serde_json::to_string(&profile)?],
    )?;
    Ok(Some(profile))
}

// Share labels and revision numbers, never a collaborator's custom rules.
fn label(raw: Option<String>) -> Result<Value> {
    Ok(
        match raw
            .map(|s| serde_json::from_str::<Profile>(&s))
            .transpose()?
        {
            Some(Profile::Custom(c)) => json!({"name":c.name,"revision":c.revision}),
            Some(Profile::Preset(p)) => json!(p),
            None => Value::Null,
        },
    )
}

pub fn next(
    db: &Connection,
    c: &Client,
    session: SessionId,
    after: i64,
) -> Result<Option<(i64, Value)>> {
    let mut q = db.prepare_cached(
        "SELECT id,call,change_id,turn FROM approval_feed
         WHERE session=? AND id>? ORDER BY id LIMIT 1",
    )?;
    let Some((cursor, call, change, turn)) = q
        .query_row(params![session.to_string(), after], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let data = if let Some(change) = change {
        let (actor, prev, profile, time, seq): (String, Option<String>, String, i64, i64) = db
            .query_row(
                "SELECT actor,previous,profile,time_ms,after_seq FROM session_profiles
                 WHERE id=? AND session=?",
                params![change, session.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        let mut entry = json!({
            "kind":"profile", "actor":actor, "previous":label(prev)?,
            "profile":label(Some(profile))?, "time":time, "after":seq
        });
        // Keep the sender's other tabs in sync. Resolve by account UID, even
        // when an account with the same display name has been re-created.
        if actor == c.actor
            && let Some(selection) = current(db, c, session)?
            && selection.version == change
        {
            entry["selection"] = json!(selection);
        }
        entry
    } else if let Some(turn) = turn {
        let (actor, profile): (String, String) = db.query_row(
            "SELECT t.actor,p.profile FROM turns t JOIN run_profiles p ON p.run=t.run
             JOIN runs r ON r.id=p.run WHERE t.run=? AND r.session=?",
            params![turn, session.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        json!({"kind":"turn","actor":actor,"profile":label(Some(profile))?,"run":turn})
    } else {
        let (mut record, profile) = db.query_row(
            "SELECT a.actor,a.target,a.tool,a.decision,a.proposed_ms,a.decided_ms,a.expires_ms,
                    a.policy,a.outcome,a.finished_ms,a.run,p.profile,c.status
             FROM approvals a JOIN runs r ON r.id=a.run
             JOIN scopes s ON s.session=r.session AND (s.worker=a.target OR EXISTS(
                SELECT 1 FROM agent_destinations d WHERE d.session=s.session
                AND a.target='nexus/'||json_extract(d.target,'$.id')))
             LEFT JOIN run_profiles p ON p.run=a.run
             LEFT JOIN calls c ON c.run=a.run AND c.call=a.call AND c.worker=s.worker AND c.root=s.root
             WHERE a.call=? AND r.session=?",
            params![call,session.to_string()], |r| {
                let policy = r.get::<_,String>(7)?;
                let finished = r.get::<_,Option<i64>>(9)?;
                let tool = r.get::<_,String>(2)?;
                let outcome = if tool_policy::WEB.contains(&tool.as_str()) {
                    r.get::<_,String>(8)?
                } else {
                    r.get::<_,Option<String>>(12)?.unwrap_or(r.get(8)?)
                };
                let outcome = match outcome.as_str() {
                    "unknown" if finished.is_some() && matches!(tool.as_str(), "fetch_page" | "web_search") => "web result unavailable",
                    "sent" if finished.is_some() => "unknown",
                    "applied" | "executed" | "exit 0" | "nonzero exit" | "terminated"
                    | "unknown" | "not accepted" | "denied" | "pending" | "sent" => outcome.as_str(),
                    _ => crate::agent::history::web_outcome(&outcome).unwrap_or("unknown"),
                };
                let record = json!({
                    "kind":"approval", "call":call, "run":r.get::<_,String>(10)?,
                    "actor":r.get::<_,String>(0)?, "target":r.get::<_,String>(1)?,
                    "tool":tool, "decision":r.get::<_,String>(3)?,
                    "requested":r.get::<_,i64>(4)?, "decided":r.get::<_,Option<i64>>(5)?,
                    "expires":r.get::<_,i64>(6)?, "automatic":policy.ends_with("-automatic"),
                    "task":policy.trim_end_matches("-automatic").ends_with("-command-task"),
                    "outcome":outcome, "finished":finished
                });
                Ok((record, r.get::<_,Option<String>>(11)?))
            },
        )?;
        record["profile"] = label(profile)?;
        record
    };
    Ok(Some((
        cursor,
        json!({"cursor":cursor,"session":session,"record":data}),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_selections_and_redacted_replay() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = state::init(&root.path().canonicalize()?)?;
        let id = SessionId::random();
        let run = RunId::random();
        db.execute_batch(
            "INSERT INTO workers(name,fingerprint,cert) VALUES('alpha','pin',X'00');
             INSERT INTO workspaces(name,machine,binding,root,label)
                VALUES('alpha','alpha','binding','root','Alpha');",
        )?;
        let client = |actor: &str| -> Result<Client> {
            db.execute(
                "INSERT INTO accounts(name,uid,owner) VALUES(?1,?1,0)",
                [actor],
            )?;
            db.execute(
                "INSERT INTO clients VALUES(?1,?1,?1,'web',NULL,9223372036854775807)",
                [actor],
            )?;
            for permission in ["member", "discover", "read", "history", "model-device/chat"] {
                db.execute(
                    "INSERT INTO grants VALUES(?,'lab','alpha',?)",
                    params![actor, permission],
                )?;
            }
            Ok(Client {
                actor: actor.into(),
                id: actor.into(),
                segment: "lab".into(),
                browser: true,
            })
        };
        let ari = client("ari")?;
        let sam = client("sam")?;
        db.execute("INSERT INTO sessions VALUES(?,'alpha')", [id.to_string()])?;
        db.execute(
            "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination)
            VALUES(?,'ari','lab','alpha','binding','device/chat','dest')",
            [id.to_string()],
        )?;
        db.execute(
            "INSERT INTO shares VALUES(?,'sam','view')",
            [id.to_string()],
        )?;
        let choose = |c: &Client, expected, p| {
            select(
                &db,
                c,
                Select {
                    session: id,
                    expected,
                    profile: Profile::Preset(p),
                    unlock_turbo: false,
                },
            )
        };
        let first = choose(&ari, 0, Preset::Restricted)?;
        assert!(choose(&sam, 0, Preset::Turbo).is_err());
        db.execute("UPDATE shares SET role='contribute'", [])?;
        let other = choose(&sam, 0, Preset::Turbo)?;
        assert!(choose(&ari, 0, Preset::Turbo).is_err());
        let pinned = choose(&ari, first.version, Preset::ReadOnly)?;
        assert_eq!(current(&db, &sam, id)?.unwrap().version, other.version);
        db.execute(
            "INSERT INTO runs VALUES(?,?,'req',0)",
            params![run.to_string(), id.to_string()],
        )?;
        db.execute(
            "INSERT INTO turns VALUES(?,'ari','ari','device/chat',0)",
            [run.to_string()],
        )?;
        assert!(choose(&ari, pinned.version, Preset::Turbo).is_err());
        assert!(pin(&db, &ari, id, run, Some(first.version)).is_err());
        let profile = pin(&db, &ari, id, run, Some(pinned.version))?.unwrap();
        assert_eq!(profile.rule("read"), Rule::Auto);
        assert_eq!(profile.rule("shell"), Rule::Block);
        assert_eq!(profile.rule("web_search"), Rule::Block);
        db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms)
            VALUES('call',?,'ari','alpha','patch','private-hash','private-rev','private-policy',12,100)",[run.to_string()])?;
        let (n, _) = next(&db, &ari, id, 0)?.unwrap();
        let (n, other) = next(&db, &ari, id, n)?.unwrap();
        assert_eq!(other["record"]["actor"], "sam");
        assert!(other["record"].get("selection").is_none());
        let (n, own) = next(&db, &ari, id, n)?.unwrap();
        assert_eq!(own["record"]["selection"]["version"], pinned.version);
        assert_eq!(own["record"]["previous"], "restricted");
        let (n, turn) = next(&db, &ari, id, n)?.unwrap();
        assert_eq!(turn["record"]["profile"], "read_only");
        let (n, pending) = next(&db, &ari, id, n)?.unwrap();
        assert_eq!(pending["record"]["decision"], "pending");
        db.execute(
            "UPDATE approvals SET decision='denied',decided_ms=42,outcome='private-detail'",
            [],
        )?;
        let (n, event) = next(&db, &ari, id, n)?.unwrap();
        assert!(!event.to_string().contains("private"));
        assert_eq!(event["record"]["call"], "call");
        assert_eq!(event["record"]["decision"], "denied");
        assert_eq!(event["record"]["decided"], 42);
        assert!(next(&db, &ari, id, n)?.is_none());
        let retained: i64 = db.query_row(
            "SELECT count(*) FROM approval_feed WHERE call='call'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(retained, 1);
        Ok(())
    }
}
