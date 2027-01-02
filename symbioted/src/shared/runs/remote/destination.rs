//! The authenticated destination independently resolves the publisher and
//! local workspace. An enrollment pin can never select an existing local
//! conversation, choose a principal, or turn a continuation into a new folder.
use super::*;

pub(in crate::shared::runs) struct Incoming {
    pub parent: SessionId,
    grant: Grant,
    tx: mpsc::Sender<Frame>,
    permissions: HandoffPermissions,
    tools: Vec<String>,
    disabled_runners: Vec<String>,
}

impl Incoming {
    pub fn allows(&self, name: &str) -> bool {
        if name.starts_with("runner:") {
            return self.allows("test") && !self.disabled_runners.iter().any(|t| t == name);
        }
        permitted(self.permissions, name) && self.tools.iter().any(|s| s == name)
    }

    pub fn check(&self, db: &Connection, run: &Live) -> Result<()> {
        self.grant.check(db)?;
        ensure!(
            !self.tx.is_closed() && run.peer.as_ref().is_some_and(Peer::connected),
            "disconnected"
        );
        Ok(())
    }

    pub(super) fn send(&self, frame: Frame) -> Result<()> {
        self.tx
            .blocking_send(frame)
            .map_err(|_| anyhow::anyhow!("disconnected"))
    }

    pub fn running(&self) -> Result<()> {
        self.send(Frame::Running)
    }

    pub fn review(&self, call: CallId, action: &Tool, review: &Review, expires: u64) -> Result<()> {
        self.send(Frame::Review {
            call,
            action: action.clone(),
            review: review.clone(),
            expires,
        })
    }

    pub fn finish(&self, event: EventKind, unused: agent::Allowance) {
        if let EventKind::Finished { reason, usage } = event {
            let _ = self.send(Frame::Finished {
                reason,
                usage,
                unused,
            });
        }
    }
}

// This runs inside the same transaction as submission. Direct clients may
// not reroute a hosted child to an ordinary unrestricted local conversation.
pub(in crate::shared::runs) fn check_origin(
    db: &Connection,
    id: SessionId,
    incoming: Option<&Incoming>,
    request: RequestId,
) -> Result<()> {
    let origin: Option<String> = db
        .query_row(
            "SELECT parent FROM agent_origins WHERE session=?",
            [id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(
        origin == incoming.map(|i| i.parent.to_string()),
        "reserved session"
    );
    if let Some(i) = incoming {
        i.grant.check(db)?;
        db.query_row(
            "SELECT 1 FROM agent_requests WHERE request=? AND session=?",
            params![request.to_string(), id.to_string()],
            |_| Ok(()),
        )?;
    }
    Ok(())
}

impl Start {
    // The durable claim precedes mkdir. A crash between this and admission
    // consumes the request ID; there is deliberately no retry-on-reconnect.
    fn claim(&self, db: &mut Connection, grant: &Grant) -> Result<()> {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        grant.check(&tx)?;
        ensure!(
            self.parent != self.session
                && self.parent_run != self.source_run
                && self.deadline_ms > now()
                && self.tools.len() <= 16
                && self
                    .tools
                    .iter()
                    .all(|name| permitted(self.config.permissions, name)),
            "invalid source turn"
        );
        // The parent must never be a child hosted on this machine, or a
        // session in this gateway's own conversation graph.
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)
            OR EXISTS(SELECT 1 FROM agent_origins WHERE session=?1)
            OR EXISTS(SELECT 1 FROM runs WHERE request=?2)",
                params![self.parent.to_string(), self.request.to_string()],
                |r| r.get::<_, bool>(0)
            )?,
            "invalid parent or duplicate request"
        );
        let source = digest(serde_json::to_vec(&(
            grant.peer.id,
            &grant.peer.pin,
            &grant.client.id,
            &self.provider,
            self.config.permissions,
        ))?);
        if self.first {
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)
                OR EXISTS(SELECT 1 FROM agent_origins WHERE parent=?1)",
                    [self.session.to_string()],
                    |r| r.get::<_, bool>(0)
                )?,
                "session exists"
            );
            tx.execute(
                "INSERT INTO agent_origins VALUES(?,?,?)",
                params![self.session.to_string(), self.parent.to_string(), source],
            )?;
        } else {
            let WorkspaceChoice::Existing { binding } = &self.config.workspace else {
                bail!("cannot create a folder on a follow-up")
            };
            tx.query_row(
                "SELECT 1 FROM agent_origins a JOIN scopes s ON a.session=s.session
                WHERE a.session=? AND a.parent=? AND a.source=? AND s.root=? AND s.owner=?",
                params![
                    self.session.to_string(),
                    self.parent.to_string(),
                    source,
                    binding,
                    grant.client.actor
                ],
                |_| Ok(()),
            )?;
        }
        tx.execute(
            "INSERT INTO agent_requests VALUES(?,?,?,?)",
            params![
                self.request.to_string(),
                self.session.to_string(),
                self.parent_run.to_string(),
                self.source_run.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn workspace(&self, app: &App, grant: &Grant, model: &models::Model) -> Result<String> {
        let mut db = open(&app.dir)?;
        grant.check(&db)?;
        let (existing, new_folder) = agents::options(app, &db, &grant.client, model)?;
        self.config.validate_for(&existing, new_folder)?;
        self.claim(&mut db, grant)?;
        match &self.config.workspace {
            WorkspaceChoice::Existing { binding } => Ok(binding.clone()),
            #[cfg(feature = "remote-worker")]
            WorkspaceChoice::NewFolder(folder) => {
                let p = self.config.permissions;
                grant.check(&db)?;
                let binding = workspaces::create_and_attach_checked(
                    &app.dir,
                    &mut db,
                    &management::browse_base(app)?,
                    &workspaces::NewWorkspace {
                        parent: folder.parent.clone(),
                        name: folder.name.clone(),
                        label: folder.label.clone(),
                        permissions: workspaces::Permissions {
                            patch: p.patch,
                            test: p.test,
                            execution: p.host.then(|| "host".to_owned()),
                        },
                    },
                    |db| {
                        grant.check(db)?;
                        ensure!(self.deadline_ms > now(), "turn expired");
                        Ok(())
                    },
                )?;
                app.manager.changed();
                Ok(binding)
            }
            #[cfg(not(feature = "remote-worker"))]
            WorkspaceChoice::NewFolder(_) => bail!("local workers unavailable"),
        }
    }

    fn bind(&self, app: &App, grant: &Grant, model: &models::Model, binding: &str) -> Result<()> {
        let mut db = open(&app.dir)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        grant.check(&tx)?;
        let client = &grant.client;
        let (existing, _) = agents::options(app, &tx, client, model)?;
        self.config.validate_for(&existing, None)?;
        let worker: String = tx.query_row(
            "SELECT name FROM available_workspaces
            WHERE binding=? AND enabled AND directory IS NOT NULL",
            [binding],
            |r| r.get(0),
        )?;
        let id = self.session.to_string();
        if self.first {
            tx.execute("INSERT INTO sessions VALUES(?,?)", params![id, worker])?;
            tx.execute("INSERT INTO scopes(session,owner,segment,worker,root,profile,destination,provider_binding)
                VALUES(?,?,?,?,?,?,?,?)", params![id,client.actor,client.segment,worker,binding,
                model.selector,model.revision,model.binding])?;
            tx.execute("INSERT INTO agent_sources VALUES(?)", [&id])?;
        }
        let scope = Scope::load(&tx, client, self.session, true)?;
        ensure!(
            scope.worker == worker
                && scope.root == binding
                && scope.owner == client.actor
                && scope.destination == model.revision
                && scope.provider_binding == model.binding
                && scope.profile == model.selector
                && self.deadline_ms > now(),
            "destination changed"
        );
        tx.commit()?;
        Ok(())
    }

    async fn admit(
        mut self,
        app: &Arc<App>,
        grant: &Grant,
        tx: mpsc::Sender<Frame>,
    ) -> Result<(Box<Execution>, agent::Budget, String)> {
        grant.check(&open(&app.dir)?)?;
        self.allowance.validate()?;
        // The provider limits each turn to ten minutes. Bound untrusted
        // absolute times before converting to Instant, including clock skew.
        let remaining = self.deadline_ms.saturating_sub(now());
        ensure!(
            (1..=610_000).contains(&remaining) && self.timeout_seconds <= 86_400,
            "invalid turn deadline"
        );
        let deadline = Instant::now() + Duration::from_millis(remaining);
        let model = self.provider.verify_for_handoff(app, &grant.client).await?;
        let mut inventory = app.hub.inventory.subscribe();
        let binding = self.workspace(app, grant, &model)?;
        let mut current = model;
        if matches!(self.config.workspace, WorkspaceChoice::NewFolder(_)) {
            self.config.workspace = WorkspaceChoice::Existing {
                binding: binding.clone(),
            };
            loop {
                {
                    let db = open(&app.dir)?;
                    grant.check(&db)?;
                    let worker: String = db.query_row(
                        "SELECT name FROM available_workspaces WHERE binding=? AND enabled AND directory IS NOT NULL",
                        [&binding], |r|r.get(0))?;
                    if app.hub.peer(&worker).is_ok_and(|p| p.root == binding) {
                        break;
                    }
                }
                inventory.changed().await?;
            }
            current = self.provider.verify_for_handoff(app, &grant.client).await?;
        }
        self.bind(app, grant, &current, &binding)?;
        let turn = Turn {
            id: self.session,
            request: self.request,
            prompt_input: Prompt::New(self.config.task),
            image: None,
            options: TurnOptions {
                allow_delegation: false,
                reviews: None,
                version: None,
                timeout_seconds: Some(self.timeout_seconds),
                tool_call_limit: None,
            },
        };
        let origin = Origin::Incoming(Box::new(Incoming {
            parent: self.parent,
            grant: grant.clone(),
            tx,
            permissions: self.config.permissions,
            tools: self.tools,
            disabled_runners: self.disabled_runners,
        }));
        let Admission::Start(job) = prepare(app, grant.client.clone(), turn, origin)? else {
            bail!("duplicate turn")
        };
        let budget = agent::Budget::receive(self.allowance, job.run.provider.limits(), deadline);
        Ok((job, budget, binding))
    }
}

struct StopOnDrop(Arc<Live>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

async fn control(
    run: &Arc<Live>,
    provider: &ProviderIdentity,
    command: Control,
) -> Result<Option<Frame>> {
    let (call, decision) = match command {
        Control::Heartbeat => return Ok(None),
        Control::Refresh { call } => (call, None),
        Control::Decide {
            call,
            revision,
            approve,
        } => (call, Some((revision, approve))),
    };
    // A fresh worker review is required even if the client never refreshed
    // the preview. Worker execution checks the revision a second time.
    if decision.as_ref().is_none_or(|(_, approve)| *approve) {
        let app = run.app.upgrade().context("gateway stopped")?;
        let current = provider.verify_active(&app, &run.client).await?;
        ensure!(
            current.revision == run.scope.destination
                && current.binding == run.scope.provider_binding
                && current.selector == run.scope.profile,
            "provider changed"
        );
        let active = run.clone();
        let reply = tokio::task::spawn_blocking(move || {
            active.refresh(&open(&active.dir)?, &active.client)
        })
        .await??;
        ensure!(
            matches!(reply,Reply::Approval{call:id,..} if id==call),
            "stale review"
        );
    }
    let Some((revision, approve)) = decision else {
        return Ok(Some(Frame::Verified { call }));
    };
    let mut guard = run.pending.lock().unwrap();
    let p = guard.as_ref().context("not pending")?;
    ensure!(
        p.call == call
            && p.review.revision == revision
            && p.expires > now()
            && run.can_review(&run.check(Some(&p.action.tool))?, &p.action.tool),
        "stale approval"
    );
    let db = open(&run.dir)?;
    let accepted = Store::decide_on(
        &db,
        run.scope.id,
        run.run,
        call,
        if approve { "approved" } else { "denied" },
    )?;
    guard.take();
    run.approval_changed.notify_all();
    ensure!(accepted == approve, "expired");
    Ok(None)
}

pub(in crate::shared) async fn serve<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    app: Arc<App>,
    grant: Grant,
    start: Start,
    mut lines: FramedRead<R, LinesCodec>,
    mut out: W,
) -> Result<()> {
    ensure!(grant.route == relay::FleetRoute::Session, "wrong service");
    let request = start.request;
    let provider = start.provider.clone();
    let (tx, mut rx) = mpsc::channel(32);
    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    let mut last = Instant::now();
    let (job, budget, binding) = {
        let admission = timeout(Duration::from_secs(45), start.admit(&app, &grant, tx));
        tokio::pin!(admission);
        loop {
            tokio::select! {
                biased;
                line = lines.next() => {
                    let msg = serde_json::from_str::<Control>(&line.context("origin disconnected")??)?;
                    ensure!(matches!(msg, Control::Heartbeat), "not yet admitted");
                    last = Instant::now();
                }
                result = &mut admission => break result??,
                _ = heartbeat.tick() => {
                    grant.check(&open(&app.dir)?)?;
                    ensure!(last.elapsed() < STALE, "origin timed out");
                    write(&mut out,&Frame::Heartbeat).await?;
                }
            }
        }
    };
    let run = job.run.clone();
    let _stop = StopOnDrop(run.clone());
    let gateway = app.clone();
    tokio::task::spawn_blocking(move || job.execute(&gateway, budget));
    write(&mut out, &Frame::Accepted { request, binding }).await?;
    let verify = async {
        loop {
            sleep(Duration::from_secs(5)).await;
            if provider.verify_active(&app, &grant.client).await.is_err() {
                break;
            }
        }
    };
    tokio::pin!(verify);
    // Continue reading the transport even during a worker refresh. A drop
    // cancels the pending decision before the worker can receive Execute.
    let mut commands = std::collections::VecDeque::new();
    let mut active = None;
    loop {
        if active.is_none()
            && let Some(command) = commands.pop_front()
        {
            active = Some(Box::pin(control(&run, &provider, command)));
        }
        let frame = tokio::select! {
            _ = &mut verify => bail!("provider revoked"),
            _ = heartbeat.tick() => {
                ensure!(last.elapsed() < STALE, "origin timed out");
                Frame::Heartbeat
            }
            line = lines.next() => {
                let command = serde_json::from_str(&line.context("origin disconnected")??)?;
                last = Instant::now();
                if !matches!(command, Control::Heartbeat) {
                    ensure!(commands.len() < 4, "review busy");
                    commands.push_back(command);
                }
                continue;
            }
            result = async { active.as_mut().unwrap().await }, if active.is_some() => {
                active = None;
                let Some(frame) = result? else { continue };
                frame
            }
            frame = rx.recv() => frame.context("destination stopped")?,
        };
        grant.check(&open(&app.dir)?)?;
        let done = matches!(frame, Frame::Finished { .. });
        write(&mut out, &frame).await?;
        if done {
            let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
            let _ = timeout(Duration::from_secs(2), lines.next()).await;
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(db: &Connection) -> Result<Grant> {
        let principal = format!("{}/{}/{}", Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        db.execute(
            "INSERT INTO settings SELECT 'managed-owner',uid FROM accounts WHERE owner",
            [],
        )?;
        hosted::set_access(db, &relay::nexus_origin()?, "alex", &principal)?;
        db.execute(
            "INSERT INTO settings SELECT 'remote-agents',client FROM nexus_access",
            [],
        )?;
        let owner = management::agent_access(db)?.context("missing access")?;
        let peer = fleet::Peer {
            id: Uuid::new_v4(),
            name: None,
            pin: "pin".into(),
            cert: String::new(),
            share_providers: false,
            online: true,
            owner_scope: Some("source".into()),
            same_owner: true,
            allow_agent_inspection: false,
            allow_remote_agents: false,
        };
        Ok(Grant::linked(peer, owner, relay::FleetRoute::Session))
    }

    fn start() -> Start {
        let mut budget = agent::Budget::new(agent::Limits::default(), 8);
        Start {
            session: SessionId::random(),
            request: RequestId::random(),
            source_run: RunId::random(),
            parent: SessionId::random(),
            parent_run: RunId::random(),
            first: true,
            provider: ProviderIdentity {
                publisher: Uuid::new_v4(),
                profile: "web-demo".into(),
                revision: "e".repeat(64),
            },
            config: HandoffConfig {
                task: "check".to_string(),
                workspace: WorkspaceChoice::Existing {
                    binding: "f".repeat(32),
                },
                permissions: HandoffPermissions::default(),
            },
            tools: vec!["read".to_owned()],
            disabled_runners: vec![],
            allowance: budget.lend(),
            timeout_seconds: 300,
            deadline_ms: now() + 60_000,
        }
    }

    #[test]
    fn durable_claim_blocks_replay_wrong_link_and_direct_resubmission() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        state::administer(&dir, "bootstrap", &["alex"])?;
        let mut db = state::init(&dir)?;
        let grant = grant(&db)?;
        let mut turn = start();
        turn.claim(&mut db, &grant)?;
        drop(db);
        let mut db = open(&dir)?;
        assert!(turn.claim(&mut db, &grant).is_err());
        assert!(check_origin(&db, turn.session, None, RequestId::random()).is_err());
        db.execute(
            "INSERT INTO sessions VALUES(?,'workspace')",
            [turn.session.to_string()],
        )?;
        db.execute(
            "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination)
            VALUES(?,'alex','lab','workspace',?,'web-demo','test')",
            params![turn.session.to_string(), "f".repeat(32)],
        )?;
        turn.first = false;
        turn.source_run = RunId::random();
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.request = RequestId::random();
        let mut wrong = grant.clone();
        wrong.peer.pin = "another".into();
        assert!(turn.claim(&mut db, &wrong).is_err());
        let parent = std::mem::replace(&mut turn.parent, SessionId::random());
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.parent = parent;
        turn.config.permissions.patch = true;
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.config.permissions.patch = false;
        turn.provider.revision = "c".repeat(64);
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.provider.revision = "e".repeat(64);
        turn.config.workspace = WorkspaceChoice::NewFolder(FolderProposal {
            parent: String::new(),
            name: "x".into(),
            label: None,
        });
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.config.workspace = WorkspaceChoice::Existing {
            binding: "f".repeat(32),
        };
        turn.claim(&mut db, &grant)?;
        db.execute("DELETE FROM settings WHERE name='remote-agents'", [])?;
        turn.request = RequestId::random();
        turn.source_run = RunId::random();
        assert!(turn.claim(&mut db, &grant).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM agent_requests", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        Ok(())
    }

    #[test]
    fn nesting_tools_and_unreviewed_capabilities_fail_before_claim() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        state::administer(&dir, "bootstrap", &["alex"])?;
        let mut db = state::init(&dir)?;
        let grant = grant(&db)?;
        let mut turn = start();
        for name in [
            "spawn_agent",
            "send_agent_message",
            "edit_prompt",
            "web_search",
            "inspect_worker",
            "shell",
            "test",
            "edit_lines",
            "patch",
            "create",
            "range",
        ] {
            turn.tools = vec![name.to_owned()];
            assert!(turn.claim(&mut db, &grant).is_err(), "{name}");
        }
        turn.tools = vec!["read".to_owned()];
        turn.parent = turn.session;
        assert!(turn.claim(&mut db, &grant).is_err());
        turn.parent = SessionId::random();
        turn.claim(&mut db, &grant)?;
        let mut nested = start();
        nested.parent = turn.session;
        assert!(nested.claim(&mut db, &grant).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM agent_requests", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
}
