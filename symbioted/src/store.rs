//! Durable, per-session event order. Keep the session lock for the lifetime of
//! the connection so restart recovery cannot interrupt another live gateway.
use std::fs::File;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::protocol::{CallId, Review, ToolRequest, ToolResult};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::protocol::{
    self, Event, EventKind, Finish, MAX_PROMPT, RequestId, RunId, Selection, SessionId, Usage,
};

pub struct Store {
    db: Connection,
    id: SessionId,
    _lock: Option<File>,
    #[cfg(windows)]
    _pinned: Vec<File>,
}

#[derive(Debug)]
pub enum Submission {
    Started(Event),
    Duplicate(RunId),
    Busy,
}

fn private_dir(path: &Path, workspace: &Path) -> Result<PathBuf> {
    let ancestor = path
        .ancestors()
        .find(|p| p.exists())
        .context("state directory needs a valid parent")?;
    ensure!(
        !ancestor.canonicalize()?.starts_with(workspace),
        "state must be outside the workspace"
    );
    let state = crate::shared::private_dir(path)?;
    ensure!(
        !state.starts_with(workspace) && !workspace.starts_with(&state),
        "workspace and state must be separate"
    );
    Ok(state)
}

pub(crate) fn open_database(path: &Path) -> Result<Connection> {
    // SQLite opens by name. On Windows first create or check the owner-only
    // regular file and hold it against replacement until SQLite has its handle.
    #[cfg(windows)]
    let _file = symbiote_windows::write_private(path, false)?;
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

impl Store {
    pub fn open(state: &Path, workspace: &Path, selection: Selection) -> Result<Self> {
        Self::open_scoped(state, workspace, selection, "")
    }

    pub fn open_scoped(
        state: &Path,
        workspace: &Path,
        selection: Selection,
        profile: &str,
    ) -> Result<Self> {
        #[cfg(windows)]
        let mut pinned = symbiote_windows::pin(workspace)?;
        let workspace = workspace.canonicalize()?;
        let metadata = workspace.metadata()?;
        ensure!(metadata.is_dir(), "expected a workspace directory");
        let state = private_dir(&std::env::current_dir()?.join(state), &workspace)?;
        #[cfg(windows)]
        let mut scope = format!(
            "windows:{:?}:{}",
            symbiote_windows::identity(pinned.last().unwrap())?,
            workspace.display()
        );
        #[cfg(windows)]
        pinned.extend(symbiote_windows::pin(&state)?);
        #[cfg(unix)]
        let mut scope = format!(
            "{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            workspace.display()
        );
        if !profile.is_empty() {
            scope = format!("profile:{:x}:{scope}", Sha256::digest(profile));
        }
        let mut db = open_database(&state.join("sessions.sqlite3"))?;
        db.execute_batch(include_str!("schema.sql"))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let selected: Option<String> = match selection {
            Selection::Latest => tx
                .query_row(
                    "SELECT id FROM sessions WHERE workspace=?1 ORDER BY rowid DESC LIMIT 1",
                    [&scope],
                    |r| r.get(0),
                )
                .optional()?,
            Selection::Id(id) => Some(
                tx.query_row(
                    "SELECT id FROM sessions WHERE id=?1 AND workspace=?2",
                    params![id.to_string(), scope],
                    |r| r.get(0),
                )
                .context("session unavailable for this workspace")?,
            ),
            Selection::New => None,
        };
        let id = if let Some(id) = selected {
            id.parse()?
        } else {
            let id = SessionId::random();
            tx.execute(
                "INSERT INTO sessions(id,workspace) VALUES (?1,?2)",
                params![id.to_string(), scope],
            )?;
            id
        };
        let lock = crate::shared::open_lock_file(&state.join(format!("{id}.lock")))?;
        lock.try_lock().context("session already open")?;
        tx.commit()?;
        let mut store = Self {
            db,
            id,
            _lock: Some(lock),
            #[cfg(windows)]
            _pinned: pinned,
        };
        if let Some(run) = active(&store.db, id)? {
            store.append(
                run,
                EventKind::Finished {
                    reason: Finish::Interrupted,
                    usage: Usage::default(),
                },
            )?;
        }
        Ok(store)
    }

    // Shared mode takes one exclusive daemon lock and recovers every open run
    // at startup. Multiple authorized clients may then read the same session.
    pub(crate) fn shared(db: Connection, id: SessionId) -> Self {
        Self {
            db,
            id,
            _lock: None,
            #[cfg(windows)]
            _pinned: Vec::new(), // shared::cli pins the state directory
        }
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn submit(&mut self, request: RequestId, text: String) -> Result<Submission> {
        self.submit_checked(request, |_, _| Ok(text))
    }

    pub(crate) fn submit_checked(
        &mut self,
        request: RequestId,
        prepare: impl FnOnce(&Connection, RunId) -> Result<String>,
    ) -> Result<Submission> {
        self.submit_with_scope(request, |_| Ok(()), prepare)
    }

    pub(crate) fn submit_with_scope(
        &mut self,
        request: RequestId,
        initialize: impl FnOnce(&Connection) -> Result<()>,
        prepare: impl FnOnce(&Connection, RunId) -> Result<String>,
    ) -> Result<Submission> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(String, String)> = tx
            .query_row(
                "SELECT id,session FROM runs WHERE request=?1",
                [request.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((run, session)) = previous {
            ensure!(session == self.id.to_string(), "request ID unavailable");
            return Ok(Submission::Duplicate(run.parse()?));
        }
        if active(&tx, self.id)?.is_some() {
            return Ok(Submission::Busy);
        }
        initialize(&tx)?;
        let run = RunId::random();
        tx.execute(
            "INSERT INTO runs(id,session,request) VALUES (?1,?2,?3)",
            params![run.to_string(), self.id.to_string(), request.to_string()],
        )?;
        let text = prepare(&tx, run)?;
        ensure!(
            !text.trim().is_empty() && text.len() <= MAX_PROMPT,
            "invalid prompt"
        );
        let event = insert(&tx, self.id, run, EventKind::User { request, text })?;
        tx.commit()?;
        Ok(Submission::Started(event))
    }

    pub(crate) fn propose(
        &self,
        run: RunId,
        call: CallId,
        req: &ToolRequest,
        review: &Review,
        expires: u64,
    ) -> Result<()> {
        ensure!(active(&self.db, self.id)? == Some(run), "inactive proposal");
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(req)?));
        self.db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms)
            VALUES (?1,?2,'local-owner',?3,?4,?5,?6,?7,?8,?9)",
            params![call.to_string(),run.to_string(),req.workspace,req.action.name(),hash,review.revision,review.policy,now_ms() as i64,expires as i64])?;
        Ok(())
    }

    pub(crate) fn policy_denial(
        &self,
        run: RunId,
        call: CallId,
        req: &ToolRequest,
        independent: bool,
    ) -> Result<()> {
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(req)?));
        let policy = if independent {
            "independent-unavailable"
        } else {
            "local-worker-v1"
        };
        self.db.execute(
            "INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,
              expires_ms,decision,decided_ms) VALUES (?1,?2,'local-owner',?3,?4,?5,'',?6,?7,?7,'denied',?7)",
            params![call.to_string(),run.to_string(),req.workspace,req.action.name(),hash,policy,now_ms() as i64])?;
        Ok(())
    }

    pub(crate) fn decide(&self, run: RunId, call: CallId, decision: &str) -> Result<bool> {
        Self::decide_on(&self.db, self.id, run, call, decision)
    }

    pub(crate) fn decide_on(
        db: &Connection,
        id: SessionId,
        run: RunId,
        call: CallId,
        decision: &str,
    ) -> Result<bool> {
        let now = now_ms() as i64;
        let changed=db.execute("UPDATE approvals SET decision=CASE WHEN expires_ms<=?1 THEN 'expired' ELSE ?2 END, decided_ms=?1
            WHERE call=?3 AND run=?4 AND decision='pending' AND EXISTS
            (SELECT 1 FROM runs WHERE id=?4 AND session=?5 AND finished=0)",
            params![now,decision,call.to_string(),run.to_string(),id.to_string()])?;
        ensure!(changed == 1, "invalid or consumed approval");
        Ok(db.query_row(
            "SELECT decision='approved' FROM approvals WHERE call=?1",
            [call.to_string()],
            |r| r.get(0),
        )?)
    }

    pub fn append(&mut self, run: RunId, kind: EventKind) -> Result<Event> {
        self.append_with_summary(run, kind, "")
    }

    pub(crate) fn append_with_summary(
        &mut self,
        run: RunId,
        kind: EventKind,
        summary: &str,
    ) -> Result<Event> {
        ensure!(
            !matches!(kind, EventKind::User { .. }),
            "submit user turns through submit()"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(active(&tx, self.id)? == Some(run), "run is not active");
        if let EventKind::ToolFinished { call, result, .. } = &kind {
            let outcome = match result {
                ToolResult::UntrustedSearch { .. } | ToolResult::UntrustedPage { .. } => {
                    "retrieved"
                }
                ToolResult::Applied | ToolResult::PromptEdit { pending: false } => "applied",
                ToolResult::Output { status, .. }
                    if crate::agent::history::execution_uncertain(status) =>
                {
                    "unknown"
                }
                ToolResult::Output { status, .. } => status,
                ToolResult::Denied => "denied",
                ToolResult::Agents { agents }
                    if agents
                        .iter()
                        .any(|a| matches!(a.state.as_str(), "interrupted" | "unknown")) =>
                {
                    "unknown"
                }
                // This is the receipt for starting the link. Subsequent
                // child actions have independent approvals and outcomes.
                ToolResult::Agents { .. } => "executed",
                _ => "read",
            };
            tx.execute("UPDATE approvals SET outcome=?1,finished_ms=?2 WHERE call=?3 AND run=?4 AND outcome='pending'",
                params![outcome,now_ms() as i64,call.to_string(),run.to_string()])?;
        }
        if let EventKind::Finished { reason, .. } = &kind {
            if self._lock.is_none() {
                // Publish the terminal state in the same transaction as the
                // final event, including startup interruption reconciliation.
                let state = serde_json::to_value(reason)?;
                tx.execute(
                    "UPDATE agent_turns SET state=?,summary=? WHERE child_run=?",
                    params![
                        state.as_str().context("invalid finish")?,
                        summary,
                        run.to_string()
                    ],
                )?;
            }
            // A lost lookup reply says nothing about delivery or metering.
            // Old browser approvals lack a preview marker and might be POSTs.
            tx.execute("UPDATE approvals SET decision=CASE WHEN decision='pending' THEN 'interrupted' ELSE decision END,
                outcome=CASE WHEN decision!='approved' THEN 'denied'
                    WHEN tool IN ('fetch_page','web_search') OR
                         (tool='browser' AND (policy GLOB '*-public-https-preview-v1'
                                         OR policy GLOB '*-public-https-preview-v1-automatic'))
                    THEN 'web result unavailable' ELSE 'unknown' END,
                decided_ms=coalesce(decided_ms,?1),finished_ms=?1 WHERE run=?2 AND outcome='pending'",
                params![now_ms() as i64,run.to_string()])?;
            tx.execute("UPDATE runs SET finished=1 WHERE id=?1", [run.to_string()])?;
        }
        let event = insert(&tx, self.id, run, kind)?;
        tx.commit()?;
        Ok(event)
    }

    // Join only actions from this session and run. Reconciliation may have
    // completed after the immutable transcript stopped. Never read arguments
    // or worker results to fill the gap.
    pub(crate) fn recover_history(&self, history: &mut crate::agent::History) -> Result<()> {
        Self::recover_history_on(&self.db, self.id, self._lock.is_none(), history)
    }

    pub(crate) fn recover_history_on(
        db: &Connection,
        session: SessionId,
        shared: bool,
        history: &mut crate::agent::History,
    ) -> Result<()> {
        // Only shared stores have worker receipts. Bind each receipt to
        // the immutable workspace identity of the original session.
        // A shared disclosure cannot start until its approval is committed.
        // A proposal interrupted before review has no such row. Distinguish
        // that from an existing approval with the wrong run or target.
        let sql = if shared {
            "SELECT CASE WHEN EXISTS(
                            SELECT 1 FROM agent_turns t
                            WHERE t.call=?1 AND t.parent_run=r.id AND t.parent_session=r.session
                            AND t.state IN ('complete','cancelled','paused','failed')
                            AND NOT EXISTS(SELECT 1 FROM approvals WHERE run=t.child_run AND outcome='unknown')
                         ) THEN 'delegation settled'
                         WHEN a.call IS NULL THEN 'no web approval'
                         WHEN a.run!=r.id OR a.target!=s.worker THEN NULL
                         WHEN a.decision!='approved' THEN 'denied'
                         WHEN a.tool IN ('fetch_page','web_search') AND a.outcome='unknown'
                              THEN 'web result unavailable'
                         WHEN a.tool IN ('fetch_page','web_search','browser') THEN a.outcome
                         ELSE c.status END
             FROM runs r JOIN scopes s ON s.session=r.session
             LEFT JOIN approvals a ON a.call=?1
             LEFT JOIN calls c ON c.call=a.call AND c.run=a.run
                              AND c.worker=s.worker AND c.root=s.root
             WHERE r.id=?2 AND r.session=?3 AND r.finished=1"
        } else {
            "SELECT CASE WHEN a.decision='approved' THEN a.outcome ELSE 'denied' END
             FROM approvals a JOIN runs r ON r.id=a.run
             WHERE a.call=?1 AND a.run=?2 AND r.session=?3 AND r.finished=1"
        };
        history.recover(|run, call| {
            let receipt = db
                .query_row(
                    sql,
                    params![call.to_string(), run.to_string(), session.to_string()],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?;
            Ok(receipt.flatten())
        })
    }

    pub fn replay(&self, after: u64, mut emit: impl FnMut(Event) -> Result<()>) -> Result<()> {
        let mut statement = self
            .db
            .prepare("SELECT payload FROM events WHERE session=?1 AND seq>?2 ORDER BY seq")?;
        let mut rows = statement.query(params![self.id.to_string(), i64::try_from(after)?])?;
        while let Some(row) = rows.next()? {
            let data: Vec<u8> = row.get(0)?;
            emit(protocol::receive(&mut data.as_slice())?.context("missing event")?)?;
        }
        Ok(())
    }
}

fn active(db: &Connection, session: SessionId) -> Result<Option<RunId>> {
    let id: Option<String> = db
        .query_row(
            "SELECT id FROM runs WHERE session=?1 AND finished=0",
            [session.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id.map(|s| s.parse()).transpose()?)
}

fn insert(db: &Connection, session: SessionId, run: RunId, kind: EventKind) -> Result<Event> {
    let sequence: i64 = db.query_row(
        "SELECT coalesce(max(seq),0)+1 FROM events WHERE session=?1",
        [session.to_string()],
        |r| r.get(0),
    )?;
    let event = Event {
        session,
        sequence: sequence.try_into()?,
        run,
        kind,
    };
    let mut payload = Vec::new();
    protocol::send(&mut payload, &event)?;
    db.execute(
        "INSERT INTO events(session,seq,payload) VALUES (?1,?2,?3)",
        params![session.to_string(), sequence, payload],
    )?;
    Ok(event)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
