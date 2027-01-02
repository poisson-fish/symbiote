//! A turn belongs to the gateway, never to an HTTP connection. Permission to
//! see a turn does not confer the ability to initiate or approve its actions.
mod delegation;
mod handoff;
pub(super) mod remote;
use super::{
    api::App,
    approval_profiles::Rule,
    approvals::{Preset, Profile as ApprovalProfile},
    hub::{self, Peer},
    provider::Problem,
    state::{Client, Rights, Scope, open},
    *,
};
use crate::{
    agent,
    protocol::*,
    store::{Store, Submission},
};
use delegation::Link;
pub(super) use delegation::{agents, parent};
use rusqlite::{Connection, params};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

// A command policy can never automate a reviewed edit, test or disclosure.
fn action_approval(
    tool: &str,
    workspace: ApprovalMode,
    provider: ApprovalMode,
    grant: Option<ApprovalMode>,
    owner: bool,
) -> ApprovalMode {
    if command_kind(tool).is_none() {
        return ApprovalMode::Ask;
    }
    let user = grant.unwrap_or(if owner {
        ApprovalMode::Unattended
    } else {
        ApprovalMode::Ask
    });
    workspace.min(provider).min(user)
}

#[test]
fn approvals_respect_every_limit_and_never_automate_edits() {
    use ApprovalMode::*;
    assert_eq!(action_approval("shell", Unattended, Task, None, true), Task);
    assert_eq!(action_approval("sandbox", Ask, Unattended, None, true), Ask);
    assert_eq!(
        action_approval("shell", Task, Unattended, Some(Ask), false),
        Ask
    );
    assert_eq!(
        action_approval("patch", Unattended, Unattended, None, true),
        Ask
    );
    assert_eq!(
        action_approval("test", Unattended, Unattended, None, true),
        Ask
    );
}

// The v1 ToolFinished event carries untrusted text for successes and failures.
// Save definite failures before that event, which finalizes only pending rows.
fn record_web_failure(
    db: &Connection,
    run: RunId,
    call: CallId,
    failure: egress::Failure,
) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE approvals SET outcome=?,finished_ms=?
             WHERE call=? AND run=? AND decision='approved' AND outcome='pending'
             AND (tool IN ('fetch_page','web_search') OR
                  (tool='browser' AND (policy GLOB '*-public-https-preview-v1'
                                    OR policy GLOB '*-public-https-preview-v1-automatic')))",
            params![
                failure.receipt(),
                now() as i64,
                call.to_string(),
                run.to_string()
            ],
        )? == 1,
        "missing web approval"
    );
    Ok(())
}

#[test]
fn web_failure_receipts_survive_tool_completion_and_replay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().canonicalize()?;
    let db = state::init(&path)?;
    let session = SessionId::random();
    db.execute(
        "INSERT INTO sessions VALUES(?,'workspace')",
        [session.to_string()],
    )?;
    db.execute(
        "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination)
        VALUES(?,'ari','lab','desk','root','chat','pin')",
        [session.to_string()],
    )?;
    let mut store = Store::shared(open(&path)?, session);
    let Submission::Started(event) = store.submit(RequestId::random(), "test".into())? else {
        panic!("missing run");
    };
    let run = event.run;
    let cases = [
        (
            Some(egress::Failure::HttpStatus(401, None)),
            "HTTP 401 unauthorized",
        ),
        (Some(egress::Failure::Dns), "web DNS failed"),
        (Some(egress::Failure::Timeout), "web timeout"),
        (Some(egress::Failure::Connect), "web connection failed"),
        (Some(egress::Failure::Transport), "web transport failed"),
        (
            Some(egress::Failure::Destination),
            "web destination refused",
        ),
        (Some(egress::Failure::PageCooldown), "page cooldown"),
    ];
    // Fill the checkpoint with thirteen reads, two distinct refusals and
    // one interrupted lookup. Earlier results must compact normally.
    for (error, expected) in cases
        .into_iter()
        .chain(std::iter::repeat_n((None, "retrieved"), 13))
        .chain([
            (
                Some(egress::Failure::HttpStatus(403, None)),
                "HTTP 403 forbidden",
            ),
            (Some(egress::Failure::Challenge(403)), "HTTP 403 challenge"),
        ])
    {
        let call = CallId::random();
        store.append(
            run,
            EventKind::Action {
                call,
                effect: Effect::Disclose,
            },
        )?;
        db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms,decision)
            VALUES(?,?,'ari','desk','fetch_page','','','',0,0,'approved')",
            params![call.to_string(),run.to_string()])?;
        if let Some(failure) = error {
            record_web_failure(&db, run, call, failure)?;
        }
        // Identical, potentially misleading page text cannot set the outcome.
        store.append(
            run,
            EventKind::ToolFinished {
                file: None,
                call,
                result: ToolResult::UntrustedPage {
                    text: "fetch_page failed: HTTP 403 forbidden".into(),
                    truncated: false,
                },
            },
        )?;
        let outcome: String = db.query_row(
            "SELECT outcome FROM approvals WHERE call=?",
            [call.to_string()],
            |r| r.get(0),
        )?;
        assert_eq!(outcome, expected);
        assert_eq!(agent::history::web_outcome(&outcome), Some(expected));
    }
    let call = CallId::random();
    store.append(
        run,
        EventKind::Action {
            call,
            effect: Effect::Disclose,
        },
    )?;
    db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms,decision,outcome)
        VALUES(?,?,'ari','desk','fetch_page','','','',0,0,'approved','unknown')",
        params![call.to_string(),run.to_string()])?;
    store.append(
        run,
        EventKind::Finished {
            reason: Finish::Failed,
            usage: Usage::default(),
        },
    )?;
    let mut history = agent::History::default();
    store.replay(0, |event| {
        history.observe(&event);
        Ok(())
    })?;
    store.recover_history(&mut history)?;
    assert!(!history.unresolved());

    struct Probe;
    impl Tools for Probe {
        fn execute(&self, _: &ToolRequest) -> ToolResult {
            panic!("must not retry a previous lookup")
        }
    }
    impl agent::Provider for Probe {
        fn tools(&self, _: &dyn Tools) -> Vec<&'static str> {
            vec!["web_search", "fetch_page"]
        }
        fn stream(&self, request: &agent::ModelRequest) -> Result<agent::Stream> {
            assert_eq!(request.tools, ["web_search", "fetch_page"]);
            assert!(request.history.contains("[incomplete: failed]"));
            assert_eq!(request.history.matches("disclosure retrieved").count(), 13);
            for status in [
                "HTTP 403 challenge",
                "HTTP 403 forbidden",
                "web result unavailable",
            ] {
                assert!(request.history.contains(status));
            }
            assert!(!request.history.contains("fetch_page failed"));
            assert!(!request.instruction.contains("read-only"));
            Ok(Box::new(
                [
                    Ok(agent::Chunk::Text("Missing evidence.".into())),
                    Ok(agent::Chunk::Stop),
                ]
                .into_iter(),
            ))
        }
    }
    let reason = agent::Run {
        provider: &Probe,
        worker: &Probe,
        tool_call_limit: 32,
        cancel: &AtomicBool::new(false),
        history: &history,
        usage: &mut Usage::default(),
    }
    .execute(
        "verify".into(),
        |_| Ok(()),
        |_, _, _, _| panic!("unexpected approval"),
    )?;
    assert_eq!(reason, Finish::Complete);
    Ok(())
}

#[test]
fn missing_web_results_are_scoped_and_do_not_disable_the_next_turn() -> Result<()> {
    // Old versions finished a failed lookup with an approved "unknown" row.
    // No event body, notice or untrusted output can confer this exemption.
    let dir = tempfile::tempdir()?;
    let path = dir.path().canonicalize()?;
    let db = state::init(&path)?;
    for (tool, policy, guarded) in [
        ("fetch_page", "", false),
        ("web_search", "", false),
        ("browser", "worker-public-https-preview-v1", false),
        ("browser", "worker-public-https-preview-v1-automatic", false),
        ("browser", "worker-public-https-v1", true),
        (
            "browser",
            "worker-public-https-preview-v1-public-https-v1",
            true,
        ),
        ("browser", "", true),
        ("", "", false), // stopped before the approval was created
    ] {
        let session = SessionId::random();
        db.execute(
            "INSERT INTO sessions VALUES(?,'workspace')",
            [session.to_string()],
        )?;
        db.execute(
            "INSERT INTO scopes(session,owner,segment,worker,root,profile,destination)
            VALUES(?,'ari','lab','desk','root','chat','pin')",
            [session.to_string()],
        )?;
        let mut store = Store::shared(open(&path)?, session);
        let Submission::Started(event) = store.submit(RequestId::random(), "verify".into())? else {
            panic!("missing run");
        };
        let run = event.run;
        let call = CallId::random();
        store.append(
            run,
            EventKind::Action {
                call,
                effect: Effect::Disclose,
            },
        )?;
        if !tool.is_empty() {
            db.execute("INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms,decision)
                VALUES(?,?,'ari','desk',?,'','',?,0,0,'approved')",
                params![call.to_string(), run.to_string(), tool, policy])?;
        }
        store.append(
            run,
            EventKind::Finished {
                reason: Finish::Interrupted,
                usage: Usage::default(),
            },
        )?;
        let unresolved = || -> Result<bool> {
            let mut history = agent::History::default();
            store.replay(0, |event| {
                history.observe(&event);
                Ok(())
            })?;
            store.recover_history(&mut history)?;
            Ok(history.unresolved())
        };
        assert_eq!(unresolved()?, guarded, "{tool} {policy}");
        if tool.is_empty() {
            continue;
        }
        let outcome: String = db.query_row(
            "SELECT outcome FROM approvals WHERE call=?",
            [call.to_string()],
            |row| row.get(0),
        )?;
        assert_eq!(
            outcome,
            if guarded {
                "unknown"
            } else {
                "web result unavailable"
            }
        );
        if matches!(tool, "fetch_page" | "web_search") {
            db.execute(
                "UPDATE approvals SET outcome='unknown' WHERE call=?",
                [call.to_string()],
            )?;
            assert!(!unresolved()?);
            db.execute(
                "UPDATE approvals SET target='another' WHERE call=?",
                [call.to_string()],
            )?;
            assert!(unresolved()?);
        }
    }
    Ok(())
}

#[test]
fn web_failure_notices_include_only_sanitized_categories() {
    let call = CallId::random();
    let usage = Usage::default();
    let fetch = ToolProgress::Lookup("fetch_page", call);
    assert_eq!(
        fetch.failure_notice(&usage, Some(egress::Failure::ResponseTooLarge)),
        format!(
            "No usable result for fetch_page request {call} (response exceeded 4 MiB limit). The request may have reached the site."
        )
    );
    let search = ToolProgress::Lookup("web_search", call);
    assert_eq!(
        search.failure_notice(
            &usage,
            Some(egress::Failure::HttpStatus(
                429,
                Some(egress::SearchError::RateLimited)
            ))
        ),
        format!(
            "No usable result for web_search request {call} (HTTP 429 rate limited (RATE_LIMITED)). The request may have reached the site."
        )
    );
    let browser = ToolProgress::Submission(call);
    assert_eq!(
        browser.failure_notice(&usage, Some(egress::Failure::HttpStatus(403, None))),
        format!(
            "The outcome of browser request {call} is unknown (HTTP 403 forbidden). Check the destination before retrying."
        )
    );
    assert_eq!(
        browser.failure_notice(&usage, None),
        format!(
            "The outcome of browser request {call} is unknown. Check the destination before retrying."
        )
    );
}

struct Pending {
    call: CallId,
    action: Action,
    review: Review,
    handoff: Option<handoff::PendingHandoff>,
    expires: u64,
    resolved: tokio_util::sync::CancellationToken,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.resolved.cancel();
    }
}

// Only the execution boundary can introduce an uncertain side effect.
// Keep raw provider errors, arguments and worker paths out of shared history.
enum ToolProgress {
    None,
    Preparing,
    Reading,
    Worker(CallId),
    Lookup(&'static str, CallId),
    Submission(CallId),
    Returned,
}

impl ToolProgress {
    fn stage(&self) -> &'static str {
        match self {
            Self::None => "model",
            Self::Preparing => "tool_prepare",
            Self::Reading => "workspace_read",
            Self::Worker(_) => "worker_action",
            Self::Lookup(tool, _) => tool,
            Self::Submission(_) => "browser",
            Self::Returned => "post_tool",
        }
    }

    fn failure_notice(&self, usage: &Usage, web_failure: Option<egress::Failure>) -> String {
        match self {
            Self::None if usage.model_calls == 0 => {
                "The turn stopped before contacting the model. No tool ran.".into()
            }
            Self::None => {
                "The model response failed or was incomplete. No tool ran. Check the provider's streaming and tool-call support.".into()
            }
            Self::Preparing => {
                "The gateway could not prepare or review the requested tool. This call did not run.".into()
            }
            Self::Reading => {
                "The workspace read did not return a usable result. Check the worker connection.".into()
            }
            Self::Worker(call) => format!(
                "The outcome of worker action {call} is unknown. Check the worker and gateway outcomes before retrying."
            ),
            Self::Lookup(tool, call) => match web_failure {
                Some(failure) => format!("No usable result for {tool} request {call} ({failure}). The request may have reached the site."),
                None => format!("No usable result for {tool} request {call}. The request may have reached the site."),
            },
            Self::Submission(call) => match web_failure {
                Some(failure) => format!(
                    "The outcome of browser request {call} is unknown ({failure}). Check the destination before retrying."
                ),
                None => format!(
                    "The outcome of browser request {call} is unknown. Check the destination before retrying."
                ),
            },
            Self::Returned => {
                "The turn stopped after a tool returned a result. Check the result before repeating the action.".into()
            }
        }
    }
}

pub(super) const MAX_RUNS: usize = 32;

pub(super) struct Live {
    pub run: RunId,
    pub client: Client,
    scope: Scope,
    provider: Arc<dyn agent::Provider>,
    allow_delegation: bool,
    parent: Option<SessionId>,
    // A delegated turn uses its parent's thread or one of the bounded
    // additional child threads. It never competes for root admission.
    delegated: bool,
    mirror: Option<Box<remote::Mirror>>,
    incoming: Option<Box<remote::Incoming>>,
    children: Mutex<Vec<std::sync::Weak<Live>>>,
    app: std::sync::Weak<App>,
    tool_call_limit: u32,
    prompt: super::prompts::Pin,
    cancel: AtomicBool,
    pending: Mutex<Option<Pending>>,
    approval_changed: Condvar,
    approval_timeout_seconds: u32,
    task_approved: AtomicBool,
    rights: Rights,
    peer: Option<Peer>,
    remote: Option<Arc<super::provider::Remote>>,
    automatic_tools: bool,
    nexus_account: bool,
    turbo: Option<hosted::Turbo>,
    approval_profile: ApprovalProfile,
    profiled: bool,
    provider_approval: ApprovalMode,
    browser_version: Option<String>,
    tools: tool_policy::Policy,
    web: super::egress::Web,
    dir: PathBuf,
}
impl Tools for Live {
    fn allows_tool(&self, name: &str) -> bool {
        self.incoming.as_ref().is_none_or(|i| i.allows(name))
            && self.approval_profile.rule(name) != Rule::Block
            && self.tools.allows(name)
            && (self.gateway_tool(name) || (!AGENT_TOOLS.contains(&name) && self.file_tool(name)))
    }
    fn execute(&self, _: &ToolRequest) -> ToolResult {
        ToolResult::Denied
    }
    fn test_runners(&self) -> Vec<&str> {
        self.peer
            .iter()
            .flat_map(|p| &p.tools)
            .filter(|t| self.tools.allows(t) && self.incoming.as_ref().is_none_or(|i| i.allows(t)))
            .filter_map(|t| t.strip_prefix("runner:"))
            .take(8)
            .collect()
    }
    fn prompt_layers(&self) -> String {
        // Cross-machine tasks carry only the reviewed instruction. Never
        // attach the destination account's personal profile or preferences.
        let mut layers = if self.incoming.is_some() {
            String::new()
        } else {
            self.prompt.layers()
        };
        if self.parent.is_some() {
            layers.push_str("\nYou are a child agent. Work only on this task and return a concise report, including unresolved issues. You cannot delegate.");
        }
        layers
    }
    fn command_tool(&self, name: &str) -> bool {
        if !self
            .peer
            .as_ref()
            .is_some_and(|p| p.tools.iter().any(|t| t == name))
        {
            return false;
        }
        if state::command_access(&self.rights, name, &self.scope.profile).is_some() {
            return true;
        }
        self.automatic_tools && self.rights.contains("approve") && self.rights.contains("output")
    }
    fn file_tool(&self, name: &str) -> bool {
        self.peer
            .as_ref()
            .is_some_and(|p| p.tools.iter().any(|t| t == name))
    }
    fn gateway_tool(&self, name: &str) -> bool {
        if self.peer.is_none() || !self.tools.allows(name) {
            return false;
        }
        if AGENT_TOOLS.contains(&name) {
            return self.parent.is_none()
                && self.scope.owner == self.client.actor
                && (self.allow_delegation || self.provider.max_concurrent_requests() > 0);
        }
        if name == "edit_prompt" {
            return self.prompt.enabled();
        }
        self.web.enabled(name)
            && self.rights.contains(name)
            && self.rights.contains("output")
            && tool_policy::can_approve(&self.rights, name)
    }
    fn supports(&self, effect: Effect) -> bool {
        let Some(peer) = &self.peer else {
            return false;
        };
        let tool = match effect {
            Effect::Disclose => return false,
            Effect::Write => "patch",
            Effect::Execute => "test",
            Effect::Read => return true,
        };
        self.rights.contains(tool)
            && self.rights.contains("approve")
            && self.rights.contains("output")
            && peer.tools.iter().any(|s| s == tool)
    }
}

pub(super) struct TurnOptions {
    pub allow_delegation: bool,
    pub reviews: Option<hosted::Reviews>,
    pub tool_call_limit: Option<u32>,
    pub version: Option<i64>,
    pub timeout_seconds: Option<u32>,
}

pub(super) enum Prompt {
    New(String),
    Revise(TurnRevision),
}

fn check_daily_runs(
    db: &Connection,
    actor: &str,
    profile: &str,
    day: i64,
    shared: bool,
    limit: u32,
) -> Result<()> {
    let used: u32 = if shared {
        super::fleet::shared_usage(db, profile, day)?
    } else {
        db.query_row(
            "SELECT count(*) FROM turns WHERE actor=? AND profile=? AND day=?",
            params![actor, profile, day],
            |r| r.get(0),
        )?
    };
    ensure!(used < limit, "quota exhausted");
    Ok(())
}

pub(super) fn submit(
    app: &Arc<App>,
    client: Client,
    id: SessionId,
    request: RequestId,
    prompt_input: Prompt,
    image: Option<(&str, &[u8])>,
    options: TurnOptions,
) -> Result<Reply> {
    let turn = Turn {
        id,
        request,
        prompt_input,
        image,
        options,
    };
    match prepare(app, client, turn, Origin::User)? {
        Admission::Duplicate(run) => Ok(Reply::Duplicate { run }),
        Admission::Start(job) => {
            let app = app.clone();
            std::thread::spawn(move || {
                let budget = agent::Budget::new(job.run.provider.limits(), job.run.tool_call_limit);
                job.execute(&app, budget);
            });
            Ok(Reply::Ready)
        }
    }
}

struct Turn<'a> {
    id: SessionId,
    request: RequestId,
    prompt_input: Prompt,
    image: Option<(&'a str, &'a [u8])>,
    options: TurnOptions,
}

struct Execution {
    run: Arc<Live>,
    store: Store,
    text: String,
    quota: Option<u32>,
    shared_quota: bool,
}
enum Admission {
    Duplicate(RunId),
    Start(Box<Execution>),
}

enum Origin<'a> {
    User,
    Child(&'a Arc<Live>, Option<&'a handoff::ReviewedHandoff>),
    Incoming(Box<remote::Incoming>),
}

fn prepare(
    app: &Arc<App>,
    client: Client,
    turn: Turn<'_>,
    origin: Origin<'_>,
) -> Result<Admission> {
    let (delegation, review, incoming) = match origin {
        Origin::User => (None, None, None),
        Origin::Child(parent, review) => (Some(parent), review, None),
        Origin::Incoming(incoming) => (None, None, Some(incoming)),
    };
    let Turn {
        id,
        request,
        prompt_input,
        image,
        options,
    } = turn;
    let db = open(&app.dir)?;
    let link = Link::resolve(&db, &client, id, delegation)?;
    let mirror = remote::Mirror::load(&db, &client, id, link.as_ref(), review)?;
    if mirror.is_some() {
        ensure!(
            image.is_none() && matches!(prompt_input, Prompt::New(_)),
            "remote child requires a new message"
        );
    }
    ensure!(incoming.is_none() || link.is_none(), "invalid destination");
    let scope = if let Some(link) = link.as_ref().filter(|l| l.create) {
        Scope {
            id,
            ..Scope::load(&db, &client, link.session, true)?
        }
    } else {
        Scope::load(&db, &client, id, true)?
    };
    let nexus_account = client.nexus_account(&db)?;
    let rights = client.rights(&db, &scope.worker)?;
    let is_fleet = scope.profile.starts_with("fleet-")
        && scope
            .provider_binding
            .as_deref()
            .is_some_and(|b| b.starts_with("fleet-"));
    let profile_approval = (scope.provider_binding.is_none()
        && app.cfg.browser_providers
        && scope.profile.starts_with("web-"))
    .then(|| super::browser_profiles::owner_approval(&db, &client, &scope.profile))
    .flatten();
    let automatic_tools =
        (is_fleet || profile_approval.is_some()) && super::fleet::is_owner(&db, &client);
    if !scope.permits_model(&db, &client, &rights) {
        if scope.provider_binding.is_some() {
            bail!(Problem::Revoked);
        }
        bail!("profile denied");
    }
    if let Some((choice, _)) = image {
        let agent = client.agent_id(&db, &app.host_pin, &app.cfg.origin)?;
        let pinned = super::models::Catalog::new(app, &db, &client)?
            .pinned(&db, &scope)
            .context("destination unavailable")?;
        ensure!(
            scope.provider_binding.is_some()
                && rights.contains("image")
                && pinned.choice(&agent) == choice,
            "image denied"
        );
    }
    let mut provider_approval = ApprovalMode::Unattended;
    let mut shared_quota = false;
    let browser_version =
        if scope.provider_binding.is_none() && !app.cfg.profiles.contains_key(&scope.profile) {
            let (version, limit, shared) =
                super::browser_profiles::run_policy(&db, &client, &scope.profile)?;
            provider_approval = limit;
            shared_quota = shared;
            Some(version)
        } else {
            None
        };
    let (provider, remote, quota): (Arc<dyn agent::Provider>, _, _) = if is_fleet {
        let fleet = app.fleet.resolve(&scope.profile, &scope.destination)?;
        provider_approval = fleet.command_approval;
        (Arc::new(fleet), None, None)
    } else if scope.provider_binding.is_some() {
        let mut remote = app.hub.providers.resolve(&db, &client, &scope)?;
        if let Some((_, bytes)) = image {
            remote.attach(bytes)?;
        }
        let remote = Arc::new(remote);
        (remote.clone(), Some(remote), None)
    } else {
        let (model, provider, quota) = super::models::direct(app, &db, &client, &scope.profile)?;
        ensure!(model.revision == scope.destination, "destination changed");
        (provider.into(), None, Some(quota))
    };
    let peer = if scope.worker == state::CHAT_ONLY {
        None
    } else {
        let peer = app.hub.peer(&scope.worker)?;
        ensure!(peer.root == scope.root, "wrong workspace");
        Some(peer)
    };
    let tools = tool_policy::Policy::load(&db, &scope.root)?;
    let web = app.cfg.web.configured(&app.dir, &db, app.manager.managed)?;
    let mut store = Store::shared(db, id);
    let mut live = app.live.lock().unwrap();
    if let Some(link) = &link {
        let capacity = delegation.map_or(1, |p| p.provider.max_concurrent_requests().max(1));
        ensure!(
            live.values()
                .filter(|other| other.parent == Some(link.session) && other.scope.id != id)
                .count()
                < usize::from(capacity),
            "child capacity reached"
        );
    }
    if let Some(parent) = delegation {
        ensure!(
            live.get(&parent.scope.id.to_string())
                .is_some_and(|p| Arc::ptr_eq(p, parent))
                && !parent.cancel.load(Ordering::Acquire)
                && parent.gateway_tool("spawn_agent"),
            "inactive parent"
        );
    } else if incoming.is_some() {
        // Incoming children cannot themselves delegate. Reserve an independent
        // admission lane, even if every root is waiting for another gateway.
        ensure!(
            live.values().filter(|run| run.incoming.is_some()).count() < MAX_RUNS,
            "destination busy"
        );
    } else {
        ensure!(
            live.values().filter(|run| !run.delegated).count() < MAX_RUNS,
            "busy"
        );
    }
    let mut prompt = None;
    let mut approval_profile = None;
    let mut turbo = None;
    let mut timeout = options.timeout_seconds;
    let mut tool_call_limit = options.tool_call_limit;
    let profile_session = link.as_ref().map_or(id, |l| l.session);
    let event = match store.submit_with_scope(
        request,
        |db| {
            remote::check_origin(db, id, incoming.as_deref(), request)?;
            if let Some(link) = &link {
                link.initialize(db, &client, id, delegation)?;
            }
            if let Some(mirror) = &mirror {
                mirror.pin(db, &client, id)?;
            }
            Ok(())
        },
        |db, run| {
            Scope::load(db, &client, id, true)?;
            if let Some(link) = &link {
                link.record(db, id, run, request)?;
            }
            approval_profile =
                super::approvals::pin(db, &client, profile_session, run, options.version)?;
            // A saved selection is shared by this actor's clients. A live
            // authorization belongs only to the stream submitting this turn.
            if nexus_account
                && approval_profile == Some(ApprovalProfile::Preset(Preset::Turbo))
                && let (Some(reviews), Some(version)) = (&options.reviews, options.version)
            {
                turbo = reviews.turbo(profile_session, version);
            }
            // Hosted clients supply the Nexus preference. Direct and terminal
            // clients inherit the account setting on the gateway.
            if timeout.is_none() || tool_call_limit.is_none() {
                let settings = super::approvals::settings(db, &client)?;
                timeout.get_or_insert(settings.approval_timeout_seconds);
                tool_call_limit.get_or_insert(settings.tool_call_limit);
            }
            prompt = Some(super::prompts::pin(db, &scope, &client, run)?);
            let day = now() as i64 / 86_400_000;
            if let Some(remote) = &remote {
                remote.check(db)?;
                let rights = client.rights(db, &scope.worker)?;
                ensure!(
                    scope.permits_model(db, &client, &rights)
                        && (!remote.has_image() || rights.contains("image")),
                    Problem::Revoked
                );
            }
            if let Some(version) = &browser_version {
                ensure!(
                    super::browser_profiles::run_policy(db, &client, &scope.profile)?.0 == *version,
                    "provider settings changed"
                );
            }
            if let Some(daily_runs) = quota.filter(|_| mirror.is_none()) {
                check_daily_runs(
                    db,
                    &client.actor,
                    &scope.profile,
                    day,
                    shared_quota,
                    daily_runs,
                )?;
            }
            // Keep the turn available for history, audit and cancellation while
            // queued. Only the first admitted request consumes a daily allowance.
            let day = if quota.is_some() { -1 } else { day };
            db.execute(
                "INSERT INTO turns VALUES(?,?,?,?,?)",
                params![run.to_string(), client.actor, client.id, scope.profile, day],
            )?;
            match prompt_input {
                Prompt::New(text) => Ok(text),
                Prompt::Revise(revision) => super::chat::revise(db, &client, id, revision),
            }
        },
    )? {
        Submission::Busy => bail!("busy"),
        Submission::Duplicate(run) => return Ok(Admission::Duplicate(run)),
        Submission::Started(event) => event,
    };
    let EventKind::User { text, .. } = event.kind else {
        unreachable!("submission always creates a user event")
    };
    let tool_call_limit = tool_call_limit.context("missing tool call limit")?;
    let run = Arc::new(Live {
        run: event.run,
        provider,
        allow_delegation: options.allow_delegation && link.is_none() && incoming.is_none(),
        parent: link
            .as_ref()
            .map(|l| l.session)
            .or_else(|| incoming.as_ref().map(|i| i.parent)),
        delegated: delegation.is_some() || incoming.is_some(),
        mirror,
        incoming,
        children: Mutex::new(
            live.values()
                .filter(|r| r.parent == Some(id))
                .map(Arc::downgrade)
                .collect(),
        ),
        app: Arc::downgrade(app),
        tool_call_limit,
        client,
        scope,
        prompt: prompt.context("missing prompt pin")?,
        cancel: AtomicBool::default(),
        pending: Mutex::default(),
        approval_changed: Condvar::new(),
        approval_timeout_seconds: timeout.context("missing review timeout")?,
        task_approved: AtomicBool::default(),
        rights,
        peer,
        remote,
        automatic_tools,
        nexus_account,
        turbo,
        profiled: approval_profile.is_some(),
        approval_profile: approval_profile.unwrap_or(ApprovalProfile::Preset(Preset::Unrestricted)),
        provider_approval,
        browser_version,
        tools,
        web,
        dir: app.dir.clone(),
    });
    if let Some(parent) = delegation {
        let mut children = parent.children.lock().unwrap();
        children.retain(|c| c.strong_count() > 0);
        children.push(Arc::downgrade(&run));
        if parent.cancel.load(Ordering::Acquire) {
            run.stop();
        }
    }
    live.insert(id.to_string(), run.clone());
    Ok(Admission::Start(Box::new(Execution {
        run,
        store,
        text,
        quota,
        shared_quota,
    })))
}

impl Execution {
    fn execute(self, app: &Arc<App>, mut budget: agent::Budget) -> Instant {
        let Self {
            run,
            mut store,
            text,
            quota,
            shared_quota,
        } = self;
        let id = run.scope.id;
        let mut summary = String::new();
        let start = Instant::now();
        let mut usage = Usage::default();
        let mut unreserved = quota;
        let mut progress = ToolProgress::None;
        let mut reads = egress::Reads::default();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Finish> {
                if let Some(mirror) = &run.mirror {
                    let reason;
                    (reason, usage, summary) =
                        mirror.execute(app, &run, &mut store, text, &mut budget)?;
                    return Ok(reason);
                }
                let mut history = agent::History::default();
                store.replay(0, |ev| {
                    if ev.run != run.run {
                        history.observe(&ev)
                    }
                    Ok(())
                })?;
                let rights = run.check(None)?;
                if run.peer.is_some() && rights.contains("output") && run.rights.contains("output")
                {
                    store.recover_history(&mut history)?;
                } else {
                    history.hide_outcomes();
                }
                agent::Run {
                    tool_call_limit: run.tool_call_limit,
                    provider: run.provider.as_ref(),
                    worker: run.as_ref(),
                    cancel: &run.cancel,
                    history: &history,
                    usage: &mut usage,
                }
                .execute_with(
                    &mut budget,
                    text,
                    |kind| {
                        run.check(None)?;
                        if run.parent.is_some() {
                            delegation::observe(&mut summary, &kind);
                        }
                        let event = store.append(run.run, kind)?;
                        run.forward(event.kind)
                    },
                    |sections, deadline| run.worker_context(sections, deadline, false),
                    |query| {
                        run.check(None)?;
                        if let Some(incoming) = &run.incoming {
                            incoming.running()?;
                        } else if run.parent.is_some() {
                            run.mark_running()?;
                        }
                        if let Some(query) = query {
                            run.scope
                                .record_context(&mut open(&run.dir)?, &run.client, query)?;
                            run.check(None)?;
                        }
                        if let Some(limit) = unreserved.take() {
                            let mut db = open(&run.dir)?;
                            let tx = db.transaction_with_behavior(
                                rusqlite::TransactionBehavior::Immediate,
                            )?;
                            let day = now() as i64 / 86_400_000;
                            check_daily_runs(
                                &tx,
                                &run.client.actor,
                                &run.scope.profile,
                                day,
                                shared_quota,
                                limit,
                            )
                            .map_err(|_| Problem::Quota)?;
                            ensure!(!run.cancel.load(Ordering::Acquire), "cancelled");
                            ensure!(
                                tx.execute(
                                    "UPDATE turns SET day=? WHERE run=? AND day=-1",
                                    params![day, run.run.to_string()]
                                )? == 1,
                                "turn already charged"
                            );
                            tx.commit()?;
                        }
                        Ok(())
                    },
                    |call, req, budget, diff| {
                        progress = ToolProgress::Preparing;
                        let result = if AGENT_TOOLS.contains(&req.action.name()) {
                            run.agent_tool(app, call, &req.action, budget)?
                        } else {
                            run.dispatch(
                                call,
                                req.action,
                                &mut budget.deadline,
                                &mut progress,
                                &mut reads,
                                diff,
                            )?
                        };
                        progress = ToolProgress::Returned;
                        Ok(result)
                    },
                )
            }));
        // Return unspent reservations before publishing completion. The
        // parent's last event must never race a child still doing work.
        let deadline = budget.deadline;
        let unused = run.incoming.as_ref().map(|_| budget.unused());
        drop(budget);
        if run.parent.is_none() {
            run.stop_delegated(app);
        }
        let result = result.unwrap_or_else(|_| Err(anyhow::anyhow!("agent stopped")));
        // The monitor can interrupt a blocked HTTP reader or a pending
        // review. Preserve the cause even if cancellation wins that race.
        let problem = run
            .remote
            .as_ref()
            .and_then(|_| {
                run.access(None)
                    .err()
                    .and_then(|e| e.downcast::<Problem>().ok())
            })
            .or_else(|| {
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<Problem>())
                    .copied()
            });
        let reason = if run.mirror.is_some() && result.is_err() {
            let _ = store.append(run.run, EventKind::Notice {
                message: "Remote session interrupted. Check the destination before retrying. No action was replayed.".into()
            });
            if run.cancel.load(Ordering::Acquire) {
                Finish::Cancelled
            } else {
                Finish::Interrupted
            }
        } else if run.incoming.is_some() && run.peer.as_ref().is_none_or(|p| !p.connected()) {
            Finish::Interrupted
        } else if let Some(problem) = problem {
            let _ = store.append(
                run.run,
                EventKind::Notice {
                    message: problem.to_string(),
                },
            );
            match problem {
                Problem::Busy | Problem::Quota | Problem::SignInRequired => Finish::Paused,
                Problem::Revoked => Finish::Cancelled,
                Problem::Unavailable | Problem::Duplicate | Problem::Interrupted => {
                    Finish::Interrupted
                }
                Problem::InvalidResponse => Finish::Failed,
            }
        } else if run.cancel.load(Ordering::Acquire) {
            Finish::Cancelled
        } else {
            result.as_ref().copied().unwrap_or(Finish::Failed)
        };
        usage.elapsed_ms = start.elapsed().as_millis() as u64;
        if reason == Finish::Failed && problem.is_none() && run.mirror.is_none() {
            let web_failure = result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<egress::Failure>())
                .copied();
            if let Some(failure) = web_failure {
                let tool = progress.stage();
                eprintln!(
                    "Shared run {} {tool} request failed: {}",
                    run.run,
                    failure.code()
                );
            } else {
                eprintln!("Shared run {} failed during {}", run.run, progress.stage());
            }
            if let Ok(event) = store.append(
                run.run,
                EventKind::Notice {
                    message: progress.failure_notice(&usage, web_failure),
                },
            ) {
                let _ = run.forward(event.kind);
            }
        }
        let mut live = app.live.lock().unwrap();
        run.pending.lock().unwrap().take();
        let terminal = store.append_with_summary(
            run.run,
            EventKind::Finished { reason, usage },
            if reason == Finish::Complete {
                &summary
            } else {
                ""
            },
        );
        if terminal.is_err() {
            eprintln!(
                "Could not finish shared run {}. Check gateway storage.",
                run.run
            );
        }
        live.remove(&id.to_string());
        if run.parent.is_some() {
            app.agent_changed.notify_all();
        }
        drop(live);
        if let (Some(incoming), Some(unused), Ok(event)) = (&run.incoming, unused, terminal) {
            incoming.finish(event.kind, unused);
        }
        deadline
    }
}

impl Live {
    fn worker_context(
        self: &Arc<Self>,
        sections: &[crate::metadata::Section],
        deadline: Instant,
        inspection: bool,
    ) -> Option<agent::WorkerContext> {
        if self.incoming.is_some() || !self.tools.allows("inspect") {
            return None;
        }
        let peer = self.peer.as_ref()?;
        // A remote provider can advertise capabilities, but cannot opt a
        // gateway into sending its worker diagnostics.
        let current = self.check(None).ok()?;
        if self.scope.provider_binding.is_some()
            && !(self.rights.contains("worker-context") && current.contains("worker-context"))
        {
            return None;
        }
        let owner = if self.client.actor == self.scope.owner {
            None
        } else {
            Some(
                self.scope
                    .sources(
                        &open(&self.dir).ok()?,
                        &self.scope.owner,
                        &self.client.segment,
                    )
                    .ok()?,
            )
        };
        let query = WorkerQuery {
            worker: self.scope.worker.clone(),
            sections: sections
                .iter()
                .copied()
                .filter(|s| {
                    let permission = state::inspection_permission(*s);
                    self.rights.contains(&permission)
                        && current.contains(&permission)
                        && owner
                            .as_ref()
                            .is_none_or(|rights| rights.contains(&permission))
                })
                .collect(),
        };
        if query.sections.is_empty() {
            return None;
        }
        let run = self.clone();
        let check = query.clone();
        let reply = peer
            .call(
                Job::Inspect {
                    query: query.clone(),
                },
                deadline.min(Instant::now() + Duration::from_secs(6)),
                move || {
                    run.check(None).is_ok_and(|rights| {
                        (run.scope.provider_binding.is_none() || rights.contains("worker-context"))
                            && check
                                .sections
                                .iter()
                                .all(|s| rights.contains(&state::inspection_permission(*s)))
                    })
                },
            )
            .ok()?;
        let Answer::Report { report } = reply else {
            return None;
        };
        if inspection {
            agent::WorkerContext::inspection(query, &report)
        } else {
            agent::WorkerContext::new(query, &report)
        }
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
        self.approval_changed.notify_all();
        if let Some(app) = self.app.upgrade() {
            app.agent_changed.notify_all();
        }
        for child in self
            .children
            .lock()
            .unwrap()
            .iter()
            .filter_map(|c| c.upgrade())
        {
            child.stop();
        }
    }
    fn access(&self, tool: Option<&Tool>) -> Result<Rights> {
        let db = open(&self.dir)?;
        let authorize = || -> Result<Rights> {
            Scope::load(&db, &self.client, self.scope.id, true)?;
            if let Some(incoming) = &self.incoming {
                incoming.check(&db, self)?;
            }
            if let Some(mirror) = &self.mirror {
                mirror.check(&db, self, &self.client)?;
            }
            // A running model has already seen a fixed set of schemas. Stop
            // stale turns, including pending approvals and in-flight RPCs.
            ensure!(
                self.tools == tool_policy::Policy::load(&db, &self.scope.root)?,
                "workspace tools changed"
            );
            if let Some(t) = tool.filter(|_| self.mirror.is_none()) {
                ensure!(self.allows_tool(t.name()), "tool disabled");
                if let Tool::Test { argv } = t
                    && let [id] = argv.as_slice()
                {
                    ensure!(
                        self.test_runners().contains(&id.as_str()),
                        "test runner disabled"
                    );
                }
                if t.effect() == Effect::Disclose {
                    ensure!(self.web.current(&db, t.name())?, "web settings changed");
                }
            }
            if let Some(version) = &self.browser_version {
                ensure!(
                    super::browser_profiles::run_policy(&db, &self.client, &self.scope.profile)?.0
                        == *version,
                    "provider settings changed"
                );
            }
            let rights = self.client.rights(&db, &self.scope.worker)?;
            ensure!(
                self.scope.permits_model(&db, &self.client, &rights),
                "model revoked"
            );
            ensure!(
                self.remote.as_ref().is_none_or(|r| !r.has_image()) || rights.contains("image"),
                "image revoked"
            );
            Ok(rights)
        };
        if let Some(remote) = &self.remote {
            let rights = authorize().map_err(|_| Problem::Revoked)?;
            remote.check(&db)?;
            Ok(rights)
        } else {
            authorize()
        }
    }
    pub fn check(&self, tool: Option<&Tool>) -> Result<Rights> {
        ensure!(!self.cancel.load(Ordering::Acquire), "cancelled");
        let current = self.access(tool)?;
        if let Some(t) = tool {
            if let Some(mirror) = &self.mirror {
                ensure!(mirror.allows(self, t.name()), "remote tool denied");
                return Ok(current);
            }
            let peer = self.peer.as_ref().context("No workspace")?;
            if AGENT_TOOLS.contains(&t.name()) {
                ensure!(self.gateway_tool(t.name()), "delegation unavailable");
                if let Tool::SpawnAgent {
                    worker: Some(worker),
                    ..
                } = t
                    && worker != &self.scope.worker
                {
                    self.check_handoff_owner(&open(&self.dir)?, &self.client)?;
                }
                return Ok(current);
            }
            if matches!(t, Tool::EditPrompt { .. }) {
                ensure!(self.gateway_tool(t.name()), "preferences unavailable");
                return Ok(current);
            }
            if t.effect() == Effect::Disclose {
                ensure!(self.gateway_tool(t.name()), "web action unavailable");
            } else {
                ensure!(peer.tools.iter().any(|s| s == t.name()), "unavailable");
            }
            if command_kind(t.name()).is_some() {
                if self.automatic_tools {
                    ensure!(
                        current.contains("approve") && current.contains("output"),
                        "command grant changed"
                    );
                } else {
                    let grant = state::command_access(&self.rights, t.name(), &self.scope.profile)
                        .context("no command grant")?;
                    ensure!(
                        state::command_access(&current, t.name(), &self.scope.profile)
                            == Some(grant),
                        "command grant changed"
                    );
                }
            } else if t.effect() != Effect::Read {
                let permission = if matches!(t, Tool::Create { .. } | Tool::EditLines { .. }) {
                    "patch"
                } else {
                    t.name()
                };
                ensure!(
                    current.contains(permission)
                        && tool_policy::can_approve(&current, t.name())
                        && current.contains("output")
                        && self.rights.contains(permission),
                    "tool denied"
                );
            }
            if matches!(t, Tool::Range { .. }) {
                ensure!(current.contains("output"), "output revoked")
            }
        }
        Ok(current)
    }
    fn can_review(&self, rights: &Rights, tool: &Tool) -> bool {
        if let Some(mirror) = &self.mirror {
            self.nexus_account && mirror.allows(self, tool.name())
        } else if matches!(tool, Tool::SpawnAgent { .. }) {
            // A read-only source workspace need not grant local edits to
            // review a handoff. check() verifies the active Nexus owner.
            self.nexus_account && self.gateway_tool("spawn_agent")
        } else if matches!(tool, Tool::EditPrompt { .. }) {
            self.prompt.enabled() && self.allows_tool("edit_prompt")
        } else {
            tool_policy::can_approve(rights, tool.name())
        }
    }
    pub(super) fn review_lifetime(
        &self,
        call: CallId,
    ) -> Option<(u64, tokio_util::sync::CancellationToken)> {
        let pending = self.pending.lock().unwrap();
        let p = pending.as_ref()?;
        (p.call == call && p.expires > now() && !self.cancel.load(Ordering::Acquire))
            .then(|| (p.expires, p.resolved.clone()))
    }

    fn turbo_active(&self) -> bool {
        self.turbo
            .as_ref()
            .is_some_and(|g| !g.remaining().is_zero())
    }

    pub fn pending(&self, db: &Connection, c: &Client) -> Option<Reply> {
        let p = self.pending.lock().unwrap();
        let p = p.as_ref()?;
        if self.cancel.load(Ordering::Acquire)
            || p.expires <= now()
            || self.client.actor != c.actor
            || self
                .mirror
                .as_ref()
                .is_some_and(|m| m.check(db, self, c).is_err())
            || (p.handoff.is_some() && self.check_handoff_owner(db, c).is_err())
            || self.check(Some(&p.action.tool)).is_err()
            || !self.can_review(&c.rights(db, &self.scope.worker).ok()?, &p.action.tool)
        {
            return None;
        }
        Some(Reply::Approval {
            session: self.scope.id,
            run: self.run,
            call: p.call,
            action: p.action.tool.clone(),
            review: p.review.clone(),
            handoff: p.handoff.as_ref().map(|h| Box::new(h.review.clone())),
            expires_ms: p.expires,
        })
    }
    // A resumed browser must review a still-live proposal against current
    // worker inputs. Never hold a gateway mutex across the worker round trip.
    pub fn refresh(self: &Arc<Self>, db: &Connection, c: &Client) -> Result<Reply> {
        let Some(Reply::Approval { call, review, .. }) = self.pending(db, c) else {
            bail!("unavailable")
        };
        if let Some(mirror) = &self.mirror {
            mirror.refresh(call)?;
            return self
                .pending(db, c)
                .filter(|p| matches!(p, Reply::Approval {call:id,..} if *id==call))
                .context("stale");
        }
        let mut action = self
            .pending
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| p.call == call)
            .context("changed")?
            .action
            .clone();
        self.check(Some(&action.tool))?;
        if matches!(action.tool, Tool::SpawnAgent { .. }) {
            let app = self.app.upgrade().context("gateway unavailable")?;
            let (_, _, current) =
                self.handoff_preflight(&app, &action, Instant::now() + Duration::from_secs(30))?;
            ensure!(current == review, "handoff changed");
            return self
                .pending(db, c)
                .filter(|p| matches!(p, Reply::Approval {call:id,..} if *id==call))
                .context("stale");
        }
        if matches!(action.tool, Tool::EditPrompt { .. }) {
            ensure!(
                self.prompt.review(db, &action.tool)? == review,
                "preferences changed"
            );
            return self
                .pending(db, c)
                .filter(|p| matches!(p,Reply::Approval{call:id,..} if *id==call))
                .context("stale");
        }
        if action.tool.effect() == Effect::Disclose {
            ensure!(
                self.web.review(&action.tool)? == review,
                "changed disclosure"
            );
            return self
                .pending(db, c)
                .filter(|p| matches!(p, Reply::Approval {call:id,..} if *id==call))
                .context("stale");
        }
        // Revalidate the same inputs under a fresh, short worker lease.
        let deadline = Instant::now() + Duration::from_secs(5);
        action.expires = now() + 5_000;
        let run = self.clone();
        let tool = action.tool.clone();
        let current = self.peer.as_ref().context("No workspace")?.call(
            Job::Review { action },
            deadline,
            move || run.check(Some(&tool)).is_ok(),
        )?;
        let reply = self.pending(db, c).context("stale")?;
        ensure!(
            matches!(&reply,Reply::Approval{call:id,..} if *id==call),
            "changed"
        );
        ensure!(
            matches!(current,Answer::Review{review:r} if r==review),
            "changed revision"
        );
        Ok(reply)
    }
    pub fn decide(
        &self,
        mut db: Connection,
        c: &Client,
        call: CallId,
        approve: bool,
        handoff: Option<Box<HandoffConfig>>,
        access: Option<hosted::ReviewAccess>,
    ) -> Result<()> {
        let mut guard = self.pending.lock().unwrap();
        let p = guard.as_ref().context("not pending")?;
        ensure!(self.incoming.is_none(), "review on originating gateway");
        if let Some(mirror) = &self.mirror {
            mirror.check(&db, self, c)?;
        }
        ensure!(
            self.client.actor == c.actor
                && p.call == call
                && p.expires > now()
                && self.can_review(&c.rights(&db, &self.scope.worker)?, &p.action.tool),
            "approval denied"
        );
        self.check(Some(&p.action.tool))?;
        if let Some(proposal) = &p.handoff {
            self.check_handoff_owner(&db, c)?;
            if approve {
                // A previous manual verification or Turbo never grants a handoff.
                ensure!(
                    access.and_then(|a| a.confirmed).is_some(),
                    "confirm this handoff with Nexus"
                );
                let choice = handoff.context("missing reviewed configuration")?;
                proposal.record(&mut db, self.scope.id, self.run, p, choice)?;
                guard.take();
                self.approval_changed.notify_all();
                return Ok(());
            }
        }
        ensure!(handoff.is_none(), "unexpected handoff");
        if approve && c.nexus_account(&db)? {
            ensure!(
                access.as_ref().is_some_and(|a| a.allows(self.scope.id)),
                "Review verification expired"
            );
        }
        let granted = Store::shared(db, self.scope.id).decide(
            self.run,
            call,
            if approve { "approved" } else { "denied" },
        )?;
        if granted
            && approve
            && let Some(hosted::ReviewAccess {
                reviews,
                confirmed: Some(proof),
            }) = access
        {
            reviews.approved(self.scope.id, proof);
        }
        if granted && p.action.approval == ApprovalMode::Task {
            self.task_approved.store(true, Ordering::Release);
        }
        guard.take();
        self.approval_changed.notify_all();
        ensure!(granted == approve, "expired");
        Ok(())
    }
    fn wait(
        &self,
        a: &mut Action,
        call: CallId,
        review: &Review,
        handoff: Option<handoff::PendingHandoff>,
        run_deadline: &mut Instant,
        deadline: &mut Instant,
    ) -> Result<bool> {
        let mut db = open(&self.dir)?;
        ensure!(
            self.can_review(&self.check(Some(&a.tool))?, &a.tool),
            "no approval grant"
        );
        // Acquire the writer before checking the deadline. A grant can
        // expire during worker preparation or while waiting on SQLite.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            matches!(a.tool, Tool::SpawnAgent { .. }) == handoff.is_some(),
            "invalid handoff review"
        );
        let automatic = if handoff.is_some() || self.incoming.is_some() {
            false
        } else if self.nexus_account {
            a.no_prompt && self.turbo_active()
        } else {
            self.approval_profile.rule(a.tool.name()) == Rule::Auto
                || (matches!(a.tool, Tool::EditPrompt { .. })
                    && self.prompt.automatic()
                    && self.approval_profile.rule("edit_prompt") == Rule::Configured)
                || a.approval == ApprovalMode::Unattended
                || (a.approval == ApprovalMode::Task && self.task_approved.load(Ordering::Acquire))
        };
        let source = if automatic { "-automatic" } else { "" };
        // Publish an automatic decision atomically. A browser must never
        // see a reviewable pending proposal for an unattended action.
        let proposed = now();
        let start = Instant::now();
        ensure!(start < *deadline, "review preparation timed out");
        let expires = match self.approval_timeout_seconds {
            0 => NO_APPROVAL_DEADLINE,
            seconds => proposed + u64::from(seconds) * 1000,
        };
        tx.execute(
            "INSERT INTO approvals(call,run,actor,target,tool,args_sha256,revision,policy,proposed_ms,expires_ms)
             VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                call.to_string(),self.run.to_string(),a.actor,a.worker,a.tool.name(),
                digest(serde_json::to_vec(a)?),review.revision,format!("{}-{}{source}",a.policy,review.policy),
                proposed as i64,expires as i64
            ])?;
        if automatic {
            ensure!(!self.nexus_account || self.turbo_active(), "Turbo ended");
            let approved = Store::decide_on(&tx, self.scope.id, self.run, call, "approved")?;
            tx.commit()?;
            return Ok(approved);
        }
        tx.commit()?;
        let mut guard = self.pending.lock().unwrap();
        *guard = Some(Pending {
            call,
            action: a.clone(),
            review: review.clone(),
            handoff,
            expires,
            resolved: tokio_util::sync::CancellationToken::new(),
        });
        // Notify wait_agent outside the approval mutex. Live registry users
        // (including the approval API) take the registry lock first.
        drop(guard);
        self.review_changed();
        if let Some(incoming) = &self.incoming {
            incoming.review(call, &a.tool, review, expires)?;
        }
        let mut guard = self.pending.lock().unwrap();
        while guard.is_some() {
            let remaining = expires.saturating_sub(now());
            if remaining == 0
                || !self
                    .check(Some(&a.tool))
                    .is_ok_and(|r| self.can_review(&r, &a.tool))
            {
                guard.take();
                Store::decide_on(&db, self.scope.id, self.run, call, "cancelled")?;
                break;
            }
            (guard, _) = self
                .approval_changed
                .wait_timeout(guard, Duration::from_millis(remaining.min(1000)))
                .unwrap();
        }
        drop(guard);
        self.review_changed();
        let approved = db.query_row(
            "SELECT decision='approved' FROM approvals WHERE call=?",
            [call.to_string()],
            |r| r.get(0),
        )?;
        // Only time spent awaiting the user is free. Preparation, execution
        // and subsequent model calls all consume their original budgets.
        let waited = start.elapsed();
        *deadline += waited;
        *run_deadline += waited;
        a.expires = now()
            + deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
        Ok(approved)
    }
    fn dispatch(
        self: &Arc<Self>,
        call: CallId,
        tool: Tool,
        run_deadline: &mut Instant,
        progress: &mut ToolProgress,
        reads: &mut egress::Reads,
        diff: &mut Option<String>,
    ) -> Result<ToolResult> {
        let Some(peer) = &self.peer else {
            return Ok(ToolResult::Denied);
        };
        if self.check(Some(&tool)).is_err() {
            return Ok(ToolResult::Denied);
        }
        let mut deadline = (*run_deadline).min(Instant::now() + Duration::from_secs(60));
        let rule = self.approval_profile.rule(tool.name());
        let mut action = Action {
            no_prompt: if self.nexus_account {
                self.turbo_active()
            } else {
                matches!(
                    self.approval_profile,
                    ApprovalProfile::Preset(Preset::Turbo)
                ) || (rule == Rule::Auto && tool.effect() != Effect::Read)
            },
            actor: self.client.actor.clone(),
            client: self.client.id.clone(),
            segment: self.client.segment.clone(),
            worker: self.scope.worker.clone(),
            session: self.scope.id.into(),
            run: self.run.into(),
            call: call.into(),
            tool: tool.clone(),
            approval: action_approval(
                tool.name(),
                peer.approval,
                self.provider_approval,
                state::command_access(&self.rights, tool.name(), &self.scope.profile),
                self.automatic_tools,
            )
            .min(match rule {
                _ if self.nexus_account => ApprovalMode::Ask,
                Rule::Ask => ApprovalMode::Ask,
                Rule::Task => ApprovalMode::Task,
                _ => ApprovalMode::Unattended,
            }),
            policy: peer.policy.clone(),
            expires: now()
                + deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64,
        };
        if matches!(tool, Tool::EditPrompt { .. }) {
            let mut db = open(&self.dir)?;
            if self.profiled || self.nexus_account {
                let review = self.prompt.review(&db, &tool)?;
                if !self.wait(
                    &mut action,
                    call,
                    &review,
                    None,
                    run_deadline,
                    &mut deadline,
                )? {
                    return Ok(ToolResult::Denied);
                }
                self.check(Some(&tool))?;
            }
            return Ok(self
                .prompt
                .edit(
                    &mut db,
                    &self.client,
                    self.scope.id,
                    &tool,
                    self.profiled || self.nexus_account,
                    || !self.cancel.load(Ordering::Acquire) && Instant::now() < deadline,
                )
                .unwrap_or(ToolResult::Denied));
        }
        if tool.effect() == Effect::Disclose {
            // Live grants, settings and output access were rechecked above.
            // Only an actual outbound request can consume a new approval.
            if let Some(result) = reads.local(&tool)? {
                return Ok(result);
            }
            let review = self.web.review(&tool)?;
            if !self.wait(
                &mut action,
                call,
                &review,
                None,
                run_deadline,
                &mut deadline,
            )? {
                return Ok(ToolResult::Denied);
            }
            self.check(Some(&tool))?;
            open(&self.dir)?.execute(
                "UPDATE scopes SET outputs=1 WHERE session=?",
                [self.scope.id.to_string()],
            )?;
            *progress = if matches!(tool, Tool::Browser { submit: true, .. }) {
                ToolProgress::Submission(call)
            } else {
                ToolProgress::Lookup(tool.name(), call)
            };
            let outcome = self.web.execute(&tool, reads, deadline, || {
                now() < action.expires && self.check(Some(&tool)).is_ok()
            });
            self.check(Some(&tool))?;
            // The gateway returns bounded observations for failed lookups.
            // A lost form POST reply still propagates without a retry.
            let egress::Outcome { result, error } = outcome?;
            if let Some(failure) = error {
                eprintln!(
                    "Shared run {} {} returned error: {}",
                    self.run,
                    tool.name(),
                    failure.code()
                );
                record_web_failure(&open(&self.dir)?, self.run, call, failure)?;
            }
            return Ok(result);
        }
        let rpc = |job, deadline| {
            let run = self.clone();
            let tool = tool.clone();
            peer.call(job, deadline, move || {
                run.check(Some(&tool))
                    .is_ok_and(|r| tool.effect() == Effect::Read || r.contains("approve"))
            })
        };
        let db = open(&self.dir)?;
        let review = if tool.effect() == Effect::Read {
            None
        } else {
            if !self.check(Some(&tool))?.contains("approve") {
                return Ok(ToolResult::Denied);
            }
            let Answer::Review { review } = rpc(
                Job::Review {
                    action: action.clone(),
                },
                deadline,
            )?
            else {
                return Ok(ToolResult::Denied);
            };
            ensure!(
                (command_kind(tool.name()).is_none() || review.policy == action.approval.policy())
                    && review.detail.len() <= 8192
                    && review.revision.len() <= 128
                    && review.policy.len() <= 128,
                "invalid review"
            );
            if matches!(
                tool,
                Tool::EditLines { .. } | Tool::Create { .. } | Tool::Patch { .. }
            ) {
                *diff = Some(review.detail.clone());
            }
            if !self.wait(
                &mut action,
                call,
                &review,
                None,
                run_deadline,
                &mut deadline,
            )? {
                return Ok(ToolResult::Denied);
            }
            db.execute(
                "UPDATE scopes SET outputs=1 WHERE session=?",
                [self.scope.id.to_string()],
            )?;
            Some(review)
        };
        self.check(Some(&tool))?;
        db.execute(
            "INSERT INTO calls VALUES(?,?,?,?,'sent',?)",
            params![
                call.to_string(),
                self.run.to_string(),
                action.worker,
                self.scope.root,
                now() as i64
            ],
        )?;
        *progress = if tool.effect() == Effect::Read {
            ToolProgress::Reading
        } else {
            ToolProgress::Worker(call)
        };
        let mut answer = rpc(Job::Execute { action, review }, deadline).unwrap_or(Answer::Unknown);
        // A lookup is read-only and cannot execute the accepted action again.
        // Use the same pinned peer, live grants and original deadline. A lost
        // connection is reconciled separately when the worker reconnects.
        if matches!(answer, Answer::Unknown)
            && tool.effect() != Effect::Read
            && Instant::now() + LEASE < deadline
            && self.check(Some(&tool)).is_ok()
        {
            answer = hub::receipt(
                rpc(Job::Lookup { call: call.into() }, deadline).unwrap_or(Answer::Unknown),
            );
        }
        if matches!(&answer, Answer::Result { result } if !result.matches(&tool)) {
            answer = Answer::Unknown;
        }
        hub::record(&db, call.into(), &answer)?;
        if matches!(answer, Answer::Result { .. } | Answer::Denied) {
            *progress = ToolProgress::Returned;
        }
        self.check(Some(&tool))?;
        match answer {
            Answer::Result { result } => Ok(result),
            Answer::Denied | Answer::Absent => Ok(ToolResult::Denied),
            _ => bail!("unknown outcome"),
        }
    }
}
