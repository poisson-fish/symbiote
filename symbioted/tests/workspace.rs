#![cfg(feature = "worker")]
use std::fs;
#[cfg(unix)]
use std::os::unix::{fs::symlink, net::UnixListener};

use symbioted::protocol::{MAX_PREVIEW, Tool, ToolRequest, ToolResult, Tools, WORKSPACE};
use symbioted::worker::Worker;

fn run(worker: &Worker, action: Tool) -> ToolResult {
    worker.execute(&ToolRequest {
        workspace: WORKSPACE.into(),
        action,
    })
}

fn read(path: &str) -> Tool {
    Tool::Read {
        path: path.into(),
        start: 1,
        count: 3,
    }
}

#[cfg(unix)]
#[test]
fn policy_applies_to_every_component_and_operation() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("workspace");
    let sibling = tmp.path().join("private");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir(&sibling)?;
    fs::write(root.join("src/ok"), "hello\nworld")?;
    fs::write(sibling.join("value"), "outside-secret")?;
    symlink(&sibling, root.join("linked"))?;
    symlink(sibling.join("value"), root.join("file-link"))?;
    fs::hard_link(sibling.join("value"), root.join("alias"))?;
    fs::write(root.join(".env"), "protected")?;
    fs::write(root.join("account.PEM"), "protected")?;
    fs::create_dir(root.join(".git"))?;
    fs::write(root.join(".git/config"), "protected")?;
    let _socket = UnixListener::bind(root.join("socket"))?;
    assert!(
        std::process::Command::new("mkfifo")
            .arg(root.join("fifo"))
            .status()?
            .success()
    );
    let worker = Worker::open(&root)?;
    let allowed = run(&worker, read("src/ok"));
    assert!(matches!(allowed, ToolResult::Read {lines,..} if lines[1].text == "world"));
    let list = run(&worker, Tool::List { path: ".".into() });
    assert_eq!(
        list,
        ToolResult::List {
            entries: vec!["src/".into()],
            truncated: false
        }
    );
    for path in [
        sibling.join("value").to_str().unwrap(),
        "../private/value",
        "src/../../private/value",
        "linked/value",
        "file-link",
        "alias",
        ".env",
        "account.PEM",
        ".git/config",
        "socket",
        "fifo",
        "src//ok",
    ] {
        for action in [
            read(path),
            Tool::Search {
                path: path.into(),
                query: "secret".into(),
            },
            Tool::List { path: path.into() },
        ] {
            assert_eq!(run(&worker, action), ToolResult::Denied, "{path}");
        }
    }
    assert_eq!(
        worker.execute(&ToolRequest {
            workspace: "other".into(),
            action: read("src/ok")
        }),
        ToolResult::Denied
    );
    // Replacing the path the owner originally granted does not redirect the handle.
    fs::rename(&root, tmp.path().join("previous"))?;
    symlink(sibling, &root)?;
    assert_eq!(run(&worker, read("value")), ToolResult::Denied);
    assert!(matches!(
        run(&worker, read("src/ok")),
        ToolResult::Read { .. }
    ));
    Ok(())
}

#[test]
fn bounds_include_escaped_json() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    fs::write(
        tmp.path().join("log"),
        format!("FAILED{}\n", "\0".repeat(500)).repeat(100),
    )?;
    for i in 0..200 {
        fs::write(tmp.path().join(format!("entry-number-{i:03}")), "")?;
    }
    let worker = Worker::open(tmp.path())?;
    for tool in [
        read("log"),
        Tool::List { path: ".".into() },
        Tool::Search {
            path: "log".into(),
            query: "FAILED".into(),
        },
    ] {
        let result = run(&worker, tool);
        assert_eq!(serde_json::to_value(&result)?["truncated"], true);
        assert!(serde_json::to_vec(&result)?.len() <= MAX_PREVIEW);
    }
    Ok(())
}

#[test]
fn range_stops_at_requested_lines_and_search_stops_at_scan_limit() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("log");
    fs::write(&path, b"first\nsecond\n\xff")?;
    let worker = Worker::open(tmp.path())?;
    let result = run(
        &worker,
        Tool::Read {
            path: "log".into(),
            start: 2,
            count: 1,
        },
    );
    assert!(
        matches!(result, ToolResult::Read{lines,truncated:false,..} if lines.len()==1 && lines[0].text=="second" && lines[0].number==2)
    );
    let mut data = vec![b'x'; 8 * 1024 * 1024];
    data.extend_from_slice(b"FAILED\n");
    fs::write(path, data)?;
    let result = run(
        &worker,
        Tool::Search {
            path: "log".into(),
            query: "FAILED".into(),
        },
    );
    assert_eq!(
        result,
        ToolResult::Search {
            hit: None,
            truncated: true
        }
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn reject_junctions_aliases_and_side_effects() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir(&outside)?;
    fs::write(root.join("src/ok"), "allowed")?;
    fs::write(outside.join("value"), "protected")?;
    fs::hard_link(outside.join("value"), root.join("alias"))?;
    let link = root.join("junction");
    assert!(
        std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()?
            .success()
    );
    assert!(Worker::open(&link).is_err());
    let worker = Worker::open(&root)?;
    assert!(matches!(
        run(&worker, read("src/ok")),
        ToolResult::Read { .. }
    ));
    for path in [
        "junction/value",
        "alias",
        "src/ok:stream",
        "../outside/value",
        "src/ok.",
        r"src\ok",
    ] {
        assert_eq!(run(&worker, read(path)), ToolResult::Denied);
    }
    assert_eq!(
        run(&worker, Tool::List { path: ".".into() }),
        ToolResult::List {
            entries: vec!["src/".into()],
            truncated: false
        }
    );
    assert!(!worker.supports(symbioted::protocol::Effect::Write));
    assert!(!worker.supports(symbioted::protocol::Effect::Execute));
    Ok(())
}
