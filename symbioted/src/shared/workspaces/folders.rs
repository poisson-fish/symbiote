//! One verified creation request maps to one new directory and one immutable binding.
use super::*;
use crate::protocol::validate_folder_name;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::shared) struct NewWorkspace {
    /// Relative folder returned by list_directories. The empty string is the browse root.
    pub parent: String,
    pub name: String,
    pub label: Option<String>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// Call only after authorizing the owner and the exact reviewed request. Check
/// overlaps and install the worker and its grants in the same write transaction.
pub(in crate::shared) fn create_and_attach(
    dir: &Path,
    db: &mut Connection,
    base: &Path,
    request: &NewWorkspace,
) -> Result<String> {
    create_and_attach_checked(dir, db, base, request, |_| Ok(()))
}

pub(in crate::shared) fn create_and_attach_checked(
    dir: &Path,
    db: &mut Connection,
    base: &Path,
    request: &NewWorkspace,
    authorize: impl FnOnce(&Connection) -> Result<()>,
) -> Result<String> {
    let NewWorkspace {
        parent,
        name,
        label,
        permissions,
    } = request;
    validate_folder_name(name)?;
    if let Some(label) = label.as_deref().filter(|s| !s.trim().is_empty()) {
        display_label(label)?;
    }
    validate_permissions(permissions.patch, permissions.test, permissions.execution())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let state = dir.canonicalize()?;
    let parent = management::browse_directory(base, &state, parent)?;
    let path = parent.join(name);
    ensure!(!state.starts_with(&path), "Private directory");
    check_overlap(dir, &tx, &path)?;
    authorize(&tx)?;
    let register_folder = |root: &str| {
        register(
            dir,
            tx,
            &path,
            None,
            label.as_deref(),
            permissions,
            Some(root),
        )
    };
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Mode, OFlags, fstat, mkdirat, open, openat, statat, unlinkat};
        let flags = OFlags::CLOEXEC | OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        // Walk the canonical path from /, retaining the descriptor for mkdir
        // and cleanup. No component can redirect creation through a symlink.
        let mut pinned = open("/", flags, Mode::empty())?;
        for component in parent.strip_prefix("/")?.components() {
            pinned = openat(&pinned, component.as_os_str(), flags, Mode::empty())?;
        }
        mkdirat(&pinned, name.as_str(), Mode::RWXU).map_err(|err| creation_error(err.into()))?;
        let created = File::from(openat(&pinned, name.as_str(), flags, Mode::empty())?);
        let meta = created.metadata()?;
        let result = register_folder(&node::unix_root(&path, &meta));
        if result.is_err()
            && let Ok(curr) = statat(&pinned, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            && let Ok(original) = fstat(&created)
            && curr.st_dev == original.st_dev
            && curr.st_ino == original.st_ino
        {
            // Never remove user files or recursively remove the selected path.
            let _ = unlinkat(&pinned, name.as_str(), AtFlags::REMOVEDIR);
        }
        result
    }
    #[cfg(windows)]
    {
        // Pinned handles exclude reparse points and deny renames.
        let pinned = symbiote_windows::pin(&parent)?;
        fs::create_dir(&path).map_err(creation_error)?;
        let created = symbiote_windows::child(pinned.last().context("No parent directory")?, name)?;
        let root = digest(format!(
            "windows:{:?}:{}",
            symbiote_windows::identity(&created)?,
            path.display()
        ));
        let result = register_folder(&root);
        if result.is_err() {
            drop(created);
            let _ = fs::remove_dir(&path);
        }
        result
    }
}

fn creation_error(err: std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        anyhow::anyhow!("A file or folder with this name already exists")
    } else {
        anyhow::Error::new(err).context("Could not create the folder in this directory")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(parent: &str, name: &str) -> NewWorkspace {
        NewWorkspace {
            parent: parent.into(),
            name: name.into(),
            label: None,
            permissions: Permissions::default(),
        }
    }

    fn fixture() -> Result<(tempfile::TempDir, PathBuf, PathBuf, Connection)> {
        let temp = tempfile::tempdir()?;
        let base = private_dir(&temp.path().join("home"))?;
        let state = private_dir(&base.join("state"))?;
        relay::ensure_identity(&private_dir(&state.join("link"))?)?;
        setup::gateway::initialize(&state, &json!({"network":"local","owner":"owner"}))?;
        let db = state::init(&state)?;
        Ok((temp, base, state, db))
    }

    #[test]
    fn create_workspace_sets_initial_policy_and_grants_together() -> Result<()> {
        let (_temp, base, state, mut db) = fixture()?;
        fs::create_dir(base.join("Projects"))?;
        let new = request("Projects", "First folder");
        let id = create_and_attach(&state, &mut db, &base, &new)?;
        let policy = &local_policies(&state, &db)?[0];
        assert_eq!(
            policy["workspace"],
            json!(base.join("Projects/First folder"))
        );
        assert_eq!(policy["label"], "First folder");
        assert_eq!(policy["id"], id);
        assert_eq!(policy["enabled"], true);
        assert_eq!(policy["patch"], false);
        assert_eq!(policy["test"], false);
        assert_eq!(policy["execution"], "disabled");
        assert_eq!(policy["approval"], "ask");
        let rights = state::rights(&db, "owner", "lab", policy["worker"].as_str().unwrap())?;
        assert!(rights.contains("read"));
        for grant in ["patch", "test", "approve", "output"] {
            assert!(!rights.contains(grant));
        }
        let mut new = request("", "second");
        new.label = Some("Custom label".into());
        new.permissions.patch = cfg!(unix);
        new.permissions.test = cfg!(target_os = "linux");
        new.permissions.execution = Some("host".into());
        let id = create_and_attach(&state, &mut db, &base, &new)?;
        let policies = local_policies(&state, &db)?;
        let policy = policies.iter().find(|p| p["id"] == id).unwrap();
        assert_eq!(policy["label"], "Custom label");
        assert_eq!(policy["patch"], cfg!(unix));
        assert_eq!(policy["test"], cfg!(target_os = "linux"));
        assert_eq!(policy["execution"], "host");
        assert_eq!(policy["approval"], "ask");
        let rights = state::rights(&db, "owner", "lab", policy["worker"].as_str().unwrap())?;
        assert_eq!(rights.contains("patch"), cfg!(unix));
        assert_eq!(rights.contains("test"), cfg!(target_os = "linux"));
        assert!(rights.contains("approve") && rights.contains("output"));
        Ok(())
    }

    #[test]
    fn create_workspace_refuses_invalid_paths_collisions_and_overlap() -> Result<()> {
        let (temp, base, state, mut db) = fixture()?;
        for name in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a\\b",
            "a:b",
            "bad\nname",
            "NUL",
            "com1.txt",
            "id_rsa",
            "token-store",
            "credentials",
            "file.pem",
            "bad.",
            " padded",
            "a\u{202e}b",
            &"x".repeat(81),
        ] {
            assert!(
                create_and_attach(&state, &mut db, &base, &request("", name)).is_err(),
                "{name:?}"
            );
        }
        let mut invalid = request("", "new");
        invalid.label = Some("\u{202e}label".into());
        assert!(create_and_attach(&state, &mut db, &base, &invalid).is_err());
        invalid.label = None;
        invalid.permissions.execution = Some("unrecognized".into());
        assert!(create_and_attach(&state, &mut db, &base, &invalid).is_err());
        let outside = temp.path().join("outside");
        fs::create_dir(&outside)?;
        fs::create_dir(base.join(".ssh"))?;
        fs::create_dir(base.join("keys.pem"))?;
        fs::write(base.join("exists"), "preserve")?;
        fs::create_dir(base.join("existing"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, base.join("link"))?;
        for parent in [
            "state",
            ".ssh",
            "keys.pem",
            "missing",
            "link",
            "../outside",
            "existing/..",
            outside.to_str().unwrap(),
        ] {
            assert!(
                create_and_attach(&state, &mut db, &base, &request(parent, "new")).is_err(),
                "{parent:?}"
            );
        }
        for name in ["exists", "existing", "state"] {
            assert!(create_and_attach(&state, &mut db, &base, &request("", name)).is_err());
        }
        assert_eq!(fs::read_to_string(base.join("exists"))?, "preserve");
        assert!(base.join("existing").is_dir());
        for parent in [
            &base,
            &state,
            &outside,
            &base.join(".ssh"),
            &base.join("keys.pem"),
        ] {
            assert!(!parent.join("new").exists());
        }
        let first = request("", "outer");
        create_and_attach(&state, &mut db, &base, &first)?;
        db.execute("UPDATE workspaces SET enabled=0", [])?;
        assert!(create_and_attach(&state, &mut db, &base, &first).is_err());
        assert!(create_and_attach(&state, &mut db, &base, &request("outer", "inner")).is_err());
        assert!(!base.join("outer/inner").exists());
        assert_eq!(local_policies(&state, &db)?.len(), 1);
        Ok(())
    }

    #[test]
    fn create_workspace_rolls_back_registration_failure() -> Result<()> {
        let (_temp, base, state, mut db) = fixture()?;
        db.execute_batch(
            "CREATE TEMP TRIGGER reject_grants BEFORE INSERT ON grants
            BEGIN SELECT raise(ABORT, 'failed to store grants'); END;",
        )?;
        let error =
            create_and_attach(&state, &mut db, &base, &request("", "rollback")).unwrap_err();
        assert!(error.to_string().contains("failed to store grants"));
        assert!(!base.join("rollback").exists());
        assert!(local_policies(&state, &db)?.is_empty());
        assert!(
            !fs::read_dir(&state)?
                .flatten()
                .any(|f| f.file_name().to_string_lossy().starts_with("workspace-"))
        );
        Ok(())
    }
}
