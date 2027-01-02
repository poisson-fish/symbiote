//! Outbound only. The connection owns a single in-flight job. A host policy
//! change drops the connection and cancels that job, including local consent.
use super::*;
use crate::{
    metadata::{Access, Endpoint, Section},
    protocol::{Decision, Effect, Permit, ToolRequest, Tools, WORKSPACE},
    worker::{CommandInput, Worker},
};
#[cfg(unix)]
use std::os::unix::{
    fs::PermissionsExt,
    net::{UnixListener, UnixStream},
};
use std::{
    io::BufReader,
    net::SocketAddrV4,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
#[cfg(target_os = "macos")]
mod desktop;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
use pipe::confirm;
use tokio::time::{interval, sleep, timeout};
use tokio_rustls::rustls::ClientConfig;

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Execution {
    #[default]
    Disabled,
    Sandbox,
    Host,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestRunner {
    image: String,
    script: String,
}
impl TestRunner {
    fn validate(&self) -> Result<()> {
        // A local image ID, never a mutable tag, flag or remote reference.
        ensure!(
            self.image
                .strip_prefix("sha256:")
                .is_some_and(|hash| hash.len() == 64
                    && hash
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())),
            "test runner requires a local image ID"
        );
        Tool::Sandbox {
            script: self.script.clone(),
        }
        .validate()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(default)]
    test_runners: std::collections::BTreeMap<String, TestRunner>,
    #[serde(default)]
    execution: Execution,
    #[serde(default)]
    approval: ApprovalMode,
    #[serde(default)]
    transfer: bool,
    #[serde(default)]
    desktop: bool,
    #[serde(default)]
    terminal: bool,
    #[serde(default)]
    network: Network,
    gateway: SocketAddrV4,
    fingerprint: String,
    worker: String,
    workspace: PathBuf,
    label: Option<String>,
    #[serde(default)]
    sections: Vec<Section>,
    #[serde(default)]
    grep: bool,
    #[serde(default)]
    create: bool,
    #[serde(default)]
    patch: bool,
    #[serde(default)]
    test: bool,
    #[serde(default)]
    independent: bool,
}
#[cfg(unix)]
pub(super) fn unix_root(path: &Path, meta: &fs::Metadata) -> String {
    digest(format!("{}:{}:{}", meta.dev(), meta.ino(), path.display()))
}

#[cfg(feature = "gateway")]
pub(super) fn local_root(dir: &Path, data: &[u8]) -> Result<String> {
    Ok(local_node(dir, data)?.root)
}

#[cfg(feature = "gateway")]
fn local_node(dir: &Path, data: &[u8]) -> Result<Node> {
    let mut node = Node::from_data(dir, None, data)?;
    // A local worker and gateway share the same binary. Paired workers opt
    // in explicitly since older gateways reject unknown inventory entries.
    node.enable_file_tools(true, true);
    let gateway = dir.parent().context("missing gateway")?;
    let path = node.policy.workspace.canonicalize()?;
    #[cfg(windows)]
    let (path, gateway) = (
        PathBuf::from(path.to_string_lossy().to_lowercase()),
        PathBuf::from(gateway.to_string_lossy().to_lowercase()),
    );
    #[cfg(windows)]
    let gateway = gateway.as_path();
    ensure!(
        !path.starts_with(gateway) && !gateway.starts_with(&path),
        "Choose a folder separate from agent state"
    );
    ensure!(
        !node.policy.independent
            && !node.policy.terminal
            && !node.policy.desktop
            && !node.policy.transfer,
        "Unsupported local workspace feature"
    );
    let cfg: serde_json::Value = serde_json::from_slice(&read(&gateway.join("gateway.json"))?)?;
    if let Some(file) = cfg["web"]["search"]["secret_file"].as_str() {
        outside(&path, Path::new(file))?;
    }
    let file = gateway.join("profiles.json");
    if file.try_exists()? {
        let profiles: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&read(&file)?)?;
        for profile in profiles.values() {
            for key in ["secret_file", "ca_file"] {
                if let Some(file) = profile[key].as_str() {
                    outside(&path, Path::new(file))?;
                }
            }
        }
    }
    Ok(node)
}

#[cfg(feature = "gateway")]
pub(super) fn outside(workspace: &Path, path: &Path) -> Result<()> {
    let path = path.canonicalize()?;
    #[cfg(windows)]
    let (path, workspace) = (
        PathBuf::from(path.to_string_lossy().to_lowercase()),
        PathBuf::from(workspace.to_string_lossy().to_lowercase()),
    );
    ensure!(
        !path.starts_with(workspace),
        "Keep model credentials and trust anchors outside the shared folder"
    );
    Ok(())
}

// Reuse the normal authenticated worker protocol, leases and journal. No
// listening socket, relay registration or expiring invitation is needed.
#[cfg(feature = "gateway")]
pub(super) async fn local(
    gateway: &Path,
    directory: &str,
    hub: &hub::Hub,
    enabled: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let dir = private_dir(&gateway.join(directory))?;
    let _guard = lock(&dir)?;
    let data = read(&dir.join("worker.json"))?;
    let node = Arc::new(local_node(&dir, &data)?);
    let cfg = uplink::client(&dir, &node.policy.fingerprint)?;
    let mut retry = presence::Backoff::default();
    loop {
        let (a, b) = tokio::io::duplex(65536);
        let client = async {
            let ws = uplink::handshake(
                node.policy.gateway,
                &node.policy.fingerprint,
                cfg.clone(),
                "worker",
                b,
            )
            .await?;
            join(
                &dir,
                &node.policy.worker,
                std::collections::HashMap::from([(node.policy.worker.clone(), node.clone())]),
                vec![],
                ws,
                Cadence::default(),
                &mut retry,
            )
            .await
        };
        // Let both ends close so the hub removes its peer before any retry.
        let worker = async {
            tokio::select! {
                _=enabled.changed()=>None,
                result=client=>Some(result)
            }
        };
        let (host, worker) = tokio::join!(hub.accept(gateway, a, true, false), worker);
        let Some(worker) = worker else { return Ok(()) };
        if host.is_err() || worker.is_err() {
            eprintln!("Local worker disconnected. Verify folder identity and pairing. Retrying.");
        }
        ensure!(node.current(), "local worker policy changed");
        tokio::select! {_=enabled.changed()=>return Ok(()),_=sleep(retry.next())=>()}
    }
}

struct Node {
    dir: PathBuf,
    policy: Policy,
    revision: String,
    root: String,
    worker: Worker,
    tools: Vec<String>,
}

impl Node {
    fn load(dir: &Path, relay: Option<&relay::Link>) -> Result<Self> {
        let data = read(&dir.join("worker.json"))?;
        Self::from_data(dir, relay, &data)
    }
    fn from_data(dir: &Path, relay: Option<&relay::Link>, data: &[u8]) -> Result<Self> {
        let policy: Policy = serde_json::from_slice(data).context("invalid worker.json")?;
        policy.network.validate(*policy.gateway.ip())?;
        ensure!(policy.gateway.port() != 0, "invalid gateway port");
        name(&policy.worker)?;
        ensure!(
            policy.workspace.is_absolute(),
            "absolute workspace required"
        );
        let worker = Worker::open(&policy.workspace)?
            .with_metadata(Access::new(&policy.worker, policy.sections.clone()));
        #[cfg(target_os = "linux")]
        worker.check_shared_roots(dir)?;
        let path = policy.workspace.canonicalize()?;
        for private in std::iter::once(dir).chain(relay.map(|link| link.dir.as_path())) {
            #[cfg(windows)]
            let (path, private) = (
                PathBuf::from(path.to_string_lossy().to_lowercase()),
                PathBuf::from(private.to_string_lossy().to_lowercase()),
            );
            #[cfg(windows)]
            let private = private.as_path();
            ensure!(
                !path.starts_with(private) && !private.starts_with(&path),
                "state must be separate from workspace"
            );
        }
        #[cfg(windows)]
        let root = digest(worker.binding()?);
        #[cfg(unix)]
        let root = unix_root(&path, &path.metadata()?);
        let mut tools = vec!["read".into(), "list".into(), "search".into()];
        if cfg!(unix) && policy.transfer && !policy.independent {
            tools.push("transfer".into());
        }
        #[cfg(target_os = "macos")]
        if policy.desktop && desktop::available() {
            tools.push("desktop".into());
        }
        #[cfg(not(target_os = "macos"))]
        let _ = policy.desktop;
        if policy.patch && worker.supports(Effect::Write) {
            tools.push("patch".into());
            tools.push("edit_lines".into())
        }
        ensure!(policy.test_runners.len() <= 8, "too many test runners");
        for (id, runner) in &policy.test_runners {
            name(id)?;
            runner.validate()?;
            if policy.test {
                tools.push(format!("runner:{id}"));
            }
        }
        if policy.test && (worker.supports(Effect::Execute) || !policy.test_runners.is_empty()) {
            tools.push("test".into());
            tools.push("range".into())
        }
        if policy.execution != Execution::Disabled {
            let shell = match policy.execution {
                Execution::Host if cfg!(windows) => "powershell",
                Execution::Host => "shell",
                Execution::Sandbox => "sandbox",
                Execution::Disabled => unreachable!(),
            };
            tools.push(shell.into());
            if !tools.iter().any(|s| s == "range") {
                tools.push("range".into());
            }
        }
        #[cfg(target_os = "linux")]
        if policy.terminal && worker.supports(Effect::Execute) && worker.terminal_available() {
            tools.push("terminal".into());
        }
        #[cfg(not(target_os = "linux"))]
        let _ = policy.terminal;
        private_dir(&dir.join("journal"))?;
        let mut node = Self {
            dir: dir.to_owned(),
            policy,
            revision: digest(data),
            root,
            worker,
            tools,
        };
        node.enable_file_tools(node.policy.grep, node.policy.create);
        Ok(node)
    }
    fn enable_file_tools(&mut self, grep: bool, create: bool) {
        if grep && !self.tools.iter().any(|t| t == "grep") {
            self.tools.push("grep".into());
        }
        if create
            && self.tools.iter().any(|t| t == "patch")
            && !self.tools.iter().any(|t| t == "create")
        {
            self.tools.push("create".into());
        }
    }
    fn current(&self) -> bool {
        read(&self.dir.join("worker.json")).is_ok_and(|data| digest(data) == self.revision)
    }
    fn request(&self, a: &Action) -> Result<ToolRequest> {
        // Only Windows workers require independent consent for reads.
        let needs_consent =
            self.policy.independent && (cfg!(windows) || a.tool.effect() != Effect::Read);
        ensure!(
            !(a.no_prompt && needs_consent)
                && a.worker == self.policy.worker
                && a.policy == self.revision
                && a.expires > now()
                && a.expires <= now() + 610_000
                && self.tools.iter().any(|s| s == a.tool.name()),
            "unavailable"
        );
        if matches!(&a.tool, Tool::Test{argv} if argv.len()==1) {
            ensure!(
                a.approval.ask() && !self.dir.join("execution.stop").try_exists()?,
                "test runner disabled"
            );
        }
        if command_kind(a.tool.name()).is_some() {
            ensure!(
                a.approval <= self.policy.approval
                    && !self.dir.join("execution.stop").try_exists()?,
                "command permission denied"
            );
        } else {
            ensure!(a.approval.ask(), "unexpected command policy");
        }
        a.tool.validate()?;
        Ok(ToolRequest {
            workspace: WORKSPACE.to_owned(),
            action: a.tool.clone(),
        })
    }
    // Recompute the full snapshot on execute. A change to the worker policy,
    // selected runner, command or copied files invalidates the original review.
    fn prepared_command(&self, a: &Action) -> Result<Option<(CommandInput, Review)>> {
        if let Tool::Test { argv } = &a.tool
            && let [id] = argv.as_slice()
        {
            let runner = self
                .policy
                .test_runners
                .get(id)
                .context("unknown test runner")?;
            ensure!(self.policy.test && a.approval.ask(), "test not allowed");
            let data = self.worker.sandbox_input(&runner.script, &runner.image)?;
            let review = Review {
                policy: "test-runner".into(),
                revision: self.review_revision(a, data.bytes())?,
                detail: format!(
                    "Run test {id} once in disposable Docker image {}. Filtered copy, no external network or host mounts. Up to 60 seconds and 64 KiB output.\n/bin/sh\n{}",
                    runner.image, runner.script
                ),
            };
            return Ok(Some((data, review)));
        }
        if command_kind(a.tool.name()).is_some() {
            let data = self.worker.command_input(&a.tool)?;
            let review = self.command_review(a, data.bytes())?;
            return Ok(Some((data, review)));
        }
        Ok(None)
    }
    fn review_revision(&self, a: &Action, snapshot: &[u8]) -> Result<String> {
        // Renewing a short RPC lease must not change what the user reviewed.
        // request() checks the live lease separately on review AND execution.
        // Bind every other field, including call, policy, identity and inputs.
        let reviewed = Action {
            expires: 0,
            ..a.clone()
        };
        Ok(digest(serde_json::to_vec(&(
            reviewed,
            &self.root,
            digest(snapshot),
        ))?))
    }
    fn command_review(&self, a: &Action, snapshot: &[u8]) -> Result<Review> {
        let scope = if a.tool.name() == "sandbox" {
            "Disposable Debian /bin/sh. Changes to the filtered copy are discarded. No host mounts or external network."
        } else {
            "Full host access as the worker account. Commands can access files outside this workspace, the network, credentials and Symbiote settings."
        };
        let approval = match a.approval {
            ApprovalMode::Ask => "Approve this command once.",
            ApprovalMode::Task => {
                "Approving also allows subsequent commands on this worker until this user request finishes."
            }
            ApprovalMode::Unattended => "Unattended command grant.",
        };
        Ok(Review {
            revision: self.review_revision(a, snapshot)?,
            policy: a.approval.policy().into(),
            detail: format!(
                "{scope} {approval} Up to 60 seconds and 64 KiB of output per command."
            ),
        })
    }
    fn run(&self, job: Job, stop: &AtomicBool, _io: &stream::Stream) -> Result<Answer> {
        ensure!(self.current() && !stop.load(Ordering::Acquire), "stopped");
        let journal = self.dir.join("journal");
        #[cfg(unix)]
        let enabled = |name: &str| self.tools.iter().any(|s| s == name);
        #[cfg(unix)]
        let live =
            |expires: u64| !stop.load(Ordering::Acquire) && self.current() && now() < expires;
        match job {
            #[cfg(target_os = "linux")]
            Job::Terminal { grant } if enabled("terminal") => {
                name(&grant.actor)?;
                name(&grant.segment)?;
                ensure!(
                    grant.worker == self.policy.worker
                        && grant.policy == self.revision
                        && live(grant.expires)
                        && grant.expires <= now() + 120_000
                        && !self.dir.join("terminal.stop").try_exists()?,
                    "disabled"
                );
                let deadline = Instant::now()
                    + Duration::from_millis(grant.expires.saturating_sub(now()).min(120_000));
                create(
                    &journal.join(grant.call.to_string()),
                    b"terminal accepted\n",
                )?;
                let review=Review {
                    policy:self.revision.clone(),
                    revision:self.root.clone(),
                    detail:concat!("INTERACTIVE TERMINAL. Allow shell commands in the read-only /src snapshot ",
                        "with private /build and no host network. Up to 120 seconds and 64 KiB output. ",
                        "Create terminal.stop in worker state to stop.").into()
                };
                local_consent(
                    &self.dir,
                    &grant,
                    b'T',
                    &review,
                    stop,
                    deadline.min(Instant::now() + Duration::from_secs(30)),
                )?;
                self.worker.terminal(
                    || {
                        live(grant.expires)
                            && Instant::now() < deadline
                            && !self.dir.join("terminal.stop").try_exists().unwrap_or(true)
                    },
                    || _io.read_input(),
                    |s| _io.output(s),
                )?;
                create(
                    &journal.join(format!("{}.done", grant.call)),
                    &serde_json::to_vec(&Answer::Closed)?,
                )?;
                Ok(Answer::Closed)
            }
            Job::Terminal { .. } => bail!("unsupported"),
            #[cfg(unix)]
            Job::FileInfo { path, destination } if enabled("transfer") => {
                let (revision, bytes) = if destination {
                    (self.worker.vacant(&path)?, 0)
                } else {
                    let (revision, data) = self.worker.export_file(&path)?;
                    (revision, data.len() as u64)
                };
                Ok(Answer::FileInfo { revision, bytes })
            }
            #[cfg(unix)]
            Job::Export {
                path,
                revision,
                expires,
            } if enabled("transfer") => {
                use base64::{Engine, engine::general_purpose::STANDARD};
                let (current, data) = self.worker.export_file(&path)?;
                ensure!(live(expires) && revision == current, "stale source");
                Ok(Answer::Data {
                    data: STANDARD.encode(data),
                })
            }
            #[cfg(unix)]
            Job::Import {
                path,
                revision,
                expires,
                call,
                data,
            } if enabled("transfer") => {
                use base64::{Engine, engine::general_purpose::STANDARD};
                let bytes = STANDARD.decode(data)?;
                ensure!(live(expires), "expired");
                once(&journal, call, || {
                    if self
                        .worker
                        .import_file(&path, &revision, &bytes, || live(expires))
                        .is_ok()
                    {
                        ToolResult::Applied
                    } else {
                        ToolResult::Denied
                    }
                })
            }
            #[cfg(target_os = "macos")]
            Job::Desktop {
                actor,
                call,
                expires,
                request,
            } if enabled("desktop") => {
                name(&actor)?;
                ensure!(live(expires) && expires <= now() + 30000, "expired");
                create(&journal.join(call.to_string()), b"accepted\n")?;
                let answer =
                    desktop::attend(&actor, &self.policy.worker, &request, || live(expires))?;
                // Keep the completion receipt, never the image. If the helper
                // exits mid-action, the acceptance marker alone means unknown.
                let receipt = serde_json::to_vec(&Answer::Desktop { jpeg: None })?;
                create(&journal.join(format!("{call}.done")), &receipt)?;
                Ok(answer)
            }
            Job::Desktop { .. }
            | Job::FileInfo { .. }
            | Job::Import { .. }
            | Job::Export { .. } => bail!("unsupported"),

            Job::Inspect { query } => {
                let report = self.worker.inspect(&query).context("not shared")?;
                ensure!(report.matches(&query) && self.current(), "invalid report");
                Ok(Answer::Report {
                    report: Box::new(report),
                })
            }
            Job::Lookup { call } => Ok(lookup(&journal, call).unwrap_or(Answer::Unknown)),
            Job::Review { action } => {
                let request = self.request(&action)?;
                if let Some((_, review)) = self.prepared_command(&action)? {
                    return Ok(Answer::Review { review });
                }
                let Decision::Approval(review) = self.worker.decide(&request) else {
                    bail!("denied")
                };
                Ok(Answer::Review { review })
            }
            Job::Execute { action, review } => {
                let request = self.request(&action)?;
                let deadline = Instant::now()
                    + Duration::from_millis(action.expires.saturating_sub(now()).min(60_000));
                if let Some((data, actual)) = self.prepared_command(&action)? {
                    let expected = review.context("missing command review")?;
                    ensure!(expected == actual, "changed command");
                    if self.policy.independent {
                        confirm(&self.dir, &action, &expected, stop, deadline)?;
                    }
                    return once(&journal, action.call, || {
                        self.worker
                            .run_command(&self.policy.workspace, data, deadline, || {
                                self.current()
                                    && !stop.load(Ordering::Acquire)
                                    && now() < action.expires
                                    && self
                                        .dir
                                        .join("execution.stop")
                                        .try_exists()
                                        .is_ok_and(|stopped| !stopped)
                            })
                            .unwrap_or(ToolResult::Denied)
                    });
                }
                match (&review, self.worker.decide(&request)) {
                    (None, Decision::Allow) if action.tool.effect() == Effect::Read => {
                        #[cfg(windows)]
                        if self.policy.independent {
                            let prompt = Review {
                                revision: self.root.clone(),
                                policy: self.revision.clone(),
                                detail: "Allow this read request on the Windows workspace once?"
                                    .into(),
                            };
                            confirm(&self.dir, &action, &prompt, stop, deadline)?;
                        }
                    }
                    (Some(expected), Decision::Approval(actual)) if *expected == actual => {
                        if self.policy.independent {
                            confirm(&self.dir, &action, expected, stop, deadline)?;
                        }
                    }
                    _ => bail!("denied"),
                }
                once(&journal, action.call, || {
                    if !self.current()
                        || stop.load(Ordering::Acquire)
                        || Instant::now() >= deadline
                        || now() >= action.expires
                    {
                        return ToolResult::Denied;
                    }
                    match review {
                        Some(review) => self.worker.approved(
                            Permit {
                                request,
                                review,
                                expires: deadline,
                            },
                            stop,
                            deadline,
                        ),
                        None => self.worker.execute(&request),
                    }
                })
            }
        }
    }
}

// A create-new acceptance marker survives a crash before result commit.
// No lookup path can ever transition an accepted call back to runnable.
fn lookup(dir: &Path, call: Uuid) -> Result<Answer> {
    if !dir.join(call.to_string()).try_exists()? {
        return Ok(Answer::Absent);
    }
    Ok(read(&dir.join(format!("{call}.done")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Answer::Unknown))
}
fn once(dir: &Path, call: Uuid, f: impl FnOnce() -> ToolResult) -> Result<Answer> {
    create(&dir.join(call.to_string()), b"accepted\n")?;
    let result = f();
    let answer = Answer::Result { result };
    let bytes = serde_json::to_vec(&answer)?;
    // Once the callback has run, a failed sync cannot be called a denial.
    if bytes.len() > protocol::MAX_PREVIEW + 64
        || create(&dir.join(format!("{call}.done")), &bytes).is_err()
    {
        return Ok(Answer::Unknown);
    }
    Ok(answer)
}

#[cfg(unix)]
fn confirm(dir: &Path, a: &Action, r: &Review, stop: &AtomicBool, deadline: Instant) -> Result<()> {
    local_consent(dir, a, b'Y', r, stop, deadline)
}

#[cfg(unix)]
fn local_consent(
    dir: &Path,
    a: &impl Serialize,
    expected: u8,
    r: &Review,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    let path = dir.join("consent.sock");
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let result = (|| {
        let mut conn = None;
        while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
            if let Some(ref mut stream) = conn {
                let mut b = [0u8; 1];
                match Read::read(stream, &mut b) {
                    Ok(1) if b[0] == expected => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    _ => bail!("veto"),
                }
            } else {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(true)?;
                        protocol::send(&mut stream, &(a, r))?;
                        conn = Some(stream);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.into()),
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        bail!("expired")
    })();
    drop(listener);
    let _ = fs::remove_file(path);
    result
}

pub(super) fn consent(dir: &Path) -> Result<()> {
    #[cfg(windows)]
    let mut stream = pipe::client(dir)?;
    #[cfg(unix)]
    let mut stream =
        UnixStream::connect(dir.join("consent.sock")).context("no pending local confirmation")?;
    let (a, r): (serde_json::Value, Review) =
        protocol::receive(&mut BufReader::new(&stream))?.context("closed")?;
    let (word, allowed) = if a.get("tool").is_some() {
        ("YES", b'Y')
    } else {
        ("TERMINAL", b'T')
    };
    println!(
        "Worker confirmation\n{}\n{}\nType {word} to allow once. Any other response denies.",
        serde_json::to_string_pretty(&a)?
            .lines()
            .map(|line| line.escape_default().to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        r.detail
            .lines()
            .map(|s| s.escape_default().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    stream.write_all(&[if line.trim() == word { allowed } else { b'N' }])?;
    Ok(())
}

// The machine may serve models without sharing any folder.
#[derive(Deserialize)]
struct Machine {
    #[serde(default)]
    network: Network,
    worker: String,
    gateway: SocketAddrV4,
    fingerprint: String,
    workspace: Option<PathBuf>,
}

impl Machine {
    fn load(dir: &Path) -> Result<Self> {
        let machine: Self = serde_json::from_slice(&read(&dir.join("worker.json"))?)?;
        name(&machine.worker)?;
        machine.network.validate(*machine.gateway.ip())?;
        ensure!(machine.gateway.port() != 0, "Invalid gateway port");
        Ok(machine)
    }
    fn paths(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut paths = folders(dir)?;
        if self.workspace.is_some() {
            paths.insert(0, dir.to_owned());
        }
        Ok(paths)
    }
}

fn folders(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    let base = dir.join("workspaces");
    if base.try_exists()? {
        for item in fs::read_dir(private_dir(&base)?)? {
            let item = item?;
            ensure!(item.file_type()?.is_dir(), "Invalid workspace state");
            let path = private_dir(&item.path())?;
            if path.join("worker.json").try_exists()? {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

pub(super) async fn connect(dir: &Path, relay: Option<relay::Link>) -> Result<()> {
    let _lock = lock(dir)?;
    let publisher = dir.join("publisher");
    let publish = async {
        if !publisher.join("provider.json").is_file() {
            return std::future::pending::<Result<()>>().await;
        }
        let config: serde_json::Value =
            serde_json::from_slice(&read(&publisher.join("provider.json"))?)?;
        if config["enabled"] != true {
            return std::future::pending::<Result<()>>().await;
        }
        let mut retry = presence::Backoff::default();
        loop {
            let route = if let Some(link) = &relay {
                Some(relay::Link::load(
                    link.dir.to_str().context("Invalid route")?,
                    false,
                )?)
            } else if Machine::load(dir)?.network == Network::Nexus {
                Some(relay::Link::managed(dir, false)?)
            } else {
                None
            };
            let _ = provider::outbound::connect(&publisher, None, route).await;
            eprintln!("Model service disconnected. Retrying.");
            sleep(retry.next()).await;
        }
    };
    tokio::select! {result=publish=>result,result=connect_folders(dir,relay.as_ref())=>result}
}

async fn connect_folders(dir: &Path, relay: Option<&relay::Link>) -> Result<()> {
    let mut retry = presence::Backoff::default();
    loop {
        let machine = Machine::load(dir)?;
        let managed;
        let relay = match machine.network {
            Network::Nexus => {
                ensure!(relay.is_none(), "Nexus workers use their paired link");
                managed = relay::Link::managed(dir, false)?;
                Some(&managed)
            }
            Network::Local | Network::Lan => {
                ensure!(relay.is_none(), "direct worker cannot use a relay");
                None
            }
            Network::Tailscale => relay,
        };
        let cfg = uplink::client(dir, &machine.fingerprint)?;
        let mut nodes = std::collections::HashMap::new();
        let mut paths: Vec<PathBuf> = vec![];
        let mut unavailable = Vec::new();
        for path in machine.paths(dir)? {
            // An unmounted project must not revoke its grants or disable its
            // siblings. Send no tools for it until a successful reconnect.
            let node = match Node::load(&path, relay) {
                Ok(n) => Arc::new(n),
                Err(error) => {
                    let id = if path == dir {
                        &machine.worker
                    } else {
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .context("Invalid workspace id")?
                    };
                    name(id)?;
                    eprintln!("Workspace {id} unavailable: {error}");
                    unavailable.push(id.to_owned());
                    continue;
                }
            };
            let folder = node.policy.workspace.canonicalize()?;
            ensure!(
                !folder.starts_with(dir)
                    && !dir.starts_with(&folder)
                    && node.policy.fingerprint == machine.fingerprint
                    && node.policy.gateway == machine.gateway
                    && node.policy.network == machine.network
                    && (path == dir
                        || path.file_name().and_then(|n| n.to_str())
                            == Some(node.policy.worker.as_str()))
                    && !paths
                        .iter()
                        .any(|other| folder.starts_with(other) || other.starts_with(&folder)),
                "Invalid or overlapping workspace"
            );
            paths.push(folder);
            ensure!(
                nodes.insert(node.policy.worker.clone(), node).is_none(),
                "Duplicate workspace"
            );
        }
        if session(dir, &machine, nodes, unavailable, cfg, relay, &mut retry)
            .await
            .is_err()
        {
            eprintln!("Worker disconnected. Retrying.");
        }
        sleep(retry.next()).await;
    }
}

// The lease watchdog runs even when a socket write blocks. Leave one tick
// for namespace teardown and journal sync before the two-second bound.
struct Lease {
    id: Uuid,
    cancel: Arc<AtomicBool>,
    renewal: tokio::sync::watch::Sender<tokio::time::Instant>,
}
impl Lease {
    fn start(id: Uuid) -> Self {
        let cancel = Arc::new(AtomicBool::default());
        let flag = cancel.clone();
        let (renewal, mut rx) = tokio::sync::watch::channel(tokio::time::Instant::now());
        tokio::spawn(async move {
            loop {
                let deadline = *rx.borrow_and_update() + LEASE - TICK;
                if !matches!(
                    tokio::time::timeout_at(deadline, rx.changed()).await,
                    Ok(Ok(()))
                ) {
                    flag.store(true, Ordering::Release);
                    break;
                }
            }
        });
        Self {
            id,
            cancel,
            renewal,
        }
    }
    fn renew(&self, id: Uuid) {
        if self.id == id
            && !self.cancel.load(Ordering::Acquire)
            && self.renewal.borrow().elapsed() < LEASE - TICK
        {
            self.renewal.send_replace(tokio::time::Instant::now());
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release)
    }
}

async fn session(
    dir: &Path,
    machine: &Machine,
    nodes: std::collections::HashMap<String, Arc<Node>>,
    unavailable: Vec<String>,
    cfg: ClientConfig,
    relay: Option<&relay::Link>,
    retry: &mut presence::Backoff,
) -> Result<()> {
    let presence_seconds = relay.map(|link| link.presence_seconds).unwrap_or_default();
    let ws = uplink::dial(machine.gateway, &machine.fingerprint, cfg, "worker", relay).await?;
    join(
        dir,
        &machine.worker,
        nodes,
        unavailable,
        ws,
        presence_seconds,
        retry,
    )
    .await
}

async fn join<S: AsyncRead + AsyncWrite + Unpin>(
    dir: &Path,
    machine: &str,
    nodes: std::collections::HashMap<String, Arc<Node>>,
    unavailable: Vec<String>,
    mut ws: WebSocketStream<S>,
    presence_seconds: Cadence,
    retry: &mut presence::Backoff,
) -> Result<()> {
    let path = dir.join("invite");
    let invite = uplink::invitation(&path)?;
    send(
        &mut ws,
        &Packet::Hello {
            worker: machine.to_owned(),
            presence_seconds,
            invite: invite.clone(),
            workspace_count: nodes.len(),
            unavailable,
        },
    )
    .await?;
    // Each offer has a bounded size, independent of the catalog length.
    for n in nodes.values() {
        let offer = WorkspaceOffer {
            name: n.policy.worker.clone(),
            label: n
                .policy
                .label
                .clone()
                .unwrap_or_else(|| n.policy.worker.clone()),
            tools: n.tools.clone(),
            approval: n.policy.approval,
            policy: n.revision.clone(),
            root: n.root.clone(),
        };
        send(&mut ws, &Packet::Workspace { offer }).await?;
    }
    let Packet::Welcome { local_uid } = timeout(LEASE, receive(&mut ws)).await?? else {
        bail!("not enrolled")
    };
    // This detects an accidental same-account deployment. A malicious
    // gateway is contained only by separate OS accounts and private IPC.
    if nodes
        .values()
        .any(|n| n.policy.independent || n.tools.iter().any(|t| t == "terminal"))
        && let Some(uid) = local_uid
    {
        ensure!(
            uid != 0 && uid != local_account_id()?,
            "independent consent requires separate non-root service accounts"
        );
    }
    if invite.is_some() {
        fs::remove_file(path)?
    }
    *retry = presence::Backoff::default();
    serve(nodes, ws, presence_seconds).await
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    nodes: std::collections::HashMap<String, Arc<Node>>,
    mut ws: WebSocketStream<S>,
    cadence: Cadence,
) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut active: Option<Lease> = None;
    let mut stream: Option<stream::Stream> = None;
    let mut tick = interval(TICK);
    let mut presence = Presence::new(cadence);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                presence.check(active.is_some())?;
                ensure!(nodes.values().all(|n|n.current()), "policy changed");
                let Some(lease) = &active else { continue };
                if let Some(io) = &stream {
                    let text=io.read_output();
                    if !text.is_empty(){
                        send(&mut ws,&Packet::Output{id:lease.id,text}).await?;
                        continue;
                    }
                }
                send(&mut ws, &Packet::Beat).await?;
            }
            due = presence.probe(), if active.is_none() => {
                due?;
                send(&mut ws, &Packet::Beat).await?;
            }
            Some((id, answer)) = rx.recv() => {
                active.take();
                presence.observe(true)?;
                if let Some(io)=stream.take(){
                    loop {
                        let text=io.read_output();
                        if text.is_empty(){break}
                        send(&mut ws,&Packet::Output{id,text}).await?;
                    }
                }
                send(&mut ws, &Packet::Done { id, answer }).await?;
            }
            msg = receive(&mut ws) => {
                presence.observe(active.is_some())?;
                match msg? {
                    Packet::Beat => {},
                    Packet::Start { id, job, workspace } if active.is_none() => {
                        let io=stream::Stream::default();
                        if matches!(&*job,Job::Terminal{..}){stream=Some(io.clone());}
                        let lease = Lease::start(id);
                        let cancel = lease.cancel.clone();
                        active = Some(lease);
                        let node = nodes.get(&workspace).context("Unknown workspace")?.clone();
                        let tx = tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let answer = node.run(*job, &cancel,&io).unwrap_or(Answer::Denied);
                            let _ = tx.blocking_send((id, answer));
                        });
                    }
                    Packet::Input{id,text}=>{
                        if let Some(lease)=&active && lease.id==id{
                            stream.as_ref().context("unexpected input")?.input(&text)?;
                        }
                    }
                    Packet::Renew { id } => {
                        if let Some(lease) = &active {
                            lease.renew(id);
                        }
                    }
                    Packet::Cancel { id } => {
                        if let Some(lease) = &active && lease.id == id {
                            lease.cancel.store(true, Ordering::Release);
                        }
                    }
                    _ => bail!("unexpected gateway packet"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(dir: &Path, execution: &str) -> Result<(Node, Action)> {
        let state = private_dir(&dir.join("state"))?;
        let workspace = dir.join("project with spaces");
        fs::create_dir(&workspace)?;
        let data = serde_json::to_vec(&serde_json::json!({
            "gateway":"100.64.0.1:9443","fingerprint":"fixture","worker":"desk","workspace":workspace,
            "execution":execution,"approval":"task"
        }))?;
        create(&state.join("worker.json"), &data)?;
        let node = Node::load(&state, None)?;
        #[cfg(windows)]
        let tool = Tool::PowerShell {
            script: "$v = 'hello 世界'\nSet-Content -Path result -Value done\nWrite-Output $v"
                .into(),
        };
        #[cfg(unix)]
        let tool = Tool::Shell {
            script: "echo done > result\nprintf 'hello 世界'".into(),
        };
        let action = Action {
            no_prompt: false,
            worker: "desk".into(),
            actor: "ari".into(),
            client: "local".into(),
            segment: "lab".into(),
            session: Uuid::new_v4(),
            run: Uuid::new_v4(),
            call: Uuid::new_v4(),
            tool,
            approval: ApprovalMode::Task,
            policy: node.revision.clone(),
            expires: now() + 30000,
        };
        Ok((node, action))
    }

    #[test]
    fn paired_file_extensions_require_opt_in_and_review() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (worker, mut action) = fixture(temp.path(), "disabled")?;
        let path = worker.dir.join("worker.json");
        let mut policy: serde_json::Value = serde_json::from_slice(&read(&path)?)?;
        action.tool = Tool::Grep {
            path: ".".into(),
            query: "needle".into(),
        };
        action.approval = ApprovalMode::Ask;
        assert!(worker.request(&action).is_err());
        policy["grep"] = true.into();
        policy["create"] = true.into();
        fs::write(&path, serde_json::to_vec(&policy)?)?;
        let opted = Node::load(&worker.dir, None)?;
        action.policy = opted.revision.clone();
        assert!(opted.request(&action).is_ok());
        action.tool = Tool::Create {
            path: "new".into(),
            content: "ok".into(),
        };
        assert!(opted.request(&action).is_err());
        policy["patch"] = true.into();
        fs::write(&path, serde_json::to_vec(&policy)?)?;
        let writable = Node::load(&worker.dir, None)?;
        action.policy = writable.revision.clone();
        assert_eq!(writable.request(&action).is_ok(), cfg!(unix));
        action.approval = ApprovalMode::Task;
        assert!(writable.request(&action).is_err());
        Ok(())
    }

    #[test]
    fn commands_require_matching_mode_review_and_live_single_use_grant() -> Result<()> {
        for mode in ["disabled", "sandbox"] {
            let tmp = tempfile::tempdir()?;
            let (node, action) = fixture(tmp.path(), mode)?;
            assert!(node.request(&action).is_err());
        }
        let tmp = tempfile::tempdir()?;
        let (node, action) = fixture(tmp.path(), "host")?;
        let run = |job| node.run(job, &AtomicBool::default(), &stream::Stream::default());
        let path = node.policy.workspace.join("result");
        assert!(
            run(Job::Execute {
                action: action.clone(),
                review: None
            })
            .is_err()
        );
        let mut elevated = action.clone();
        elevated.approval = ApprovalMode::Unattended;
        assert!(node.request(&elevated).is_err());
        let Answer::Review { review } = run(Job::Review {
            action: action.clone(),
        })?
        else {
            panic!()
        };
        assert_eq!(review.policy, "command-task");
        let job = |action| Job::Execute {
            action,
            review: Some(review.clone()),
        };
        let mut edited = action.clone();
        edited.expires = now() - 1;
        assert!(run(job(edited)).is_err());
        let mut action = action;
        action.expires = now() + 5_000;
        let mut edited = action.clone();
        edited.approval = ApprovalMode::Ask;
        assert!(run(job(edited)).is_err());
        create(&node.dir.join("execution.stop"), b"")?;
        assert!(run(job(action.clone())).is_err());
        fs::remove_file(node.dir.join("execution.stop"))?;
        assert!(!path.exists());
        let Answer::Result {
            result: ToolResult::Output { text, status, .. },
        } = run(job(action.clone()))?
        else {
            panic!()
        };
        assert_eq!(status, "exit 0", "{text}");
        assert_eq!(text.trim(), "hello 世界");
        assert!(path.is_file());
        assert!(run(job(action)).is_err());
        Ok(())
    }

    #[test]
    fn test_runners_pin_images_commands_and_workspace_without_host_access() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (original, mut action) = fixture(tmp.path(), "disabled")?;
        let path = original.dir.join("worker.json");
        let mut config: serde_json::Value = serde_json::from_slice(&read(&path)?)?;
        let image = format!("sha256:{}", "a".repeat(64));
        config["test"] = serde_json::json!(true);
        config["test_runners"] = serde_json::json!({"ci":{"image":image,"script":"npm test"}});
        let save = |config: &serde_json::Value| -> Result<Node> {
            fs::write(&path, serde_json::to_vec(config)?)?;
            Node::load(&original.dir, None)
        };
        let node = save(&config)?;
        assert!(node.tools.iter().any(|t| t == "runner:ci"));
        assert!(!node.tools.iter().any(|t| command_kind(t).is_some()));
        action.policy = node.revision.clone();
        action.tool = Tool::Test {
            argv: vec!["ci".into()],
        };
        let run = |job| node.run(job, &AtomicBool::default(), &stream::Stream::default());
        let review = |a| run(Job::Review { action: a });
        assert!(review(action.clone()).is_err());
        action.approval = ApprovalMode::Ask;
        let Answer::Review { review: expected } = review(action.clone())? else {
            panic!()
        };
        assert!(expected.detail.contains("npm test") && expected.detail.contains(&image));
        let mut forged = action.clone();
        forged.tool = Tool::Test {
            argv: vec!["other".into()],
        };
        assert!(review(forged).is_err());
        assert!(
            run(Job::Execute {
                action: action.clone(),
                review: None
            })
            .is_err()
        );
        fs::write(node.policy.workspace.join("new.js"), "changed")?;
        assert!(
            run(Job::Execute {
                action: action.clone(),
                review: Some(expected)
            })
            .is_err()
        );
        create(&node.dir.join("execution.stop"), b"")?;
        assert!(review(action).is_err());
        config["test_runners"]["ci"]["image"] = serde_json::json!("--privileged");
        assert!(save(&config).is_err());
        config["test_runners"]["ci"]["image"] = serde_json::json!("node:latest");
        assert!(save(&config).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires local Docker and a SYMBIOTE_TEST_IMAGE_ID for a Linux test image"]
    fn named_runner_executes_only_the_reviewed_copy() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (original, mut action) = fixture(tmp.path(), "disabled")?;
        let path = original.dir.join("worker.json");
        let mut config: serde_json::Value = serde_json::from_slice(&read(&path)?)?;
        let image = std::env::var("SYMBIOTE_TEST_IMAGE_ID")?;
        config["test"] = serde_json::json!(true);
        config["test_runners"] = serde_json::json!({"ci":{"image":image,
            "script":"set -e\ntest ! -e /sys/class/net/eth0\ntest ! -e .env\ntest -f app.rs\necho discarded > app.rs\nprintf 'success'"}});
        fs::write(&path, serde_json::to_vec(&config)?)?;
        let node = Node::load(&original.dir, None)?;
        let file = node.policy.workspace.join("app.rs");
        fs::write(&file, "original")?;
        fs::write(node.policy.workspace.join(".env"), "hidden")?;
        action.policy = node.revision.clone();
        action.tool = Tool::Test {
            argv: vec!["ci".into()],
        };
        action.approval = ApprovalMode::Ask;
        let run = |job| node.run(job, &AtomicBool::default(), &stream::Stream::default());
        let Answer::Review { review } = run(Job::Review {
            action: action.clone(),
        })?
        else {
            panic!()
        };
        let job = || Job::Execute {
            action: action.clone(),
            review: Some(review.clone()),
        };
        let Answer::Result {
            result: ToolResult::Output { status, text, .. },
        } = run(job())?
        else {
            panic!()
        };
        assert_eq!(status, "exit 0", "{text}");
        assert!(text.ends_with("success"));
        assert_eq!(fs::read_to_string(file)?, "original");
        assert!(run(job()).is_err());
        Ok(())
    }

    #[test]
    fn sandbox_review_pins_filtered_contents() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (node, mut action) = fixture(tmp.path(), "sandbox")?;
        action.tool = Tool::Sandbox {
            script: "cat example".into(),
        };
        let data = || node.worker.command_input(&action.tool);
        let copy = data()?;
        fs::write(node.policy.workspace.join(".env"), "excluded")?;
        fs::write(node.policy.workspace.join("credential.txt"), "excluded")?;
        assert_eq!(copy, data()?);
        let review = node.command_review(&action, copy.bytes())?;
        fs::write(node.policy.workspace.join("example"), "included")?;
        assert_ne!(review, node.command_review(&action, data()?.bytes())?);
        assert!(
            node.run(
                Job::Execute {
                    action,
                    review: Some(review)
                },
                &AtomicBool::default(),
                &stream::Stream::default()
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_current_live_lease_can_be_extended() {
        assert_eq!(LEASE, Duration::from_secs(2));
        assert_eq!(TICK, Duration::from_millis(250));
        let id = Uuid::new_v4();
        let lease = Lease::start(id);
        for _ in 0..12 {
            sleep(TICK).await;
            lease.renew(id);
            assert!(!lease.cancel.load(Ordering::Acquire));
        }
        let last = *lease.renewal.borrow();
        for _ in 0..7 {
            sleep(TICK).await;
            lease.renew(Uuid::new_v4());
        }
        tokio::task::yield_now().await;
        assert!(lease.cancel.load(Ordering::Acquire));
        lease.renew(id);
        assert_eq!(*lease.renewal.borrow(), last);
        let fresh = Lease::start(Uuid::new_v4());
        let cancelled = fresh.cancel.clone();
        drop(fresh);
        assert!(cancelled.load(Ordering::Acquire));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn presence_and_unrelated_renewals_cannot_keep_local_consent_alive() -> Result<()> {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let temp = tempfile::tempdir_in("/tmp")?;
        let state = private_dir(&temp.path().join("state"))?;
        let workspace = private_dir(&temp.path().join("work"))?;
        let path = workspace.join("example");
        fs::write(&path, "old\n")?;
        create(
            &state.join("worker.json"),
            &serde_json::to_vec(&serde_json::json!({
                "gateway":"100.64.0.42:9443", "fingerprint":"fixture", "worker":"desk",
                "workspace":workspace, "independent":true, "patch":true
            }))?,
        )?;
        let node = Arc::new(Node::load(&state, None)?);
        let action = Action {
            no_prompt: false,
            approval: ApprovalMode::Ask,
            worker: "desk".into(),
            actor: "ari".into(),
            client: "test".into(),
            segment: "lab".into(),
            session: Uuid::new_v4(),
            run: Uuid::new_v4(),
            call: Uuid::new_v4(),
            tool: Tool::Patch {
                path: "example".into(),
                before: "old".into(),
                after: "new".into(),
            },
            policy: node.revision.clone(),
            expires: now() + 30_000,
        };
        let mut turbo = action.clone();
        turbo.no_prompt = true;
        assert!(node.request(&turbo).is_err());
        let Decision::Approval(review) = node.worker.decide(&node.request(&action)?) else {
            bail!("expected a local review")
        };
        let id = Uuid::new_v4();
        let job = Box::new(Job::Execute {
            action,
            review: Some(review),
        });
        let (a, b) = tokio::io::duplex(MAX_FRAME);
        let mut host = WebSocketStream::from_raw_socket(a, Role::Server, ws_limits()).await;
        let worker = WebSocketStream::from_raw_socket(b, Role::Client, ws_limits()).await;
        let test = async {
            send(
                &mut host,
                &Packet::Start {
                    id,
                    job,
                    workspace: "desk".into(),
                },
            )
            .await?;
            timeout(LEASE, async {
                while !state.join("consent.sock").exists() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await?;
            send(&mut host, &Packet::Renew { id }).await?;
            let lost = Instant::now();
            loop {
                match receive(&mut host).await? {
                    Packet::Beat => {
                        send(&mut host, &Packet::Beat).await?;
                        send(&mut host, &Packet::Renew { id: Uuid::new_v4() }).await?;
                    }
                    Packet::Done {
                        id: done,
                        answer: Answer::Denied,
                    } if done == id => break,
                    _ => bail!("unexpected worker reply"),
                }
            }
            assert!((LEASE - TICK..LEASE).contains(&lost.elapsed()));
            assert!(!state.join("consent.sock").exists());
            assert_eq!(fs::read_to_string(path)?, "old\n");
            Ok(())
        };
        tokio::select! {
            result = serve(std::collections::HashMap::from([("desk".to_string(),node)]), worker, Cadence::default()) => result,
            result = timeout(LEASE * 2, test) => result?,
        }
    }

    #[test]
    fn count_once_across_interruptions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let private = private_dir(&tmp.path().join("state"))?;
        let dir = private.as_path();
        let call = Uuid::new_v4();
        let mut count = 0;
        assert!(matches!(lookup(dir, call)?, Answer::Absent));
        once(dir, call, || {
            count += 1;
            ToolResult::Applied
        })?;
        assert!(matches!(
            lookup(dir, call)?,
            Answer::Result {
                result: ToolResult::Applied
            }
        ));
        assert!(
            once(dir, call, || {
                count += 1;
                ToolResult::Applied
            })
            .is_err()
        );
        let other = Uuid::new_v4();
        create(&dir.join(other.to_string()), b"accepted")?;
        count += 1;
        assert!(matches!(lookup(dir, other)?, Answer::Unknown));
        assert!(
            once(dir, other, || {
                count += 1;
                ToolResult::Applied
            })
            .is_err()
        );
        assert_eq!(count, 2);
        Ok(())
    }
}
