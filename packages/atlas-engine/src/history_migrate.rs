//! History storage separation and migration helper.

use std::path::Path;

use anyhow::Result;

/// Ensure historical snapshots are isolated in `history.db` rather than
/// bloating the active graph database (`worldtree.db`).
pub fn isolate_history_database(db_path: &str) -> Result<()> {
    if !atlas_store_sqlite::database_has_snapshots(db_path) {
        return Ok(());
    }
    let hist_path = crate::paths::history_db_path(db_path);
    if !Path::new(&hist_path).exists() {
        tracing::info!(
            from = %db_path,
            to = %hist_path,
            "migrating historical snapshots from graph database to history.db"
        );
        atlas_store_sqlite::backup_sqlite_database(db_path, &hist_path)?;
    }
    tracing::info!(db = %db_path, "pruning historical snapshots from active graph database");
    atlas_store_sqlite::prune_history_from_graph_database(db_path)?;
    Ok(())
}

#[cfg(test)]
mod tests;
