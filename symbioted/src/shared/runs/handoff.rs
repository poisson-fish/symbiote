//! Machine and provider are pinned by the gateway. The verified reviewer
//! may choose only the task, workspace and a supported permission subset.
use super::*;
use crate::shared::fleet::agents as fleet_agents;
use std::sync::OnceLock;

pub(super) struct PendingHandoff {
    pub review: HandoffReview,
    choice: Arc<OnceLock<Box<HandoffConfig>>>,
}

// Pass only this checked decision to the remote admission request. Never
// reconstruct it from the model arguments or default missing parameters.
pub(super) struct ReviewedHandoff {
    pub peer: fleet::Peer,
    pub provider: ProviderIdentity,
    pub config: Box<HandoffConfig>,
}

fn revision(action: &Action, peer: &fleet::Peer, review: &HandoffReview) -> Result<String> {
    Ok(digest(serde_json::to_vec(&(
        action,
        &peer.pin,
        &peer.owner_scope,
        review,
    ))?))
}

fn args(revision: &str, config: &HandoffConfig) -> Result<String> {
    Ok(digest(serde_json::to_vec(&(revision, config))?))
}

impl PendingHandoff {
    pub fn record(
        &self,
        db: &mut Connection,
        session: SessionId,
        run: RunId,
        p: &Pending,
        config: Box<HandoffConfig>,
    ) -> Result<()> {
        self.review.validate(&config)?;
        let a = &p.action;
        ensure!(
            a.session == Uuid::from(session)
                && a.run == Uuid::from(run)
                && a.call == Uuid::from(p.call),
            "invalid handoff context"
        );
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Keep edited task text and directory names out of the audit log.
        ensure!(
            tx.execute(
                "UPDATE approvals SET args_sha256=? WHERE call=? AND run=? AND actor=? AND target=?
             AND tool='spawn_agent' AND revision=? AND args_sha256=? AND decision='pending'",
                params![
                    args(&p.review.revision, &config)?,
                    p.call.to_string(),
                    a.run.to_string(),
                    a.actor,
                    a.worker,
                    p.review.revision,
                    digest(serde_json::to_vec(a)?)
                ]
            )? == 1,
            "handoff changed"
        );
        ensure!(
            Store::decide_on(&tx, session, run, p.call, "approved")?,
            "handoff expired"
        );
        tx.commit()?;
        self.choice
            .set(config)
            .map_err(|_| anyhow::anyhow!("handoff consumed"))
    }
}

impl Live {
    pub(super) fn check_handoff_owner(&self, db: &Connection, c: &Client) -> Result<()> {
        let current = management::agent_access(db)?.context("Nexus owner revoked")?;
        ensure!(
            self.nexus_account
                && self.parent.is_none()
                && self.scope.owner == c.actor
                && self.client.actor == c.actor
                && self.client.segment == c.segment
                && self.client.id == c.id
                && c.browser
                && c.id == current.client.id
                && c.actor == current.client.actor
                && c.segment == current.client.segment,
            "Nexus owner required"
        );
        let scope = Scope::load(db, c, self.scope.id, true)?;
        ensure!(
            scope.owner == self.scope.owner
                && scope.root == self.scope.root
                && scope.worker == self.scope.worker
                && scope.destination == self.scope.destination
                && scope.profile == self.scope.profile
                && scope.provider_binding == self.scope.provider_binding,
            "source changed"
        );
        Ok(())
    }

    pub(super) fn handoff_preflight(
        &self,
        app: &App,
        action: &Action,
        deadline: Instant,
    ) -> Result<(fleet::Peer, HandoffReview, Review)> {
        self.check(Some(&action.tool))?;
        action.tool.validate()?;
        let Tool::SpawnAgent {
            worker: Some(worker),
            ..
        } = &action.tool
        else {
            bail!("remote spawn required")
        };
        ensure!(worker != &self.scope.worker, "same workspace");
        let target = fleet_agents::Target::parse(worker)?;
        let (peer, provider, mut workspaces, new_folder) =
            app.fleet.agent_call(&self.cancel, deadline, async {
                let provider =
                    ProviderIdentity::from_parent(app, &self.client, &self.scope).await?;
                let peer = app
                    .fleet
                    .owner_directory(&self.client)
                    .await?
                    .into_iter()
                    .find(|p| p.id == target.id)
                    .context("machine unavailable")?;
                let fleet_agents::Response::Verified {
                    workspaces,
                    new_folder,
                } = fleet_agents::exchange(
                    &app.fleet,
                    &peer,
                    fleet_agents::Request::Preflight {
                        provider: provider.clone(),
                    },
                )
                .await?
                else {
                    bail!("preflight denied")
                };
                Ok((peer, provider, workspaces, new_folder))
            })?;
        self.check(Some(&action.tool))?;
        let allowed =
            |name| self.tools.allows(name) && self.approval_profile.rule(name) != Rule::Block;
        let limits = HandoffPermissions {
            patch: allowed("patch"),
            test: allowed("test"),
            host: allowed("shell") && allowed("powershell"),
        };
        for w in &mut workspaces {
            w.permissions = w.permissions.intersect(limits);
        }
        let handoff = HandoffReview::propose(
            &action.tool,
            peer.id,
            peer.display_name(),
            provider,
            workspaces,
            new_folder.map(|p| p.intersect(limits)),
        )?;
        let review = Review {
            revision: revision(action, &peer, &handoff)?,
            policy: "handoff".into(),
            detail: format!(
                "Delegate to {} using the inherited provider {}. Review the task, workspace and permissions. Remote work excludes web tools, account preferences and system inspection. Each edit, test or command needs a separate approval.",
                handoff.machine_label, handoff.provider.profile
            ),
        };
        Ok((peer, handoff, review))
    }

    pub(super) fn review_handoff(
        &self,
        app: &App,
        call: CallId,
        tool: &Tool,
        budget: &mut agent::Budget,
    ) -> Result<ReviewedHandoff> {
        let mut deadline = budget
            .deadline
            .min(Instant::now() + Duration::from_secs(60));
        let action = Action {
            no_prompt: false,
            actor: self.client.actor.clone(),
            client: self.client.id.clone(),
            segment: self.client.segment.clone(),
            worker: self.scope.worker.clone(),
            session: self.scope.id.into(),
            run: self.run.into(),
            call: call.into(),
            tool: tool.clone(),
            approval: ApprovalMode::Ask,
            policy: "nexus".into(),
            expires: 0,
        };
        let (_, handoff, review) = self.handoff_preflight(app, &action, deadline)?;
        let db = open(&self.dir)?;
        db.execute(
            "INSERT OR IGNORE INTO agent_sources VALUES(?)",
            [self.scope.id.to_string()],
        )?;
        let choice = Arc::new(OnceLock::new());
        let pending = PendingHandoff {
            review: handoff,
            choice: choice.clone(),
        };
        ensure!(
            self.wait(
                &mut action.clone(),
                call,
                &review,
                Some(pending),
                &mut budget.deadline,
                &mut deadline
            )?,
            "handoff declined"
        );
        let config = Arc::into_inner(choice)
            .and_then(OnceLock::into_inner)
            .context("no verified decision")?;
        let (peer, current, refreshed) = self.handoff_preflight(app, &action, deadline)?;
        ensure!(refreshed == review, "handoff changed");
        current.validate(&config)?;
        db.query_row(
            "SELECT 1 FROM approvals a JOIN runs r ON a.run=r.id
             WHERE a.call=? AND a.run=? AND r.session=? AND r.finished=0 AND a.actor=?
             AND a.tool='spawn_agent' AND a.decision='approved' AND a.outcome='pending'
             AND a.revision=? AND a.args_sha256=?",
            params![
                call.to_string(),
                self.run.to_string(),
                self.scope.id.to_string(),
                self.client.actor,
                review.revision,
                args(&review.revision, &config)?
            ],
            |_| Ok(()),
        )?;
        self.check(Some(tool))?;
        ensure!(Instant::now() < deadline, "handoff expired");
        Ok(ReviewedHandoff {
            peer,
            provider: current.provider,
            config,
        })
    }
}

#[test]
fn edited_handoff_is_bound_to_one_owner_request_machine_and_provider() -> Result<()> {
    use serde_json::json;
    let dir = tempfile::tempdir()?;
    let mut db = state::init(&dir.path().canonicalize()?)?;
    let session = SessionId::random();
    let run = RunId::random();
    let call = CallId::random();
    let mut peer = fleet::Peer {
        id: Uuid::new_v4(),
        name: Some("Desk".into()),
        pin: "pin".into(),
        cert: "unused".into(),
        share_providers: false,
        online: true,
        owner_scope: Some("owner".into()),
        same_owner: true,
        allow_agent_inspection: false,
        allow_remote_agents: true,
    };
    let action = Action {
        no_prompt: false,
        actor: "owner".into(),
        client: "browser".into(),
        segment: "lab".into(),
        worker: "source".into(),
        session: session.into(),
        run: run.into(),
        call: call.into(),
        tool: serde_json::from_value(
            json!({"tool":"spawn_agent","task":"Review","worker":format!("nexus/{}",peer.id),"new_folder":{"name":"suggestion"}}),
        )?,
        approval: ApprovalMode::Ask,
        policy: "nexus".into(),
        expires: 0,
    };
    let provider = ProviderIdentity {
        publisher: Uuid::new_v4(),
        profile: "web-pinned".into(),
        revision: "a".repeat(64),
    };
    let mut review = HandoffReview::propose(
        &action.tool,
        peer.id,
        peer.display_name(),
        provider,
        vec![],
        Some(HandoffPermissions {
            patch: true,
            test: true,
            host: false,
        }),
    )?;
    let rev = revision(&action, &peer, &review)?;
    peer.pin.push('x');
    assert_ne!(revision(&action, &peer, &review)?, rev);
    peer.pin.pop();
    review.provider.revision = "e".repeat(64);
    assert_ne!(revision(&action, &peer, &review)?, rev);
    review.provider.revision = "a".repeat(64);
    let mut changed = action.clone();
    changed.actor = "other".into();
    assert_ne!(revision(&changed, &peer, &review)?, rev);
    db.execute(
        "INSERT INTO sessions VALUES(?,'source')",
        [session.to_string()],
    )?;
    db.execute(
        "INSERT INTO runs(id,session,request) VALUES(?,?,?)",
        params![
            run.to_string(),
            session.to_string(),
            RequestId::random().to_string()
        ],
    )?;
    db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms)
        VALUES(?,?,'owner','source','spawn_agent',?,?,'nexus-handoff',0,?)",
        params![call.to_string(),run.to_string(),digest(serde_json::to_vec(&action)?),rev,NO_APPROVAL_DEADLINE as i64])?;
    let mut approved = Box::new(review.suggested.clone());
    approved.task = "Implement the server".into();
    approved.workspace = WorkspaceChoice::NewFolder(FolderProposal {
        parent: "Projects".into(),
        name: "reviewed".into(),
        label: None,
    });
    approved.permissions.patch = true;
    let original = args(&rev, &review.suggested)?;
    let pending = Pending {
        action,
        call,
        expires: NO_APPROVAL_DEADLINE,
        handoff: Some(PendingHandoff {
            review,
            choice: Arc::default(),
        }),
        review: Review {
            revision: rev.clone(),
            policy: "handoff".into(),
            detail: String::new(),
        },
        resolved: Default::default(),
    };
    let request = pending.handoff.as_ref().unwrap();
    assert!(
        request
            .record(
                &mut db,
                SessionId::random(),
                run,
                &pending,
                approved.clone()
            )
            .is_err()
    );
    assert!(
        request
            .record(
                &mut db,
                session,
                RunId::random(),
                &pending,
                approved.clone()
            )
            .is_err()
    );
    let mut elevated = approved.clone();
    elevated.permissions.host = true;
    assert!(
        request
            .record(&mut db, session, run, &pending, elevated)
            .is_err()
    );
    db.execute("UPDATE approvals SET revision='stale'", [])?;
    assert!(
        request
            .record(&mut db, session, run, &pending, approved.clone())
            .is_err()
    );
    assert!(request.choice.get().is_none());
    db.execute("UPDATE approvals SET revision=?", [&rev])?;
    request.record(&mut db, session, run, &pending, approved.clone())?;
    assert_eq!(request.choice.get(), Some(&approved));
    assert!(
        request
            .record(&mut db, session, run, &pending, approved.clone())
            .is_err()
    );
    let stored: String = db.query_row(
        "SELECT args_sha256 FROM approvals WHERE decision='approved'",
        [],
        |r| r.get(0),
    )?;
    assert_ne!(stored, original);
    assert_eq!(stored, args(&rev, &approved)?);
    Ok(())
}
