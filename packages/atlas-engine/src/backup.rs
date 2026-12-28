//! Automatic pre-write backup orchestration.

use std::path::Path;

use anyhow::{Context, Result};
use atlas_store_sqlite::{BackupInfo, Store};
use camino::Utf8Path;

/// Backup policy resolved from `[maintenance]` config or CLI overrides.
#[derive(Debug, Clone, Copy)]
pub struct BackupPolicy {
    pub enabled: bool,
    pub keep: usize,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            keep: 2,
        }
    }
}

impl BackupPolicy {
    /// Disable the backup (`--no-backup`).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            keep: 2,
        }
    }

    /// Clamp `keep` to the hard maximum of two.
    pub fn with_keep(mut self, keep: usize) -> Self {
        self.keep = keep.clamp(1, 2);
        self
    }
}

/// Back up `worldtree.db` before a graph write.
///
/// Returns `Ok(None)` for dry runs and disabled policy. Any backup or
/// quick-check failure is an error naming the failed step; callers must abort.
pub fn pre_write_backup(
    store: &Store,
    db_path: &str,
    policy: &BackupPolicy,
    dry_run: bool,
) -> Result<Option<BackupInfo>> {
    pre_write_backup_with_verified_source(store, db_path, policy, dry_run, false)
}

/// Back up `worldtree.db` before a graph write, reusing an in-command
/// `PRAGMA quick_check` verification when `source_verified_in_command` is true
/// so the same command does not scan the whole DB twice.
pub fn pre_write_backup_with_verified_source(
    store: &Store,
    db_path: &str,
    policy: &BackupPolicy,
    dry_run: bool,
    source_verified_in_command: bool,
) -> Result<Option<BackupInfo>> {
    if dry_run || !policy.enabled {
        return Ok(None);
    }
    let db = Utf8Path::new(db_path);
    let Some(parent) = db.parent() else {
        anyhow::bail!("cannot derive backup directory from database path '{db_path}'");
    };
    let backup_dir = parent.join("backups");
    let destination = atlas_store_sqlite::worldtree_backup_path(backup_dir.as_std_path());
    let destination = destination
        .to_str()
        .context("backup destination path is not valid UTF-8")?;
    let info = store
        .backup_to_with_verified_source(destination, source_verified_in_command)
        .with_context(|| format!("cannot back up graph database before write: {destination}"))?;
    if let Err(error) = atlas_store_sqlite::prune_backups(backup_dir.as_std_path(), policy.keep) {
        tracing::warn!(%error, "cannot prune backups after successful backup");
    }
    Ok(Some(info))
}

/// Backup one of the auxiliary SQLite stores by path.
pub fn backup_auxiliary_store(source: &Path, backup_dir: &Path) -> Result<BackupInfo> {
    let name = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("store");
    let destination = backup_dir.join(format!(
        "{name}-{}.db",
        atlas_store_sqlite::backup_timestamp()
    ));
    let destination = destination
        .to_str()
        .context("backup destination path is not valid UTF-8")?;
    atlas_store_sqlite::backup_sqlite_database(
        source
            .to_str()
            .context("backup source path is not valid UTF-8")?,
        destination,
    )
}

#[cfg(test)]
mod tests;
