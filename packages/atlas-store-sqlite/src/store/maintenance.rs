//! Planner maintenance for the graph database.
//!
//! Index quality is only half of query speed: without `sqlite_stat1` the
//! planner falls back to hard-coded heuristics and can pick a full scan over a
//! selective index. Full builds and postprocess runs change table sizes enough
//! that the statistics should be refreshed before the next read-heavy MCP
//! session.

use atlas_core::{AtlasError, Result};

use super::Store;

impl Store {
    /// Refresh planner statistics for the graph database.
    ///
    /// Runs `ANALYZE` so `sqlite_stat1` exists, then `PRAGMA optimize` so any
    /// remaining per-query planner hints are recorded. Both are cheap relative
    /// to a build/update/postprocess pass and are safe to repeat.
    pub fn optimize_for_reads(&self) -> Result<()> {
        self.conn
            .execute_batch("ANALYZE; PRAGMA optimize;")
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Refresh planner statistics cheaply after incremental updates.
    ///
    /// Runs full `ANALYZE` when `force_analyze` is true or `sqlite_stat1` has
    /// not been populated yet; otherwise runs `PRAGMA optimize` so small
    /// 1-file updates avoid a ~250 ms full-DB `ANALYZE`.
    pub fn optimize_incremental(&self, force_analyze: bool) -> Result<()> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        if force_analyze {
            return self.optimize_for_reads();
        }
        let has_stat1: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_stat1')",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let stat1_populated = has_stat1
            && self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_stat1 LIMIT 1)",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false);
        if stat1_populated {
            self.conn.execute_batch("PRAGMA optimize;").map_err(db_err)
        } else {
            self.optimize_for_reads()
        }
    }
}
