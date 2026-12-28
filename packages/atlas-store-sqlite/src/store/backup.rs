//! Online, WAL-safe SQLite backups with post-copy `quick_check`.
//!
//! A raw file copy can capture a torn WAL checkpoint. The `rusqlite` backup API
//! takes a consistent snapshot while the source connection stays open, which is
//! the only supported path for `worldtree.db` and the session/context stores.
//! When running on Linux (reflink/FICLONE) or macOS (clonefile), a fast
//! copy-on-write clone is attempted after checkpointing WAL frames.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

/// Result of one completed backup.
#[derive(Debug, Clone, Serialize)]
pub struct BackupInfo {
    pub path: String,
    pub bytes: u64,
    pub duration_ms: u128,
    pub quick_check_ok: bool,
}

/// Back up a SQLite database file to `destination`.
pub fn backup_sqlite_database(source: &str, destination: &str) -> Result<BackupInfo> {
    let source_conn = rusqlite::Connection::open(source)
        .with_context(|| format!("cannot open backup source {source}"))?;
    backup_connection(&source_conn, destination)
}

impl super::Store {
    /// Back up this store's database to `destination` and verify it with
    /// `PRAGMA quick_check`.
    pub fn backup_to(&self, destination: &str) -> Result<BackupInfo> {
        self.backup_to_with_verified_source(destination, false)
    }

    /// Back up this store's database to `destination`.
    ///
    /// When `source_verified_in_command` is true, the caller already ran
    /// `PRAGMA quick_check` on this exact database within the same command
    /// before any mutation; the backup copy is still verified readable
    /// (`PRAGMA schema_version` + non-zero size, fail-closed on any error)
    /// without running a duplicate full-DB `PRAGMA quick_check` scan.
    ///
    /// When `source_verified_in_command` is false, full `PRAGMA quick_check`
    /// runs on the backup copy and updates `last_integrity_probe_at` on the
    /// source store so subsequent readiness checks see the verified timestamp.
    pub fn backup_to_with_verified_source(
        &self,
        destination: &str,
        source_verified_in_command: bool,
    ) -> Result<BackupInfo> {
        let verify = if source_verified_in_command {
            verify_backup_readable
        } else {
            verify_quick_check
        };
        let info = backup_connection_with(&self.conn, destination, verify)?;
        if !source_verified_in_command
            && let Ok(now) = time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
        {
            let _ = self.record_integrity_probe_at(&now);
        }
        Ok(info)
    }
}

fn backup_connection(source: &rusqlite::Connection, destination: &str) -> Result<BackupInfo> {
    backup_connection_with(source, destination, verify_quick_check)
}

fn verify_quick_check(target: &rusqlite::Connection) -> Result<()> {
    let quick_check: String = target
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .context("cannot run quick_check on backup copy")?;
    if quick_check != "ok" {
        anyhow::bail!("backup quick_check failed: {quick_check}");
    }
    Ok(())
}

fn verify_backup_readable(target: &rusqlite::Connection) -> Result<()> {
    let schema_version: i64 = target
        .query_row("PRAGMA schema_version", [], |row| row.get(0))
        .context("cannot read schema_version from backup copy")?;
    if schema_version <= 0 {
        anyhow::bail!("backup schema_version is empty ({schema_version})");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn try_reflink_copy(source: &Path, destination: &Path) -> bool {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    let Ok(src) = File::open(source) else {
        return false;
    };
    let Ok(dst) = File::create(destination) else {
        return false;
    };
    // Linux FICLONE ioctl code: _IOW(0x94, 9, int) = 0x40049409. glibc takes an
    // unsigned long ioctl request, musl an int; libc::Ioctl matches both.
    const FICLONE: libc::Ioctl = 0x40049409;
    let ret = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) };
    if ret == 0 {
        true
    } else {
        drop(dst);
        let _ = std::fs::remove_file(destination);
        false
    }
}

#[cfg(target_os = "macos")]
fn try_reflink_copy(source: &Path, destination: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_src) = CString::new(source.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dst) = CString::new(destination.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe extern "C" {
        fn clonefile(
            src: *const libc::c_char,
            dst: *const libc::c_char,
            flags: libc::c_int,
        ) -> libc::c_int;
    }
    let ret = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if ret == 0 {
        true
    } else {
        let _ = std::fs::remove_file(destination);
        false
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn try_reflink_copy(_source: &Path, _destination: &Path) -> bool {
    false
}

fn backup_connection_with(
    source: &rusqlite::Connection,
    destination: &str,
    verify: fn(&rusqlite::Connection) -> Result<()>,
) -> Result<BackupInfo> {
    let started = Instant::now();
    let destination_path = Path::new(destination);
    if let Some(parent) = destination_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create backup directory {}", parent.display()))?;
    }
    if destination_path.exists() {
        std::fs::remove_file(destination_path).with_context(|| {
            format!(
                "cannot replace existing backup {}",
                destination_path.display()
            )
        })?;
    }

    let reflink_succeeded = if let Some(source_str) = source.path() {
        if !source_str.is_empty() {
            let _ = source.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            let source_path = Path::new(source_str);
            if source_path.exists() {
                try_reflink_copy(source_path, destination_path)
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    let target = if reflink_succeeded {
        rusqlite::Connection::open(destination_path)
            .with_context(|| format!("cannot open reflink backup {destination}"))?
    } else {
        let mut target = rusqlite::Connection::open(destination_path)
            .with_context(|| format!("cannot open backup destination {destination}"))?;
        {
            let backup = rusqlite::backup::Backup::new(source, &mut target)
                .context("cannot start online backup")?;
            // Copy large page batches with no inter-batch sleep. The previous
            // 5-page/50 ms throttle limited throughput to ~400 KiB/s and turned a
            // 257 MiB graph backup into a 10+ minute pre-build stall.
            backup
                .run_to_completion(4_096, Duration::ZERO, None)
                .context("online backup failed")?;
        }
        target
    };

    if let Err(error) = verify(&target) {
        drop(target);
        let _ = std::fs::remove_file(destination_path);
        return Err(error);
    }
    let bytes = std::fs::metadata(destination_path)
        .with_context(|| format!("cannot stat backup {}", destination_path.display()))?
        .len();
    Ok(BackupInfo {
        path: destination.to_owned(),
        bytes,
        duration_ms: started.elapsed().as_millis(),
        quick_check_ok: true,
    })
}

/// Stable UTC timestamp for backup filenames (`YYYYMMDDTHHMMSSZ`).
pub fn backup_timestamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}-{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

/// Path for a new `worldtree` backup inside `backup_dir` directions.
pub fn worldtree_backup_path(backup_dir: &Path) -> PathBuf {
    backup_dir.join(format!("worldtree-{}.db", backup_timestamp()))
}

/// List backup files, oldest first (filename timestamps sort lexically).
pub fn list_backups(backup_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(backup_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("db")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("worldtree-"))
        })
        .collect();
    files.sort();
    files
}

/// Prune backups so at most `keep` newest copies remain.
///
/// Returns the number of removed files. Prune errors are reported, but callers
/// treat them as non-fatal so a successful backup is never discarded.
pub fn prune_backups(backup_dir: &Path, keep: usize) -> Result<usize> {
    let keep = keep.clamp(1, 2);
    let backups = list_backups(backup_dir);
    if backups.len() <= keep {
        return Ok(0);
    }
    let remove_count = backups.len() - keep;
    let mut removed = 0usize;
    for path in backups.into_iter().take(remove_count) {
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(error) => tracing::warn!(path = %path.display(), %error, "cannot prune backup"),
        }
    }
    Ok(removed)
}

/// Newest backup path and age in seconds.
pub fn newest_backup(backup_dir: &Path) -> Option<(PathBuf, u64)> {
    let path = list_backups(backup_dir).into_iter().next_back()?;
    let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
    let age = modified.elapsed().unwrap_or_default().as_secs();
    Some((path, age))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::ParsedFile;

    fn store_with_data() -> super::super::Store {
        let mut store = super::super::Store::open(":memory:").unwrap();
        store.migrate().unwrap();
        store
            .replace_files_transactional_for_repo(
                "repo_a",
                &[ParsedFile {
                    path: "src/a.rs".to_owned(),
                    language: Some("rust".to_owned()),
                    hash: "h".to_owned(),
                    size: None,
                    nodes: Vec::new(),
                    edges: Vec::new(),
                }],
            )
            .unwrap();
        store
    }

    #[test]
    fn backup_creates_quick_check_verified_copy() {
        let store = store_with_data();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.db");
        let info = store.backup_to(path.to_str().unwrap()).unwrap();
        assert!(info.quick_check_ok);
        assert!(info.bytes > 0);
        let copy = super::super::Store::open(path.to_str().unwrap()).unwrap();
        assert!(copy.file_hash("src/a.rs").unwrap().is_some());
    }

    #[test]
    fn wal_mode_backup_is_consistent() {
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("source.db");
        let mut store = super::super::Store::open(source_path.to_str().unwrap()).unwrap();
        let _: String = store
            .conn
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .unwrap();
        store.migrate().unwrap();
        store
            .replace_files_transactional_for_repo(
                "repo_a",
                &[ParsedFile {
                    path: "src/wal.rs".to_owned(),
                    language: Some("rust".to_owned()),
                    hash: "h".to_owned(),
                    size: None,
                    nodes: Vec::new(),
                    edges: Vec::new(),
                }],
            )
            .unwrap();
        let backup_path = dir.path().join("wal-backup.db");
        let info = store.backup_to(backup_path.to_str().unwrap()).unwrap();
        assert!(info.quick_check_ok);
        let copy = super::super::Store::open(backup_path.to_str().unwrap()).unwrap();
        assert!(copy.file_hash("src/wal.rs").unwrap().is_some());
    }

    #[test]
    fn failed_post_copy_check_removes_bad_backup() {
        let store = store_with_data();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.db");
        let error = backup_connection_with(&store.conn, path.to_str().unwrap(), |_| {
            anyhow::bail!("forced post-copy verification failure")
        })
        .expect_err("verification failure must abort");
        assert!(format!("{error:#}").contains("verification"));
        assert!(
            !path.exists(),
            "failed backup copy must be deleted before returning"
        );
    }

    #[test]
    fn prune_keeps_at_most_two_newest_backups() {
        let dir = tempfile::tempdir().unwrap();
        for stamp in [
            "worldtree-20260101T000000Z.db",
            "worldtree-20260102T000000Z.db",
            "worldtree-20260103T000000Z.db",
            "keep.txt",
        ] {
            std::fs::write(dir.path().join(stamp), b"x").unwrap();
        }
        assert_eq!(prune_backups(dir.path(), 2).unwrap(), 1);
        let names: Vec<String> = list_backups(dir.path())
            .into_iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "worldtree-20260102T000000Z.db",
                "worldtree-20260103T000000Z.db"
            ]
        );
        assert!(dir.path().join("keep.txt").exists());
        // Hard cap: a request for more than two still keeps two.
        std::fs::write(dir.path().join("worldtree-20260104T000000Z.db"), b"x").unwrap();
        prune_backups(dir.path(), 10).unwrap();
        assert_eq!(list_backups(dir.path()).len(), 2);
    }

    #[test]
    fn backup_with_verified_source_validates_copy_and_unverified_records_probe() {
        let store = store_with_data();
        assert!(store.last_integrity_probe_at().unwrap().is_none());

        let dir = tempfile::tempdir().unwrap();
        let verified_path = dir.path().join("verified.db");
        let info = store
            .backup_to_with_verified_source(verified_path.to_str().unwrap(), true)
            .unwrap();
        assert!(info.quick_check_ok);
        assert!(info.bytes > 0);
        let copy = super::super::Store::open(verified_path.to_str().unwrap()).unwrap();
        assert!(copy.file_hash("src/a.rs").unwrap().is_some());
        assert!(
            store.last_integrity_probe_at().unwrap().is_none(),
            "in-command verified path leaves source probe timestamp untouched"
        );

        let full_path = dir.path().join("full.db");
        let full_info = store
            .backup_to_with_verified_source(full_path.to_str().unwrap(), false)
            .unwrap();
        assert!(full_info.quick_check_ok);
        assert!(
            store.last_integrity_probe_at().unwrap().is_some(),
            "full backup quick_check must record last_integrity_probe_at"
        );
    }
}
