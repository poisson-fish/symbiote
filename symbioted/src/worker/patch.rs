//! Single replacement against a specific regular file. All operations are
//! relative to verified directory descriptors, including staging and rename.
use super::*;
use crate::protocol::{Permit, Review};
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

impl Worker {
    fn edit<'a>(&self, action: &'a Tool) -> Result<Edit<'a>> {
        let Tool::Patch {
            path,
            before,
            after,
        } = action
        else {
            anyhow::bail!("expected patch")
        };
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
            text.len() as u64 == meta.len()
                && !text.contains('\0')
                && text.find(before).is_some()
                && text.find(before) == text.rfind(before),
            "ambiguous or stale edit"
        );
        let replacement = text.replacen(before, after, 1);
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
