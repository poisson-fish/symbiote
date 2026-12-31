//! No file paths, account selectors or provider configuration in the edit tool.
//! Owner commands and model writes serialize against the same revision.
use super::{
    api::App,
    state::{Client, Scope},
    *,
};
use crate::protocol::{RunId, SessionId};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Serialize)]
pub(super) struct Pin {
    #[serde(skip)]
    key: String,
    revision: i64,
    mode: String,
    profile: String,
    addendum: String,
}

fn key(c: &Client, scope: &Scope) -> String {
    digest(serde_json::to_vec(&(&c.actor, &c.segment, &scope.root, &scope.destination)).unwrap())
}

fn load(db: &Connection, key: String, revision: Option<i64>) -> Result<Pin> {
    let version = db
        .query_row(
            "SELECT revision,mode,profile,addendum FROM prompt_versions
        WHERE scope=?1 AND (?2 IS NULL OR revision=?2) ORDER BY revision DESC LIMIT 1",
            params![key, revision],
            |r| {
                Ok(Pin {
                    key: key.clone(),
                    revision: r.get(0)?,
                    mode: r.get(1)?,
                    profile: r.get(2)?,
                    addendum: r.get(3)?,
                })
            },
        )
        .optional()?;
    if let Some(v) = version {
        return Ok(v);
    }
    ensure!(revision.unwrap_or(0) == 0, "missing revision");
    Ok(Pin {
        key,
        revision: 0,
        mode: "off".into(),
        profile: String::new(),
        addendum: String::new(),
    })
}

pub(super) fn pin(db: &Connection, scope: &Scope, c: &Client, run: RunId) -> Result<Pin> {
    let pin = load(db, key(c, scope), None)?;
    db.execute(
        "INSERT INTO prompt_pins VALUES(?,?,?)",
        params![run.to_string(), pin.key, pin.revision],
    )?;
    Ok(pin)
}

impl Pin {
    pub fn enabled(&self) -> bool {
        matches!(self.mode.as_str(), "review" | "auto")
    }
    pub fn layers(&self) -> String {
        let mut text = String::new();
        if !self.profile.is_empty() {
            text.push_str(&format!("\nOwner profile:\n{}", self.profile))
        }
        if self.enabled() && !self.addendum.is_empty() {
            text.push_str(&format!("\nReply preferences:\n{}", self.addendum))
        }
        text
    }
    fn save(&mut self, db: &Connection, reason: &str) -> Result<()> {
        self.revision += 1;
        db.execute(
            "INSERT INTO prompt_versions VALUES(?,?,?,?,?,?,?)",
            params![
                self.key,
                self.revision,
                self.mode,
                self.profile,
                self.addendum,
                reason,
                now() as i64
            ],
        )?;
        db.execute(
            "UPDATE prompt_reviews SET decision='superseded' WHERE scope=? AND decision='pending'",
            [&self.key],
        )?;
        Ok(())
    }
    pub fn review(&self, db: &Connection, tool: &Tool) -> Result<Review> {
        let current = load(db, self.key.clone(), None)?;
        ensure!(
            self.enabled() && current.revision == self.revision,
            "preferences changed"
        );
        tool.validate()?;
        Ok(Review {
            revision: digest(serde_json::to_vec(&(tool, &self.key, self.revision))?),
            policy: "preferences".into(),
            detail:
                "Replace your saved reply preferences for future turns in this workspace and model."
                    .into(),
        })
    }
    pub fn automatic(&self) -> bool {
        self.mode == "auto"
    }

    pub fn edit(
        &self,
        db: &mut Connection,
        c: &Client,
        session: SessionId,
        tool: &Tool,
        reviewed: bool,
        live: impl Fn() -> bool,
    ) -> Result<ToolResult> {
        let Tool::EditPrompt {
            preferences,
            reason,
        } = tool
        else {
            bail!("invalid edit")
        };
        tool.validate()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let scope = Scope::load(&tx, c, session, true)?;
        let mut current = load(&tx, key(c, &scope), None)?;
        ensure!(
            scope.permits_model(&tx, c, &c.rights(&tx, &scope.worker)?)
                && tool_policy::Policy::load(&tx, &scope.root)?.allows("edit_prompt")
                && self.enabled()
                && self.key == current.key
                && self.revision == current.revision
                && self.mode == current.mode,
            "prompt editing unavailable"
        );
        let addendum = preferences.join("\n");
        ensure!(current.addendum != addendum && live(), "stale");
        let pending = current.mode == "review" && !reviewed;
        if pending {
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM prompt_reviews WHERE scope=? AND decision='pending'",
                [&self.key],
                |r| r.get(0),
            )?;
            ensure!(count < 8, "review inbox full");
            tx.execute(
                "INSERT INTO prompt_reviews VALUES(?,?,?,?,?,'pending',?)",
                params![
                    Uuid::new_v4().to_string(),
                    self.key,
                    self.revision,
                    addendum,
                    reason,
                    now() as i64
                ],
            )?;
        } else {
            current.addendum = addendum;
            let source = if reviewed {
                "Chat approval"
            } else {
                "Automatic edit"
            };
            current.save(&tx, &format!("{source} · {reason}"))?;
        }
        tx.commit()?;
        Ok(ToolResult::PromptEdit { pending })
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Manage {
    Show,
    History { before: Option<i64> },
    Compare { revision: i64 },
    Profile { text: String },
    Off,
    Review,
    Auto { confirm: bool },
    Accept { id: Uuid },
    Reject { id: Uuid },
    Rollback { revision: i64 },
    Reset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    session: SessionId,
    action: Manage,
}

fn diff(old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .header("current", "proposed")
        .to_string()
}

fn manage(app: &App, db: &mut Connection, c: &Client, req: Request) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let scope = Scope::load(&tx, c, req.session, true)?;
    super::models::Catalog::new(app, &tx, c)?
        .pinned(&tx, &scope)
        .context("model unavailable")?;
    let mut v = load(&tx, key(c, &scope), None)?;
    let mut info = json!({"actor":c.actor,"worker":scope.worker,"model":scope.profile});
    let reason = match req.action {
        Manage::Show => {
            let mut q = tx.prepare(
                "SELECT id,reason,addendum FROM prompt_reviews
                 WHERE scope=? AND decision='pending' ORDER BY rowid",
            )?;
            info["pending"] = Value::Array(
                q.query_map([&v.key], |r| {
                    Ok(json!({
                        "id": r.get::<_,String>(0)?,
                        "reason": r.get::<_,String>(1)?,
                        "diff": diff(&v.addendum,&r.get::<_,String>(2)?),
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?,
            );
            None
        }
        Manage::History { before } => {
            let mut q = tx.prepare(
                "SELECT revision,mode,reason,time_ms FROM prompt_versions
                 WHERE scope=?1 AND (?2 IS NULL OR revision<?2) ORDER BY revision DESC LIMIT 32",
            )?;
            info["history"] = Value::Array(
                q.query_map(params![v.key, before], |r| {
                    Ok(json!({
                        "revision": r.get::<_,i64>(0)?,
                        "mode": r.get::<_,String>(1)?,
                        "reason": r.get::<_,String>(2)?,
                        "time_ms": r.get::<_,i64>(3)?,
                    }))
                })?
                .collect::<rusqlite::Result<_>>()?,
            );
            None
        }
        Manage::Compare { revision } => {
            let past = load(&tx, v.key.clone(), Some(revision))?;
            info["comparison"] = json!({"revision":revision,"profile":diff(&v.profile,&past.profile),"addendum":diff(&v.addendum,&past.addendum)});
            None
        }
        Manage::Profile { text } => {
            ensure!(
                text.len() <= 1024 && !text.chars().any(|ch| ch.is_control() && ch != '\n'),
                "invalid profile"
            );
            v.profile = text;
            Some("Owner profile".into())
        }
        Manage::Off | Manage::Review | Manage::Auto { confirm: true } => {
            v.mode = match req.action {
                Manage::Off => "off",
                Manage::Review => "review",
                _ => "auto",
            }
            .into();
            Some(format!("Owner selected {}", v.mode))
        }
        Manage::Auto { confirm: false } => bail!("explicit opt-in required"),
        Manage::Accept { id } | Manage::Reject { id } => {
            let accept = matches!(req.action, Manage::Accept { .. });
            ensure!(v.mode == "review", "disabled");
            let decision = if accept { "accepted" } else { "rejected" };
            let (addendum, reason): (String, String) = tx.query_row(
                "UPDATE prompt_reviews SET decision=?
                 WHERE scope=? AND id=? AND base=? AND decision='pending'
                 RETURNING addendum,reason",
                params![decision, v.key, id.to_string(), v.revision],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if accept {
                v.addendum = addendum;
                Some(format!("Owner accepted · {reason}"))
            } else {
                None
            }
        }
        Manage::Rollback { revision } => {
            let past = load(&tx, v.key.clone(), Some(revision))?;
            v.profile = past.profile;
            v.addendum = past.addendum;
            Some(format!("Owner restored content from revision {revision}"))
        }
        Manage::Reset => {
            v.addendum.clear();
            Some("Owner reset addendum".into())
        }
    };
    if let Some(reason) = reason {
        v.save(&tx, &reason)?
    }
    tx.commit()?;
    info["current"] = json!(v);
    Ok(info)
}

pub(super) async fn handle(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Result<Json<Value>, StatusCode> {
    let (mut db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    manage(&app, &mut db, &c, req)
        .map(Json)
        .map_err(|_| StatusCode::FORBIDDEN)
}
