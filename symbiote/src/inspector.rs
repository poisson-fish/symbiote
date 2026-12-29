//! Poll only the section visible to this user. Drop a late reply after a
//! navigation change instead of showing data on an unrelated screen.
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Tabs, Wrap};
use symbioted::metadata::{ALL, LOCAL_WORKER, Report, WorkerQuery};
use symbioted::protocol::{self, Command, RunId};

use crate::tui::{ACCENT, HIGHLIGHT, MUTED};

#[derive(Default)]
pub struct Inspector {
    pub visible: bool,
    remote: Option<String>,
    page: usize,
    scroll: u16,
    pending: Option<usize>,
    updated: Option<Instant>,
    report: Option<Box<Report>>,
}

impl Inspector {
    pub fn new(remote: Option<String>) -> Self {
        Self {
            remote,
            ..Default::default()
        }
    }
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }
    pub fn key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Tab | KeyCode::Esc => self.visible = !self.visible,
            KeyCode::Right => self.page = (self.page + 1) % ALL.len(),
            KeyCode::Left => self.page = (self.page + ALL.len() - 1) % ALL.len(),
            KeyCode::Char(c @ '1'..='5') => self.page = (c as u8 - b'1') as usize,
            KeyCode::Char('r' | 'R') => {
                self.updated = None;
                return;
            }
            KeyCode::PageDown | KeyCode::Down => {
                self.scroll = self
                    .scroll
                    .saturating_add(if key == KeyCode::Down { 1 } else { 8 });
                return;
            }
            KeyCode::PageUp | KeyCode::Up => {
                self.scroll = self
                    .scroll
                    .saturating_sub(if key == KeyCode::Up { 1 } else { 8 });
                return;
            }
            _ => return,
        }
        self.updated = None;
        self.report = None;
        self.scroll = 0;
    }

    pub fn refresh(&mut self, socket: impl Write) -> Result<bool> {
        if !self.visible
            || self.pending.is_some()
            || (self.remote.is_some() && self.updated.is_some() && self.report.is_none())
            || self
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        {
            return Ok(false);
        }
        let query = WorkerQuery {
            worker: self.remote.clone().unwrap_or_else(|| LOCAL_WORKER.into()),
            sections: [ALL[self.page]].into(),
        };
        protocol::send(socket, &Command::Inspect { query })?;
        self.pending = Some(self.page);
        Ok(true)
    }

    pub fn receive(&mut self, report: Option<Box<Report>>) {
        if report.is_none() && self.remote.is_some() {
            self.report = None;
            self.pending = None;
            self.updated = Some(Instant::now());
            return;
        }
        if self.pending.take() == Some(self.page) && self.visible {
            self.updated = Some(Instant::now());
            self.report = report.filter(|r| {
                r.matches(&WorkerQuery {
                    worker: self.remote.clone().unwrap_or_else(|| LOCAL_WORKER.into()),
                    sections: [ALL[self.page]].into(),
                })
            });
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, active: Option<RunId>) {
        let [title, tabs, body, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let status = if self.pending.is_some() {
            "Sampling…"
        } else if self.report.is_some() {
            "Live  ·  5s refresh"
        } else {
            "Unavailable"
        };
        frame.render_widget(
            Line::from(vec![
                " WORKER ".fg(Color::Black).bg(ACCENT).bold(),
                format!(
                    "  {}     ",
                    self.remote.as_deref().unwrap_or("local   /   local owner")
                )
                .fg(MUTED),
                status.fg(HIGHLIGHT),
            ]),
            title,
        );
        frame.render_widget(
            Tabs::new(["1 System", "2 GPUs", "3 Software", "4 Network", "5 Tasks"])
                .select(self.page)
                .highlight_style(Style::new().fg(ACCENT).bold())
                .divider("  "),
            tabs,
        );
        let rows = match &self.report {
            Some(report) => lines(report, active),
            None if self.pending.is_some() => vec![Line::from(" Collecting a sample…".fg(MUTED))],
            None => vec![Line::from(" Worker information unavailable.".fg(HIGHLIGHT))],
        };
        let content = Paragraph::new(rows).wrap(Wrap { trim: false });
        let end = content
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        self.scroll = self.scroll.min(end.min(u16::MAX as usize) as u16);
        frame.render_widget(content.scroll((self.scroll, 0)), body);
        frame.render_widget(
            " ← → section   ↑ ↓ scroll   R refresh   Tab/Esc chat   Ctrl+Q quit".fg(MUTED),
            keys,
        );
    }
}

fn bytes(value: u64) -> String {
    let mut n = value as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if n < 1024.0 || unit == "TiB" {
            return format!("{n:.1} {unit}");
        }
        n /= 1024.0;
    }
    unreachable!()
}

fn duration(s: u64) -> String {
    format!(
        "{}d {:02}h {:02}m",
        s / 86400,
        (s / 3600) % 24,
        (s / 60) % 60
    )
}

fn number(value: Option<impl std::fmt::Display>, unit: &str) -> String {
    value.map_or_else(|| "—".to_owned(), |v| format!("{v}{unit}"))
}

fn safe(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn row(key: &str, value: impl AsRef<str>) -> Line<'static> {
    Line::from(vec![
        format!(" {key:<17}").fg(MUTED),
        safe(value.as_ref()).into(),
    ])
}

fn heading(text: &str) -> Line<'static> {
    Line::from(format!(" {}", safe(text)).fg(ACCENT).bold())
}

fn lines(report: &Report, active: Option<RunId>) -> Vec<Line<'static>> {
    let mut rows = vec![];
    if let Some(s) = &report.system {
        let [a, b, c] = s.load_average_1m_5m_15m;
        rows.extend([
            heading(s.hostname.as_deref().unwrap_or("Host")),
            row(
                "OS",
                format!(
                    "{}  ·  {}  ·  kernel {}",
                    s.operating_system.as_deref().unwrap_or("—"),
                    s.architecture,
                    s.kernel.as_deref().unwrap_or("—")
                ),
            ),
            row("Shell", s.shell.as_deref().unwrap_or("—")),
            row("Host uptime", duration(s.uptime_secs)),
            Line::default(),
            heading("Resources"),
            row(
                "Processor",
                format!(
                    "{}  ·  {} physical / {} logical",
                    s.cpu_model.as_deref().unwrap_or("—"),
                    number(s.physical_cores, ""),
                    s.logical_cores
                ),
            ),
            row("CPU", format!("{:.1}% used", s.cpu_percent)),
            row("Load 1/5/15 min", format!("{a:.2}   {b:.2}   {c:.2}")),
            row(
                "Memory",
                format!(
                    "{} / {}",
                    bytes(s.memory_used_bytes),
                    bytes(s.memory_total_bytes)
                ),
            ),
            row(
                "Swap",
                format!(
                    "{} / {}",
                    bytes(s.swap_used_bytes),
                    bytes(s.swap_total_bytes)
                ),
            ),
            row(
                "Workspace disk",
                format!(
                    "{} free of {}",
                    number(s.workspace_disk_free_bytes.map(bytes), ""),
                    number(s.workspace_disk_total_bytes.map(bytes), "")
                ),
            ),
            Line::default(),
            heading("Symbiote"),
            row(
                "Worker",
                format!("v{}  ·  up {}s", s.worker_version, s.worker_uptime_secs),
            ),
            row(
                "Tool calls",
                format!("{} total  ·  {} denied", s.tool_calls, s.denied_calls),
            ),
            row(
                "Session run",
                active.map_or_else(|| "Idle".into(), |id| id.to_string()),
            ),
        ]);
    }
    if let Some(gpus) = &report.gpus {
        if gpus.is_empty() {
            rows.push(heading("No GPU reported by this host"));
        }
        for gpu in gpus {
            rows.extend([
                heading(&gpu.model),
                row("Utilization", number(gpu.utilization_percent, "%")),
                row("Cores", number(gpu.cores, "")),
                row("Memory used", number(gpu.memory_used_bytes.map(bytes), "")),
                row(
                    "Memory total",
                    number(gpu.memory_total_bytes.map(bytes), ""),
                ),
                row("Temperature", number(gpu.temperature_c, " °C")),
                Line::default(),
            ]);
        }
    }
    if let Some(sw) = &report.software {
        rows.extend([
            heading("Worker tools"),
            row("Read only", sw.worker_tools.join("   ")),
            Line::default(),
            heading("Known executables found on PATH"),
            Line::from(" Presence does not grant execution permission.".fg(MUTED)),
        ]);
        for group in sw.executables.chunks(5) {
            rows.push(Line::from(format!(
                " {}",
                safe(&group.iter().map(|s| format!("{s:<14}")).collect::<String>())
            )));
        }
    }
    if let Some(net) = &report.network {
        rows.push(heading(&format!(
            "Interfaces  ·  {} ms sample  ·  {} omitted",
            net.sample_ms, net.omitted
        )));
        rows.push(Line::from(
            " Link speed is reported by the OS. Rates show observed traffic.".fg(MUTED),
        ));
        for nic in &net.interfaces {
            rows.extend([
                Line::default(),
                heading(&format!(
                    "{}  ·  {}",
                    nic.name,
                    match nic.link_up {
                        Some(true) => "Up",
                        Some(false) => "Down",
                        None => "State unknown",
                    }
                )),
                row(
                    "Addresses",
                    if nic.addresses.is_empty() {
                        "—".into()
                    } else {
                        nic.addresses.join("  ")
                    },
                ),
                row(
                    "Link / MTU",
                    format!(
                        "{}  ·  {}",
                        number(nic.link_mbps, " Mbps"),
                        number(nic.mtu_bytes, " B")
                    ),
                ),
                row(
                    "Receive",
                    format!(
                        "{}/s   ·  {} total",
                        bytes(nic.rx_bytes_per_sec),
                        bytes(nic.rx_bytes)
                    ),
                ),
                row(
                    "Transmit",
                    format!(
                        "{}/s   ·  {} total",
                        bytes(nic.tx_bytes_per_sec),
                        bytes(nic.tx_bytes)
                    ),
                ),
            ]);
        }
    }
    if let Some(tasks) = &report.tasks {
        rows.push(row(
            "Session run",
            active.map_or_else(|| "Idle".into(), |id| id.to_string()),
        ));
        rows.push(row("Active tools", tasks.active_tool_calls.to_string()));
        rows.push(heading(&format!(
            "Top {} of {} processes by CPU  ·  100% per core",
            tasks.processes.len(),
            tasks.total_processes
        )));
        rows.push(Line::from(
            "     PID    CPU %      Memory     Status       Name".fg(MUTED),
        ));
        for t in &tasks.processes {
            rows.push(Line::from(format!(
                " {:>7}   {:>6.1}   {:>10}     {:<12} {}",
                t.pid,
                t.cpu_percent,
                bytes(t.memory_bytes),
                safe(&t.status),
                safe(&t.name)
            )));
        }
    }
    rows
}
