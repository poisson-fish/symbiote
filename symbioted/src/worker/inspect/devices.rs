//! Optional platform counters. Helpers use fixed absolute paths and arguments,
//! a clean environment, no shell, a deadline and bounded output.
use std::collections::HashMap;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(any(unix, test))]
use super::label;
use crate::metadata::Gpu;

#[cfg(unix)]
fn probe(binary: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(binary)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.take(512 * 1024).read_to_string(&mut text).ok()?;
        Some(text)
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return reader.join().ok().flatten(),
            Ok(None) if start.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn gpus() -> Vec<Gpu> {
    let output = probe(
        "/usr/sbin/ioreg",
        &["-r", "-c", "IOAccelerator", "-d", "1", "-w0"],
    )
    .unwrap_or_default();
    apple_gpus(&output)
}

#[cfg(any(target_os = "macos", test))]
fn apple_gpus(text: &str) -> Vec<Gpu> {
    text.split("+-o ")
        .filter_map(|device| {
            let value = |key: &str| {
                device
                    .split_once(key)
                    .and_then(|(_, rest)| rest.split([',', '}', '\n']).next())
                    .map(str::trim)
            };
            let model = label(value("\"model\" = ")?.trim_matches('"'));
            Some(Gpu {
                model,
                cores: value("\"gpu-core-count\" = ").and_then(|v| v.parse().ok()),
                utilization_percent: value("\"Device Utilization %\"=")
                    .and_then(|v| v.parse().ok()),
                memory_used_bytes: value("\"In use system memory\"=").and_then(|v| v.parse().ok()),
                ..Gpu::default()
            })
        })
        .take(16)
        .collect()
}

#[derive(Default)]
pub struct Link {
    pub mbps: Option<u64>,
    pub up: Option<bool>,
}

#[cfg(target_os = "macos")]
pub fn links() -> HashMap<String, Link> {
    let text = probe("/sbin/ifconfig", &["-a"]).unwrap_or_default();
    let mut links = media_links(&text);
    let controllers = probe(
        "/usr/sbin/ioreg",
        &["-r", "-c", "IONetworkController", "-d", "2", "-w0"],
    )
    .unwrap_or_default();
    for (name, speed) in controller_speeds(&controllers) {
        links.entry(name).or_default().mbps.get_or_insert(speed);
    }
    links
}

#[cfg(any(target_os = "macos", test))]
fn controller_speeds(text: &str) -> HashMap<String, u64> {
    text.split("\n+-o ")
        .filter_map(|controller| {
            let bps = controller
                .split_once("\"IOLinkSpeed\" = ")?
                .1
                .lines()
                .next()?
                .trim()
                .parse::<u64>()
                .ok()?;
            let name = controller
                .split_once("\n  +-o ")?
                .1
                .split_whitespace()
                .next()?;
            (bps >= 1_000_000).then(|| (name.to_owned(), bps / 1_000_000))
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
fn media_links(text: &str) -> HashMap<String, Link> {
    let mut result: HashMap<String, Link> = HashMap::new();
    let mut name = None;
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            name = line.split_once(':').map(|(name, _)| name);
        } else if let Some(status) = line.trim().strip_prefix("status: ")
            && let Some(name) = name
        {
            result.entry(name.to_owned()).or_default().up = match status {
                "active" => Some(true),
                "inactive" => Some(false),
                _ => None,
            };
        } else if let Some((prefix, _)) = line
            .trim()
            .strip_prefix("media: ")
            .and_then(|s| s.split_once("base"))
            && let Some(name) = name
        {
            let token = prefix.rsplit([' ', '(']).next().unwrap_or_default();
            let (digits, factor) = token.strip_suffix('G').map_or((token, 1), |n| (n, 1000));
            if let Ok(rate) = digits.parse::<u64>()
                && rate > 0
            {
                result.entry(name.to_owned()).or_default().mbps = Some(rate.saturating_mul(factor));
            }
        }
    }
    result
}

#[cfg(target_os = "linux")]
pub fn links() -> HashMap<String, Link> {
    std::fs::read_dir("/sys/class/net")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let mbps = std::fs::read_to_string(entry.path().join("speed"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&n| n > 0 && n < u32::MAX as u64);
            let up = std::fs::read_to_string(entry.path().join("operstate"))
                .ok()
                .and_then(|s| match s.trim() {
                    "up" => Some(true),
                    "down" | "lowerlayerdown" => Some(false),
                    _ => None,
                });
            (
                entry.file_name().to_string_lossy().into_owned(),
                Link { mbps, up },
            )
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
fn nvidia_gpus(text: &str) -> Vec<Gpu> {
    let mib = |s: &str| s.parse::<u64>().ok()?.checked_mul(1024 * 1024);
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(',').map(str::trim);
            Some(Gpu {
                model: label(fields.next()?),
                cores: None,
                utilization_percent: fields.next()?.parse().ok(),
                memory_used_bytes: mib(fields.next()?),
                memory_total_bytes: mib(fields.next()?),
                temperature_c: fields.next()?.parse().ok(),
            })
        })
        .take(16)
        .collect()
}

#[cfg(target_os = "linux")]
pub fn gpus() -> Vec<Gpu> {
    let output = probe(
        "/usr/bin/nvidia-smi",
        &[
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ],
    );
    let mut gpus = nvidia_gpus(output.as_deref().unwrap_or_default());
    let have_nvidia = !gpus.is_empty();
    for entry in std::fs::read_dir("/sys/bus/pci/devices")
        .into_iter()
        .flatten()
        .flatten()
    {
        let read = |key: &str| {
            std::fs::read_to_string(entry.path().join(key))
                .ok()
                .map(|s| label(&s))
        };
        if gpus.len() >= 16 {
            break;
        }
        if !read("class").is_some_and(|s| s.starts_with("0x03")) {
            continue;
        }
        let vendor = read("vendor").unwrap_or_default();
        let vendor = match vendor.as_str() {
            "0x10de" if have_nvidia => continue,
            "0x10de" => "NVIDIA",
            "0x1002" => "AMD",
            "0x8086" => "Intel",
            other => other,
        };
        let model = read("product_name")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{vendor} PCI {}", read("device").unwrap_or_default()));
        gpus.push(Gpu {
            model,
            utilization_percent: read("gpu_busy_percent").and_then(|s| s.parse().ok()),
            memory_used_bytes: read("mem_info_vram_used").and_then(|s| s.parse().ok()),
            memory_total_bytes: read("mem_info_vram_total").and_then(|s| s.parse().ok()),
            ..Gpu::default()
        });
    }
    gpus
}

#[cfg(windows)]
pub fn links() -> HashMap<String, Link> {
    HashMap::new()
}
#[cfg(windows)]
pub fn gpus() -> Vec<Gpu> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_optional_gpu_counters_and_link_rates() {
        let gpus = apple_gpus(
            "+-o GPU\n  \"model\" = \"Apple M2\"\n  \"gpu-core-count\" = 10\n  \"PerformanceStatistics\" = {\"Device Utilization %\"=12,\"In use system memory\"=1024}\n",
        );
        assert_eq!(gpus[0].cores, Some(10));
        assert_eq!(gpus[0].utilization_percent, Some(12));
        assert_eq!(gpus[0].memory_used_bytes, Some(1024));
        let gpus = nvidia_gpus("GPU 1, 15, 100, 2048, 68\nGPU 2, N/A, N/A, 4096, N/A");
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].memory_total_bytes, Some(2147483648));
        assert_eq!(gpus[1].utilization_percent, None);
        let speeds = media_links(
            "en0: flags\n  media: autoselect (1000baseT <full-duplex>)\n  status: active\nen1: flags\n media: none\nen2: flags\n media: 10Gbase-T",
        );
        let controller = controller_speeds(
            "+-o NIC\n   \"IOLinkSpeed\" = 2500000000\n  +-o en4  <class IOEthernetInterface>",
        );
        assert_eq!(controller["en4"], 2500);
        assert_eq!(speeds["en0"].mbps, Some(1000));
        assert_eq!(speeds["en0"].up, Some(true));
        assert_eq!(speeds["en2"].mbps, Some(10000));
        assert!(!speeds.contains_key("en1"));
    }
}
