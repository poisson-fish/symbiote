//! Worker diagnostics. The optional model projection lives in agent/context.rs.
//! A request never carries the caller's grants.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const LOCAL_WORKER: &str = "local";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    System,
    Gpus,
    Software,
    Network,
    Tasks,
}

pub const ALL: [Section; 5] = [
    Section::System,
    Section::Gpus,
    Section::Software,
    Section::Network,
    Section::Tasks,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerQuery {
    pub worker: String,
    pub sections: BTreeSet<Section>,
}

impl WorkerQuery {
    pub fn local() -> Self {
        Self {
            worker: LOCAL_WORKER.into(),
            sections: ALL.into_iter().collect(),
        }
    }
}

/// Issued independently by the gateway and by worker policy. Never deserialized.
#[derive(Default, Clone)]
pub struct Access {
    worker: String,
    sections: BTreeSet<Section>,
}

impl Access {
    #[cfg(feature = "gateway")]
    pub(crate) fn query(&self, requested: &[Section]) -> Option<WorkerQuery> {
        let query = WorkerQuery {
            worker: self.worker.clone(),
            sections: requested
                .iter()
                .copied()
                .filter(|s| self.sections.contains(s))
                .collect(),
        };
        self.allows(&query).then_some(query)
    }

    pub fn new(worker: &str, sections: impl IntoIterator<Item = Section>) -> Self {
        Self {
            worker: worker.to_owned(),
            sections: sections.into_iter().collect(),
        }
    }

    pub fn local_owner() -> Self {
        Self::new(LOCAL_WORKER, ALL)
    }

    pub fn allows(&self, query: &WorkerQuery) -> bool {
        !query.sections.is_empty()
            && self.worker == query.worker
            && query.sections.is_subset(&self.sections)
    }
}

pub trait Endpoint: crate::protocol::Tools {
    fn inspect(&self, query: &WorkerQuery) -> Option<Report>;
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub worker: String,
    pub sampled_at_unix_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpus: Option<Vec<Gpu>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software: Option<Software>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Tasks>,
}

impl Report {
    pub fn matches(&self, query: &WorkerQuery) -> bool {
        self.worker == query.worker
            && self.system.is_some() == query.sections.contains(&Section::System)
            && self.gpus.is_some() == query.sections.contains(&Section::Gpus)
            && self.software.is_some() == query.sections.contains(&Section::Software)
            && self.network.is_some() == query.sections.contains(&Section::Network)
            && self.tasks.is_some() == query.sections.contains(&Section::Tasks)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SystemInfo {
    pub hostname: Option<String>,
    pub operating_system: Option<String>,
    pub kernel: Option<String>,
    pub architecture: String,
    pub shell: Option<String>,
    pub uptime_secs: u64,
    pub cpu_model: Option<String>,
    pub physical_cores: Option<usize>,
    pub logical_cores: usize,
    pub cpu_percent: f32,
    pub load_average_1m_5m_15m: [f64; 3],
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub workspace_disk_free_bytes: Option<u64>,
    pub workspace_disk_total_bytes: Option<u64>,
    pub worker_version: String,
    pub worker_uptime_secs: u64,
    pub tool_calls: u64,
    pub denied_calls: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Gpu {
    pub model: String,
    pub cores: Option<u32>,
    pub utilization_percent: Option<u32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<i32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Software {
    pub executables: Vec<String>,
    pub worker_tools: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Network {
    pub sample_ms: u64,
    pub interfaces: Vec<Interface>,
    pub omitted: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub addresses: Vec<String>,
    pub mtu_bytes: Option<u64>,
    pub link_mbps: Option<u64>,
    pub link_up: Option<bool>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bytes_per_sec: u64,
    pub tx_bytes_per_sec: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Tasks {
    pub total_processes: usize,
    pub processes: Vec<Task>,
    pub active_tool_calls: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Task {
    pub pid: u32,
    pub name: String,
    pub status: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub runtime_secs: u64,
}

impl std::str::FromStr for Section {
    type Err = String;
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(raw))
            .map_err(|e| e.to_string())
    }
}
