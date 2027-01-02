use std::collections::VecDeque;
use std::io::BufReader;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use crossterm::event::{self, Event as Input, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Paragraph, Wrap};
use symbioted::protocol::{
    self, CallId, Command, EventKind, Finish, MAX_PROMPT, Reply, RunId, SessionId, Tool, ToolResult,
};
use unicode_width::UnicodeWidthStr;

pub(crate) const ACCENT: Color = Color::Rgb(104, 217, 197);
pub(crate) const MUTED: Color = Color::Rgb(140, 160, 184);
pub(crate) const HIGHLIGHT: Color = Color::Rgb(246, 193, 112);

struct Approval {
    run: RunId,
    call: CallId,
    details: String,
    task: bool,
    scroll: u16,
}

fn literal(text: &str) -> String {
    text.split('\n')
        .map(|line| line.escape_default().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

struct Chat {
    destination: Option<String>,
    history_only: bool,
    owner: String,
    approval: Option<Approval>,
    inspector: crate::inspector::Inspector,
    session: SessionId,
    workspace: String,
    cursor: u64,
    active: Option<RunId>,
    ready: bool,
    pending: bool,
    allow_delegation: bool,
    agents: Option<(String, u16)>,
    cancel_requested: bool,
    status: String,
    input: String,
    scroll: u16,
    entries: VecDeque<(Color, String, Option<String>)>,
    show_files: bool,
    reading: Option<CallId>,
    streaming: bool,
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

impl Chat {
    fn add(&mut self, color: Color, text: String) {
        if self.entries.len() == 512 {
            self.entries.pop_front();
        }
        self.reading = None;
        self.entries.push_back((color, clean(&text), None));
        self.streaming = false;
    }

    fn apply(&mut self, reply: Reply) -> Result<()> {
        match reply {
            Reply::Destination {
                label,
                history_only,
            } => {
                self.destination = Some(clean(&label));
                self.history_only = history_only;
            }
            Reply::Approval {
                session,
                run,
                call,
                action,
                review,
                expires_ms,
                handoff,
            } => {
                ensure!(handoff.is_none(), "Remote handoffs require Nexus");
                ensure!(
                    session == self.session && self.active == Some(run) && self.approval.is_none(),
                    "unexpected approval"
                );
                let target = match &action {
                    Tool::Create { path, .. } => format!("Create file  {}", literal(path)),
                    Tool::EditLines { path, .. } => format!("Edit lines  {}", literal(path)),
                    Tool::Patch { path, .. } => format!("Replace file  {}", literal(path)),
                    Tool::PowerShell { script }
                    | Tool::Shell { script }
                    | Tool::Sandbox { script } => format!(
                        "{}  {}",
                        action.name(),
                        literal(&serde_json::to_string(script)?)
                    ),
                    Tool::Test { argv } => {
                        format!("Run tests  {}", literal(&serde_json::to_string(argv)?))
                    }
                    Tool::WebSearch { .. } | Tool::FetchPage { .. } | Tool::Browser { .. } => {
                        format!(
                            "External disclosure on gateway  {}",
                            literal(&serde_json::to_string(&action)?)
                        )
                    }
                    _ => bail!("unsupported approval"),
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis() as u64;
                let window = if expires_ms == symbioted::protocol::NO_APPROVAL_DEADLINE {
                    "no time limit".to_owned()
                } else {
                    format!("{}s", expires_ms.saturating_sub(now).div_ceil(1000))
                };
                let details = format!(
                    "{}  /  {}\n{target}\n{}  ·  review window {window}\nInput {}\n\n{}",
                    literal(&self.owner),
                    literal(&self.workspace),
                    literal(&review.policy),
                    literal(&review.revision),
                    literal(&review.detail)
                );
                self.approval = Some(Approval {
                    run,
                    call,
                    details,
                    task: review.policy == "command-task",
                    scroll: 0,
                });
                self.inspector.visible = false;
            }
            Reply::Metadata { report } => self.inspector.receive(Some(report)),
            Reply::MetadataUnavailable => self.inspector.receive(None),
            Reply::Ready => {
                self.ready = true;
                self.status = if self.cursor == 0 {
                    "Ready"
                } else {
                    "Restored from disk"
                }
                .into();
            }
            Reply::Event(event) => {
                ensure!(
                    event.session == self.session && event.sequence == self.cursor + 1,
                    "out-of-order event"
                );
                self.cursor = event.sequence;
                match event.kind {
                    EventKind::User { text, .. } => {
                        self.pending = false;
                        self.active = Some(event.run);
                        if self.ready {
                            self.status = "Working".into();
                        }
                        let author = if self.inspector.is_remote() {
                            "User"
                        } else {
                            "You"
                        };
                        self.add(ACCENT, format!("\n{author}   {text}"));
                    }
                    EventKind::Notice { message } => self.add(HIGHLIGHT, message),
                    EventKind::Action { effect, .. } => {
                        self.add(HIGHLIGHT, format!("  {effect:?} requested"))
                    }
                    EventKind::ToolStarted { action, call } => {
                        let reading = matches!(action, Tool::Read { .. }).then_some(call);
                        let label = match action {
                            Tool::ListWorkers {} => "List workers".into(),
                            Tool::InspectWorker { worker } => {
                                format!("Inspect   {}", clean(&worker))
                            }
                            Tool::AgentStatus { .. } => "Agent status".into(),
                            Tool::WaitAgent { .. } => "Wait for agents".into(),
                            Tool::SpawnAgent { .. }
                            | Tool::SendAgentMessage { .. }
                            | Tool::CancelAgent { .. } => bail!("unexpected delegation event"),
                            Tool::EditPrompt { .. } => "Prompt preferences".into(),
                            Tool::Grep { path, query } => {
                                format!("Search tree   {path}  ·  {query}")
                            }
                            Tool::Search { path, query } => format!("Search   {path}  ·  {query}"),
                            Tool::Read { path, start, count } => {
                                format!("Read     {path}  ·  lines {start}–{}", start + count - 1)
                            }
                            Tool::Create { .. }
                            | Tool::EditLines { .. }
                            | Tool::Patch { .. }
                            | Tool::PowerShell { .. }
                            | Tool::Shell { .. }
                            | Tool::Sandbox { .. }
                            | Tool::Test { .. }
                            | Tool::WebSearch { .. }
                            | Tool::FetchPage { .. }
                            | Tool::Browser { .. } => {
                                bail!("unexpected unreviewed action")
                            }
                            Tool::Range { offset, bytes, .. } => {
                                format!("Output   {bytes} bytes from {offset}")
                            }
                            Tool::List { path } => format!("List     {path}"),
                        };
                        self.add(MUTED, format!("  {label}"));
                        self.reading = reading;
                    }
                    EventKind::ToolFinished { call, result, file } => {
                        if self.approval.as_ref().is_some_and(|p| p.call == call) {
                            self.approval = None;
                        }
                        if let Some(file) = file {
                            if self.reading == Some(call) {
                                self.entries.pop_back();
                            }
                            let detail = file.detail(&result);
                            self.add(
                                if result == ToolResult::Denied {
                                    HIGHLIGHT
                                } else {
                                    MUTED
                                },
                                file.summary,
                            );
                            if !detail.is_empty() {
                                self.entries.back_mut().unwrap().2 = Some(literal(&detail));
                            }
                            return Ok(());
                        }
                        let label = match result {
                            ToolResult::Agents { agents } => agents
                                .iter()
                                .map(|a| {
                                    format!(
                                        "Agent {} · {}  {}",
                                        clean(&a.session),
                                        clean(&a.state),
                                        clean(&a.summary)
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                            ToolResult::Workers { workers } => workers
                                .iter()
                                .map(|w| clean(&w.label))
                                .collect::<Vec<_>>()
                                .join(", "),
                            ToolResult::Grep { hits, truncated } => format!(
                                "{} matches{}",
                                hits.len(),
                                if truncated { " (partial)" } else { "" }
                            ),
                            ToolResult::Search {
                                hit: Some(line), ..
                            } => format!("match at line {}", line.number),
                            ToolResult::Search { hit: None, .. } => "no match".into(),
                            ToolResult::Read { lines, .. } => format!("{} lines", lines.len()),
                            ToolResult::List { entries, .. } => {
                                format!("{} entries", entries.len())
                            }
                            ToolResult::UntrustedSearch { .. }
                            | ToolResult::UntrustedPage { .. } => format!(
                                "Untrusted web data  {}",
                                literal(&serde_json::to_string(&result)?)
                            ),
                            ToolResult::PromptEdit { pending: true } => {
                                "prompt change awaiting owner review".into()
                            }
                            ToolResult::PromptEdit { pending: false } => {
                                "prompt updated for future runs".into()
                            }
                            ToolResult::Applied => "file change applied".into(),
                            ToolResult::Output {
                                status,
                                text,
                                omitted_bytes,
                                ..
                            } => format!(
                                "{}  ·  {} bytes omitted\n{}",
                                clean(&status),
                                omitted_bytes,
                                clean(&text)
                            ),
                            ToolResult::Denied => "access denied".into(),
                        };
                        if let Some((_, entry, _)) = self.entries.back_mut() {
                            entry.push_str(&format!("  ·  {label}"));
                        }
                    }
                    EventKind::Delta { text } => {
                        if !self.streaming {
                            self.add(Color::Reset, String::from("\n"));
                            self.streaming = true;
                        }
                        if let Some((_, entry, _)) = self.entries.back_mut() {
                            entry.push_str(&clean(&text));
                        }
                    }
                    EventKind::Finished { reason, usage } => {
                        self.active = None;
                        self.approval = None;
                        self.cancel_requested = false;
                        if self.ready {
                            self.status = "Saved".into();
                        }
                        let color = if reason == Finish::Complete {
                            MUTED
                        } else {
                            HIGHLIGHT
                        };
                        let calls = if usage.model_calls == 1 {
                            "call"
                        } else {
                            "calls"
                        };
                        self.add(color, format!(
                            "{reason:?}  ·  {} {calls}  ·  ~{} in / ~{} out tokens  ·  {} tool bytes  ·  {} ms",
                            usage.model_calls, usage.estimated_input_tokens,
                            usage.estimated_output_tokens, usage.tool_bytes,usage.elapsed_ms
                        ));
                        if let (Some(input), Some(output)) =
                            (usage.reported_input_tokens, usage.reported_output_tokens)
                        {
                            let cached = usage
                                .cached_input_tokens
                                .map(|n| format!("  ·  {n} cached"))
                                .unwrap_or_default();
                            self.add(
                                MUTED,
                                format!("Provider   {input} in / {output} out tokens{cached}"),
                            );
                        }
                    }
                }
            }
            Reply::Error { message } => {
                self.pending = false;
                self.cancel_requested = false;
                self.status = clean(&message);
            }
            Reply::Duplicate { .. } => {
                self.pending = false;
                self.cancel_requested = false;
                self.status = "Already submitted".into();
            }
            Reply::Agents { agents } => {
                let mut text = if agents.is_empty() {
                    "No linked conversations yet.".to_string()
                } else {
                    "Open a child in another terminal with symbiote shared --client PATH --session ID.\n".to_string()
                };
                for agent in agents {
                    text.push_str(&format!(
                        "\n{}   {}\n{}\n",
                        clean(&agent.session),
                        clean(&agent.state),
                        clean(&agent.summary)
                    ));
                }
                self.agents = Some((text, 0));
            }
            Reply::Opened { .. } => bail!("unexpected session reply"),
        }
        Ok(())
    }

    fn draw(&mut self, frame: &mut Frame) {
        if let Some(review) = self.approval.as_mut() {
            let [header, body, keys] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            frame.render_widget(
                " REVIEW ACTION  ·  changes require your approval "
                    .bold()
                    .fg(Color::Black)
                    .bg(HIGHLIGHT),
                header,
            );
            let text = Paragraph::new(review.details.as_str()).wrap(Wrap { trim: false });
            let max = text
                .line_count(body.width)
                .saturating_sub(body.height as usize)
                .min(u16::MAX as usize) as u16;
            review.scroll = review.scroll.min(max);
            frame.render_widget(text.scroll((review.scroll, 0)), body);
            frame.render_widget(
                if review.task {
                    " Ctrl+Y approve for this task    N deny    Esc cancel    PgUp/PgDn scroll"
                } else {
                    " Ctrl+Y approve once    N deny    Esc cancel    PgUp/PgDn scroll"
                }
                .fg(ACCENT),
                keys,
            );
            return;
        }
        if let Some((details, scroll)) = self.agents.as_mut() {
            let [header, body, keys] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .areas(frame.area());
            let text = Paragraph::new(details.as_str()).wrap(Wrap { trim: false });
            *scroll = (*scroll).min(
                text.line_count(body.width)
                    .saturating_sub(body.height as usize)
                    .min(u16::MAX as usize) as u16,
            );
            frame.render_widget(" SUBAGENTS ".fg(Color::Black).bg(ACCENT).bold(), header);
            frame.render_widget(text.scroll((*scroll, 0)), body);
            frame.render_widget(
                " Ctrl+A refresh   PgUp/PgDn scroll   Esc close".fg(MUTED),
                keys,
            );
            return;
        }
        if self.inspector.visible {
            return self.inspector.draw(frame, self.active);
        }
        let destination = Paragraph::new(format!(
            " Model      {}",
            self.destination.as_deref().unwrap_or("mock  /  read only")
        ))
        .wrap(Wrap { trim: true })
        .fg(MUTED);
        let height = destination.line_count(frame.area().width) as u16;
        let [title, workspace, session, model, body, input, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(height),
            Constraint::Min(1),
            Constraint::Length(if self.history_only { 0 } else { 3 }),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(
            Line::from(vec![
                " SYMBIOTE ".fg(Color::Black).bg(ACCENT).bold(),
                format!("  {}   ", self.owner).fg(MUTED),
                self.status.as_str().fg(HIGHLIGHT),
            ]),
            title,
        );
        frame.render_widget(format!(" Workspace  {}", self.workspace), workspace);
        frame.render_widget(format!(" Session    {}", self.session).fg(MUTED), session);
        frame.render_widget(destination, model);
        let mut lines = vec![];
        if self.entries.is_empty() && self.history_only {
            lines.push(Line::from(" No saved messages.").fg(MUTED));
        } else if self.entries.is_empty() && self.destination.is_some() {
            lines.extend([
                Line::raw(""),
                Line::from(
                    " Type a request. Review any proposed write or test before it runs.".fg(MUTED),
                ),
            ]);
        } else if self.entries.is_empty() {
            lines.extend([
                Line::raw(""),
                Line::from(" Find a failing test".bold()),
                Line::from(
                    " The mock searches build.log and reads the lines around FAILED.".fg(MUTED),
                ),
                Line::from(" Try typing “Which test failed?”".fg(ACCENT)),
            ]);
        }
        for (color, entry, detail) in &self.entries {
            lines.extend(
                entry
                    .split('\n')
                    .map(|line| Line::from(format!(" {line}").fg(*color))),
            );
            if self.show_files
                && let Some(detail) = detail
            {
                lines.extend(
                    detail
                        .lines()
                        .map(|line| Line::from(format!("   {line}").fg(*color))),
                );
            }
        }
        let content = Paragraph::new(lines).wrap(Wrap { trim: false });
        let end = content
            .line_count(body.width)
            .saturating_sub(body.height as usize)
            .min(u16::MAX as usize) as u16;
        self.scroll = self.scroll.min(end);
        frame.render_widget(content.scroll((end - self.scroll, 0)), body);
        if self.history_only {
            frame.render_widget(
                " History only   Tab worker   PgUp/PgDn scroll   Ctrl+F files   Ctrl+Q quit"
                    .fg(MUTED),
                keys,
            );
            return;
        }
        let block = Block::bordered()
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(if self.allow_delegation {
                " Message · delegation allowed for this turn "
            } else {
                " Message "
            });
        let inner = block.inner(input);
        // A UTF-8 character takes at most four bytes. Bound the work on
        // long prompts before measuring the visible suffix in terminal cells.
        let offset = self
            .input
            .len()
            .saturating_sub(usize::from(inner.width) * 4);
        let mut visible = &self.input[self.input.floor_char_boundary(offset)..];
        while !visible.is_empty() && visible.width() >= usize::from(inner.width) {
            visible = &visible[visible.chars().next().unwrap().len_utf8()..];
        }
        frame.render_widget(Paragraph::new(visible).block(block), input);
        if inner.width > 0 && inner.height > 0 {
            frame.set_cursor_position((inner.x + visible.width() as u16, inner.y));
        }
        frame.render_widget(
            if self.inspector.is_remote() {
                " Enter send  Ctrl+G delegate  Ctrl+A agents  Ctrl+F files  Esc cancel  Tab worker  Ctrl+Q quit"
            } else {
                " Tab worker   Enter send   Esc cancel   PgUp/PgDn scroll   Ctrl+F files   Ctrl+Q quit"
            }.fg(MUTED),
            keys,
        );
    }

    fn interact(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        socket: impl Write + Copy,
        replies: mpsc::Receiver<Reply>,
    ) -> Result<()> {
        let mut dirty = true;
        loop {
            for _ in 0..64 {
                match replies.try_recv() {
                    Ok(reply) => {
                        self.apply(reply)?;
                        dirty = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => bail!("gateway disconnected"),
                }
            }
            // Esc can arrive before the gateway has acknowledged the turn.
            if self.cancel_requested
                && let Some(run) = self.active
            {
                protocol::send(
                    socket,
                    &Command::Cancel {
                        session: self.session,
                        run,
                    },
                )?;
                self.cancel_requested = false;
                self.status = "Cancelling".into();
            }
            dirty |= self.inspector.refresh(socket)?;
            if dirty {
                terminal.draw(|frame| self.draw(frame))?;
                dirty = false;
            }
            if !event::poll(Duration::from_millis(25))? {
                continue;
            }
            dirty = true;
            let Input::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('f') if ctrl && self.approval.is_none() => {
                    self.show_files = !self.show_files
                }
                KeyCode::Char('q' | 'c') if ctrl => return Ok(()),
                code if self.approval.is_some() => {
                    let review = self.approval.as_mut().unwrap();
                    match code {
                        KeyCode::PageDown => review.scroll = review.scroll.saturating_add(8),
                        KeyCode::PageUp => review.scroll = review.scroll.saturating_sub(8),
                        KeyCode::Esc => self.cancel_requested = true,
                        KeyCode::Char(c) if matches!(c, 'n' | 'N') || (ctrl && c == 'y') => {
                            protocol::send(
                                socket,
                                &Command::Decide {
                                    session: self.session,
                                    run: review.run,
                                    call: review.call,
                                    approve: c == 'y',
                                    handoff: None,
                                },
                            )?;
                            self.approval = None;
                        }
                        _ => {}
                    }
                }
                KeyCode::Char('a') if ctrl && self.ready && self.inspector.is_remote() => {
                    protocol::send(
                        socket,
                        &Command::Agents {
                            session: self.session,
                        },
                    )?;
                }
                code if self.agents.is_some() => {
                    let (_, scroll) = self.agents.as_mut().unwrap();
                    match code {
                        KeyCode::PageDown => *scroll = scroll.saturating_add(8),
                        KeyCode::PageUp => *scroll = scroll.saturating_sub(8),
                        KeyCode::Esc => self.agents = None,
                        _ => {}
                    }
                }
                KeyCode::Tab if self.ready => self.inspector.key(key.code),
                code if self.inspector.visible => self.inspector.key(code),
                KeyCode::Esc => {
                    if self.ready && (self.pending || self.active.is_some()) {
                        self.cancel_requested = true;
                    } else {
                        self.input.clear();
                        self.allow_delegation = false;
                    }
                }
                KeyCode::PageUp => self.scroll = self.scroll.saturating_add(8),
                KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(8),
                _ if self.history_only => {}
                KeyCode::Char('g')
                    if ctrl
                        && self.ready
                        && self.inspector.is_remote()
                        && self.active.is_none()
                        && !self.pending =>
                {
                    self.allow_delegation = !self.allow_delegation;
                }
                KeyCode::Enter
                    if self.ready
                        && self.active.is_none()
                        && !self.pending
                        && !self.input.trim().is_empty() =>
                {
                    protocol::send(
                        socket,
                        &Command::Submit {
                            allow_delegation: std::mem::take(&mut self.allow_delegation),
                            approval_version: None,
                            tool_call_limit: None,
                            approval_timeout_seconds: None,
                            session: self.session,
                            request: uuid::Uuid::new_v4().into(),
                            text: std::mem::take(&mut self.input),
                        },
                    )?;
                    self.pending = true;
                    self.scroll = 0;
                }
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Char(c)
                    if !ctrl
                        && !c.is_control()
                        && self.input.len() + c.len_utf8() <= MAX_PROMPT =>
                {
                    self.input.push(c)
                }
                _ => {}
            }
        }
    }
}

pub fn run(
    socket: impl Write + Copy,
    mut reader: BufReader<impl Read + Send + 'static>,
    workspace: &Path,
    session: SessionId,
    shared: Option<String>,
) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(64);
    std::thread::spawn(move || {
        while let Ok(Some(reply)) = protocol::receive(&mut reader) {
            if tx.send(reply).is_err() {
                break;
            }
        }
    });
    let mut chat = Chat {
        destination: None,
        history_only: false,
        approval: None,
        owner: shared.clone().unwrap_or_else(|| "Local owner".into()),
        inspector: crate::inspector::Inspector::new(
            shared.map(|_| workspace.display().to_string()),
        ),
        session,
        workspace: clean(&workspace.display().to_string()),
        cursor: 0,
        active: None,
        ready: false,
        pending: false,
        allow_delegation: false,
        agents: None,
        cancel_requested: false,
        status: "Opening".into(),
        input: String::new(),
        scroll: 0,
        entries: VecDeque::new(),
        show_files: false,
        reading: None,
        streaming: false,
    };
    let result = ratatui::try_init()
        .map_err(anyhow::Error::from)
        .and_then(|mut terminal| chat.interact(&mut terminal, socket, rx));
    ratatui::restore();
    result
}
