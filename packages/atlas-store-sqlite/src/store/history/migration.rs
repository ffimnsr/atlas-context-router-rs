//! History database migration and separation helpers.

use anyhow::{Context, Result};

use crate::Store;

/// Check if database at `path` contains any historical snapshots or tables with rows.
pub fn database_has_snapshots(path: &str) -> bool {
    let Ok(conn) = rusqlite::Connection::open(path) else {
        return false;
    };
    let count: rusqlite::Result<i64> = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('graph_snapshots', 'historical_nodes')",
        [],
        |r| r.get(0),
    );
    if count.unwrap_or(0) > 0 {
        let snapshots: i64 = conn
            .query_row("SELECT count(*) FROM graph_snapshots", [], |r| r.get(0))
            .unwrap_or(0);
        let hist_nodes: i64 = conn
            .query_row("SELECT count(*) FROM historical_nodes", [], |r| r.get(0))
            .unwrap_or(0);
        snapshots > 0 || hist_nodes > 0
    } else {
        false
    }
}

/// Prune all history/snapshot tables from a graph database and vacuum it.
pub fn prune_history_from_graph_database(path: &str) -> Result<()> {
    {
        let conn = rusqlite::Connection::open(path)
            .with_context(|| format!("cannot open database to prune history: {path}"))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE IF EXISTS snapshot_edges;
             DROP TABLE IF EXISTS snapshot_nodes;
             DROP TABLE IF EXISTS snapshot_files;
             DROP TABLE IF EXISTS snapshot_membership_blobs;
             DROP TABLE IF EXISTS historical_nodes;
             DROP TABLE IF EXISTS historical_edges;
             DROP TABLE IF EXISTS node_history;
             DROP TABLE IF EXISTS edge_history;
             DROP TABLE IF EXISTS graph_snapshots;
             VACUUM;",
        )
        .with_context(|| format!("cannot drop history tables from {path}"))?;
    }
    let mut store = Store::open(path)
        .with_context(|| format!("cannot re-open store to migrate after prune: {path}"))?;
    store
        .migrate()
        .with_context(|| format!("cannot migrate store after prune: {path}"))?;
    {
        let conn = rusqlite::Connection::open(path)
            .with_context(|| format!("cannot open database to prune history: {path}"))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE IF EXISTS snapshot_edges;
             DROP TABLE IF EXISTS snapshot_nodes;
             DROP TABLE IF EXISTS snapshot_files;
             DROP TABLE IF EXISTS snapshot_membership_blobs;
             DROP TABLE IF EXISTS historical_nodes;
             DROP TABLE IF EXISTS historical_edges;
             DROP TABLE IF EXISTS node_history;
             DROP TABLE IF EXISTS edge_history;
             DROP TABLE IF EXISTS graph_snapshots;
             VACUUM;",
        )
        .with_context(|| format!("cannot drop history tables from {path}"))?;
    }
    let mut store = Store::open(path)
        .with_context(|| format!("cannot re-open store to migrate after prune: {path}"))?;
    store
        .migrate()
        .with_context(|| format!("cannot migrate store after prune: {path}"))?;
    Ok(())
}
