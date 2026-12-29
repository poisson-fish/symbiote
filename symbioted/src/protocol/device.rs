//! Explicit user operations, never part of model input or tool schemas.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Desktop {
    Capture,
    Click { x: u16, y: u16 },
}

#[cfg(any(feature = "gateway", feature = "client"))]
mod api {
    use super::*;
    use crate::protocol::SessionId;
    use uuid::Uuid;

    #[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    pub struct CopyFile {
        pub session: SessionId,
        pub source: String,
        pub path: String,
        pub destination: String,
        pub new_path: String,
    }

    #[derive(Debug, Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct Quote {
        pub request: CopyFile,
        pub call: Uuid,
        pub bytes: u64,
        pub source_revision: String,
        pub destination_revision: String,
        pub actor: String,
        pub segment: String,
        pub expires: u64,
    }

    #[derive(Deserialize, Serialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    pub enum DeviceCommand {
        Preview {
            request: CopyFile,
        },
        Decide {
            quote: Box<Quote>,
            approve: bool,
        },
        Desktop {
            worker: String,
            call: Uuid,
            request: Desktop,
        },
        Attend {
            call: Uuid,
        },
    }

    #[derive(Deserialize, Serialize)]
    #[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
    pub enum DeviceReply {
        Preview { quote: Box<Quote> },
        Screen { jpeg: String },
        Done,
    }
}
#[cfg(any(feature = "gateway", feature = "client"))]
pub use api::*;
