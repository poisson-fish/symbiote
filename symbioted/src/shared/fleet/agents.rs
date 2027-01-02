//! Only verified Nexus owners can cross gateway boundaries. No path, actor,
//! credential, client id or raw diagnostics are taken from a peer request.
use super::*;
use crate::protocol::{HandoffPermissions, HandoffWorkspace as Workspace, valid_binding};
use crate::{agent::WorkerContext, metadata::Section, protocol::AgentWorker};
use relay::FleetRoute;
use std::time::Instant;

pub(super) async fn publish(app: &App) {
    if !app.manager.managed {
        return std::future::pending().await;
    }
    let mut changes = app.manager.changes.subscribe();
    let mut last: Option<String> = None;
    loop {
        let published = (|| -> Result<_> {
            let db = state::open(&app.dir)?;
            let Some(a) = management::agent_access(&db)? else {
                return Ok(None);
            };
            let flags =
                u8::from(a.inspection) | (u8::from(a.sessions && state::hosting(&db)?) << 1);
            Ok(Some((a.scope, flags)))
        })()
        .ok()
        .flatten();
        // Retire old permissions if the owner mapping disappears. Re-advertise
        // enabled settings periodically to repair a lost host registration.
        let next = published.or_else(|| last.clone().map(|scope| (scope, 0)));
        if let Some((scope, flags)) = next
            && (flags != 0 || last.is_some())
            && let Ok(link) = relay::Link::managed(&app.dir, true)
        {
            // A lost acknowledgement might still mean the relay applied the
            // flags. Remember the scope until it acknowledges a withdrawal.
            last = Some(scope.clone());
            let applied = timeout(HANDSHAKE, link.publish_agents(&scope, flags))
                .await
                .is_ok_and(|r| r.is_ok());
            if applied && flags == 0 {
                last = None;
            }
        }
        tokio::select! {
            _ = changes.changed() => (),
            _ = sleep(Duration::from_secs(10)) => (),
        }
    }
}

impl Peer {
    fn allows(&self, route: FleetRoute) -> bool {
        self.online
            && self.same_owner
            && match route {
                FleetRoute::Inspection => self.allow_agent_inspection,
                FleetRoute::Session => self.allow_remote_agents,
                FleetRoute::Provider => false,
            }
    }
}

impl Fleet {
    pub(super) async fn directory(&self) -> Result<Vec<Peer>> {
        let link = relay::Link::managed(&self.dir, true)?;
        timeout(CALL_TIMEOUT, link.fleet()).await?
    }

    pub(in crate::shared) async fn owner_directory(&self, client: &Client) -> Result<Vec<Peer>> {
        let peers = self.directory().await?;
        let access =
            management::agent_access(&state::open(&self.dir)?)?.context("unlinked owner")?;
        ensure!(
            client.id == access.client.id
                && client.actor == access.client.actor
                && client.segment == access.client.segment
                && client.browser
                && peers.iter().any(|p| p.pin == self.own_pin
                    && p.same_owner
                    && p.owner_scope.as_deref() == Some(&access.scope)),
            "Nexus owner required"
        );
        Ok(peers)
    }

    pub(in crate::shared) async fn connect(
        &self,
        peer: &Peer,
        route: FleetRoute,
    ) -> Result<relay::Tunnel> {
        ensure!(
            peer.pin != self.own_pin && peer.allows(route),
            "agent access denied"
        );
        let link = relay::Link::managed(&self.dir, true)?;
        timeout(CALL_TIMEOUT, link.dial_fleet(peer.id, peer.der()?, route)).await?
    }

    /// Agent tools run on blocking threads. A stopped run drops pending
    /// discovery / handshakes without waiting for a stalled peer.
    pub(in crate::shared) fn agent_call<T>(
        &self,
        cancel: &AtomicBool,
        deadline: Instant,
        operation: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        self.handle.block_on(async {
            tokio::pin!(operation);
            loop {
                ensure!(
                    !cancel.load(Ordering::Acquire) && Instant::now() < deadline,
                    "agent request stopped"
                );
                tokio::select! {
                    result = &mut operation => return result,
                    _ = sleep(Duration::from_millis(100)) => (),
                }
            }
        })
    }
}

#[derive(Clone)]
pub(in crate::shared) struct Grant {
    pub peer: Peer,
    pub client: Client,
    pub route: FleetRoute,
    scope: String,
}

impl Grant {
    pub(super) async fn incoming(app: &App, pin: &str, route: FleetRoute) -> Result<Self> {
        let access =
            management::agent_access(&state::open(&app.dir)?)?.context("owner unavailable")?;
        let peers = app.fleet.owner_directory(&access.client).await?;
        let peer = peers
            .into_iter()
            .find(|p| p.pin == pin && pin != app.fleet.own_pin && p.online && p.same_owner)
            .context("unknown agent")?;
        let grant = Self::linked(peer, access, route);
        grant.check(&state::open(&app.dir)?)?;
        Ok(grant)
    }

    pub(in crate::shared) fn linked(
        peer: Peer,
        access: management::AgentAccess,
        route: FleetRoute,
    ) -> Self {
        Self {
            peer,
            client: access.client,
            scope: access.scope,
            route,
        }
    }

    /// The relay independently watches both enrollments and the requested
    /// permission for the life of the stream. This check also runs locally
    /// before any use, including while an updated setting is being published.
    pub fn check(&self, db: &Connection) -> Result<()> {
        let a = management::agent_access(db)?.context("agent owner revoked")?;
        ensure!(
            a.scope == self.scope
                && a.client.id == self.client.id
                && match self.route {
                    FleetRoute::Inspection => a.inspection,
                    FleetRoute::Session => a.sessions && state::hosting(db)?,
                    FleetRoute::Provider => false,
                },
            "agent access revoked"
        );
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::shared) struct Target {
    pub id: Uuid,
    pub binding: Option<String>,
}

impl Target {
    pub fn parse(selector: &str) -> Result<Self> {
        let (raw, binding) = protocol::remote_selector(selector)?;
        Ok(Self {
            id: Uuid::parse_str(raw)?,
            binding: binding.map(str::to_owned),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::shared) enum Request {
    Start {
        turn: Box<runs::remote::Start>,
    },
    Preflight {
        provider: ProviderIdentity,
    },
    Discover {
        provider: Option<ProviderIdentity>,
    },
    Inspect {
        binding: Option<String>,
        sections: BTreeSet<Section>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::shared) enum Response {
    Verified {
        workspaces: Vec<Workspace>,
        new_folder: Option<HandoffPermissions>,
    },
    Workspaces {
        workspaces: Vec<Workspace>,
        provider_ready: bool,
    },
    Inspection {
        system: String,
    },
    Denied,
}

impl Request {
    fn route(&self) -> FleetRoute {
        match self {
            Self::Start { .. } | Self::Discover { .. } | Self::Preflight { .. } => {
                FleetRoute::Session
            }
            Self::Inspect { .. } => FleetRoute::Inspection,
        }
    }
}

pub(in crate::shared) async fn write<W: AsyncWrite + Unpin>(
    out: &mut W,
    msg: &impl Serialize,
) -> Result<()> {
    let mut buf = serde_json::to_vec(msg)?;
    ensure!(buf.len() <= MAX_FLEET_LINE, "oversize agent frame");
    buf.push(b'\n');
    timeout(CALL_TIMEOUT, out.write_all(&buf)).await??;
    timeout(CALL_TIMEOUT, out.flush()).await??;
    Ok(())
}

pub(in crate::shared) async fn exchange(
    fleet: &Fleet,
    peer: &Peer,
    req: Request,
) -> Result<Response> {
    timeout(CALL_TIMEOUT, async {
        let stream = fleet.connect(peer, req.route()).await?;
        let (input, mut out) = tokio::io::split(stream);
        write(&mut out, &req).await?;
        let mut lines = FramedRead::new(input, LinesCodec::new_with_max_length(MAX_FLEET_LINE));
        let line = lines.next().await.context("agent disconnected")??;
        Ok(serde_json::from_str(&line)?)
    })
    .await?
}

// Limit peer work to this machine's own active folders. Workers paired to
// this gateway have their own machine owner and cannot be exported transitively.
fn workspaces(app: &App, db: &Connection, client: &Client) -> Result<Vec<Workspace>> {
    let mut query = db.prepare(
        "SELECT name,binding,label FROM available_workspaces
         WHERE directory IS NOT NULL AND enabled ORDER BY label COLLATE NOCASE,binding",
    )?;
    let mut rows = query.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let worker: String = row.get(0)?;
        let binding: String = row.get(1)?;
        let Ok(peer) = app.hub.peer(&worker) else {
            continue;
        };
        let Ok(rights) = client.rights(db, &worker) else {
            continue;
        };
        let policy = tool_policy::Policy::load(db, &binding)?;
        let label: String = row.get(2)?;
        if !valid_binding(&binding)
            || peer.root != binding
            || !rights.contains("read")
            || !rights.contains("history")
            || !policy.enabled
            || !display_label(&label).is_ok_and(|l| l == label)
        {
            continue;
        }
        let allowed = |name: &str| {
            policy.allows(name)
                && peer.tools.iter().any(|t| t == name)
                && rights.contains("approve")
                && rights.contains("output")
        };
        result.push(Workspace {
            binding,
            label,
            permissions: HandoffPermissions {
                patch: rights.contains("patch") && allowed("patch"),
                test: rights.contains("test") && allowed("test"),
                host: allowed("shell") || allowed("powershell"),
            },
        });
        if result.len() == 32 {
            break;
        }
    }
    Ok(result)
}

// Reuse at admission. These are ceilings, never a substitute for checking
// the current worker, binding and its grants before each action.
pub(in crate::shared) fn options(
    app: &App,
    db: &Connection,
    client: &Client,
    model: &Model,
) -> Result<(Vec<Workspace>, Option<HandoffPermissions>)> {
    let offered = HandoffPermissions {
        patch: model.offers_tool("patch"),
        test: model.offers_tool("test"),
        host: model.allows_command("shell"),
    };
    let mut existing = workspaces(app, db, client)?;
    for w in &mut existing {
        w.permissions = w.permissions.intersect(offered);
    }
    // Workspace creation is only available under a configured browse root.
    // A new worker must still advertise each tool before any use.
    let new_folder = (cfg!(feature = "remote-worker") && management::browse_base(app).is_ok())
        .then(|| {
            offered.intersect(HandoffPermissions {
                patch: cfg!(unix),
                test: cfg!(target_os = "linux"),
                host: true,
            })
        });
    Ok((existing, new_folder))
}

fn permitted(
    db: &Connection,
    grant: &Grant,
    binding: &str,
    requested: &BTreeSet<Section>,
) -> Result<WorkerQuery> {
    grant.check(db)?;
    ensure!(
        valid_binding(binding) && tool_policy::Policy::load(db, binding)?.allows("inspect"),
        "inspection disabled"
    );
    let worker: String = db.query_row(
        "SELECT name FROM available_workspaces WHERE binding=? AND enabled AND directory IS NOT NULL",
        [binding],|r|r.get(0))?;
    let rights = grant.client.rights(db, &worker)?;
    let sections: BTreeSet<_> = requested
        .iter()
        .copied()
        .filter(|s| rights.contains(&state::inspection_permission(*s)))
        .collect();
    ensure!(
        !sections.is_empty() && rights.contains("read") && rights.contains("history"),
        "inspection denied"
    );
    Ok(WorkerQuery { worker, sections })
}

fn inspect(
    app: Arc<App>,
    grant: Grant,
    binding: Option<String>,
    mut sections: BTreeSet<Section>,
) -> Result<String> {
    let db = state::open(&app.dir)?;
    grant.check(&db)?;
    sections.retain(|s| matches!(s, Section::System | Section::Gpus | Section::Network));
    let snapshot = if let Some(binding) = binding {
        let query = permitted(&db, &grant, &binding, &sections)?;
        let peer = app.hub.peer(&query.worker)?;
        ensure!(peer.root == binding, "workspace changed");
        let (current, dir, check, id) = (
            query.clone(),
            app.dir.clone(),
            grant.clone(),
            binding.clone(),
        );
        let Answer::Report { report } = peer.call(
            Job::Inspect {
                query: query.clone(),
            },
            Instant::now() + Duration::from_secs(6),
            move || {
                state::open(&dir)
                    .and_then(|db| permitted(&db, &check, &id, &current.sections))
                    .is_ok_and(|q| q.worker == current.worker && q.sections == current.sections)
            },
        )?
        else {
            bail!("inspection unavailable")
        };
        let current = permitted(&db, &grant, &binding, &sections)?;
        ensure!(
            current.worker == query.worker && current.sections == query.sections,
            "inspection revoked"
        );
        WorkerContext::inspection(query, &report)
    } else {
        // Machine-level consent covers hardware only. Network always requires
        // an explicitly selected workspace and its own inspection grants.
        sections.remove(&Section::Network);
        ensure!(!sections.is_empty(), "no permitted sections");
        hardware(&app, sections)?
    };
    grant.check(&db)?;
    Ok(snapshot.context("no inspection data")?.text)
}

#[cfg(feature = "remote-worker")]
fn hardware(app: &App, sections: BTreeSet<Section>) -> Result<Option<WorkerContext>> {
    use crate::metadata::{Access, Endpoint, LOCAL_WORKER};
    let root = management::browse_base(app).unwrap_or_else(|_| app.dir.clone());
    let worker = crate::worker::Worker::open(&root)?
        .with_metadata(Access::new(LOCAL_WORKER, sections.iter().copied()));
    let query = WorkerQuery {
        worker: LOCAL_WORKER.into(),
        sections,
    };
    let report = worker.inspect(&query).context("inspection unavailable")?;
    Ok(WorkerContext::inspection(query, &report))
}

#[cfg(not(feature = "remote-worker"))]
fn hardware(_: &App, _: BTreeSet<Section>) -> Result<Option<WorkerContext>> {
    bail!("local worker unavailable")
}

async fn respond(app: Arc<App>, grant: Grant, request: Request) -> Result<Response> {
    ensure!(grant.route == request.route(), "wrong agent service");
    grant.check(&state::open(&app.dir)?)?;
    match request {
        Request::Start { .. } => bail!("stream required"),
        Request::Preflight { provider } => {
            let model = provider.verify_for_handoff(&app, &grant.client).await?;
            let db = state::open(&app.dir)?;
            grant.check(&db)?;
            let (workspaces, new_folder) = options(&app, &db, &grant.client, &model)?;
            Ok(Response::Verified {
                workspaces,
                new_folder,
            })
        }
        Request::Discover { provider } => {
            let provider_ready = match provider {
                Some(id) => id.verify(&app, &grant.client).await.is_ok(),
                None => false,
            };
            let db = state::open(&app.dir)?;
            grant.check(&db)?;
            Ok(Response::Workspaces {
                workspaces: workspaces(&app, &db, &grant.client)?,
                provider_ready,
            })
        }
        Request::Inspect { binding, sections } => {
            let system =
                tokio::task::spawn_blocking(move || inspect(app, grant, binding, sections))
                    .await??;
            Ok(Response::Inspection { system })
        }
    }
}

pub(super) async fn serve<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    app: Arc<App>,
    grant: Grant,
    raw: String,
    mut lines: FramedRead<R, LinesCodec>,
    mut out: W,
) -> Result<()> {
    let req: Request = serde_json::from_str(&raw)?;
    ensure!(grant.route == req.route(), "wrong agent service");
    if let Request::Start { turn } = req {
        return runs::remote::serve(app, grant, *turn, lines, out).await;
    }
    let response = tokio::select! {
        _ = lines.next() => return Ok(()),
        result = respond(app.clone(),grant.clone(),req) => result.unwrap_or(Response::Denied),
    };
    grant.check(&state::open(&app.dir)?)?;
    write(&mut out, &response).await?;
    let _ = timeout(Duration::from_secs(2), out.shutdown()).await;
    let _ = timeout(Duration::from_secs(2), lines.next()).await;
    Ok(())
}

pub(in crate::shared) async fn discover(
    app: &App,
    client: &Client,
    scope: &state::Scope,
) -> Result<Vec<AgentWorker>> {
    let peers = app.fleet.owner_directory(client).await?;
    let peers: Vec<_> = peers
        .iter()
        .filter(|p| {
            p.pin != app.fleet.own_pin
                && (p.allows(FleetRoute::Inspection) || p.allows(FleetRoute::Session))
        })
        .collect();
    let identity = if peers.iter().any(|p| p.allow_remote_agents) {
        ProviderIdentity::from_parent(app, client, scope).await.ok()
    } else {
        None
    };
    let mut results = futures_util::stream::iter(peers.into_iter().map(|peer| {
        let provider = identity.clone();
        async move {
            let mut workers = Vec::new();
            let machine = format!("nexus/{}", peer.id);
            let display = peer.display_name();
            let discovered = if peer.allow_remote_agents {
                exchange(&app.fleet, peer, Request::Discover { provider })
                    .await
                    .ok()
            } else {
                None
            };
            let (workspaces, status) = match discovered {
                Some(Response::Workspaces {
                    workspaces,
                    provider_ready,
                }) => (
                    workspaces,
                    if provider_ready {
                        ""
                    } else {
                        " (provider unavailable)"
                    },
                ),
                _ if peer.allow_agent_inspection => (vec![], " (inspection only)"),
                _ => return workers,
            };
            workers.push(AgentWorker {
                worker: machine.clone(),
                label: format!("{display}{status}"),
                system: None,
            });
            for w in workspaces {
                if valid_binding(&w.binding) && display_label(&w.label).is_ok() {
                    workers.push(AgentWorker {
                        worker: format!("{machine}/{}", w.binding),
                        label: format!("{display} · {}{status}", w.label),
                        system: None,
                    });
                }
            }
            workers
        }
    }))
    .buffered(3);
    let mut workers = Vec::new();
    while let Some(mut batch) = results.next().await {
        workers.append(&mut batch);
    }
    Ok(workers)
}

pub(in crate::shared) async fn inspect_worker(
    fleet: &Fleet,
    client: &Client,
    target: Target,
    sections: Vec<Section>,
) -> Result<AgentWorker> {
    let peers = fleet.owner_directory(client).await?;
    let peer = peers
        .iter()
        .find(|p| p.id == target.id)
        .context("machine unavailable")?;
    let selector = match &target.binding {
        Some(binding) => format!("nexus/{}/{binding}", peer.id),
        None => format!("nexus/{}", peer.id),
    };
    let response = exchange(
        fleet,
        peer,
        Request::Inspect {
            binding: target.binding,
            sections: sections.into_iter().collect(),
        },
    )
    .await?;
    let Response::Inspection { system } = response else {
        bail!("inspection unavailable")
    };
    ensure!(
        serde_json::to_vec(&system)?.len() <= 1300,
        "oversize summary"
    );
    Ok(AgentWorker {
        worker: selector,
        label: peer.display_name(),
        system: Some(system),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_use_enrollments_and_bindings_only() -> Result<()> {
        let id = Uuid::new_v4();
        let machine = format!("nexus/{id}");
        assert_eq!(Target::parse(&machine)?.binding, None);
        let binding = Uuid::new_v4().simple().to_string();
        assert_eq!(
            Target::parse(&format!("{machine}/{binding}"))?.binding,
            Some(binding)
        );
        for bad in [
            "nexus/name".into(),
            format!("{machine}/"),
            format!("{machine}/workspace"),
            format!("{machine}/../../file"),
        ] {
            assert!(Target::parse(&bad).is_err());
        }
        Ok(())
    }
}
