#![forbid(unsafe_code)]

mod inspector;
mod shared;
mod tui;

use std::env;
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{self, Stdio};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use symbioted::metadata::{Access, Section, WorkerQuery};
use symbioted::protocol::{self, Command, Reply, Selection, SessionId};

#[derive(Parser)]
#[command(
    version,
    about = "Run a standalone agent or connect to a private gateway"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Confirm this terminal in a browser, saving its own private credential.
    Pair(shared::Pair),
    /// Manage paired agent hosts and preferred models in a private directory.
    Hosts(shared::hosts::Options),
    /// Open a shared chat or list authorized devices and models.
    Shared(shared::Options),
    /// Set or remove access to a shared session you own.
    Share(shared::Share),
    /// Submit one PNG to a selected provider in an existing shared session.
    Image(shared::Image),
    /// Manage your prompt and review proposed preferences for this workspace.
    Prompt(shared::Prompt),
    /// Read one text file currently offered by your phone.
    PhoneFile(shared::PhoneFile),
    /// Request a time-limited interactive shell with local worker consent.
    Terminal(shared::Terminal),
    /// Review a one-time copy from a session into a second workspace.
    Transfer(shared::Transfer),
    /// Request one locally attended capture or click.
    Desktop(shared::Attend),
    /// Print a fresh worker report as JSON without opening a chat.
    Info {
        #[arg(long, default_value = ".")]
        workspace: PathBuf,
        /// Comma-separated system,gpus,network,software,tasks. Defaults to all.
        #[arg(long, value_delimiter = ',')]
        section: Vec<Section>,
    },
    /// Start a standalone chat or reopen one for this workspace and model.
    Local {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value = "mock")]
        provider: String,
        /// Owner-only JSON profile file for named providers.
        #[arg(long)]
        profiles: Option<PathBuf>,
        /// Open this saved chat for the workspace.
        #[arg(long)]
        session: Option<SessionId>,
        /// Start a fresh chat.
        #[arg(long, conflicts_with = "session")]
        new: bool,
        /// Private application directory outside the workspace.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    // Re-exec with the same linked gateway as symbioted. No PATH lookup or
    // separate daemon installation is needed for a standalone cargo run.
    #[command(hide = true)]
    Serve {
        workspace: PathBuf,
        state: PathBuf,
        provider: String,
        profiles: Option<PathBuf>,
    },
}

#[cfg(unix)]
fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .context("set --state-dir or HOME")?;
    Ok(base.join("symbiote"))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Action::Hosts(options) => shared::hosts::run(options),
        Action::Share(share) => shared::share(share),
        Action::Image(opts) => shared::image(opts),
        Action::PhoneFile(opts) => shared::phone_file(opts),
        Action::Terminal(opts) => shared::terminal(opts),
        Action::Prompt(opts) => shared::prompt(opts),
        Action::Transfer(opts) => shared::transfer(opts),
        Action::Desktop(opts) => shared::desktop(opts),
        Action::Pair(pair) => shared::pair(pair),
        Action::Shared(options) => shared::run(options).context(
            "Shared session unavailable. For separate offline work use symbiote local --workspace PATH"
        ),
        other=>local(other),
    }
}
#[cfg(windows)]
fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("set --state-dir or LOCALAPPDATA")?;
    Ok(base.join("Symbiote"))
}

fn workspace_path(path: PathBuf) -> Result<PathBuf> {
    #[cfg(unix)]
    return path.canonicalize().context("cannot open workspace");
    // Let the worker inspect every original ancestor for reparse points.
    #[cfg(windows)]
    Ok(std::path::absolute(path)?)
}

fn local(action: Action) -> Result<()> {
    let (workspace, state, first, provider, profiles) = match action {
        Action::Serve {
            workspace,
            state,
            provider,
            profiles,
        } => {
            return symbioted::gateway::configured(
                &workspace,
                &state,
                Access::local_owner(),
                &provider,
                profiles.as_deref(),
            );
        }
        Action::Info { workspace, section } => {
            let mut query = WorkerQuery::local();
            if !section.is_empty() {
                query.sections = section.into_iter().collect();
            }
            (
                workspace_path(workspace)?,
                env::temp_dir(),
                Command::Inspect { query },
                "mock".to_owned(),
                None,
            )
        }
        Action::Local {
            workspace,
            session,
            new,
            state_dir: custom,
            provider,
            profiles,
        } => {
            let selection = if new {
                Selection::New
            } else {
                session.map_or(Selection::Latest, Selection::Id)
            };
            let state = match custom {
                Some(path) => env::current_dir()?.join(path),
                None => state_dir()?,
            };
            (
                workspace_path(workspace)?,
                state,
                Command::Open {
                    session: selection,
                    after: 0,
                },
                provider,
                profiles
                    .map(|p| env::current_dir().map(|dir| dir.join(p)))
                    .transpose()?,
            )
        }
        _ => unreachable!(),
    };
    // Only this client and the child inherit an endpoint. No socket path,
    // listener, registration service or ambient credential is involved.
    #[cfg(unix)]
    let (mut client, gateway) = UnixStream::pair()?;
    #[cfg(unix)]
    let (stdin, stdout) = (
        Stdio::from(OwnedFd::from(gateway.try_clone()?)),
        Stdio::from(OwnedFd::from(gateway)),
    );
    #[cfg(windows)]
    let (stdin, stdout) = (Stdio::piped(), Stdio::piped());
    let child = process::Command::new(env::current_exe()?)
        .arg("serve")
        .arg(&workspace)
        .arg(state)
        .arg(provider)
        .args(profiles)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()?;
    #[cfg(windows)]
    let mut child = child;
    #[cfg(windows)]
    let mut client = child.stdin.take().context("gateway input unavailable")?;
    let result = (|| {
        protocol::send(&mut client, &first)?;
        #[cfg(unix)]
        let mut reader = BufReader::new(client.try_clone()?);
        #[cfg(windows)]
        let mut reader = BufReader::new(child.stdout.take().context("gateway output unavailable")?);
        match (first, protocol::receive(&mut reader)?) {
            (Command::Open { .. }, Some(Reply::Opened { session })) => {
                tui::run(&client, reader, &workspace, session, None)
            }
            (Command::Inspect { query }, Some(Reply::Metadata { report }))
                if report.matches(&query) =>
            {
                serde_json::to_writer_pretty(std::io::stdout().lock(), &report)?;
                println!();
                Ok(())
            }
            (_, Some(Reply::MetadataUnavailable)) => bail!("worker information unavailable"),
            _ => bail!("unexpected local gateway reply"),
        }
    })();
    #[cfg(unix)]
    let _ = client.shutdown(Shutdown::Both);
    #[cfg(windows)]
    drop(client);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "gateway stopped: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    result
}
