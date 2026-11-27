//! Backup-before-write maintenance configuration.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Automatic pre-write backup settings for `worldtree.db`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MaintenanceConfig {
    /// Take a verified backup before every non-dry-run build/update.
    pub backup_before_write: bool,
    /// Number of backups kept on disk. Valid range is `1..=2`; larger values
    /// are rejected at config load so at most two backups are ever pruned to.
    pub backup_keep: usize,
    /// Also back up before each watch batch (default false: one backup at start).
    pub backup_watch_batches: bool,
}

impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            backup_before_write: true,
            backup_keep: 2,
            backup_watch_batches: false,
        }
    }
}

impl MaintenanceConfig {
    pub fn validate(&self) -> Result<()> {
        if !(1..=2).contains(&self.backup_keep) {
            anyhow::bail!(
                "invalid config: maintenance.backup_keep must be between 1 and 2 (got {})",
                self.backup_keep
            );
        }
        Ok(())
    }
}
