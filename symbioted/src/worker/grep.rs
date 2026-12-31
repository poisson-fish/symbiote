//! Bounded literal search over the same descriptor-relative files as read.
//! No subprocess, glob expansion or workspace path is passed to the OS.
use super::*;
use crate::protocol::GrepHit;

const ENTRIES: usize = 4096;
const DEPTH: u8 = 24;
const HITS: usize = 16;

struct Scan<'a> {
    query: &'a str,
    entries: usize,
    bytes: u64,
    remaining: usize,
    hits: Vec<GrepHit>,
    truncated: bool,
}

impl Worker {
    pub(super) fn grep(&self, dir: &File, path: &str, query: &str) -> Result<ToolResult> {
        ensure!(dir.metadata()?.is_dir(), "expected a directory");
        let mut scan = Scan {
            query,
            entries: ENTRIES,
            bytes: SCAN_BYTES,
            remaining: MAX_PREVIEW - 64,
            hits: Vec::new(),
            truncated: false,
        };
        scan.walk(self, dir, path, 0)?;
        Ok(ToolResult::Grep {
            hits: scan.hits,
            truncated: scan.truncated,
        })
    }
}

impl Scan<'_> {
    fn walk(&mut self, worker: &Worker, dir: &File, path: &str, depth: u8) -> Result<()> {
        let mut names = Vec::new();
        for entry in Worker::names(dir)? {
            if self.entries == 0 {
                self.truncated = true;
                break;
            }
            self.entries -= 1;
            if let Some(name) = entry?
                && permitted(&name)
            {
                names.push(name);
            }
        }
        names.sort_unstable();
        for name in names {
            if self.bytes == 0 || self.hits.len() == HITS || self.remaining == 0 {
                self.truncated = true;
                break;
            }
            let child = if path == "." {
                name.clone()
            } else {
                format!("{path}/{name}")
            };
            if child.len() > 512 {
                self.truncated = true;
                continue;
            }
            let Ok(file) = worker.child(dir, &name) else {
                continue;
            };
            let meta = file.metadata()?;
            if meta.is_dir() {
                if self.entries == 0
                    || depth + 1 >= DEPTH
                    || matches!(name.as_str(), "node_modules" | "target" | "__pycache__")
                {
                    self.truncated = true;
                } else {
                    self.walk(worker, &file, &child, depth + 1)?;
                }
            } else if meta.is_file() {
                self.search(file, meta.len(), &child)?;
            }
        }
        Ok(())
    }

    fn search(&mut self, file: File, size: u64, path: &str) -> Result<()> {
        // A single large source file may use the remaining scan budget.
        // Stop early on binary data so it cannot crowd out later files.
        let mut data = Vec::new();
        let mut file = file.take(self.bytes);
        while self.bytes > 0 {
            let start = data.len();
            let n = file.by_ref().take(512 * 1024).read_to_end(&mut data)?;
            self.bytes -= n as u64;
            if data[start..].contains(&0) {
                return Ok(());
            }
            if n == 0 || data.len() as u64 >= size {
                break;
            }
        }
        if data.len() as u64 != size {
            self.truncated = true;
            // A partial line is never evidence of a match.
            data.truncate(data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
        }
        let Ok(text) = std::str::from_utf8(&data) else {
            return Ok(());
        };
        for (i, line) in text.lines().enumerate() {
            let Some(pos) = line.find(self.query) else {
                continue;
            };
            if self.hits.len() >= HITS {
                self.truncated = true;
                break;
            }
            let start = line.ceil_char_boundary(pos.saturating_sub(48));
            let end = line.floor_char_boundary((pos + self.query.len() + 48).min(line.len()));
            self.truncated |= start > 0 || end < line.len();
            let hit = GrepHit {
                path: path.to_owned(),
                number: (i + 1) as u32,
                text: line[start..end].to_owned(),
            };
            let cost = serde_json::to_vec(&hit)?.len() + 1;
            if cost > self.remaining {
                self.truncated = true;
                self.remaining = 0;
                break;
            }
            self.remaining -= cost;
            self.hits.push(hit);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn grep(worker: &Worker, path: &str) -> ToolResult {
        worker.execute(&ToolRequest {
            workspace: WORKSPACE.into(),
            action: Tool::Grep {
                path: path.into(),
                query: "needle".into(),
            },
        })
    }

    #[test]
    fn recursive_search_reaches_late_lines_within_the_shared_scan_budget() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut data = "theorem example : True := by trivial\n".repeat(37_731);
        data.push_str("needle\n");
        fs::write(root.join("Challenge.lean"), &data)?;
        let worker = Worker::open(root)?;
        assert!(matches!(grep(&worker, "."),
            ToolResult::Grep { hits, truncated: false }
            if hits.len() == 1 && hits[0].number == 37_732));

        // A partial line at the aggregate boundary cannot supply a hit.
        let mut bounded = vec![b'x'; SCAN_BYTES as usize - data.len() - 6];
        bounded.extend_from_slice(b"needle continued\nneedle\n");
        fs::write(root.join("later"), bounded)?;
        assert!(matches!(grep(&worker, "."),
            ToolResult::Grep { hits, truncated: true }
            if hits.len() == 1 && hits[0].number == 37_732));
        Ok(())
    }

    #[test]
    fn recursive_search_is_relative_filtered_and_bounded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("sub"))?;
        fs::write(root.join("sub/log"), "skip\nneedle one\nneedle two\n")?;
        fs::write(root.join("bin"), b"needle\0")?;
        fs::write(root.join(".hidden"), "needle")?;
        fs::write(root.join("sub/secret.txt"), "needle")?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("sub"), root.join("redirect"))?;
            fs::write(root.join("linked"), "needle")?;
            fs::hard_link(root.join("linked"), root.join("also-linked"))?;
        }
        let worker = Worker::open(root)?;
        let expected = ToolResult::Grep {
            hits: vec![
                GrepHit {
                    path: "sub/log".into(),
                    number: 2,
                    text: "needle one".into(),
                },
                GrepHit {
                    path: "sub/log".into(),
                    number: 3,
                    text: "needle two".into(),
                },
            ],
            truncated: false,
        };
        assert_eq!(grep(&worker, "."), expected);
        assert_eq!(grep(&worker, "sub"), expected);
        assert_eq!(grep(&worker, ".."), ToolResult::Denied);
        assert_eq!(grep(&worker, "sub/log"), ToolResult::Denied);
        fs::write(
            root.join("many"),
            format!("{}needle{}\n", "λ".repeat(128), "\u{1}".repeat(48)).repeat(100),
        )?;
        let preview = grep(&worker, ".");
        assert!(serde_json::to_vec(&preview)?.len() <= MAX_PREVIEW);
        assert!(
            matches!(preview,ToolResult::Grep{hits,truncated:true} if !hits.is_empty() && hits.iter().all(|h|h.text.contains("needle")))
        );
        Ok(())
    }
}
