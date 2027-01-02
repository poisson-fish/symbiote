//! One authenticated stream carries a single request, its observations, and
//! narrowly scoped reviews. Neither gateway reconnects a stream to retry work.
//! The source is a linked Live turn. The destination runs the ordinary agent
//! loop against a real local workspace and the independently resolved model.
use super::*;
use crate::shared::fleet::agents::{self, Grant, write};
use rusqlite::OptionalExtension;
use tokio::{
    io::AsyncWriteExt,
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_util::codec::{FramedRead, LinesCodec};

mod destination;
mod source;
pub(in crate::shared) use destination::serve;
pub(super) use destination::{Incoming, check_origin};
pub(super) use source::Mirror;

const HEARTBEAT: Duration = Duration::from_secs(2);
const STALE: Duration = Duration::from_secs(12);

// Only an explicit handoff may set these ceilings. A more permissive worker,
// account or provider at either end cannot expand a prior approval.
fn permitted(permissions: HandoffPermissions, name: &str) -> bool {
    match name {
        "list" | "read" | "search" | "grep" => true,
        "patch" | "create" | "edit_lines" => permissions.patch,
        "test" => permissions.test,
        "shell" | "powershell" => permissions.host,
        "range" => permissions.host || permissions.test,
        _ => false,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::shared) struct Start {
    session: SessionId,
    request: RequestId,
    source_run: RunId,
    parent: SessionId,
    parent_run: RunId,
    first: bool,
    provider: ProviderIdentity,
    config: HandoffConfig,
    tools: Vec<String>,
    disabled_runners: Vec<String>,
    allowance: agent::Allowance,
    timeout_seconds: u32,
    deadline_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Accepted {
        request: RequestId,
        binding: String,
    },
    Running,
    Event {
        event: EventKind,
    },
    Review {
        call: CallId,
        action: Tool,
        review: Review,
        expires: u64,
    },
    Verified {
        call: CallId,
    },
    Finished {
        reason: Finish,
        usage: Usage,
        unused: agent::Allowance,
    },
    Heartbeat,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Heartbeat,
    Refresh {
        call: CallId,
    },
    Decide {
        call: CallId,
        revision: String,
        approve: bool,
    },
}

impl Live {
    pub(super) fn forward(&self, event: EventKind) -> Result<()> {
        if let Some(incoming) = &self.incoming {
            incoming.send(Frame::Event { event })?;
        }
        Ok(())
    }

    pub(super) fn mark_running(&self) -> Result<()> {
        open(&self.dir)?.execute(
            "UPDATE agent_turns SET state='running' WHERE child_run=? AND state='queued'",
            [self.run.to_string()],
        )?;
        Ok(())
    }
}
