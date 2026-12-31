#![forbid(unsafe_code)]
use anyhow::Result;
#[cfg(any(feature = "gateway", feature = "worker"))]
use symbioted::metadata::{Access, LOCAL_WORKER, Section};

#[cfg(any(feature = "gateway", feature = "worker"))]
fn access_arg(raw: &std::ffi::OsStr) -> Result<Access> {
    let sections = raw
        .to_string_lossy()
        .split(',')
        .map(str::parse::<Section>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(anyhow::Error::msg)?;
    Ok(Access::new(LOCAL_WORKER, sections))
}

#[cfg(feature = "worker")]
fn run_worker(path: &std::path::Path, access: Access) -> Result<()> {
    use symbioted::metadata::{Endpoint, WorkerQuery};
    use symbioted::protocol::{self, Tools};
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Request {
        Tool(protocol::ToolRequest),
        Inspect(WorkerQuery),
    }
    let worker = symbioted::worker::Worker::open(path)?.with_metadata(access);
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    while let Some(request) = protocol::receive(&mut input)? {
        match request {
            Request::Tool(r) => protocol::send(&mut output, &worker.execute(&r))?,
            Request::Inspect(q) => protocol::send(&mut output, &worker.inspect(&q))?,
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(feature = "gateway")]
        [cmd, rest @ ..] if cmd == "up" => symbioted::shared::up(rest),
        #[cfg(any(
            feature = "gateway",
            feature = "remote-worker",
            feature = "remote-provider"
        ))]
        [cmd, rest @ ..] if cmd == "shared" => symbioted::shared::cli(rest),
        #[cfg(feature = "provider")]
        [cmd, flag, name, file, path]
            if cmd == "provider" && flag == "--profile" && file == "--profiles" =>
        {
            symbioted::agent::provider::serve(
                path.as_ref(),
                name.to_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid profile name"))?,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )
        }
        #[cfg(feature = "worker")]
        [cmd, workspace] if cmd == "worker" => run_worker(workspace.as_ref(), Access::default()),
        #[cfg(feature = "worker")]
        [cmd, workspace, flag, sections] if cmd == "worker" && flag == "--metadata" => {
            run_worker(workspace.as_ref(), access_arg(sections)?)
        }
        #[cfg(feature = "gateway")]
        [cmd, workspace, state] if cmd == "gateway" => {
            symbioted::gateway::local(workspace.as_ref(), state.as_ref(), Access::default())
        }
        #[cfg(feature = "gateway")]
        [cmd, workspace, state, flag, sections] if cmd == "gateway" && flag == "--metadata" => {
            symbioted::gateway::local(workspace.as_ref(), state.as_ref(), access_arg(sections)?)
        }
        #[cfg(feature = "gateway")]
        [cmd, workspace, state, flag, name, file, path, rest @ ..]
            if cmd == "gateway" && flag == "--provider" && file == "--profiles" =>
        {
            let access = match rest {
                [] => Access::default(),
                [option, sections] if option == "--metadata" => access_arg(sections)?,
                _ => anyhow::bail!("expected --metadata SECTIONS"),
            };
            symbioted::gateway::configured(
                workspace.as_ref(),
                state.as_ref(),
                access,
                name.to_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid profile name"))?,
                Some(path.as_ref()),
            )
        }
        _ => anyhow::bail!(
            "expected `up [STATE_DIR] [--root DIR]`, `shared ...`, `worker WORKSPACE`, `gateway WORKSPACE STATE_DIR` or `provider --profile NAME --profiles FILE`"
        ),
    }
}
