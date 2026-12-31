//! Only new regular files can be published. One transfer fits in one bounded
//! frame and never exposes the worker's staging name through workspace tools.
use super::*;
use rustix::fs::{linkat, unlinkat};
use sha2::{Digest, Sha256};
use std::io::Write;

pub(crate) const LIMIT: usize = 24 * 1024;

impl Worker {
    fn parent<'a>(&self, path: &'a str) -> Result<(File, &'a str)> {
        self.check_root()?;
        ensure!(path.len() <= 512 && !path.starts_with("./"), "invalid path");
        let (dir, name) = path.rsplit_once('/').unwrap_or((".", path));
        ensure!(permitted(name), "protected name");
        let dir = self.resolve(dir)?;
        ensure!(dir.metadata()?.is_dir(), "not a directory");
        Ok((dir, name))
    }

    #[cfg(feature = "remote-worker")]
    pub(crate) fn export_file(&self, path: &str) -> Result<(String, Vec<u8>)> {
        let (dir, name) = self.parent(path)?;
        let file = self.child(&dir, name)?;
        let m = file.metadata()?;
        ensure!(m.is_file() && m.len() <= LIMIT as u64, "invalid source");
        let mut bytes = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == m.len(), "changed source");
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            path,
            dir.metadata()?.ino(),
            m.dev(),
            m.ino(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
        ))?);
        hash.update(&bytes);
        Ok((format!("{:x}", hash.finalize()), bytes))
    }

    pub(crate) fn vacant(&self, path: &str) -> Result<String> {
        let (dir, name) = self.parent(path)?;
        ensure!(
            matches!(
                statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            ),
            "destination already exists"
        );
        let m = dir.metadata()?;
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                path,
                m.dev(),
                m.ino(),
                m.mode(),
                "absent"
            ))?)
        ))
    }

    pub(crate) fn import_file(
        &self,
        path: &str,
        revision: &str,
        bytes: &[u8],
        live: impl Fn() -> bool,
    ) -> Result<()> {
        ensure!(
            bytes.len() <= LIMIT && live() && self.vacant(path)? == revision,
            "stale copy"
        );
        let (dir, name) = self.parent(path)?;
        let stage = format!(".symbiote-{}", uuid::Uuid::new_v4());
        let mut file = File::from(openat(
            &dir,
            stage.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result: Result<()> = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            let m = statat(&dir, stage.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            let (current, _) = self.parent(path)?;
            ensure!(
                current.metadata()?.ino() == dir.metadata()?.ino()
                    && self.vacant(path)? == revision
                    && m.st_ino == file.metadata()?.ino()
                    && m.st_nlink == 1
                    && live(),
                "copy cancelled or changed"
            );
            // linkat fails atomically if another writer won the name.
            linkat(&dir, stage.as_str(), &dir, name, AtFlags::empty())?;
            Ok(())
        })();
        let removed = unlinkat(&dir, stage.as_str(), AtFlags::empty());
        result?;
        // Once linkat succeeds, the requested name exists. Never return a
        // denial which could cause a caller to repeat an applied operation.
        if removed.is_err() {
            eprintln!("File published, but staging cleanup failed.");
        }
        if dir.sync_all().is_err() {
            eprintln!("File published, but directory durability was not confirmed.");
        }
        Ok(())
    }
}
