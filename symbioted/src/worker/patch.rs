//! One atomic edit against a specific regular file. All operations are
//! relative to verified directory descriptors, including staging and rename.
use super::*;
use crate::protocol::{LineEdit, Permit, Review};
use rustix::fs::{fchmod, renameat, unlinkat};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

struct Edit<'a> {
    parent: File,
    name: &'a str,
    original: File,
    replacement: String,
    review: Review,
}

// Validation excludes overlapping ranges and embedded line separators.
// Copy every untouched byte verbatim, including mixed line endings.
fn replace_lines(text: &str, edits: &[LineEdit]) -> Result<String> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut sorted: Vec<_> = edits.iter().collect();
    sorted.sort_by_key(|edit| edit.start);
    let mut cursor = 0;
    let mut out = String::new();
    let eol = |line: &str| if line.ends_with("\r\n") { "\r\n" } else { "\n" };
    for edit in sorted {
        let start = (edit.start - 1) as usize;
        let end = start + edit.count as usize;
        ensure!(cursor <= start && end <= lines.len(), "out of bounds");
        out.extend(lines[cursor..start].iter().copied());
        let separator = lines
            .get(start)
            .filter(|s| s.ends_with('\n'))
            .or_else(|| lines[..start].iter().rev().find(|s| s.ends_with('\n')))
            .map_or("\n", |s| eol(s));
        if !edit.lines.is_empty() && start == lines.len() && !out.is_empty() && !out.ends_with('\n')
        {
            out.push_str(separator);
        }
        for (i, line) in edit.lines.iter().enumerate() {
            out.push_str(line);
            if i + 1 < edit.lines.len()
                || end < lines.len()
                || text.ends_with('\n')
                || line.is_empty()
            {
                out.push_str(
                    lines
                        .get(start + i)
                        .filter(|s| s.ends_with('\n') && start + i < end)
                        .map_or(separator, |s| eol(s)),
                );
            }
        }
        cursor = end;
    }
    out.extend(lines[cursor..].iter().copied());
    ensure!(
        out != text && out.len() <= 128 * 1024,
        "no change or oversized file"
    );
    Ok(out)
}

impl Worker {
    fn edit<'a>(&self, action: &'a Tool) -> Result<Edit<'a>> {
        let path = action.path();
        self.check_root()?;
        action.validate()?;
        ensure!(!path.starts_with("./"), "noncanonical path");
        let (dir, name) = path.rsplit_once('/').unwrap_or((".", path));
        let parent = self.resolve(dir)?;
        let original = self.child(&parent, name)?;
        let meta = original.metadata()?;
        ensure!(
            meta.is_file()
                && meta.len() <= 128 * 1024
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.mode() & 0o7200 == 0o200,
            "not editable"
        );
        let mut text = String::new();
        (&original).take(128 * 1024 + 1).read_to_string(&mut text)?;
        ensure!(
            text.len() as u64 == meta.len() && !text.contains('\0'),
            "stale or binary file"
        );
        let replacement = match action {
            Tool::Patch { before, after, .. } => {
                ensure!(
                    text.contains(before) && text.find(before) == text.rfind(before),
                    "ambiguous or stale edit"
                );
                text.replacen(before, after, 1)
            }
            Tool::EditLines {
                revision, edits, ..
            } => {
                ensure!(
                    *revision == read_revision(text.as_bytes(), meta.len()),
                    "stale edit"
                );
                replace_lines(&text, edits)?
            }
            _ => anyhow::bail!("expected patch or line edit"),
        };
        let detail = similar::TextDiff::configure()
            .timeout(Duration::from_millis(100))
            .diff_lines(&text, &replacement)
            .unified_diff()
            .header(path, path)
            .to_string();
        ensure!(detail.len() <= 8192, "diff too large");
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&(
            path,
            parent.metadata()?.ino(),
            meta.dev(),
            meta.ino(),
            meta.mode(),
            meta.mtime(),
            meta.mtime_nsec(),
        ))?);
        digest.update(text);
        let review = Review {
            policy: "local-patch-v1".into(),
            revision: format!("{:x}", digest.finalize()),
            detail,
        };
        Ok(Edit {
            parent,
            name,
            original,
            replacement,
            review,
        })
    }

    fn create_review(&self, path: &str, content: &str) -> Result<(String, Review)> {
        let vacant = self.vacant(path)?;
        let revision = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&vacant, content))?)
        );
        let detail = similar::TextDiff::configure()
            .timeout(Duration::from_millis(100))
            .diff_lines("", content)
            .unified_diff()
            .header("/dev/null", path)
            .to_string();
        ensure!(detail.len() <= 8192, "diff too large");
        Ok((
            vacant,
            Review {
                policy: "local-create-v1".into(),
                revision,
                detail: if content.is_empty() {
                    format!("Create empty file {path}")
                } else {
                    detail
                },
            },
        ))
    }

    pub(super) fn review_patch(&self, action: &Tool) -> Result<Review> {
        if let Tool::Create { path, content } = action {
            return Ok(self.create_review(path, content)?.1);
        }
        Ok(self.edit(action)?.review)
    }

    pub(super) fn apply(
        &self,
        permit: &Permit,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<ToolResult> {
        let action = &permit.request().action;
        if let Tool::Create { path, content } = action {
            let (vacant, review) = self.create_review(path, content)?;
            self.import_file(path, &vacant, content.as_bytes(), || {
                permit.valid(&review, cancel) && Instant::now() < deadline
            })?;
            return Ok(ToolResult::Applied);
        }
        let edit = self.edit(action)?;
        edit.original.try_lock()?;
        ensure!(permit.valid(&edit.review, cancel), "review expired");
        let stage = format!(".symbiote-{}", uuid::Uuid::new_v4());
        let mut output = File::from(openat(
            &edit.parent,
            stage.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result = (|| {
            output.write_all(edit.replacement.as_bytes())?;
            fchmod(
                &output,
                Mode::from_raw_mode((edit.original.metadata()?.mode() & 0o777) as _),
            )?;
            output.sync_all()?;
            let current = self.edit(action)?;
            let staged = statat(&edit.parent, stage.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            ensure!(
                staged.st_ino == output.metadata()?.ino()
                    && staged.st_nlink == 1
                    && permit.valid(&current.review, cancel)
                    && Instant::now() < deadline,
                "stale patch"
            );
            renameat(&edit.parent, stage.as_str(), &edit.parent, edit.name)?;
            Ok(ToolResult::Applied)
        })();
        if result.is_err() {
            let _ = unlinkat(&edit.parent, stage.as_str(), AtFlags::empty());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn line_edits_are_revision_bound_atomic_and_keep_crlf_and_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let worker = Worker::open(tmp.path())?;
        let file = tmp.path().join("example");
        let source = "one\r\ntwo\r\nthree\r\nfour";
        fs::write(&file, source)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750))?;
        let request = |action| ToolRequest {
            workspace: WORKSPACE.into(),
            action,
        };
        let read = |start| {
            worker.execute(&request(Tool::Read {
                path: "example".into(),
                start,
                count: 2,
            }))
        };
        let ToolResult::Read {
            revision: Some(revision),
            start: Some(2),
            end: Some(3),
            next_start: Some(4),
            ..
        } = read(2)
        else {
            panic!("missing page metadata")
        };
        assert!(
            matches!(read(4), ToolResult::Read { revision: Some(r), start:Some(4), end:Some(4), next_start:None, .. } if r == revision)
        );
        let make = |start, count, lines: &[&str]| LineEdit {
            start,
            count,
            lines: lines.iter().map(|s| (*s).into()).collect(),
        };
        let edit = |edits| {
            request(Tool::EditLines {
                path: "example".into(),
                revision: revision.clone(),
                edits,
            })
        };
        for edits in [
            vec![make(2, 2, &["r"]), make(3, 1, &[])],
            vec![make(3, 0, &["i"]), make(2, 2, &[])],
            vec![make(2, 0, &["i"]), make(2, 1, &[])],
            vec![make(1, 1, &[]), make(5, 1, &[])],
            vec![make(0, 1, &[])],
            vec![make(1, 1, &["bad\nline"])],
            vec![make(u32::MAX, 1, &[])],
        ] {
            assert!(matches!(worker.decide(&edit(edits)), Decision::Deny));
        }
        let request = edit(vec![
            make(3, 1, &[]),
            make(1, 0, &["above"]),
            make(2, 1, &["A", "B"]),
            make(5, 0, &["last"]),
        ]);
        let Decision::Approval(review) = worker.decide(&request) else {
            panic!("missing review")
        };
        assert!(review.detail.contains("+above") && review.detail.contains("-three"));
        assert_eq!(worker.execute(&request), ToolResult::Denied);
        assert_eq!(fs::read_to_string(&file)?, source);
        let expires = Instant::now() + Duration::from_secs(20);
        let commit = |review| {
            worker.approved(
                Permit {
                    request: request.clone(),
                    review,
                    expires,
                },
                &AtomicBool::new(false),
                expires,
            )
        };
        fs::write(&file, "changed\r\n")?;
        assert!(matches!(worker.decide(&request), Decision::Deny));
        assert_eq!(commit(review), ToolResult::Denied);
        assert_eq!(fs::read_to_string(&file)?, "changed\r\n");
        fs::write(&file, source)?;
        let Decision::Approval(review) = worker.decide(&request) else {
            panic!("missing review")
        };
        assert_eq!(commit(review), ToolResult::Applied);
        assert_eq!(
            fs::read_to_string(&file)?,
            "above\r\none\r\nA\r\nB\r\nfour\r\nlast"
        );
        assert_eq!(file.metadata()?.mode() & 0o777, 0o750);
        assert!(matches!(worker.decide(&request), Decision::Deny));
        Ok(())
    }

    #[test]
    fn creation_requires_current_vacancy_content_and_permit() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("sub"))?;
        let worker = Worker::open(root)?;
        let request = |path: &str| ToolRequest {
            workspace: WORKSPACE.into(),
            action: Tool::Create {
                path: path.into(),
                content: "first\n".into(),
            },
        };
        let req = request("sub/new");
        let expires = Instant::now() + Duration::from_secs(20);
        let Decision::Approval(review) = worker.decide(&req) else {
            panic!("missing review")
        };
        assert!(review.detail.contains("+first"));
        let commit = |request, review, cancel| {
            worker.approved(
                Permit {
                    request,
                    review,
                    expires,
                },
                &AtomicBool::new(cancel),
                expires,
            )
        };
        assert_eq!(worker.execute(&req), ToolResult::Denied);
        assert_eq!(
            commit(req.clone(), review.clone(), true),
            ToolResult::Denied
        );
        let mut different = req.clone();
        different.action = Tool::Create {
            path: "sub/new".into(),
            content: "different".into(),
        };
        assert_eq!(commit(different, review.clone(), false), ToolResult::Denied);
        let target = root.join("sub/new");
        assert!(!target.exists());
        fs::write(&target, "won the race")?;
        assert_eq!(
            commit(req.clone(), review.clone(), false),
            ToolResult::Denied
        );
        assert_eq!(fs::read_to_string(&target)?, "won the race");
        fs::rename(root.join("sub"), root.join("moved"))?;
        fs::create_dir(root.join("sub"))?;
        assert_eq!(commit(req.clone(), review, false), ToolResult::Denied);
        assert!(!target.exists());
        let Decision::Approval(review) = worker.decide(&req) else {
            panic!("missing review")
        };
        assert_eq!(commit(req, review, false), ToolResult::Applied);
        assert_eq!(fs::read_to_string(&target)?, "first\n");
        std::os::unix::fs::symlink(root.join("sub"), root.join("redirect"))?;
        std::os::unix::fs::symlink(root.join("missing"), root.join("link"))?;
        for path in [
            "sub/new",
            "./file",
            "../file",
            "secret.txt",
            ".env",
            "link",
            "redirect/file",
        ] {
            assert!(
                matches!(worker.decide(&request(path)), Decision::Deny),
                "{path}"
            );
        }
        Ok(())
    }
}
