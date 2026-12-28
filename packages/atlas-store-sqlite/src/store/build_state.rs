use atlas_core::{AtlasError, Result};
use rusqlite::{Row, params};

use super::Store;

/// Canonical column list for `graph_build_state` row mapping; shared by the
/// single-repo and multi-repo build status queries.
const BUILD_STATUS_COLUMNS: &str = "repo_root, state, source_repo_id, files_discovered, files_processed, files_accepted, files_skipped_by_byte_budget, files_failed, bytes_accepted, bytes_skipped, nodes_written, edges_written, budget_stop_reason, last_built_at, last_error, recovery_mode, quarantine_path, updated_at, last_indexed_ref, built_at_commit";

/// Lifecycle state of the graph build for a given repo root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphBuildState {
    Building,
    Built,
    Degraded,
    BuildFailed,
}

impl GraphBuildState {
    fn from_str(s: &str) -> Self {
        match s {
            "building" => Self::Building,
            "degraded" => Self::Degraded,
            "build_failed" => Self::BuildFailed,
            _ => Self::Built,
        }
    }
}

/// Persisted build counters and timestamps for a repo.
#[derive(Debug, Clone)]
pub struct GraphBuildStatus {
    pub repo_root: String,
    pub source_repo_id: String,
    pub state: GraphBuildState,
    pub files_discovered: i64,
    pub files_processed: i64,
    pub files_accepted: i64,
    pub files_skipped_by_byte_budget: i64,
    pub files_failed: i64,
    pub bytes_accepted: i64,
    pub bytes_skipped: i64,
    pub nodes_written: i64,
    pub edges_written: i64,
    pub budget_stop_reason: Option<String>,
    pub last_built_at: Option<String>,
    pub last_error: Option<String>,
    pub recovery_mode: Option<String>,
    pub quarantine_path: Option<String>,
    pub last_indexed_ref: Option<String>,
    /// Commit SHA the graph was built at, from `git rev-parse HEAD`.
    pub built_at_commit: Option<String>,
    pub updated_at: String,
}

/// Counters provided when finishing a successful or degraded build.
pub struct BuildFinishStats {
    pub state: GraphBuildState,
    pub files_discovered: i64,
    pub files_processed: i64,
    pub files_accepted: i64,
    pub files_skipped_by_byte_budget: i64,
    pub files_failed: i64,
    pub bytes_accepted: i64,
    pub bytes_skipped: i64,
    pub nodes_written: i64,
    pub edges_written: i64,
    pub budget_stop_reason: Option<String>,
}

fn state_as_str(state: &GraphBuildState) -> &'static str {
    match state {
        GraphBuildState::Building => "building",
        GraphBuildState::Built => "built",
        GraphBuildState::Degraded => "degraded",
        GraphBuildState::BuildFailed => "build_failed",
    }
}

fn row_to_build_status(row: &Row<'_>) -> rusqlite::Result<GraphBuildStatus> {
    let state_str: String = row.get(1)?;
    Ok(GraphBuildStatus {
        repo_root: row.get(0)?,
        source_repo_id: row.get(2)?,
        state: GraphBuildState::from_str(&state_str),
        files_discovered: row.get(3)?,
        files_processed: row.get(4)?,
        files_accepted: row.get(5)?,
        files_skipped_by_byte_budget: row.get(6)?,
        files_failed: row.get(7)?,
        bytes_accepted: row.get(8)?,
        bytes_skipped: row.get(9)?,
        nodes_written: row.get(10)?,
        edges_written: row.get(11)?,
        budget_stop_reason: row.get(12)?,
        last_built_at: row.get(13)?,
        last_error: row.get(14)?,
        recovery_mode: row.get(15)?,
        quarantine_path: row.get(16)?,
        last_indexed_ref: row.get(18)?,
        built_at_commit: row.get(19)?,
        updated_at: row.get(17)?,
    })
}

impl Store {
    pub fn begin_build_for_repo(&self, source_repo_id: &str, repo_root: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, files_discovered, files_processed, files_accepted,
                     files_skipped_by_byte_budget, files_failed, bytes_accepted, bytes_skipped,
                     nodes_written, edges_written, budget_stop_reason, last_built_at, last_error,
                     recovery_mode, quarantine_path, updated_at)
                 VALUES (?1, ?2, 'building', 0, 0, 0, 0, 0, 0, 0, 0, 0, NULL, NULL, NULL, NULL, NULL, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id   = ?2,
                    state            = 'building',
                    files_discovered = 0,
                    files_processed  = 0,
                    files_accepted   = 0,
                    files_skipped_by_byte_budget = 0,
                    files_failed     = 0,
                    bytes_accepted   = 0,
                    bytes_skipped    = 0,
                    nodes_written    = 0,
                    edges_written    = 0,
                    budget_stop_reason = NULL,
                    last_error       = NULL,
                    recovery_mode    = NULL,
                    quarantine_path  = NULL,
                    updated_at       = datetime('now')",
                params![repo_root, source_repo_id],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        self.invalidate_repo_provenance_cache();
        Ok(())
    }

    pub fn finish_build_for_repo(
        &self,
        source_repo_id: &str,
        repo_root: &str,
        stats: BuildFinishStats,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, files_discovered, files_processed, files_accepted,
                     files_skipped_by_byte_budget, files_failed, bytes_accepted, bytes_skipped,
                     nodes_written, edges_written, budget_stop_reason, last_built_at, last_error,
                     recovery_mode, quarantine_path, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, datetime('now'), NULL, NULL, NULL, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id   = ?2,
                    state            = ?3,
                    files_discovered = ?4,
                    files_processed  = ?5,
                    files_accepted   = ?6,
                    files_skipped_by_byte_budget = ?7,
                    files_failed     = ?8,
                    bytes_accepted   = ?9,
                    bytes_skipped    = ?10,
                    nodes_written    = ?11,
                    edges_written    = ?12,
                    budget_stop_reason = ?13,
                    last_built_at    = datetime('now'),
                    last_error       = NULL,
                    updated_at       = datetime('now')",
                params![
                    repo_root,
                    source_repo_id,
                    state_as_str(&stats.state),
                    stats.files_discovered,
                    stats.files_processed,
                    stats.files_accepted,
                    stats.files_skipped_by_byte_budget,
                    stats.files_failed,
                    stats.bytes_accepted,
                    stats.bytes_skipped,
                    stats.nodes_written,
                    stats.edges_written,
                    stats.budget_stop_reason,
                ],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    pub fn fail_build_for_repo(
        &self,
        source_repo_id: &str,
        repo_root: &str,
        error: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, files_discovered, files_processed, files_failed,
                     nodes_written, edges_written, last_built_at, last_error, recovery_mode,
                     quarantine_path, updated_at)
                 VALUES (?1, ?2, 'build_failed', 0, 0, 0, 0, 0, NULL, ?3, NULL, NULL, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id = ?2,
                    state      = 'build_failed',
                    last_error = ?3,
                    updated_at = datetime('now')",
                params![repo_root, source_repo_id, error],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Return the epoch-ms timestamp of the last finished build for a repo,
    /// or `None` when no build row exists or `last_built_at` is still NULL.
    ///
    /// `last_built_at` is stored as a SQLite `datetime('now')` UTC string, so
    /// the conversion happens in SQL via `strftime('%s', ...)` to keep the
    /// Rust side free of a date-format parser. Used by the `status` tool to
    /// flag derived analytics (communities) that predate the latest build.
    pub fn last_built_at_ms(&self, repo_root: &str) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT CAST(strftime('%s', last_built_at) AS INTEGER) * 1000
                 FROM graph_build_state WHERE repo_root = ?1",
                params![repo_root],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()
            .map(|value| value.flatten())
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Return the last indexed git ref for a repo, or `None` when the repo
    /// has never recorded one (fresh DB or pre-migration 017 database).
    pub fn last_indexed_ref(&self, repo_root: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT last_indexed_ref FROM graph_build_state WHERE repo_root = ?1",
                params![repo_root],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|value| value.flatten())
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Return the commit SHA the graph was built at.
    pub fn built_at_commit(&self, repo_root: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT built_at_commit FROM graph_build_state WHERE repo_root = ?1",
                params![repo_root],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|value| value.flatten())
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Return the newest non-null built commit across all registered repos.
    pub fn latest_built_at_commit(&self) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT built_at_commit FROM graph_build_state
                 WHERE built_at_commit IS NOT NULL
                 ORDER BY updated_at DESC LIMIT 1",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|value| value.flatten())
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Record the commit SHA the graph was built at.
    pub fn set_built_at_commit(
        &self,
        repo_root: &str,
        source_repo_id: &str,
        commit: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, built_at_commit, updated_at)
                 VALUES (?1, ?2, 'built', ?3, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id  = ?2,
                    built_at_commit = ?3,
                    updated_at      = datetime('now')",
                params![repo_root, source_repo_id, commit],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Record the git ref the graph state for `repo_root` was synced from.
    pub fn set_last_indexed_ref(
        &self,
        repo_root: &str,
        source_repo_id: &str,
        git_ref: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, last_indexed_ref, updated_at)
                 VALUES (?1, ?2, 'built', ?3, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id   = ?2,
                    last_indexed_ref = ?3,
                    updated_at       = datetime('now')",
                params![repo_root, source_repo_id, git_ref],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Return the build status for a single repo root, or `None` if no record exists.
    pub fn get_build_status(&self, repo_root: &str) -> Result<Option<GraphBuildStatus>> {
        let sql =
            format!("SELECT {BUILD_STATUS_COLUMNS} FROM graph_build_state WHERE repo_root = ?1");
        self.query_one_row(&sql, &repo_root, row_to_build_status)
    }

    /// Return build statuses for all repos recorded in this database.
    pub fn list_build_statuses(&self) -> Result<Vec<GraphBuildStatus>> {
        let sql =
            format!("SELECT {BUILD_STATUS_COLUMNS} FROM graph_build_state ORDER BY repo_root");
        self.query_rows(&sql, None, row_to_build_status)
    }

    pub fn set_build_recovery_metadata_for_repo(
        &self,
        source_repo_id: &str,
        repo_root: &str,
        recovery_mode: Option<&str>,
        quarantine_path: Option<&str>,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO graph_build_state
                    (repo_root, source_repo_id, state, files_discovered, files_processed, files_failed,
                     nodes_written, edges_written, last_built_at, last_error, recovery_mode,
                     quarantine_path, updated_at)
                 VALUES (?1, ?2, 'build_failed', 0, 0, 0, 0, 0, NULL, NULL, ?3, ?4, datetime('now'))
                 ON CONFLICT(repo_root) DO UPDATE SET
                    source_repo_id = ?2,
                    recovery_mode = ?3,
                    quarantine_path = ?4,
                    updated_at = datetime('now')",
                params![repo_root, source_repo_id, recovery_mode, quarantine_path],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Return the parser configuration fingerprint recorded by the last
    /// successful build for `source_repo_id`.
    pub fn parser_fingerprint(&self, source_repo_id: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT value FROM metadata WHERE key = ?1",
                params![parser_fingerprint_key(source_repo_id)],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AtlasError::Db(e.to_string()))
    }

    /// Record the parser configuration fingerprint for `source_repo_id`.
    pub fn set_parser_fingerprint(&self, source_repo_id: &str, fingerprint: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO metadata(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value
                 WHERE metadata.value <> excluded.value",
                params![parser_fingerprint_key(source_repo_id), fingerprint],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Count persisted graph files for `source_repo_id` without materializing
    /// every path and hash string.
    pub fn file_count_for_repo(&self, source_repo_id: &str) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE source_repo_id = ?1",
                params![source_repo_id],
                |row| row.get(0),
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(count.max(0) as usize)
    }

    /// Return the cached coverage scan `(fingerprint, files_scanned, unclassified_top_extensions)`
    /// recorded by the last build or structural update for `source_repo_id`.
    #[allow(clippy::type_complexity)]
    pub fn cached_coverage_scan(
        &self,
        source_repo_id: &str,
    ) -> Result<Option<(String, usize, Vec<(String, usize)>)>> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM metadata WHERE key = ?1",
                params![coverage_scan_key(source_repo_id)],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let Ok(parsed) = serde_json::from_str::<CachedCoveragePayload>(&raw) else {
            return Ok(None);
        };
        Ok(Some((
            parsed.fingerprint,
            parsed.files_scanned,
            parsed.unclassified_top_extensions,
        )))
    }

    /// Persist the tracked-file coverage scan for `source_repo_id` so no-op and
    /// modify-only incremental updates avoid full-worktree rescans.
    pub fn set_cached_coverage_scan(
        &self,
        source_repo_id: &str,
        fingerprint: &str,
        files_scanned: usize,
        unclassified_top_extensions: &[(String, usize)],
    ) -> Result<()> {
        let payload = serde_json::to_string(&CachedCoveragePayload {
            fingerprint: fingerprint.to_owned(),
            files_scanned,
            unclassified_top_extensions: unclassified_top_extensions.to_vec(),
        })
        .map_err(AtlasError::Serde)?;
        self.conn
            .execute(
                "INSERT INTO metadata(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value
                 WHERE metadata.value <> excluded.value",
                params![coverage_scan_key(source_repo_id), payload],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedCoveragePayload {
    fingerprint: String,
    files_scanned: usize,
    unclassified_top_extensions: Vec<(String, usize)>,
}

const PARSER_FINGERPRINT_KEY_PREFIX: &str = "atlas_parser_fingerprint:";
const COVERAGE_SCAN_KEY_PREFIX: &str = "atlas_coverage_scan:";

fn parser_fingerprint_key(source_repo_id: &str) -> String {
    format!("{PARSER_FINGERPRINT_KEY_PREFIX}{source_repo_id}")
}

fn coverage_scan_key(source_repo_id: &str) -> String {
    format!("{COVERAGE_SCAN_KEY_PREFIX}{source_repo_id}")
}
