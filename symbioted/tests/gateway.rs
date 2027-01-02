#![cfg(all(feature = "gateway", feature = "worker"))]
use std::io::BufReader;
mod common;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use symbioted::agent::{Mock, ModelRequest, Provider, Stream};
use symbioted::gateway::{self, WorkerLink};
use symbioted::metadata::{Access, Section, WorkerQuery};
use symbioted::protocol::*;
use symbioted::worker::Worker;

#[derive(Default)]
struct CountingMock(AtomicU32);

impl Provider for CountingMock {
    fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
        Mock::default().tools(worker)
    }
    fn stream(&self, request: &ModelRequest) -> Result<Stream> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Mock {
            delay: Duration::from_millis(5),
        }
        .stream(request)
    }
}

struct Client {
    socket: BufReader<common::Stream>,
    gateway: JoinHandle<Result<()>>,
    id: SessionId,
}

impl Client {
    fn open(dir: &Path, provider: Arc<CountingMock>, after: u64) -> Result<Self> {
        let (client, server) = common::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(5)))?;
        let state = dir.join("state");
        let workspace = dir.join("workspace");
        let worker = Worker::open(&workspace)?.with_metadata(Access::local_owner());
        let gateway = thread::spawn(move || {
            gateway::serve(
                server.try_clone()?,
                server,
                &workspace,
                &state,
                Some(WorkerLink {
                    endpoint: Arc::new(worker),
                    access: Access::local_owner(),
                }),
                provider,
            )
        });
        send(
            &client,
            &Command::Open {
                session: Selection::Latest,
                after,
            },
        )?;
        let mut socket = BufReader::new(client);
        let Some(Reply::Opened { session: id }) = receive(&mut socket)? else {
            panic!("expected open")
        };
        Ok(Self {
            socket,
            gateway,
            id,
        })
    }

    fn submit(&self, request: RequestId) -> Result<()> {
        send(
            self.socket.get_ref(),
            &Command::Submit {
                allow_delegation: false,
                approval_version: None,
                tool_call_limit: None,
                approval_timeout_seconds: None,
                session: self.id,
                request,
                text: "Find the failing test".into(),
            },
        )
    }

    fn next(&mut self) -> Result<Reply> {
        receive(&mut self.socket)?.context("unexpected end of stream")
    }

    fn close(self) -> Result<()> {
        drop(self.socket);
        self.gateway.join().unwrap()
    }
}

fn fixture() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace)?;
    std::fs::write(
        workspace.join("build.log"),
        include_str!("../../demo/build.log"),
    )?;
    Ok(dir)
}

#[test]
fn restart_from_cursor_is_exact_and_never_calls_model() -> Result<()> {
    let dir = fixture()?;
    let provider = Arc::new(CountingMock::default());
    let request = RequestId::random();
    let mut client = Client::open(dir.path(), provider.clone(), 0)?;
    let id = client.id;
    assert!(matches!(client.next()?, Reply::Ready));
    client.submit(request)?;
    client.submit(request)?;
    let mut events = vec![];
    let mut duplicates = vec![];
    loop {
        match client.next()? {
            Reply::Event(e) => {
                assert_eq!(e.sequence, events.len() as u64 + 1);
                let done = matches!(
                    e.kind,
                    EventKind::Finished {
                        reason: Finish::Complete,
                        ..
                    }
                );
                events.push(e);
                if done {
                    break;
                }
            }
            Reply::Duplicate { run } => duplicates.push(run),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(duplicates, [events[0].run]);
    client.close()?;
    assert_eq!(provider.0.load(Ordering::SeqCst), 3);
    std::fs::remove_file(dir.path().join("workspace/build.log"))?;
    let mut client = Client::open(dir.path(), provider.clone(), 2)?;
    assert_eq!(id, client.id);
    for expected in &events[2..] {
        let Reply::Event(e) = client.next()? else {
            panic!("missing event")
        };
        assert_eq!(*expected, e);
    }
    assert!(matches!(client.next()?, Reply::Ready));
    client.submit(request)?;
    assert!(matches!(client.next()?,Reply::Duplicate{run} if run == events[0].run));
    client.close()?;
    assert_eq!(provider.0.load(Ordering::SeqCst), 3);
    Ok(())
}

#[test]
fn cancel_persists_and_releases_the_session() -> Result<()> {
    let dir = fixture()?;
    let provider = Arc::new(CountingMock::default());
    let mut client = Client::open(dir.path(), provider.clone(), 0)?;
    assert!(matches!(client.next()?, Reply::Ready));
    client.submit(RequestId::random())?;
    let Reply::Event(start) = client.next()? else {
        panic!("missing start")
    };
    send(
        client.socket.get_ref(),
        &Command::Cancel {
            session: client.id,
            run: start.run,
        },
    )?;
    let end = loop {
        let Reply::Event(event) = client.next()? else {
            panic!("unexpected reply")
        };
        if let EventKind::Finished { reason, .. } = event.kind {
            assert_eq!(reason, Finish::Cancelled);
            break event;
        }
    };
    client.close()?;
    let mut client = Client::open(dir.path(), provider, end.sequence - 1)?;
    assert!(matches!(client.next()?,Reply::Event(e) if e == end));
    assert!(matches!(client.next()?, Reply::Ready));
    client.submit(RequestId::random())?;
    assert!(matches!(client.next()?,Reply::Event(e) if e.run != start.run));
    // Disconnect after acceptance. The gateway still commits the answer.
    client.close()?;
    let mut client = Client::open(dir.path(), Arc::default(), end.sequence)?;
    let mut finished = false;
    while let Reply::Event(e) = client.next()? {
        finished = matches!(
            e.kind,
            EventKind::Finished {
                reason: Finish::Complete,
                ..
            }
        );
    }
    assert!(finished);
    client.close()
}

#[test]
fn inspection_is_scoped_and_independent_of_chat() -> Result<()> {
    let dir = fixture()?;
    let provider = Arc::new(CountingMock::default());
    let workspace = dir.path().join("workspace");
    let state = dir.path().join("state");
    let gateway_access = Access::new("local", [Section::System, Section::Software]);
    let endpoint = Arc::new(
        Worker::open(&workspace)?
            .with_metadata(Access::new("local", [Section::Software, Section::Network])),
    );
    let inspect = |worker: &str, sections: Vec<Section>| -> Result<Reply> {
        let query = WorkerQuery {
            worker: worker.into(),
            sections: sections.into_iter().collect(),
        };
        let mut bytes = vec![];
        send(&mut bytes, &Command::Inspect { query })?;
        let mut output = vec![];
        gateway::serve(
            std::io::Cursor::new(bytes),
            &mut output,
            &workspace,
            &state,
            Some(WorkerLink {
                endpoint: endpoint.clone(),
                access: gateway_access.clone(),
            }),
            provider.clone(),
        )?;
        receive(&mut output.as_slice())?.context("expected reply")
    };
    for (id, sections) in [
        ("other", vec![Section::Software]),
        ("local", vec![]),
        ("local", vec![Section::Network]),
        ("local", vec![Section::System]),
        ("local", vec![Section::Software, Section::Tasks]),
    ] {
        assert!(matches!(inspect(id, sections)?, Reply::MetadataUnavailable));
    }
    let Reply::Metadata { report } = inspect("local", vec![Section::Software])? else {
        panic!("missing report")
    };
    let json = serde_json::to_value(report)?;
    assert_eq!(json.as_object().unwrap().len(), 3);
    assert!(json["software"]["worker_tools"].is_array());
    assert!(!state.exists());
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn metadata_does_not_consume_model_calls_or_event_numbers() -> Result<()> {
    let dir = fixture()?;
    let provider = Arc::new(CountingMock::default());
    let mut client = Client::open(dir.path(), provider.clone(), 0)?;
    assert!(matches!(client.next()?, Reply::Ready));
    send(
        client.socket.get_ref(),
        &Command::Inspect {
            query: WorkerQuery::local(),
        },
    )?;
    let Reply::Metadata { report } = client.next()? else {
        panic!("no worker report")
    };
    assert!(report.matches(&WorkerQuery::local()));
    assert!(report.sampled_at_unix_ms > 0);
    assert_eq!(report.system.unwrap().tool_calls, 0);
    assert!(report.tasks.unwrap().processes.len() <= 32);
    let network = report.network.unwrap();
    assert!(network.sample_ms > 0 && network.interfaces.len() <= 32);
    client.close()?;
    let mut client = Client::open(dir.path(), provider.clone(), 0)?;
    assert!(matches!(client.next()?, Reply::Ready));
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    client.submit(RequestId::random())?;
    assert!(matches!(client.next()?,Reply::Event(e) if e.sequence==1));
    client.close()
}
