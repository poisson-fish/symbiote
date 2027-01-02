//! On-demand host sampling. Never use System::new_all: command lines, users,
//! environments and executable paths are outside the report's scope.
mod devices;

use std::env;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{
    MINIMUM_CPU_UPDATE_INTERVAL, Networks, ProcessRefreshKind, ProcessesToUpdate, System,
};

use super::Worker;
use crate::metadata::*;

fn label(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect()
}

impl Endpoint for Worker {
    fn inspect(&self, query: &WorkerQuery) -> Option<Report> {
        if !self.access.allows(query) {
            return None;
        }
        let requested = |s| query.sections.contains(&s);
        let mut system = System::new();
        let sample = |system: &mut System| {
            if requested(Section::System) {
                system.refresh_cpu_usage();
            }
            if requested(Section::Tasks) {
                system.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::nothing()
                        .without_tasks()
                        .with_cpu()
                        .with_memory(),
                );
            }
        };
        sample(&mut system);
        let mut networks = requested(Section::Network).then(Networks::new_with_refreshed_list);
        let start = Instant::now();
        if networks.is_some() || requested(Section::System) || requested(Section::Tasks) {
            std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
            sample(&mut system);
        }
        let network = networks.as_mut().map(|interfaces| {
            interfaces.refresh(true);
            network_info(interfaces, start.elapsed().as_millis() as u64)
        });
        let sampled_at_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        Some(Report {
            worker: query.worker.clone(),
            sampled_at_unix_ms,
            network,
            system: requested(Section::System).then(|| self.system_info(&mut system)),
            tasks: requested(Section::Tasks).then(|| self.tasks(&system)),
            software: requested(Section::Software).then(software),
            gpus: requested(Section::Gpus).then(devices::gpus),
        })
    }
}

impl Worker {
    fn system_info(&self, system: &mut System) -> SystemInfo {
        system.refresh_memory();
        let load = System::load_average();
        #[cfg(unix)]
        let (free, total) = rustix::fs::fstatvfs(&self.root)
            .ok()
            .map(|d| {
                (
                    Some(d.f_bavail.saturating_mul(d.f_frsize)),
                    Some(d.f_blocks.saturating_mul(d.f_frsize)),
                )
            })
            .unwrap_or_default();
        #[cfg(windows)]
        let (free, total) = symbiote_windows::disk_space(&self.root)
            .ok()
            .map(|(free, total)| (Some(free), Some(total)))
            .unwrap_or_default();
        let shell = env::var_os("SHELL").and_then(|s| {
            Path::new(&s)
                .file_name()
                .map(|n| label(&n.to_string_lossy()))
        });
        SystemInfo {
            hostname: System::host_name().map(|s| label(&s)),
            operating_system: System::long_os_version().map(|s| label(&s)),
            kernel: System::kernel_version().map(|s| label(&s)),
            architecture: System::cpu_arch(),
            shell,
            uptime_secs: System::uptime(),
            cpu_model: system
                .cpus()
                .first()
                .map(|cpu| label(cpu.brand()))
                .filter(|s| !s.is_empty()),
            physical_cores: System::physical_core_count(),
            logical_cores: system.cpus().len(),
            cpu_percent: system.global_cpu_usage(),
            load_average_1m_5m_15m: [load.one, load.five, load.fifteen],
            memory_used_bytes: system.used_memory(),
            memory_total_bytes: system.total_memory(),
            swap_used_bytes: system.used_swap(),
            swap_total_bytes: system.total_swap(),
            workspace_disk_free_bytes: free,
            workspace_disk_total_bytes: total,
            worker_version: env!("CARGO_PKG_VERSION").into(),
            worker_uptime_secs: self.started.elapsed().as_secs(),
            tool_calls: self.calls.load(Ordering::Relaxed),
            denied_calls: self.denied.load(Ordering::Relaxed),
        }
    }

    fn tasks(&self, system: &System) -> Tasks {
        let mut processes: Vec<_> = system.processes().values().collect();
        processes.sort_unstable_by(|a, b| {
            b.cpu_usage()
                .total_cmp(&a.cpu_usage())
                .then_with(|| b.memory().cmp(&a.memory()))
                .then_with(|| a.pid().cmp(&b.pid()))
        });
        Tasks {
            total_processes: processes.len(),
            processes: processes
                .into_iter()
                .take(32)
                .map(|p| Task {
                    pid: p.pid().as_u32(),
                    name: label(
                        &Path::new(p.name())
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                    ),
                    status: label(&p.status().to_string()),
                    cpu_percent: p.cpu_usage(),
                    memory_bytes: p.memory(),
                    runtime_secs: p.run_time(),
                })
                .collect(),
            active_tool_calls: self.active.load(Ordering::Relaxed),
        }
    }
}

fn network_info(networks: &Networks, sample_ms: u64) -> Network {
    let rate = |bytes: u64| bytes.saturating_mul(1000) / sample_ms.max(1);
    let links = devices::links();
    let mut interfaces = networks
        .iter()
        .map(|(name, data)| Interface {
            name: label(name),
            addresses: data
                .ip_networks()
                .iter()
                .take(4)
                .map(ToString::to_string)
                .collect(),
            mtu_bytes: Some(data.mtu()).filter(|&n| n > 0),
            link_mbps: links.get(name).and_then(|l| l.mbps),
            link_up: links.get(name).and_then(|l| l.up),
            rx_bytes: data.total_received(),
            tx_bytes: data.total_transmitted(),
            rx_bytes_per_sec: rate(data.received()),
            tx_bytes_per_sec: rate(data.transmitted()),
        })
        .collect::<Vec<_>>();
    interfaces.sort_by(|a, b| {
        a.addresses
            .is_empty()
            .cmp(&b.addresses.is_empty())
            .then_with(|| a.name.cmp(&b.name))
    });
    let omitted = interfaces.len().saturating_sub(32);
    interfaces.truncate(32);
    Network {
        sample_ms,
        interfaces,
        omitted,
    }
}

// Report recognizable tools only. Never execute discovered programs or
// disclose arbitrary directory names, paths, aliases or environment values.
fn software() -> Software {
    const TOOLS: &[&str] = &[
        "bash",
        "bun",
        "cargo",
        "cc",
        "clang",
        "cmake",
        "codex",
        "curl",
        "deno",
        "docker",
        "ffmpeg",
        "fish",
        "g++",
        "gcc",
        "git",
        "go",
        "gradle",
        "java",
        "javac",
        "julia",
        "kubectl",
        "make",
        "mvn",
        "ninja",
        "node",
        "npm",
        "nvidia-smi",
        "nvcc",
        "ollama",
        "perl",
        "php",
        "pip",
        "pip3",
        "pnpm",
        "podman",
        "poetry",
        "psql",
        "pwsh",
        "python",
        "python3",
        "rg",
        "rocm-smi",
        "ruby",
        "rustc",
        "sh",
        "sqlite3",
        "swift",
        "tar",
        "terraform",
        "tmux",
        "uv",
        "wget",
        "yarn",
        "zig",
        "zsh",
    ];
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .take(64)
        .collect();
    let executables = TOOLS
        .iter()
        .filter(|tool| {
            dirs.iter().any(|dir| {
                #[cfg(windows)]
                {
                    dir.join(format!("{tool}.exe")).is_file()
                }
                #[cfg(unix)]
                dir.join(tool)
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        })
        .map(|s| s.to_string())
        .collect();
    Software {
        executables,
        worker_tools: vec!["list".into(), "read".into(), "search".into()],
    }
}
