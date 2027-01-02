//! One private client connection owns one session. A single writer orders
//! commands and agent progress, commits events, then forwards them to the UI.
use crate::protocol::{CallId, Decision, Permit, Review, ToolRequest};
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::agent::{self, Mock, Provider};
use crate::metadata::{Access, Endpoint, WorkerQuery};
use crate::protocol::{self, Command, EventKind, Finish, MAX_PROMPT, Reply, RunId, Usage};
use crate::store::{Store, Submission};

/// Connection-scoped access supplied by the gateway, independent of the
/// worker's own inspection policy.
#[derive(Clone)]
pub struct WorkerLink {
    pub endpoint: Arc<dyn Endpoint>,
    pub access: Access,
}

fn inspect(link: Option<&WorkerLink>, query: &WorkerQuery) -> Reply {
    let Some(link) = link.filter(|w| w.access.allows(query)) else {
        return Reply::MetadataUnavailable;
    };
    let Some(report) = link.endpoint.inspect(query).filter(|r| r.matches(query)) else {
        return Reply::MetadataUnavailable;
    };
    let reply = Reply::Metadata {
        report: Box::new(report),
    };
    if protocol::send(std::io::sink(), &reply).is_err() {
        return Reply::MetadataUnavailable;
    }
    reply
}

struct Proposal {
    run: RunId,
    call: CallId,
    request: ToolRequest,
    review: Review,
    expires: Option<Instant>,
    reply: mpsc::Sender<Option<Permit>>,
}

impl Proposal {
    fn resolve(self, store: &Store, decision: &str) -> Result<()> {
        let choice = if self.expires.is_some_and(|end| Instant::now() >= end) {
            "expired"
        } else {
            decision
        };
        let granted = store.decide(self.run, self.call, choice)?;
        let permit = if granted {
            Some(Permit {
                request: self.request,
                review: self.review,
                expires: Instant::now() + Duration::from_secs(60),
            })
        } else {
            None
        };
        let _ = self.reply.send(permit);
        Ok(())
    }
}

enum Message {
    Denied {
        run: RunId,
        call: CallId,
        request: ToolRequest,
        independent: bool,
    },
    Propose(Proposal),
    Command(Command),
    Progress(EventKind),
    Inspection(Reply),
    Disconnected,
}

struct Turn {
    approval_timeout_seconds: u32,
    tool_call_limit: u32,
    run: RunId,
    cancel: Arc<AtomicBool>,
    provider: Arc<dyn Provider>,
    tools: WorkerLink,
    prior: agent::History,
    progress: mpsc::SyncSender<Message>,
}

impl Turn {
    fn request(
        &self,
        call: CallId,
        request: ToolRequest,
        decision: Decision,
    ) -> Result<Option<Permit>> {
        let review = match decision {
            Decision::Approval(review) => review,
            other => {
                self.progress.send(Message::Denied {
                    run: self.run,
                    call,
                    request,
                    independent: matches!(other, Decision::Independent),
                })?;
                return Ok(None);
            }
        };
        let (reply, decision) = mpsc::channel();
        let expires = (self.approval_timeout_seconds != 0)
            .then(|| Instant::now() + Duration::from_secs(self.approval_timeout_seconds.into()));
        self.progress.send(Message::Propose(Proposal {
            run: self.run,
            call,
            request,
            review,
            expires,
            reply,
        }))?;
        Ok(decision.recv()?)
    }

    fn start(self, text: String) {
        thread::spawn(move || {
            let start = Instant::now();
            let mut usage = Usage::default();
            let mut agent = agent::Run {
                tool_call_limit: self.tool_call_limit,
                provider: self.provider.as_ref(),
                worker: self.tools.endpoint.as_ref(),
                cancel: &self.cancel,
                history: &self.prior,
                usage: &mut usage,
            };
            let send = |kind| -> Result<()> { Ok(self.progress.send(Message::Progress(kind))?) };
            // Also release the session if a provider thread panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                agent.execute_local(
                    text,
                    send,
                    |sections, _| {
                        let query = self.tools.access.query(sections)?;
                        let report = self.tools.endpoint.inspect(&query)?;
                        agent::WorkerContext::new(query, &report)
                    },
                    |call, request, decision, _| self.request(call, request, decision),
                )
            }));
            let reason = match result {
                Ok(Ok(reason)) => reason,
                _ => {
                    let message =
                        "Model request failed, timed out or returned an invalid stream.".to_owned();
                    let _ = send(EventKind::Notice { message });
                    Finish::Failed
                }
            };
            usage.elapsed_ms = start.elapsed().as_millis() as u64;
            let _ = send(EventKind::Finished { reason, usage });
        });
    }
}

pub fn local(workspace: &Path, state: &Path, access: Access) -> Result<()> {
    configured(workspace, state, access, "mock", None)
}

pub fn configured(
    workspace: &Path,
    state: &Path,
    access: Access,
    name: &str,
    path: Option<&Path>,
) -> Result<()> {
    let provider: Arc<dyn Provider> = if name == "mock" {
        Arc::new(Mock {
            delay: Duration::from_millis(25),
        })
    } else {
        let path =
            path.ok_or_else(|| anyhow::anyhow!("named providers require --profiles FILE"))?;
        Arc::new(agent::profile::ChatCompletions::load(
            path, name, workspace,
        )?)
    };
    #[cfg(feature = "worker")]
    let worker = Some(WorkerLink {
        endpoint: Arc::new(
            crate::worker::Worker::open(workspace)?.with_metadata(Access::local_owner()),
        ),
        access,
    });
    #[cfg(not(feature = "worker"))]
    let worker = {
        let _ = access;
        None
    };
    serve(
        std::io::stdin(),
        std::io::stdout(),
        workspace,
        state,
        worker,
        provider,
    )
}

fn reject(message: &str) -> Reply {
    Reply::Error {
        message: message.into(),
    }
}

pub fn serve(
    input: impl Read + Send + 'static,
    mut output: impl Write,
    workspace: &Path,
    state: &Path,
    worker: Option<WorkerLink>,
    provider: Arc<dyn Provider>,
) -> Result<()> {
    let mut reader = BufReader::new(input);
    // A one-shot inspection neither opens a chat nor touches its database.
    let (session, after) = match protocol::receive(&mut reader)? {
        Some(Command::Open { session, after }) => (session, after),
        Some(Command::Inspect { query }) => {
            return protocol::send(&mut output, &inspect(worker.as_ref(), &query));
        }
        _ => bail!("expected open or inspect command"),
    };
    let mut store = Store::open_scoped(state, workspace, session, provider.scope())?;
    let id = store.id();
    protocol::send(&mut output, &Reply::Opened { session: id })?;
    if let Some(label) = provider.label() {
        protocol::send(
            &mut output,
            &Reply::Destination {
                label: label.into(),
                history_only: false,
            },
        )?;
    }
    let mut history = agent::History::default();
    store.replay(0, |event| {
        history.observe(&event);
        if event.sequence > after {
            protocol::send(&mut output, &Reply::Event(event))?;
        }
        Ok(())
    })?;
    store.recover_history(&mut history)?;
    protocol::send(&mut output, &Reply::Ready)?;

    let (tx, rx) = mpsc::sync_channel(16);
    let incoming = tx.clone();
    thread::spawn(move || {
        while let Ok(Some(command)) = protocol::receive(&mut reader) {
            if incoming.send(Message::Command(command)).is_err() {
                return;
            }
        }
        let _ = incoming.send(Message::Disconnected);
    });

    let mut connected = true;
    let mut inspecting = false;
    let mut active: Option<(RunId, Arc<AtomicBool>)> = None;
    let mut pending: Option<Proposal> = None;
    while connected || active.is_some() {
        let message = if let Some(proposal) = pending.as_ref() {
            if !connected || proposal.expires.is_some_and(|end| Instant::now() >= end) {
                pending
                    .take()
                    .unwrap()
                    .resolve(&store, if connected { "expired" } else { "disconnected" })?;
                continue;
            }
            if let Some(end) = proposal.expires {
                match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                    Ok(message) => message,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(e) => return Err(e.into()),
                }
            } else {
                rx.recv()?
            }
        } else {
            rx.recv()?
        };
        let reply = match message {
            Message::Denied {
                run,
                call,
                request,
                independent,
            } => {
                store.policy_denial(run, call, &request, independent)?;
                continue;
            }
            Message::Propose(proposal) => {
                let expires_ms = proposal
                    .expires
                    .map_or(protocol::NO_APPROVAL_DEADLINE, |end| {
                        crate::store::now_ms()
                            + end.saturating_duration_since(Instant::now()).as_millis() as u64
                    });
                store.propose(
                    proposal.run,
                    proposal.call,
                    &proposal.request,
                    &proposal.review,
                    expires_ms,
                )?;
                if !connected
                    || !active
                        .as_ref()
                        .is_some_and(|(run, c)| *run == proposal.run && !c.load(Ordering::Acquire))
                {
                    proposal.resolve(&store, "cancelled")?;
                    continue;
                }
                let reply = Reply::Approval {
                    session: id,
                    run: proposal.run,
                    call: proposal.call,
                    action: proposal.request.action.clone(),
                    review: proposal.review.clone(),
                    handoff: None,
                    expires_ms,
                };
                pending = Some(proposal);
                reply
            }
            Message::Command(Command::Decide {
                session,
                run,
                call,
                approve,
                handoff: None,
            }) if session == id => {
                if pending
                    .as_ref()
                    .is_some_and(|p| p.run == run && p.call == call)
                {
                    pending
                        .take()
                        .unwrap()
                        .resolve(&store, if approve { "approved" } else { "denied" })?;
                    continue;
                }
                reject("unknown, expired or consumed approval")
            }
            Message::Disconnected => {
                connected = false;
                continue;
            }
            Message::Command(Command::Inspect { query }) => {
                if inspecting {
                    Reply::MetadataUnavailable
                } else {
                    // Never block progress or cancellation on a system probe.
                    inspecting = true;
                    let outbound = tx.clone();
                    let link = worker.clone();
                    thread::spawn(move || {
                        let reply = inspect(link.as_ref(), &query);
                        let _ = outbound.send(Message::Inspection(reply));
                    });
                    continue;
                }
            }
            Message::Inspection(reply) => {
                inspecting = false;
                reply
            }
            Message::Command(Command::Submit {
                allow_delegation: false,
                approval_version: None,
                approval_timeout_seconds,
                tool_call_limit,
                session,
                request,
                text,
            }) if session == id => {
                let Some(tools) = worker.clone() else {
                    protocol::send(&mut output, &reject("no worker configured"))?;
                    continue;
                };
                if text.trim().is_empty() || text.len() > MAX_PROMPT {
                    protocol::send(&mut output, &reject("invalid prompt"))?;
                    continue;
                }
                match store.submit(request, text.clone())? {
                    Submission::Busy => reject("session busy"),
                    Submission::Duplicate(run) => Reply::Duplicate { run },
                    Submission::Started(event) => {
                        let cancel = Arc::new(AtomicBool::new(false));
                        active = Some((event.run, cancel.clone()));
                        Turn {
                            tool_call_limit: tool_call_limit.unwrap_or_else(
                                crate::shared::approval_profiles::default_tool_call_limit,
                            ),
                            approval_timeout_seconds: approval_timeout_seconds.unwrap_or_else(
                                crate::shared::approval_profiles::default_approval_seconds,
                            ),
                            run: event.run,
                            cancel,
                            provider: provider.clone(),
                            tools,
                            prior: history.clone(),
                            progress: tx.clone(),
                        }
                        .start(text);
                        history.observe(&event);
                        Reply::Event(event)
                    }
                }
            }
            Message::Command(Command::Cancel { session, run }) if session == id => {
                if let Some((current, flag)) = &active
                    && *current == run
                {
                    flag.store(true, Ordering::Release);
                    if let Some(proposal) = pending.take() {
                        proposal.resolve(&store, "cancelled")?;
                    }
                    continue;
                }
                reject("run is not active")
            }
            Message::Command(_) => reject("unexpected command or session"),
            Message::Progress(kind) => {
                let Some((run, _)) = active.as_ref() else {
                    bail!("missing run")
                };
                let event = store.append(*run, kind)?;
                history.observe(&event);
                if matches!(event.kind, EventKind::Finished { .. }) {
                    store.recover_history(&mut history)?;
                    active = None;
                }
                Reply::Event(event)
            }
        };
        // A closed UI must not lose the remainder of an accepted turn.
        if connected && protocol::send(&mut output, &reply).is_err() {
            connected = false;
        }
    }
    Ok(())
}
