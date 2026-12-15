//! The `config_set` override file on disk: an owner-preserving private
//! writer and the cross-process lock around a read-modify-replace.

use crate::error::CommandError;

/// `write_private` could not give the candidate the live file's owner.
#[derive(Debug, thiserror::Error)]
#[error("the override file is owned by {uid}:{gid}; run config_set as that user")]
pub(super) struct OwnerNotKept {
    uid: u32,
    gid: u32,
}

/// Write `bytes` to `candidate` with the live file's permissions, or
/// owner-only (0600) when there is no live file yet: the override can hold
/// secrets, and the rename must never widen who can read them.
pub(super) fn write_private(
    candidate: &std::path::Path,
    live: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    // create_new is O_CREAT|O_EXCL: it never follows a symlink planted at the
    // candidate path. A leftover candidate (crash) is unlinked, not opened.
    opts.write(true).create_new(true);
    if std::fs::symlink_metadata(candidate).is_ok() {
        std::fs::remove_file(candidate)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let existing = std::fs::metadata(live).ok();
        let mode = existing
            .as_ref()
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        opts.mode(mode);
        let mut f = opts.open(candidate)?;
        // The rename replaces the file, so keep its owner and group too: an
        // operator editing as root must not leave the service unable to read
        // its own override. If that is not possible, fail before replacing it.
        if let Some(m) = existing {
            let mine = f.metadata()?;
            if (mine.uid(), mine.gid()) != (m.uid(), m.gid()) {
                if let Err(e) = std::os::unix::fs::fchown(&f, Some(m.uid()), Some(m.gid())) {
                    let _ = std::fs::remove_file(candidate);
                    tracing::warn!(error = %e, "config_set could not keep the override's owner");
                    return Err(std::io::Error::other(OwnerNotKept {
                        uid: m.uid(),
                        gid: m.gid(),
                    }));
                }
            }
        }
        // `mode` is filtered by the umask; set it explicitly as well. Sync
        // before the caller's rename, so a crash cannot leave the live
        // override empty or cut short.
        let written = f
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .and_then(|()| f.write_all(bytes))
            .and_then(|()| f.sync_all());
        if written.is_err() {
            let _ = std::fs::remove_file(candidate);
        }
        written
    }
    #[cfg(not(unix))]
    {
        let _ = live;
        let mut f = opts.open(candidate)?;
        let written = f.write_all(bytes).and_then(|()| f.sync_all());
        if written.is_err() {
            let _ = std::fs::remove_file(candidate);
        }
        written
    }
}

/// True when the ignored config path `ignored` is `key`, inside it, or one of
/// its parents (setting `foo.bar` where no `foo` exists ignores `foo`).
pub(super) fn same_setting(ignored: &str, key: &str) -> bool {
    let (i, k) = (ignored.to_ascii_lowercase(), key.to_ascii_lowercase());
    i == k || k.starts_with(&format!("{i}.")) || i.starts_with(&format!("{k}."))
}

/// How long a `config_set` waits for another one to finish.
pub(super) const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Take an exclusive advisory lock on `.global_config.lock` next to `path`.
/// The OS drops it when the process exits, so a crash never leaves it held.
/// The wait is async, so a caller's timeout cancels it before anything is
/// written.
pub(super) async fn lock_override(
    path: &std::path::Path,
    wait: std::time::Duration,
) -> Result<std::fs::File, CommandError> {
    let lock_path = path.with_file_name(".global_config.lock");
    let file = open_lock_file(&lock_path, path)
        .map_err(|e| CommandError::internal("opening the config lock file", e))?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(CommandError::Conflict(
                    "another config_set is still running; try again".into(),
                ))
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(CommandError::internal("locking the config file", e))
            }
        }
    }
}

/// Open the lock file, creating it empty and world-readable when missing,
/// owned like the override file `live` where possible. Whoever runs
/// `config_set` first (root, say), the override's owner can still take the
/// lock afterwards.
///
/// It is opened for writing where allowed (NFS refuses an exclusive `flock`
/// on a read-only descriptor) and read-only otherwise (enough on local
/// filesystems). Opening never follows a symlink, creating never reuses a
/// path someone else made, and permissions and owner are only ever changed
/// on a file this call just created, through its own descriptor: a symlink
/// or hard link planted in the directory cannot redirect them.
fn open_lock_file(
    lock_path: &std::path::Path,
    live: &std::path::Path,
) -> std::io::Result<std::fs::File> {
    // Two tries: a racing `config_set` may create the file between ours.
    for _ in 0..2 {
        match open_existing(lock_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            other => return other,
        }
        match create_lock_file(lock_path, live) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            other => return other,
        }
    }
    open_existing(lock_path)
}

fn open_existing(lock_path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let open = |write: bool| {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(write);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        opts.open(lock_path)
    };
    let f = match open(true) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => open(false)?,
        other => other?,
    };
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "the config lock path is not a regular file",
        ));
    }
    Ok(f)
}

fn create_lock_file(
    lock_path: &std::path::Path,
    live: &std::path::Path,
) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    // create_new is O_CREAT|O_EXCL: it fails on any existing path, symlinks
    // included, so the file below is always the one just made.
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        opts.mode(0o644);
        let f = opts.open(lock_path)?;
        // `mode` is filtered by the umask; the file is empty, so 0644 is safe.
        f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        if let Ok(m) = std::fs::metadata(live) {
            // Best effort: only root can give the file away, and 0644 already
            // lets any user open it for the lock.
            let _ = std::os::unix::fs::fchown(&f, Some(m.uid()), Some(m.gid()));
        }
        Ok(f)
    }
    #[cfg(not(unix))]
    {
        let _ = live;
        opts.open(lock_path)
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn same_setting_matches_the_key_its_parents_and_children() {
        assert!(same_setting("sever", "sever.port"));
        assert!(same_setting("server.prot", "server.prot"));
        assert!(same_setting("Server.Prot", "server.prot"));
        assert!(same_setting("foo.bar.baz", "foo.bar"));
        assert!(!same_setting("server.port2", "server.port"));
        assert!(!same_setting("serverx", "server.port"));
    }

    #[tokio::test]
    async fn a_second_writer_waits_then_gets_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let held = lock_override(&live, Duration::ZERO).await.unwrap();
        // flock locks belong to the open file, so this conflicts even in one
        // process, exactly as a second `appctl call` would.
        let err = lock_override(&live, Duration::from_millis(120))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::Conflict(_)), "{err}");
        drop(held);
        assert!(lock_override(&live, Duration::ZERO).await.is_ok());
    }

    #[tokio::test]
    async fn a_timeout_while_waiting_cancels_the_wait() {
        // The caller's deadline (appctl call --timeout) must stop the wait,
        // not a sleep that holds the thread until the lock frees.
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let held = lock_override(&live, Duration::ZERO).await.unwrap();
        let waited = tokio::time::timeout(
            Duration::from_millis(100),
            lock_override(&live, Duration::from_secs(5)),
        )
        .await;
        assert!(waited.is_err(), "the timeout cancelled the wait");
        drop(held);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_lock_path_is_refused_and_its_target_untouched() {
        // Someone who can write the directory plants a symlink where the lock
        // goes: config_set must not open, chmod or chown what it points to.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "s").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join(".global_config.lock")).unwrap();
        assert!(lock_override(&live, Duration::ZERO).await.is_err());
        let mode = std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_only_lock_file_still_locks() {
        // A lock file another user created (here: one we cannot write) must
        // not stop the next config_set from taking the lock.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let lock = dir.path().join(".global_config.lock");
        std::fs::write(&lock, "").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(lock_override(&live, Duration::ZERO).await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_lock_file_is_readable_by_everyone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        drop(lock_override(&live, Duration::ZERO).await.unwrap());
        let lock = dir.path().join(".global_config.lock");
        let mode = std::fs::metadata(lock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
}

#[cfg(all(test, unix))]
mod perm_tests {
    use super::write_private;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn new_override_is_owner_only_and_existing_mode_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let cand = dir.path().join("cand.yaml");
        write_private(&cand, &live, b"a: 1\n").unwrap();
        assert_eq!(mode(&cand), 0o600);

        std::fs::write(&live, "a: 1\n").unwrap();
        std::fs::set_permissions(&live, std::fs::Permissions::from_mode(0o640)).unwrap();
        let cand2 = dir.path().join("cand2.yaml");
        write_private(&cand2, &live, b"a: 2\n").unwrap();
        assert_eq!(mode(&cand2), 0o640);
    }

    #[test]
    fn a_symlink_at_the_candidate_path_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "untouched").unwrap();
        let cand = dir.path().join("cand.yaml");
        std::os::unix::fs::symlink(&victim, &cand).unwrap();
        write_private(&cand, &live, b"a: 1\n").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        assert!(!std::fs::symlink_metadata(&cand)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn replacement_keeps_the_live_files_owner() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        std::fs::write(&live, "a: 1\n").unwrap();
        let me = std::fs::metadata(&live).unwrap();
        // Only root can hand a file to another user; elsewhere this checks
        // that an unchanged owner is left alone.
        let (uid, gid) = if me.uid() == 0 {
            (65534, 65534)
        } else {
            (me.uid(), me.gid())
        };
        std::os::unix::fs::chown(&live, Some(uid), Some(gid)).unwrap();
        let cand = dir.path().join("cand.yaml");
        write_private(&cand, &live, b"a: 2\n").unwrap();
        let got = std::fs::metadata(&cand).unwrap();
        assert_eq!((got.uid(), got.gid()), (uid, gid));
    }
}
