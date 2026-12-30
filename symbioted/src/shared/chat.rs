//! Per-account browser organization. Session, worker and provider authorization
//! are always evaluated independently of these preferences.
use super::{
    api::App,
    state::{Client, Scope},
    *,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use protocol::SessionId;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Change {
    Create {
        worker: String,
        label: String,
    },
    Rename {
        id: String,
        label: String,
    },
    Remove {
        id: String,
    },
    Edit {
        session: SessionId,
        title: Option<String>,
        pinned: bool,
        archived: bool,
        collection: Option<String>,
    },
}

fn update(db: &Connection, c: &Client, change: Change) -> Result<Value> {
    ensure!(c.browser, "browser only");
    c.valid(db)?;
    match change {
        Change::Create {
            worker,
            label: title,
        } => {
            let rights = c.rights(db, &worker)?;
            ensure!(
                rights.contains("read") && rights.contains("history"),
                "denied"
            );
            let id = Uuid::new_v4().to_string();
            ensure!(db.execute("INSERT INTO collections SELECT ?1,?2,?3,name,binding,?4 FROM available_workspaces
                WHERE name=?5 AND (SELECT count(*) FROM collections WHERE actor=?2 AND segment=?3)<64",
                params![id,c.actor,c.segment,display_label(&title)?,worker])? == 1, "unavailable");
            return Ok(json!({"id":id}));
        }
        Change::Rename { id, label: title } => {
            ensure!(
                db.execute(
                    "UPDATE collections SET label=? WHERE id=? AND actor=? AND segment=?",
                    params![display_label(&title)?, id, c.actor, c.segment]
                )? == 1,
                "unavailable"
            );
        }
        Change::Remove { id } => {
            ensure!(
                db.execute(
                    "DELETE FROM collections WHERE id=? AND actor=? AND segment=?",
                    params![id, c.actor, c.segment]
                )? == 1,
                "unavailable"
            );
        }
        Change::Edit {
            session,
            title,
            pinned,
            archived,
            collection,
        } => {
            let scope = Scope::load(db, c, session, false)?;
            if let Some(id) = &collection {
                db.query_row("SELECT 1 FROM collections WHERE id=? AND actor=? AND segment=? AND worker=? AND root=?",
                    params![id,c.actor,c.segment,scope.worker,scope.root], |_|Ok(()))?;
            }
            db.execute("INSERT OR REPLACE INTO chat_views(session,actor,title,pinned,archived,collection) VALUES(?,?,?,?,?,?)",
                params![session.to_string(),c.actor,title.as_deref().map(display_label).transpose()?,pinned,archived,collection])?;
        }
    }
    Ok(json!({}))
}

pub(super) async fn change(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Result<Json<Value>, StatusCode> {
    let (mut db, c) = app.client(&headers).map_err(|_| StatusCode::UNAUTHORIZED)?;
    let tx = db
        .transaction()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let response = update(&tx, &c, change).map_err(|_| StatusCode::FORBIDDEN)?;
    tx.commit().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(response))
}

pub(super) fn list(db: &Connection, c: &Client) -> Result<Vec<Value>> {
    let mut q = db.prepare("SELECT w.id,w.worker,w.label FROM collections w JOIN available_workspaces p ON p.name=w.worker AND p.binding=w.root
        WHERE w.actor=? AND w.segment=? ORDER BY w.label COLLATE NOCASE")?;
    let mut rows = q.query(params![c.actor, c.segment])?;
    let mut items = vec![];
    while let Some(row) = rows.next()? {
        let worker: String = row.get(1)?;
        if c.rights(db, &worker)
            .is_ok_and(|r| r.contains("history") && r.contains("read"))
        {
            items.push(json!({"id":row.get::<_,String>(0)?,"worker":worker,"label":row.get::<_,String>(2)?}));
        }
    }
    Ok(items)
}
