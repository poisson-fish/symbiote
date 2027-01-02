//! Gateway-owned links. Never dispatch an orchestration request to a workspace
//! peer, accept a model-selected parent, or treat child output as authorization.
use super::*;
use crate::shared::fleet::agents as fleet_agents;
use rusqlite::OptionalExtension;

pub(in crate::shared) fn parent(db: &Connection, id: SessionId) -> Result<Option<SessionId>> {
    let id: Option<String> = db
        .query_row(
            "SELECT parent_session FROM agent_turns WHERE child_session=? LIMIT 1",
            [id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(id.map(|id| id.parse()).transpose()?)
}

pub(super) struct Link {
    pub session: SessionId,
    pub run: RunId,
    pub create: bool,
}

impl Link {
    pub fn resolve(
        db: &Connection,
        client: &Client,
        id: SessionId,
        from: Option<&Arc<Live>>,
    ) -> Result<Option<Self>> {
        let existing = parent(db, id)?;
        if let Some(origin) = from {
            ensure!(
                origin.parent.is_none()
                    && origin.scope.id != id
                    && origin.client.actor == client.actor
                    && origin.scope.owner == client.actor
                    && existing.is_none_or(|p| p == origin.scope.id),
                "invalid parent"
            );
            return Ok(Some(Self {
                session: origin.scope.id,
                run: origin.run,
                create: existing.is_none(),
            }));
        }
        // A user can continue the linked conversation after its parent stops.
        // It stays a child even on another device, after restart, or if the
        // submit command explicitly requests another level of delegation.
        let Some(session) = existing else {
            return Ok(None);
        };
        let run: String = db.query_row(
            "SELECT parent_run FROM agent_turns WHERE child_session=? ORDER BY rowid DESC LIMIT 1",
            [id.to_string()],
            |r| r.get(0),
        )?;
        Ok(Some(Self {
            session,
            run: run.parse()?,
            create: false,
        }))
    }

    pub fn initialize(
        &self,
        db: &Connection,
        client: &Client,
        id: SessionId,
        from: Option<&Arc<Live>>,
    ) -> Result<()> {
        let origin = Scope::load(db, client, self.session, true)?;
        ensure!(
            origin.owner == client.actor && parent(db, self.session)?.is_none(),
            "invalid parent"
        );
        let active: Option<String> = db
            .query_row(
                "SELECT id FROM runs WHERE session=? AND finished=0",
                [self.session.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(active == from.map(|p| p.run.to_string()), "parent changed");
        if self.create {
            db.execute(
                "INSERT INTO sessions VALUES(?,?)",
                params![id.to_string(), origin.worker],
            )?;
            db.execute("INSERT INTO scopes(session,owner,segment,worker,root,profile,destination,provider_binding)
                SELECT ?,owner,segment,worker,root,profile,destination,provider_binding FROM scopes WHERE session=?",
                params![id.to_string(),self.session.to_string()])?;
        } else {
            ensure!(parent(db, id)? == Some(self.session), "wrong conversation");
            let scope = Scope::load(db, client, id, true)?;
            ensure!(
                scope.owner == origin.owner
                    && scope.worker == origin.worker
                    && scope.root == origin.root
                    && scope.destination == origin.destination
                    && scope.profile == origin.profile
                    && scope.provider_binding == origin.provider_binding,
                "destination changed"
            );
        }
        inherit_sources(db, self.session, id)?;
        Ok(())
    }

    pub fn record(
        &self,
        db: &Connection,
        child: SessionId,
        run: RunId,
        request: RequestId,
    ) -> Result<()> {
        db.execute(
            "INSERT INTO agent_turns(parent_session,parent_run,call,child_session,child_run,state)
                    VALUES(?,?,?,?,?,'queued')",
            params![
                self.session.to_string(),
                self.run.to_string(),
                request.to_string(),
                child.to_string(),
                run.to_string()
            ],
        )?;
        Ok(())
    }
}

// A delegated instruction or answer can quote any information in its source.
// Carry the same read restrictions forward, without copying history.
fn inherit_sources(db: &Connection, from: SessionId, to: SessionId) -> Result<()> {
    db.execute(
        "UPDATE scopes SET outputs=1 WHERE session=? AND EXISTS(
        SELECT 1 FROM scopes WHERE session=? AND outputs)",
        params![to.to_string(), from.to_string()],
    )?;
    db.execute(
        "INSERT OR IGNORE INTO agent_sources SELECT ? FROM agent_sources WHERE session=?",
        params![to.to_string(), from.to_string()],
    )?;
    db.execute("INSERT OR IGNORE INTO worker_context_sources SELECT ?,permission FROM worker_context_sources
        WHERE session=?", params![to.to_string(),from.to_string()])?;
    Ok(())
}

pub(super) fn observe(summary: &mut String, kind: &EventKind) {
    match kind {
        EventKind::Action { .. } | EventKind::ToolStarted { .. } => summary.clear(),
        EventKind::Delta { text } if summary.len() < 1024 => {
            summary.push_str(&text[..text.floor_char_boundary(1024 - summary.len())]);
        }
        _ => {}
    }
}

fn latest(
    db: &Connection,
    client: &Client,
    origin: SessionId,
    child: SessionId,
) -> Result<AgentInfo> {
    ensure!(
        child != origin && parent(db, child)? == Some(origin),
        "not a child"
    );
    Scope::load(db, client, child, false)?;
    Ok(db.query_row(
        "SELECT child_run, CASE WHEN EXISTS(
                SELECT 1 FROM approvals WHERE run=child_run AND decision='pending')
             THEN 'approval'
             WHEN EXISTS(SELECT 1 FROM approvals WHERE run=child_run AND decision='approved' AND outcome='unknown')
             THEN 'interrupted' ELSE state END, summary
         FROM agent_turns WHERE parent_session=? AND child_session=? ORDER BY rowid DESC LIMIT 1",
        params![origin.to_string(), child.to_string()],
        |r| {
            Ok(AgentInfo {
                machine: None,
                title: None,
                session: child.to_string(),
                run: r.get(0)?,
                state: r.get(1)?,
                summary: r.get(2)?,
            })
        },
    )?)
}

pub(in crate::shared) fn agents(db: &Connection, client: &Client, id: SessionId) -> Result<Reply> {
    let tx = db.unchecked_transaction()?;
    ensure!(
        Scope::load(&tx, client, id, false)?.owner == client.actor,
        "private"
    );
    let mut query = tx.prepare(
        "SELECT child_session FROM agent_turns WHERE parent_session=?
         GROUP BY child_session ORDER BY max(rowid) DESC LIMIT 32",
    )?;
    let mut agents = Vec::new();
    for row in query.query_map([id.to_string()], |r| r.get::<_, String>(0))? {
        if let Ok(mut agent) = latest(&tx, client, id, row?.parse()?) {
            // Display metadata stays out of bounded model observations.
            agent.machine = tx
                .query_row(
                    "SELECT machine FROM agent_destinations WHERE session=?",
                    [&agent.session],
                    |r| r.get(0),
                )
                .optional()?;
            let first: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT payload FROM events WHERE session=? ORDER BY seq LIMIT 1",
                    [&agent.session],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(Event {
                kind: EventKind::User { text, .. },
                ..
            }) = first.as_deref().map(decode).transpose()?
            {
                agent.title = Some(
                    text.trim()
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(70)
                        .collect(),
                );
            }
            agents.push(agent);
        }
    }
    bound(&mut agents, MAX_FRAME - 1024)?;
    Ok(Reply::Agents { agents })
}

fn bound(agents: &mut [AgentInfo], limit: usize) -> Result<()> {
    // Keep IDs and state for every requested conversation even with highly
    // escaped Unicode results. Summaries are never used as receipts.
    while serde_json::to_vec(&agents)?.len() > limit {
        let longest = agents
            .iter_mut()
            .max_by_key(|a| a.summary.len())
            .context("missing result")?;
        ensure!(!longest.summary.is_empty(), "too many sessions");
        longest.summary.truncate(
            longest
                .summary
                .floor_char_boundary(longest.summary.len() / 2),
        );
    }
    Ok(())
}

impl Live {
    pub(super) fn review_changed(&self) {
        if self.parent.is_some()
            && let Some(app) = self.app.upgrade()
        {
            let _live = app.live.lock().unwrap();
            app.agent_changed.notify_all();
        }
    }

    pub(super) fn stop_delegated(&self, app: &App) {
        let mut live = app.live.lock().unwrap();
        let ours = |child: &Arc<Live>| child.delegated && child.parent == Some(self.scope.id);
        for child in live.values().filter(|child| ours(child)) {
            child.stop();
        }
        while live.values().any(ours) {
            live = app.agent_changed.wait(live).unwrap();
        }
    }

    // With a selection, wait for exactly those sessions. Otherwise wait for
    // room to launch one more child under the current provider setting.
    // All dependency edges point from a root to its own direct children.
    fn wait_children(
        &self,
        app: &App,
        budget: &mut agent::Budget,
        selection: Option<&[SessionId]>,
    ) -> Result<usize> {
        let mut live = app.live.lock().unwrap();
        loop {
            ensure!(!self.cancel.load(Ordering::Acquire), "cancelled");
            let mut active = 0;
            let mut review = false;
            for child in live.values().filter(|child| {
                child.parent == Some(self.scope.id)
                    && selection.is_none_or(|ids| ids.contains(&child.scope.id))
            }) {
                active += 1;
                review |= child.pending.lock().unwrap().is_some();
            }
            let limit = if selection.is_some() {
                1
            } else {
                usize::from(self.provider.max_concurrent_requests().max(1))
            };
            if active < limit {
                return Ok(if limit == 1 { 0 } else { limit - active });
            }
            let start = Instant::now();
            let mut timeout = budget.deadline.saturating_duration_since(start);
            ensure!(!timeout.is_zero(), "agent wait expired");
            if selection.is_none() {
                // Provider files may be changed by another process. Only a
                // capacity wait needs to check for an out-of-process resize.
                timeout = timeout.min(Duration::from_millis(250));
            }
            live = if review && selection.is_some() {
                app.agent_changed.wait(live).unwrap()
            } else {
                app.agent_changed.wait_timeout(live, timeout).unwrap().0
            };
            if review {
                // Overlapping approvals pause this parent's clock only once.
                budget.deadline += start.elapsed();
            }
        }
    }

    fn worker_tool(
        self: &Arc<Self>,
        app: &App,
        tool: &Tool,
        budget: &agent::Budget,
    ) -> Result<ToolResult> {
        let mut db = open(&self.dir)?;
        let linked_owner = self.client.machine_owner(&db) && self.client.nexus_account(&db)?;
        let mut workers = Vec::new();
        let mut remote = false;
        if let Tool::InspectWorker { worker } = tool
            && worker != &self.scope.worker
        {
            ensure!(linked_owner, "Nexus owner required");
            let target = fleet_agents::Target::parse(worker)?;
            let worker = app.fleet.agent_call(
                &self.cancel,
                budget.deadline,
                fleet_agents::inspect_worker(
                    &app.fleet,
                    &self.client,
                    target,
                    self.provider.worker_sections(),
                ),
            )?;
            workers.push(worker);
            remote = true;
        } else {
            let system = if matches!(tool, Tool::InspectWorker { .. }) {
                let snapshot = self
                    .worker_context(&self.provider.worker_sections(), budget.deadline, true)
                    .context("no permitted worker details")?;
                self.scope
                    .record_context(&mut db, &self.client, &snapshot.query)?;
                Some(snapshot.text)
            } else {
                None
            };
            let label = db.query_row(
                "SELECT label FROM available_workspaces WHERE name=? AND binding=? AND enabled",
                params![self.scope.worker, self.scope.root],
                |r| r.get(0),
            )?;
            workers.push(AgentWorker {
                worker: self.scope.worker.clone(),
                label,
                system,
            });
            if linked_owner
                && matches!(tool, Tool::ListWorkers {})
                && let Ok(others) = app.fleet.agent_call(
                    &self.cancel,
                    budget.deadline,
                    fleet_agents::discover(app, &self.client, &self.scope),
                )
            {
                for item in others {
                    workers.push(item);
                    if serde_json::to_vec(&workers)?.len() > MAX_PREVIEW - 64 {
                        workers.pop();
                        break;
                    }
                    remote = true;
                }
            }
        }
        if remote {
            // A model response can quote another machine's inventory. Prevent
            // subsequent shared-chat readers from acquiring that access.
            db.execute(
                "INSERT OR IGNORE INTO agent_sources VALUES(?)",
                [self.scope.id.to_string()],
            )?;
        }
        self.check(Some(tool))?;
        let result = ToolResult::Workers { workers };
        ensure!(
            serde_json::to_vec(&result)?.len() <= MAX_PREVIEW,
            "worker response too large"
        );
        Ok(result)
    }

    pub(super) fn agent_tool(
        self: &Arc<Self>,
        app: &Arc<App>,
        call: CallId,
        tool: &Tool,
        budget: &mut agent::Budget,
    ) -> Result<ToolResult> {
        if self.check(Some(tool)).is_err() {
            return Ok(ToolResult::Denied);
        }
        let mut db = open(&self.dir)?;
        let children = match tool {
            Tool::ListWorkers {} | Tool::InspectWorker { .. } => {
                return Ok(self
                    .worker_tool(app, tool, budget)
                    .unwrap_or(ToolResult::Denied));
            }
            Tool::SpawnAgent { task, worker, .. } => {
                let handoff = if worker.as_ref().is_some_and(|w| w != &self.scope.worker) {
                    let Ok(handoff) = self.review_handoff(app, call, tool, budget) else {
                        return Ok(ToolResult::Denied);
                    };
                    Some(handoff)
                } else {
                    None
                };
                let session = SessionId::random();
                let task = handoff.as_ref().map_or(task, |h| &h.config.task);
                if !self.continue_agent(app, call, session, task, handoff.as_ref(), budget)? {
                    return Ok(ToolResult::Denied);
                }
                vec![session]
            }
            Tool::SendAgentMessage { session, message } => {
                let Ok(session) = session.parse() else {
                    return Ok(ToolResult::Denied);
                };
                if latest(&db, &self.client, self.scope.id, session).is_err()
                    || !self.continue_agent(app, call, session, message, None, budget)?
                {
                    return Ok(ToolResult::Denied);
                }
                vec![session]
            }
            Tool::AgentStatus { session } | Tool::CancelAgent { session } => {
                let Ok(id) = session.parse() else {
                    return Ok(ToolResult::Denied);
                };
                if matches!(tool, Tool::CancelAgent { .. }) {
                    let Ok(child) = latest(&db, &self.client, self.scope.id, id) else {
                        return Ok(ToolResult::Denied);
                    };
                    if let Some(active) = app.live.lock().unwrap().get(&id.to_string())
                        && active.run.to_string() == child.run
                        && active.parent == Some(self.scope.id)
                    {
                        active.stop();
                    }
                    self.wait_children(app, budget, Some(&[id]))?;
                }
                vec![id]
            }
            Tool::WaitAgent { sessions } => {
                let Ok(ids) = sessions
                    .iter()
                    .map(|s| s.parse())
                    .collect::<Result<Vec<SessionId>, _>>()
                else {
                    return Ok(ToolResult::Denied);
                };
                for &id in &ids {
                    if latest(&db, &self.client, self.scope.id, id).is_err() {
                        return Ok(ToolResult::Denied);
                    }
                }
                self.wait_children(app, budget, Some(&ids))?;
                ids
            }
            _ => return Ok(ToolResult::Denied),
        };
        self.check(None)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut agents = Vec::new();
        for id in children {
            let Ok(child) = latest(&tx, &self.client, self.scope.id, id) else {
                return Ok(ToolResult::Denied);
            };
            inherit_sources(&tx, id, self.scope.id)?;
            agents.push(child);
        }
        Scope::load(&tx, &self.client, self.scope.id, true)?;
        tx.commit()?;
        bound(&mut agents, MAX_PREVIEW - 64)?;
        Ok(ToolResult::Agents { agents })
    }

    fn continue_agent(
        self: &Arc<Self>,
        app: &Arc<App>,
        call: CallId,
        id: SessionId,
        task: &str,
        review: Option<&handoff::ReviewedHandoff>,
        budget: &mut agent::Budget,
    ) -> Result<bool> {
        let turn = Turn {
            id,
            request: RequestId::from(uuid::Uuid::from(call)),
            prompt_input: Prompt::New(task.to_string()),
            image: None,
            options: TurnOptions {
                allow_delegation: false,
                reviews: None,
                version: None,
                tool_call_limit: Some(self.tool_call_limit),
                timeout_seconds: Some(self.approval_timeout_seconds),
            },
        };
        if app.live.lock().unwrap().contains_key(&id.to_string()) {
            self.wait_children(app, budget, Some(&[id]))?;
        }
        let slots = self.wait_children(app, budget, None)?;
        // Never queue behind other suspended parents for an execution thread.
        // When the bounded parallel pool is occupied, use the parent's thread.
        let permit = (slots > 0)
            .then(|| app.parallel_children.clone().try_acquire_owned().ok())
            .flatten();
        let Some((child, parallel)) = budget.child(if permit.is_some() { slots } else { 0 }) else {
            return Ok(false);
        };
        let job = match prepare(app, self.client.clone(), turn, Origin::Child(self, review)) {
            Ok(Admission::Start(job)) => job,
            Ok(Admission::Duplicate(_)) => return Ok(true),
            Err(_) => return Ok(false),
        };
        let (job, child) = if parallel {
            // Do not transfer the durable job until thread creation succeeds.
            // A thread resource error must not leave an orphaned queued turn.
            let (tx, rx) = std::sync::mpsc::sync_channel::<(Box<Execution>, agent::Budget)>(0);
            let gateway = app.clone();
            if std::thread::Builder::new()
                .spawn(move || {
                    let _permit = permit;
                    if let Ok((job, budget)) = rx.recv() {
                        job.execute(&gateway, budget);
                    }
                })
                .is_ok()
            {
                match tx.send((job, child)) {
                    Ok(()) => return Ok(true),
                    Err(error) => error.0,
                }
            } else {
                (job, child)
            }
        } else {
            (job, child)
        };
        let deadline = child.deadline;
        budget.deadline += job.execute(app, child).saturating_duration_since(deadline);
        Ok(true)
    }
}
