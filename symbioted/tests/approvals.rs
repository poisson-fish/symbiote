#![cfg(feature = "gateway")]
use anyhow::{Context, Result};
use std::io::BufReader;
mod common;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use symbioted::agent::{Chunk, Limits, ModelRequest, Provider, Stream};
use symbioted::gateway::{self, WorkerLink};
use symbioted::metadata::{Access, Endpoint, Report, WorkerQuery};
use symbioted::protocol::*;

struct Fake {
    revision: AtomicU32,
    calls: AtomicU32,
    independent: bool,
}

impl Fake {
    fn review(&self) -> Review {
        Review {
            revision: self.revision.load(Ordering::SeqCst).to_string(),
            policy: "test-policy".into(),
            detail: "replace red with blue".into(),
        }
    }
}
impl Tools for Fake {
    fn execute(&self, _: &ToolRequest) -> ToolResult {
        panic!("bypassed approval")
    }
    fn decide(&self, _: &ToolRequest) -> Decision {
        if self.independent {
            Decision::Independent
        } else {
            Decision::Approval(self.review())
        }
    }
    fn approved(&self, permit: Permit, cancel: &AtomicBool, _: Instant) -> ToolResult {
        if !permit.valid(&self.review(), cancel) {
            return ToolResult::Denied;
        }
        assert_eq!(permit.request().action.path(), "sample");
        self.calls.fetch_add(1, Ordering::SeqCst);
        ToolResult::Applied
    }
}
impl Endpoint for Fake {
    fn inspect(&self, _: &WorkerQuery) -> Option<Report> {
        None
    }
}

struct Propose;
impl Provider for Propose {
    fn tools(&self, _: &dyn Tools) -> Vec<&'static str> {
        vec!["patch"]
    }
    fn limits(&self) -> Limits {
        Limits {
            seconds: 1,
            ..Default::default()
        }
    }
    fn stream(&self, r: &ModelRequest) -> Result<Stream> {
        let first = if r.observations.is_empty() {
            Chunk::ToolJson(
                r#"{"tool":"patch","path":"sample","before":"red","after":"blue"}"#.into(),
            )
        } else {
            Chunk::Text("done".into())
        };
        Ok(Box::new([Ok(first), Ok(Chunk::Stop)].into_iter()))
    }
}

#[derive(PartialEq, Debug)]
enum Mode {
    ApproveTwice,
    Deny,
    Changed,
    Timeout,
    Independent,
    Disconnect,
}

#[test]
fn consent_is_one_use_and_fails_closed() -> Result<()> {
    for mode in [
        Mode::ApproveTwice,
        Mode::Deny,
        Mode::Changed,
        Mode::Timeout,
        Mode::Independent,
        Mode::Disconnect,
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("work");
        let state = tmp.path().join("state");
        std::fs::create_dir(&root)?;
        let fake = Arc::new(Fake {
            revision: AtomicU32::new(1),
            calls: AtomicU32::new(0),
            independent: mode == Mode::Independent,
        });
        let worker = WorkerLink {
            endpoint: fake.clone(),
            access: Access::default(),
        };
        let (client, server) = common::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(4)))?;
        let gateway = thread::spawn(move || {
            gateway::serve(
                server.try_clone()?,
                server,
                &root,
                &state,
                Some(worker),
                Arc::new(Propose),
            )
        });
        let mut reader = BufReader::new(client);
        send(
            reader.get_ref(),
            &Command::Open {
                session: Selection::New,
                after: 0,
            },
        )?;
        let Some(Reply::Opened { session }) = receive(&mut reader)? else {
            panic!()
        };
        assert!(matches!(receive(&mut reader)?, Some(Reply::Ready)));
        send(
            reader.get_ref(),
            &Command::Submit {
                allow_delegation: false,
                approval_version: None,
                tool_call_limit: None,
                approval_timeout_seconds: (mode == Mode::Timeout).then_some(1),
                session,
                request: RequestId::random(),
                text: "run".into(),
            },
        )?;
        let mut reviewed = false;
        let mut finished = false;
        let mut rejected = false;
        while !finished || (mode == Mode::ApproveTwice && !rejected) {
            match receive(&mut reader)?.context("missing event")? {
                Reply::Approval { run, call, .. } => {
                    assert!(!reviewed);
                    reviewed = true;
                    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
                    if mode == Mode::Disconnect {
                        break;
                    }
                    if mode == Mode::Timeout {
                        continue;
                    }
                    if mode == Mode::Changed {
                        fake.revision.store(2, Ordering::SeqCst);
                    }
                    let decide = Command::Decide {
                        session,
                        run,
                        call,
                        approve: mode != Mode::Deny,
                        handoff: None,
                    };
                    if mode == Mode::ApproveTwice {
                        let barrier = Barrier::new(2);
                        let socket = reader.get_ref();
                        thread::scope(|scope| {
                            for _ in 0..2 {
                                scope.spawn(|| {
                                    barrier.wait();
                                    send(socket, &decide).unwrap();
                                });
                            }
                        });
                    } else {
                        send(reader.get_ref(), &decide)?;
                    }
                }
                Reply::Error { .. } => rejected = true,
                Reply::Event(event) => {
                    if let EventKind::Finished { reason, .. } = event.kind {
                        assert_eq!(
                            reason,
                            if mode == Mode::ApproveTwice {
                                Finish::Complete
                            } else {
                                Finish::Paused
                            }
                        );
                        finished = true;
                    }
                }
                other => panic!("unexpected reply {other:?}"),
            }
        }
        drop(reader);
        gateway.join().unwrap()?;
        assert_eq!(reviewed, mode != Mode::Independent);
        assert_eq!(
            fake.calls.load(Ordering::SeqCst),
            u32::from(mode == Mode::ApproveTwice),
            "{mode:?}"
        );
    }
    Ok(())
}
