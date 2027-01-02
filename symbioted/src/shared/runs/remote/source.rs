//! The source journal is a view of one remote turn. It never calls the
//! source worker to review or execute a destination action.
use super::*;
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize)]
struct Target {
    id: Uuid,
    pin: String,
    owner: Option<String>,
    client: String,
    provider: ProviderIdentity,
    permissions: HandoffPermissions,
}

struct Refresh {
    call: CallId,
    verified: std::sync::mpsc::SyncSender<()>,
}

pub(in crate::shared::runs) struct Mirror {
    target: Target,
    workspace: WorkspaceChoice,
    machine: String,
    first: bool,
    parent_run: RunId,
    refresh: Mutex<Option<mpsc::Sender<Refresh>>>,
}

struct Waiting {
    call: CallId,
    revision: String,
    resolved: CancellationToken,
    start: Instant,
    expires: u64,
}

impl Mirror {
    pub fn load(
        db: &Connection,
        client: &Client,
        id: SessionId,
        link: Option<&Link>,
        review: Option<&handoff::ReviewedHandoff>,
    ) -> Result<Option<Box<Self>>> {
        let (target, workspace, machine) = if let Some(h) = review {
            ensure!(link.is_some_and(|l| l.create), "handoff already linked");
            let target = Target {
                id: h.peer.id,
                pin: h.peer.pin.clone(),
                owner: h.peer.owner_scope.clone(),
                client: client.id.clone(),
                provider: h.provider.clone(),
                permissions: h.config.permissions,
            };
            (target, h.config.workspace.clone(), h.peer.display_name())
        } else {
            let saved: Option<(String, Option<String>, String)> = db
                .query_row(
                    "SELECT target,binding,machine FROM agent_destinations WHERE session=?",
                    [id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((raw, binding, machine)) = saved else {
                return Ok(None);
            };
            let binding = binding.context("remote admission unconfirmed")?;
            (
                serde_json::from_str(&raw)?,
                WorkspaceChoice::Existing { binding },
                machine,
            )
        };
        target.check(db, client)?;
        let link = link.context("missing remote link")?;
        Ok(Some(Box::new(Self {
            target,
            workspace,
            first: link.create,
            machine,
            parent_run: link.run,
            refresh: Mutex::default(),
        })))
    }

    pub fn pin(&self, db: &Connection, client: &Client, id: SessionId) -> Result<()> {
        self.target.check(db, client)?;
        if self.first {
            db.execute(
                "INSERT INTO agent_destinations(session,machine,target) VALUES(?,?,?)",
                params![
                    id.to_string(),
                    self.machine,
                    serde_json::to_string(&self.target)?
                ],
            )?;
        }
        db.execute(
            "INSERT OR IGNORE INTO agent_sources VALUES(?)",
            [id.to_string()],
        )?;
        Ok(())
    }

    pub fn check(&self, db: &Connection, run: &Live, client: &Client) -> Result<()> {
        self.target.check(db, client)?;
        let parent = Scope::load(db, client, run.parent.context("missing parent")?, true)?;
        ensure!(
            parent.owner == client.actor
                && parent.root == run.scope.root
                && parent.worker == run.scope.worker
                && parent.destination == run.scope.destination
                && parent.profile == run.scope.profile
                && parent.provider_binding == run.scope.provider_binding,
            "source changed"
        );
        Ok(())
    }

    pub fn allows(&self, run: &Live, name: &str) -> bool {
        permitted(self.target.permissions, name)
            && run.tools.allows(name)
            && run.approval_profile.rule(name) != Rule::Block
    }

    pub fn refresh(&self, call: CallId) -> Result<()> {
        let (verified, rx) = std::sync::mpsc::sync_channel(1);
        self.refresh
            .lock()
            .unwrap()
            .as_ref()
            .context("not connected")?
            .try_send(Refresh { call, verified })
            .map_err(|_| anyhow::anyhow!("busy"))?;
        rx.recv_timeout(Duration::from_secs(7))?;
        Ok(())
    }

    pub fn execute(
        &self,
        app: &App,
        run: &Live,
        store: &mut Store,
        text: String,
        budget: &mut agent::Budget,
    ) -> Result<(Finish, Usage, String)> {
        run.check(None)?;
        let db = open(&app.dir)?;
        let raw: String = db.query_row(
            "SELECT request FROM runs WHERE id=? AND session=? AND finished=0",
            params![run.run.to_string(), run.scope.id.to_string()],
            |r| r.get(0),
        )?;
        let request = raw.parse()?;
        let stream = app.fleet.agent_call(&run.cancel, budget.deadline, async {
            let id = ProviderIdentity::from_parent(app, &run.client, &run.scope).await?;
            ensure!(id == self.target.provider, "provider changed");
            let peer = app
                .fleet
                .owner_directory(&run.client)
                .await?
                .into_iter()
                .find(|p| {
                    p.id == self.target.id
                        && p.pin == self.target.pin
                        && p.owner_scope == self.target.owner
                })
                .context("destination changed")?;
            app.fleet.connect(&peer, relay::FleetRoute::Session).await
        })?;
        let (input, mut out) = tokio::io::split(stream);
        let mut lines = FramedRead::new(
            input,
            LinesCodec::new_with_max_length(fleet::MAX_FLEET_LINE),
        );
        run.check(None)?;
        let allowance = budget.lend();
        let turn = Start {
            session: run.scope.id,
            request,
            source_run: run.run,
            parent: run.parent.context("missing parent")?,
            parent_run: self.parent_run,
            first: self.first,
            provider: self.target.provider.clone(),
            config: HandoffConfig {
                task: text,
                workspace: self.workspace.clone(),
                permissions: self.target.permissions,
            },
            tools: [
                "list",
                "read",
                "search",
                "grep",
                "patch",
                "create",
                "edit_lines",
                "test",
                "shell",
                "powershell",
                "range",
            ]
            .into_iter()
            .filter(|name| self.allows(run, name))
            .map(str::to_owned)
            .collect(),
            disabled_runners: run.tools.disabled_runners(),
            allowance,
            timeout_seconds: run.approval_timeout_seconds,
            deadline_ms: now()
                + budget
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64,
        };
        app.fleet.agent_call(
            &run.cancel,
            budget.deadline,
            write(
                &mut out,
                &agents::Request::Start {
                    turn: Box::new(turn),
                },
            ),
        )?;
        let (tx, mut refresh) = mpsc::channel(1);
        *self.refresh.lock().unwrap() = Some(tx);
        let mut waiting: Option<Waiting> = None;
        let result = app.fleet.handle.block_on(async {
            let mut checking: Option<Refresh> = None;
            let mut accepted = false;
            let mut summary = String::new();
            let mut heartbeat = tokio::time::interval(HEARTBEAT);
            let mut last = Instant::now();
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            loop {
                let line = tokio::select! {
                    _ = tick.tick() => {
                        ensure!(!run.cancel.load(Ordering::Acquire) && last.elapsed() < STALE,
                            "remote session stopped");
                        match &waiting {
                            Some(w) => ensure!(now() < w.expires.saturating_add(2_000), "review expired"),
                            None => ensure!(Instant::now() < budget.deadline, "deadline expired"),
                        }
                        continue;
                    }
                    _ = heartbeat.tick() => {
                        run.check(None)?;
                        write(&mut out, &Control::Heartbeat).await?;
                        continue;
                    }
                    Some(check) = refresh.recv(), if checking.is_none() => {
                        if waiting.as_ref().is_some_and(|w| w.call == check.call) {
                            write(&mut out, &Control::Refresh { call: check.call }).await?;
                            checking = Some(check);
                        }
                        continue;
                    }
                    _ = async { match &waiting {
                        Some(w) => w.resolved.cancelled().await,
                        None => std::future::pending().await,
                    } } => {
                        run.check(None)?;
                        let w = waiting.take().context("missing review")?;
                        budget.deadline += w.start.elapsed();
                        let approve = db.query_row(
                            "SELECT decision='approved' AND expires_ms>? FROM approvals WHERE run=? AND call=? AND revision=?",
                            params![now() as i64,run.run.to_string(),w.call.to_string(),w.revision],
                            |r| r.get(0))?;
                        write(&mut out, &Control::Decide {call:w.call, revision:w.revision, approve}).await?;
                        continue;
                    }
                    line = lines.next() => line.context("destination disconnected")??,
                };
                last = Instant::now();
                let frame: Frame = serde_json::from_str(&line)?;
                if matches!(frame, Frame::Heartbeat) { continue; }
                run.check(None)?;
                if !accepted {
                    let Frame::Accepted {request: received, binding} = frame else { bail!("no admission") };
                    ensure!(received == request && valid_binding(&binding), "invalid admission");
                    if let WorkspaceChoice::Existing { binding: expected } = &self.workspace {
                        ensure!(expected == &binding, "wrong workspace");
                    }
                    ensure!(db.execute("UPDATE agent_destinations SET binding=?1 WHERE session=?2
                        AND (binding IS NULL OR binding=?1)", params![binding,run.scope.id.to_string()])? == 1,
                        "remote binding changed");
                    accepted = true;
                    continue;
                }
                match frame {
                    Frame::Running => run.mark_running()?,
                    Frame::Event { event } => {
                        ensure!(!matches!(event, EventKind::User {..} | EventKind::Finished {..}),
                            "invalid event");
                        if let EventKind::ToolStarted {action,..} = &event {
                            ensure!(action.effect() == Effect::Read && self.allows(run, action.name()),
                                "unapproved tool");
                        }
                        if let EventKind::ToolFinished { call, .. } = &event
                            && waiting.as_ref().is_some_and(|w| w.call == *call)
                        {
                            // The destination can expire its own pending review.
                            let w = waiting.take().unwrap();
                            budget.deadline += w.start.elapsed();
                            run.pending.lock().unwrap().take();
                            db.execute("UPDATE approvals SET decision='expired',decided_ms=?
                                WHERE call=? AND run=? AND decision='pending'",
                                params![now() as i64, call.to_string(), run.run.to_string()])?;
                            run.review_changed();
                        }
                        delegation::observe(&mut summary, &event);
                        store.append(run.run,event)?;
                    }
                    Frame::Review { call, action, review, expires } => {
                        ensure!(waiting.is_none(), "unexpected review");
                        waiting = Some(self.propose(&db, run, call, action, review, expires)?);
                    }
                    Frame::Verified {call} => {
                        let check = checking.take().context("unexpected refresh")?;
                        ensure!(check.call == call, "stale refresh");
                        let _ = check.verified.try_send(());
                    }
                    Frame::Finished {reason, usage, unused} => {
                        budget.settle(allowance,unused)?;
                        let _ = out.shutdown().await;
                        return Ok((reason,usage,summary));
                    }
                    _ => bail!("unexpected acknowledgement"),
                }
            }
        });
        // A disconnected or cancelled review also pauses a serial parent's
        // clock. Its remaining allowance is still treated as spent.
        if let Some(w) = waiting {
            budget.deadline += w.start.elapsed();
        }
        result
    }

    fn propose(
        &self,
        db: &Connection,
        run: &Live,
        call: CallId,
        tool: Tool,
        review: Review,
        expires: u64,
    ) -> Result<Waiting> {
        tool.validate()?;
        ensure!(
            tool.effect() != Effect::Read
                && self.allows(run, tool.name())
                && review.detail.len() <= 8192
                && review.revision.len() <= 128
                && review.policy.len() <= 128
                && expires > now()
                && expires <= NO_APPROVAL_DEADLINE,
            "invalid remote review"
        );
        if let Tool::Test { argv } = &tool
            && let [id] = argv.as_slice()
        {
            ensure!(
                run.tools.allows(&format!("runner:{id}")),
                "disabled test runner"
            );
        }
        run.check(Some(&tool))?;
        let action = Action {
            no_prompt: false,
            actor: run.client.actor.clone(),
            client: run.client.id.clone(),
            segment: run.client.segment.clone(),
            worker: format!("nexus/{}", self.target.id),
            session: run.scope.id.into(),
            run: run.run.into(),
            call: call.into(),
            tool,
            approval: ApprovalMode::Ask,
            policy: "remote".into(),
            expires,
        };
        db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms)
            VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![call.to_string(),run.run.to_string(),action.actor,action.worker,action.tool.name(),
                digest(serde_json::to_vec(&action)?),review.revision,format!("remote-{}",review.policy),
                now() as i64,expires as i64])?;
        let waiting = Waiting {
            call,
            revision: review.revision.clone(),
            resolved: CancellationToken::new(),
            start: Instant::now(),
            expires,
        };
        *run.pending.lock().unwrap() = Some(Pending {
            call,
            action,
            review,
            handoff: None,
            expires,
            resolved: waiting.resolved.clone(),
        });
        run.review_changed();
        Ok(waiting)
    }
}

impl Target {
    fn check(&self, db: &Connection, c: &Client) -> Result<()> {
        let access = management::agent_access(db)?.context("unlinked source")?;
        ensure!(
            c.browser
                && c.id == self.client
                && c.id == access.client.id
                && c.actor == access.client.actor
                && c.segment == access.client.segment,
            "source owner required"
        );
        Ok(())
    }
}
