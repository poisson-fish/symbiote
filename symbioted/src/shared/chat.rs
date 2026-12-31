//! Personal organization, owner deletion and transactional turn replacement.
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
use protocol::{Event, EventKind, RunId, SessionId, TurnRevision};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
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
    Delete {
        session: SessionId,
        latest: Option<RunId>,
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
        Change::Delete { session, latest } => {
            let scope = Scope::load(db, c, session, false)?;
            ensure!(scope.owner == c.actor, "owner only");
            let id = session.to_string();
            let last: Option<(String, bool)> = db
                .query_row(
                    "SELECT id,finished FROM runs WHERE session=? ORDER BY rowid DESC LIMIT 1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            ensure!(
                last == latest.map(|run| (run.to_string(), true)),
                "session changed"
            );
            // Drop all access and content. Keep the run IDs, quota charges,
            // approvals and worker receipts for deduplication and accounting.
            db.execute("DELETE FROM shares WHERE session=?", [&id])?;
            db.execute("DELETE FROM events WHERE session=?", [&id])?;
            db.execute("DELETE FROM scopes WHERE session=?", [&id])?;
            if last.is_none() {
                db.execute("DELETE FROM sessions WHERE id=?", [&id])?;
            }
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
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let response = update(&tx, &c, change).map_err(|_| StatusCode::FORBIDDEN)?;
    tx.commit().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(response))
}

// Called after write authorization and admission, inside submit_checked's
// immediate transaction. Any failure rolls back both the edit and the new run.
pub(super) fn revise(
    db: &Connection,
    c: &Client,
    session: SessionId,
    revision: TurnRevision,
) -> Result<String> {
    ensure!(c.browser && revision.sequence > 0, "invalid revision");
    let id = session.to_string();
    let sequence = i64::try_from(revision.sequence)?;
    let mut history = crate::agent::History::default();
    let mut original = None;
    let mut last = None;
    let mut query =
        db.prepare("SELECT payload FROM events WHERE session=? AND seq>=? ORDER BY seq")?;
    let mut rows = query.query(params![id, sequence])?;
    while let Some(row) = rows.next()? {
        let event: Event = decode(row.get_ref(0)?.as_blob()?)?;
        if original.is_none() {
            ensure!(
                event.run == revision.run
                    && event.sequence == revision.sequence
                    && matches!(event.kind, EventKind::User { .. }),
                "stale turn"
            );
        }
        match event.kind {
            EventKind::User { text, .. } => {
                // Contributors can never replace another person's messages,
                // including ones after the selected turn.
                db.query_row(
                    "SELECT 1 FROM turns t JOIN runs r ON r.id=t.run
                     WHERE r.session=? AND r.id=? AND r.finished AND t.actor=?",
                    params![id, event.run.to_string(), c.actor],
                    |_| Ok(()),
                )?;
                original.get_or_insert(text);
                last = None;
            }
            EventKind::Finished { .. } => last = Some(event.run),
            EventKind::Action { .. } | EventKind::ToolFinished { .. } => history.observe(&event),
            _ => {}
        }
    }
    ensure!(last == Some(revision.latest), "session changed");
    let text = revision.text.unwrap_or(original.context("missing prompt")?);
    // Never erase the evidence that keeps an uncertain session read-only.
    if history.unresolved() {
        crate::store::Store::recover_history_on(db, session, true, &mut history)?;
        ensure!(!history.unresolved(), "unknown action outcome");
    }
    db.execute(
        "DELETE FROM events WHERE session=? AND seq>=?",
        params![id, sequence],
    )?;
    // Keep all profile selections in order before the new prompt. Their
    // former positions may now be occupied by unrelated streaming deltas.
    db.execute(
        "UPDATE session_profiles SET after_seq=?2-1 WHERE session=?1 AND after_seq>=?2",
        params![id, sequence],
    )?;
    db.execute(
        "UPDATE scopes SET generation=generation+1 WHERE session=?",
        [&id],
    )?;
    Ok(text)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::{CallId, Effect, Finish, RequestId, Usage},
        store::{Store, Submission},
    };

    fn setup(dir: &Path) -> Result<(Connection, Store, Client, Client)> {
        let db = state::init(dir)?;
        let id = SessionId::random();
        db.execute_batch(
            "INSERT INTO workers(name,fingerprint,cert) VALUES('desk','pin',X'00');
             INSERT INTO workspaces(name,machine,binding,root,label) VALUES('desk','desk','binding','root','Desk');",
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
            for permission in ["member", "discover", "read", "history"] {
                db.execute(
                    "INSERT INTO grants VALUES(?,'lab','desk',?)",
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
        let owner = client("ari")?;
        let guest = client("sam")?;
        db.execute("INSERT INTO sessions VALUES(?,'desk')", [id.to_string()])?;
        db.execute(
            "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination)
            VALUES(?,'ari','lab','desk','binding','mock','pin')",
            [id.to_string()],
        )?;
        db.execute(
            "INSERT INTO shares VALUES(?,'sam','contribute')",
            [id.to_string()],
        )?;
        Ok((db, Store::shared(state::open(dir)?, id), owner, guest))
    }

    fn start(store: &mut Store, c: &Client, text: &str) -> Result<Event> {
        let Submission::Started(event) = store.submit_checked(RequestId::random(), |db, run| {
            db.execute(
                "INSERT INTO turns VALUES(?,?,?,'mock',0)",
                params![run.to_string(), c.actor, c.id],
            )?;
            Ok(text.into())
        })?
        else {
            bail!("busy")
        };
        Ok(event)
    }

    fn finish(store: &mut Store, e: &Event) -> Result<Event> {
        store.append(
            e.run,
            EventKind::Finished {
                reason: Finish::Complete,
                usage: Usage::default(),
            },
        )
    }

    #[test]
    fn revisions_are_atomic_authorized_and_idempotent() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (db, mut store, owner, guest) = setup(&root.path().canonicalize()?)?;
        let id = store.id();
        let first = start(&mut store, &owner, "unchanged")?;
        let end = finish(&mut store, &first)?;
        let next = start(&mut store, &guest, "original\ttext")?;
        let revision = |run, sequence, latest, text| TurnRevision {
            run,
            sequence,
            latest,
            text,
        };
        let retry = || revision(next.run, next.sequence, next.run, None);
        let request = RequestId::random();
        assert!(matches!(
            store.submit_checked(request, |_, _| panic!())?,
            Submission::Busy
        ));
        let last = finish(&mut store, &next)?;
        for (c, target) in [
            (&owner, retry()),
            (&owner, revision(first.run, first.sequence, next.run, None)),
            (&guest, revision(next.run, last.sequence, next.run, None)),
            (&guest, revision(next.run, next.sequence, first.run, None)),
            (&guest, revision(first.run, next.sequence, next.run, None)),
            (
                &guest,
                revision(next.run, next.sequence, next.run, Some(" ".into())),
            ),
        ] {
            assert!(
                store
                    .submit_checked(request, |db, _| revise(db, c, id, target))
                    .is_err()
            );
        }
        let mut events = vec![];
        store.replay(0, |e| {
            events.push(e);
            Ok(())
        })?;
        assert_eq!(events, [first, end, next.clone(), last]);
        assert_eq!(Scope::load(&db, &owner, id, false)?.generation, 0);
        let Submission::Started(saved) =
            store.submit_checked(request, |db, _| revise(db, &guest, id, retry()))?
        else {
            bail!("expected a replacement")
        };
        assert_eq!(saved.sequence, next.sequence);
        assert_ne!(saved.run, next.run);
        assert!(matches!(&saved.kind, EventKind::User { text,.. } if text=="original\ttext"));
        assert!(
            matches!(store.submit_checked(request,|_,_|panic!())?,Submission::Duplicate(r) if r==saved.run)
        );
        assert_eq!(Scope::load(&db, &owner, id, false)?.generation, 1);
        Ok(())
    }

    #[test]
    fn archive_is_personal_and_deletion_requires_an_idle_current_owned_session() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (db, mut store, owner, guest) = setup(&root.path().canonicalize()?)?;
        let session = store.id();
        let e = start(&mut store, &owner, "private prompt")?;
        let delete = || Change::Delete {
            session,
            latest: Some(e.run),
        };
        assert!(update(&db, &owner, delete()).is_err());
        store.append(
            e.run,
            EventKind::Action {
                call: CallId::random(),
                effect: Effect::Execute,
            },
        )?;
        finish(&mut store, &e)?;
        assert!(
            store
                .submit_checked(RequestId::random(), |db, _| revise(
                    db,
                    &owner,
                    session,
                    TurnRevision {
                        run: e.run,
                        sequence: e.sequence,
                        latest: e.run,
                        text: None,
                    }
                ))
                .is_err()
        );
        update(
            &db,
            &guest,
            Change::Edit {
                session,
                archived: true,
                title: Some("Private title".into()),
                pinned: true,
                collection: None,
            },
        )?;
        assert!(db.query_row(
            "SELECT archived FROM chat_views WHERE actor='sam'",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        assert!(update(&db, &guest, delete()).is_err());
        assert!(
            update(
                &db,
                &owner,
                Change::Delete {
                    session,
                    latest: None
                }
            )
            .is_err()
        );
        assert!(Scope::load(&db, &owner, session, false).is_ok());
        update(&db, &owner, delete())?;
        for c in [&owner, &guest] {
            assert!(Scope::load(&db, c, session, false).is_err());
        }
        store.replay(0, |_| panic!("deleted content"))?;
        assert!(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM chat_views) AND NOT EXISTS(SELECT 1 FROM shares)
             AND (SELECT count(*) FROM turns)=1",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        Ok(())
    }
}
