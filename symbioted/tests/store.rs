#![cfg(feature = "gateway")]

use std::fs;

use symbioted::protocol::*;
use symbioted::store::{Store, Submission};

#[test]
fn duplicate_turn_restart_and_ordered_replay() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path().join("workspace");
    let state = tmp.path().join("state");
    fs::create_dir(&workspace)?;
    let mut store = Store::open(&state, &workspace, Selection::New)?;
    let session = store.id();
    assert!(Store::open(&state, &workspace, Selection::Id(session)).is_err());

    let request = RequestId::random();
    let Submission::Started(first) = store.submit(request, "hello".into())? else {
        panic!()
    };
    let run = first.run;
    assert!(matches!(store.submit(request,"hello".into())?,Submission::Duplicate(id) if id == run));
    assert!(matches!(
        store.submit(RequestId::random(), "another".into())?,
        Submission::Busy
    ));
    let second = store.append(
        run,
        EventKind::Delta {
            text: "welcome".into(),
        },
    )?;
    let third = store.append(
        run,
        EventKind::Finished {
            reason: Finish::Complete,
            usage: Usage::default(),
        },
    )?;
    assert!(
        store
            .append(
                run,
                EventKind::Delta {
                    text: "late".into()
                }
            )
            .is_err()
    );
    drop(store);

    let mut store = Store::open(&state, &workspace, Selection::Latest)?;
    assert_eq!(store.id(), session);
    assert!(matches!(store.submit(request,"hello".into())?,Submission::Duplicate(id) if id == run));
    let mut events = vec![first];
    store.replay(1, |e| {
        events.push(e);
        Ok(())
    })?;
    assert_eq!(
        events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(events[1..], [second, third]);
    store.replay(3, |_| panic!("unexpected event"))?;
    drop(store);
    let other = tmp.path().join("other");
    fs::create_dir(&other)?;
    assert!(Store::open(&state, &other, Selection::Id(session)).is_err());
    assert!(Store::open(&workspace.join("state"), &workspace, Selection::New).is_err());
    assert!(!workspace.join("state").exists());
    Ok(())
}

#[test]
fn crash_marks_interruption_without_resubmitting() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = tmp.path().join("state");
    let workspace = tmp.path().join("workspace");
    fs::create_dir(&workspace)?;
    let mut store = Store::open(&state, &workspace, Selection::New)?;
    let request = RequestId::random();
    store.submit(request, "hello".into())?;
    drop(store);
    let mut store = Store::open(&state, &workspace, Selection::Latest)?;
    let mut events = vec![];
    store.replay(1, |e| {
        events.push(e);
        Ok(())
    })?;
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0].kind,
        EventKind::Finished {
            reason: Finish::Interrupted,
            ..
        }
    ));
    assert!(matches!(
        store.submit(request, "hello".into())?,
        Submission::Duplicate(_)
    ));
    assert!(matches!(
        store.submit(RequestId::random(), "continue".into())?,
        Submission::Started(_)
    ));
    Ok(())
}

#[test]
fn protocol_rejects_unknown_versions_commands_and_extra_authority() {
    for invalid in [
        r#"{"version":2,"body":{"op":"open","session":"latest","after":0}}"#,
        r#"{"version":1,"body":{"op":"execute","argv":["whoami"]}}"#,
        r#"{"version":1,"body":{"op":"open","session":"latest","after":0,"admin":true}}"#,
    ] {
        assert!(receive::<Command>(&mut format!("{invalid}\n").as_bytes()).is_err());
    }
    assert!(receive::<Command>(&mut &vec![b' '; MAX_FRAME + 1][..]).is_err());
}
