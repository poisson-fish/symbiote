//! Every lookup starts at the owner's open directory. Never reopen a checked
//! path by name from the process working directory.
#[cfg(feature = "remote-worker")]
mod command;
#[cfg(feature = "remote-worker")]
pub(crate) use command::CommandInput;
mod grep;
mod inspect;
#[cfg(unix)]
mod patch;
#[cfg(target_os = "linux")]
mod sandbox;
#[cfg(unix)]
mod transfer;

#[cfg(unix)]
use crate::protocol::Permit;
use crate::protocol::{Decision, Effect};
use std::sync::Mutex;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;

use crate::metadata::Access;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Result, ensure};
#[cfg(unix)]
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};

use crate::protocol::{MAX_PREVIEW, SourceLine, Tool, ToolRequest, ToolResult, Tools, WORKSPACE};

const SCAN_BYTES: u64 = 8 * 1024 * 1024;
const LIST_LIMIT: usize = 256;
#[cfg(unix)]
const OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY);

pub struct Worker {
    root: File,
    #[cfg(windows)]
    _parents: Vec<File>,
    #[cfg(unix)]
    location: std::path::PathBuf,
    output: Mutex<Option<(String, Instant, String)>>,
    #[cfg(target_os = "linux")]
    sandbox: std::sync::OnceLock<bool>,
    access: Access,
    started: Instant,
    calls: AtomicU64,
    denied: AtomicU64,
    active: AtomicU64,
}

pub(crate) use crate::protocol::permitted;

impl Worker {
    pub fn open(root: &Path) -> Result<Self> {
        #[cfg(windows)]
        let mut parents = symbiote_windows::pin(root)?;
        #[cfg(windows)]
        let root = parents.pop().unwrap();
        #[cfg(unix)]
        let location = root.canonicalize()?;
        #[cfg(unix)]
        let root = open(root, OPEN_FLAGS | OFlags::DIRECTORY, Mode::empty())?.into();
        Ok(Self {
            root,
            #[cfg(unix)]
            location,
            #[cfg(windows)]
            _parents: parents,
            output: Mutex::default(),
            #[cfg(target_os = "linux")]
            sandbox: std::sync::OnceLock::new(),
            access: Access::default(),
            started: Instant::now(),
            calls: AtomicU64::default(),
            denied: AtomicU64::default(),
            active: AtomicU64::default(),
        })
    }

    #[cfg(unix)]
    fn check_root(&self) -> Result<()> {
        let current = std::fs::symlink_metadata(&self.location)?;
        let granted = self.root.metadata()?;
        ensure!(
            current.is_dir() && current.dev() == granted.dev() && current.ino() == granted.ino(),
            "workspace moved"
        );
        Ok(())
    }

    pub fn with_metadata(mut self, access: Access) -> Self {
        self.access = access;
        self
    }

    /// Reject links, devices and FIFOs before opening. Check the resulting
    /// descriptor too, including file identity in case the entry was replaced.
    #[cfg(unix)]
    fn child(&self, dir: &File, name: &str) -> Result<File> {
        ensure!(permitted(name), "protected path");
        let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let flags = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => OPEN_FLAGS | OFlags::DIRECTORY,
            FileType::RegularFile if stat.st_nlink == 1 => OPEN_FLAGS,
            _ => anyhow::bail!("disallowed file type"),
        };
        let file = File::from(openat(dir, name, flags, Mode::empty())?);
        let meta = file.metadata()?;
        ensure!(
            meta.dev() == self.root.metadata()?.dev()
                && meta.ino() == stat.st_ino
                && (meta.is_dir() || (meta.is_file() && meta.nlink() == 1)),
            "invalid entry"
        );
        Ok(file)
    }

    #[cfg(windows)]
    fn child(&self, dir: &File, name: &str) -> Result<File> {
        ensure!(permitted(name), "protected path");
        symbiote_windows::child(dir, name)
    }

    #[cfg(unix)]
    fn resolve(&self, path: &str) -> Result<File> {
        let mut dir = self.root.try_clone()?;
        if path != "." {
            for name in path.split('/') {
                dir = self.child(&dir, name)?;
            }
        }
        Ok(dir)
    }

    #[cfg(windows)]
    fn resolve(&self, path: &str) -> Result<Vec<File>> {
        let mut pinned = vec![self.root.try_clone()?];
        if path != "." {
            for name in path.split('/') {
                pinned.push(self.child(pinned.last().unwrap(), name)?);
            }
        }
        Ok(pinned)
    }

    #[cfg(all(target_os = "linux", feature = "remote-worker"))]
    pub(crate) fn check_shared_roots(&self, state: &Path) -> Result<()> {
        if sandbox::check_filesystem(&self.root)? {
            sandbox::check_filesystem(&File::open(state)?)?;
        }
        Ok(())
    }

    #[cfg(all(windows, feature = "remote-worker"))]
    pub(crate) fn binding(&self) -> Result<String> {
        Ok(format!(
            "windows:{:?}:{}",
            symbiote_windows::identity(&self.root)?,
            symbiote_windows::location(&self.root)?.display()
        ))
    }

    fn names(dir: &File) -> Result<impl Iterator<Item = Result<Option<String>>> + '_> {
        #[cfg(unix)]
        let names = Dir::read_from(dir)?.map(|entry| {
            Ok::<_, anyhow::Error>(entry?.file_name().to_str().ok().map(str::to_owned))
        });
        #[cfg(windows)]
        let names = std::fs::read_dir(symbiote_windows::location(dir)?)?
            .map(|entry| Ok::<_, anyhow::Error>(entry?.file_name().into_string().ok()));
        Ok(names)
    }

    fn list(&self, dir: &File) -> Result<ToolResult> {
        let mut entries = Vec::new();
        let mut truncated = false;
        for (index, name) in Self::names(dir)?.enumerate() {
            if index >= LIST_LIMIT {
                truncated = true;
                break;
            }
            let Some(name) = name? else { continue };
            if !permitted(&name) {
                continue;
            }
            let entry = self.child(dir, &name);
            if let Ok(child) = entry {
                let suffix = if child.metadata()?.is_dir() { "/" } else { "" };
                entries.push(format!("{name}{suffix}"));
            }
        }
        entries.sort();
        let mut remaining = MAX_PREVIEW - 64;
        let mut count = 0;
        for entry in &entries {
            let size = serde_json::to_vec(entry)?.len() + 1;
            if size > remaining {
                truncated = true;
                break;
            }
            remaining -= size;
            count += 1;
        }
        entries.truncate(count);
        Ok(ToolResult::List { entries, truncated })
    }

    fn run(&self, request: &ToolRequest) -> Result<ToolResult> {
        ensure!(request.workspace == WORKSPACE, "unknown workspace");
        request.action.validate()?;
        ensure!(request.action.effect() == Effect::Read, "approval required");
        if let Tool::Range {
            handle,
            offset,
            bytes,
        } = &request.action
        {
            let cache = self.output.lock().unwrap();
            let (_, _, data) = cache
                .as_ref()
                .filter(|(id, expires, _)| id == handle && Instant::now() < *expires)
                .ok_or_else(|| anyhow::anyhow!("expired handle"))?;
            let start = *offset as usize;
            ensure!(data.is_char_boundary(start), "bad offset");
            return Ok(output_page(data, start, *bytes as usize, "range", handle));
        }
        let resolved = self.resolve(request.action.path())?;
        #[cfg(unix)]
        let file = &resolved;
        #[cfg(windows)]
        let file = resolved.last().unwrap();
        if let Tool::Grep { path, query } = &request.action {
            return self.grep(file, path, query);
        }
        if let Tool::List { .. } = request.action {
            return self.list(file);
        }
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "expected a regular file");
        // Hash the same bounded byte snapshot used to render the excerpt.
        // Do not require the bytes after a requested page to be UTF-8.
        let mut snapshot = Vec::new();
        let revision = if matches!(request.action, Tool::Read { .. }) {
            file.take(SCAN_BYTES).read_to_end(&mut snapshot)?;
            ensure!(
                snapshot.len() as u64 == meta.len().min(SCAN_BYTES),
                "file changed"
            );
            Some(read_revision(&snapshot, meta.len()))
        } else {
            None
        };
        let mut bytes = snapshot.as_slice();
        let source: &mut dyn Read = if revision.is_some() {
            &mut bytes
        } else {
            &mut &*file
        };
        let mut reader = BufReader::new(source).take(SCAN_BYTES);
        let mut line = String::new();
        let mut selected = Vec::new();
        let mut remaining = MAX_PREVIEW - 192;
        let mut truncated = false;
        let mut next_start = None;
        for number in 1.. {
            line.clear();
            let size = reader.read_line(&mut line)?;
            // Never present a partial line at the scan boundary as a match.
            if reader.limit() == 0 && meta.len() > SCAN_BYTES && !line.ends_with('\n') {
                truncated = true;
                break;
            }
            if size == 0 {
                break;
            }
            let text = line.trim_end_matches(['\r', '\n']);
            match &request.action {
                Tool::Search { query, .. } if text.contains(query) => {
                    let hit = preview(number, text, &mut truncated);
                    return Ok(ToolResult::Search {
                        hit: Some(hit),
                        truncated,
                    });
                }
                Tool::Read { start, count, .. } if number >= *start => {
                    let mut row = preview(number, text, &mut truncated);
                    let mut size = serde_json::to_vec(&row)?.len() + 1;
                    if size > remaining {
                        truncated = true;
                        if !selected.is_empty() {
                            next_start = Some(number);
                            break;
                        }
                        // An escape-heavy first row must still make progress.
                        row.text
                            .truncate(row.text.floor_char_boundary((remaining - 48) / 6));
                        size = serde_json::to_vec(&row)?.len() + 1;
                    }
                    remaining -= size;
                    selected.push(row);
                    let offset = SCAN_BYTES - reader.limit();
                    next_start = (offset < snapshot.len() as u64).then_some(number + 1);
                    truncated |= offset == SCAN_BYTES && meta.len() > SCAN_BYTES;
                    if selected.len() == *count as usize {
                        break;
                    }
                }
                _ => {}
            }
        }
        Ok(match request.action {
            Tool::Search { .. } => ToolResult::Search {
                hit: None,
                truncated,
            },
            _ => ToolResult::Read {
                revision,
                start: selected.first().map(|row| row.number),
                end: selected.last().map(|row| row.number),
                next_start,
                lines: selected,
                truncated,
            },
        })
    }
}

fn read_revision(bytes: &[u8], len: u64) -> String {
    use sha2::{Digest, Sha256};
    // Larger files are read-only and capped by SCAN_BYTES.
    format!(
        "{:x}",
        Sha256::new()
            .chain_update(len.to_be_bytes())
            .chain_update(bytes)
            .finalize()
    )
}

fn preview(number: u32, line: &str, truncated: &mut bool) -> SourceLine {
    // Even a byte escaped to "\u0000" must fit in the serialized result.
    let end = line.floor_char_boundary(320);
    *truncated |= end < line.len();
    SourceLine {
        number,
        text: line[..end].to_owned(),
    }
}

// Ranges stay contiguous. The initial preview includes the end of long logs
// where test failures usually appear. Omitted offsets are original UTF-8 bytes.
// Bound the encoded JSON too, including control characters escaped as \uXXXX.
fn output_page(data: &str, start: usize, limit: usize, status: &str, id: &str) -> ToolResult {
    let mut budget = limit.min(crate::protocol::OUTPUT_BYTES as usize);
    loop {
        let end = data.floor_char_boundary(start.saturating_add(budget).min(data.len()));
        let (text, omitted_bytes) = if status != "range" && end < data.len() {
            let head = data.floor_char_boundary(budget / 3);
            let tail = data.ceil_char_boundary(data.len() - (budget - head));
            let text = format!(
                "{}\n[bytes {head}..{tail} omitted]\n{}",
                &data[..head],
                &data[tail..]
            );
            (text, tail - head)
        } else {
            (data[start..end].to_string(), data.len() - end)
        };
        let result = ToolResult::Output {
            status: status.to_owned(),
            text,
            omitted_bytes,
            handle: (omitted_bytes > 0).then(|| id.to_owned()),
        };
        if serde_json::to_vec(&result).is_ok_and(|v| v.len() <= MAX_PREVIEW) {
            return result;
        }
        if budget <= 4 {
            return ToolResult::Denied;
        }
        budget = budget * 3 / 4;
    }
}

impl Tools for Worker {
    fn file_tool(&self, name: &str) -> bool {
        name == "grep" || (matches!(name, "create" | "edit_lines") && cfg!(unix))
    }
    fn supports(&self, effect: Effect) -> bool {
        match effect {
            Effect::Disclose => false,
            Effect::Read => true,
            Effect::Write => cfg!(unix),
            #[cfg(target_os = "linux")]
            Effect::Execute => {
                sandbox::check_host(&self.root).is_ok()
                    && *self.sandbox.get_or_init(sandbox::available)
            }
            #[cfg(not(target_os = "linux"))]
            Effect::Execute => false,
        }
    }

    fn decide(&self, request: &ToolRequest) -> Decision {
        if request.workspace != WORKSPACE
            || request.action.validate().is_err()
            || !self.supports(request.action.effect())
        {
            return Decision::Deny;
        }
        #[cfg(windows)]
        {
            Decision::Allow
        }
        #[cfg(unix)]
        match request.action.effect() {
            Effect::Read => return Decision::Allow,
            Effect::Write => self.review_patch(&request.action),
            #[cfg(target_os = "linux")]
            Effect::Execute => self.review_test(&request.action),
            _ => return Decision::Deny,
        }
        .map(Decision::Approval)
        .unwrap_or(Decision::Deny)
    }

    #[cfg(unix)]
    fn approved(&self, permit: Permit, cancel: &AtomicBool, deadline: Instant) -> ToolResult {
        let request = permit.request();
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
        let result = (|| {
            let effect = request.action.effect();
            ensure!(
                request.workspace == WORKSPACE
                    && self.supports(effect)
                    && Instant::now() < deadline,
                "denied"
            );
            request.action.validate()?;
            match effect {
                Effect::Write => self.apply(&permit, cancel, deadline),
                #[cfg(target_os = "linux")]
                Effect::Execute => self.run_test(&permit, cancel, deadline),
                _ => anyhow::bail!("unsupported effect"),
            }
        })()
        .unwrap_or_else(|_| {
            self.denied.fetch_add(1, Ordering::Relaxed);
            ToolResult::Denied
        });
        self.active.fetch_sub(1, Ordering::Relaxed);
        result
    }

    fn execute(&self, request: &ToolRequest) -> ToolResult {
        // Do not leak details about denied paths, including their existence.
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
        let result = self.run(request).unwrap_or_else(|_| {
            self.denied.fetch_add(1, Ordering::Relaxed);
            ToolResult::Denied
        });
        self.active.fetch_sub(1, Ordering::Relaxed);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_output_includes_the_failure_and_ranges_are_contiguous() -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        let data = format!("start{}assertion failed", "界".repeat(1500));
        let preview = output_page(&data, 0, 1536, "exit 1", &id);
        let ToolResult::Output {
            text,
            handle,
            omitted_bytes,
            ..
        } = preview
        else {
            panic!()
        };
        assert!(text.starts_with("start") && text.ends_with("assertion failed"));
        assert_eq!(handle.as_ref(), Some(&id));
        assert!(omitted_bytes >= data.len() - 1536);
        let escaped = "\u{1}世界\n".repeat(600);
        for output in [data, escaped] {
            let mut start = 0;
            while start < output.len() {
                let page = output_page(&output, start, 1536, "range", &id);
                assert!(serde_json::to_vec(&page)?.len() <= MAX_PREVIEW);
                let ToolResult::Output {
                    text,
                    omitted_bytes,
                    ..
                } = page
                else {
                    panic!()
                };
                assert!(!text.is_empty());
                assert!(output[start..].starts_with(&text));
                start += text.len();
                assert_eq!(omitted_bytes, output.len() - start);
            }
        }
        Ok(())
    }

    #[test]
    fn expired_and_foreign_handles_are_denied() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let worker = Worker::open(tmp.path())?;
        let id = uuid::Uuid::new_v4().to_string();
        let range = |handle| {
            worker.execute(&ToolRequest {
                workspace: WORKSPACE.into(),
                action: Tool::Range {
                    handle,
                    offset: 1,
                    bytes: 2,
                },
            })
        };
        let set_expiry =
            |expires| *worker.output.lock().unwrap() = Some((id.clone(), expires, "abcd".into()));
        set_expiry(Instant::now() + std::time::Duration::from_secs(60));
        assert!(
            matches!(range(id.clone()),ToolResult::Output{text,omitted_bytes:1,..} if text=="bc")
        );
        assert_eq!(range(uuid::Uuid::new_v4().to_string()), ToolResult::Denied);
        set_expiry(Instant::now());
        assert_eq!(range(id), ToolResult::Denied);
        Ok(())
    }
}
