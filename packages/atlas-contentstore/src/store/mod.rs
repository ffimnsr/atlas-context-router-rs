//! SQLite-backed content store for Atlas artifact persistence.
//!
//! Stores large command outputs, tool results, and context payloads so they
//! can be retrieved by session or keyword search without growing the prompt
//! context window.
//!
//! Uses `.atlas/context.db`, kept strictly separate from the graph database.

mod artifact;
mod lifecycle;
mod markdown;
pub mod registry;
mod repo_scope;
mod search;
#[cfg(test)]
mod tests;
mod types;
mod util;

use std::collections::HashMap;

use rusqlite::{Connection, OpenFlags};
use tracing::info;

use atlas_core::{AtlasError, Result};
use atlas_db_utils::{
    application_id, apply_atlas_pragmas, migrate_database_to, set_application_id,
};

use crate::migrations::{LATEST_VERSION, MIGRATION_SET};
use repo_scope::RepoScope;
use util::{is_corruption_error, quarantine_db};

pub use types::{
    ArtifactRecord, ChunkResult, ContentStoreConfig, DimensionMismatchError,
    EmbeddingProviderEntry, IndexRunStats, IndexState, IndexingStats, OutputRouting,
    OversizedPolicy, RetrievalIndexStatus, RoutingStats, SearchFilters, SourceMeta, SourceRow,
};

// Session/runtime artifact source types are shared with review-context filtering
// so the storage split and the content-asset filter cannot drift apart.
pub use markdown::{SESSION_ARTIFACT_SOURCE_TYPES, is_session_artifact_source_type};

/// SQLite-backed content store.
///
/// Owns exactly one thread-confined SQLite connection for `context.db`.
/// Concurrent access, when needed, must use separate connections rather than
/// sharing this one across threads.
///
/// The `_thread_bound` field holds `PhantomData<*const ()>` to explicitly
/// opt out of `Send` and `Sync` auto-traits at the compiler level.
pub struct ContentStore {
    pub(super) conn: Connection,
    pub(super) config: ContentStoreConfig,
    pub(super) routing_stats: RoutingStats,
    pub(super) run_stats: IndexRunStats,
    /// Markdown truth store rooted at the `.atlas/` directory.
    pub(super) markdown: atlas_store_markdown::MarkdownStore,
    /// Registry-derived root aliases and portable fingerprints used to scope
    /// artifact reads after a repo move.
    pub(super) repo_scope: RepoScope,
    /// In-process cache of frozen embedding dimensions, keyed by
    /// `(provider_name, model_name)`.  Populated lazily or by `warm_dimension_cache()`.
    pub(super) dim_cache: HashMap<(String, String), u32>,
    /// Marker that opts this struct out of `Send` and `Sync`.
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl ContentStore {
    /// Open (or create) the content store database at `path` with default config.
    pub fn open(path: &str) -> Result<Self> {
        Self::open_with_config(path, ContentStoreConfig::default())
    }

    /// Open (or create) the content store database at `path` with custom config.
    pub fn open_with_config(path: &str, config: ContentStoreConfig) -> Result<Self> {
        match Self::try_open(path, config.clone()) {
            Ok(store) => Ok(store),
            Err(e) => {
                if is_corruption_error(&e) {
                    quarantine_db(path);
                }
                Err(e)
            }
        }
    }

    fn try_open(path: &str, config: ContentStoreConfig) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|e| AtlasError::Db(e.to_string()))?;

        let atlas_dir = std::path::Path::new(path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| std::path::Path::new(".").join(".atlas"));
        let markdown = atlas_store_markdown::MarkdownStore::open(&atlas_dir)
            .map_err(|error| AtlasError::Other(format!("markdown store: {error}")))?;
        let repo_scope = RepoScope::load(&atlas_dir);
        let mut store = Self {
            conn,
            config,
            routing_stats: RoutingStats::default(),
            run_stats: IndexRunStats::default(),
            markdown,
            repo_scope,
            dim_cache: HashMap::new(),
            _thread_bound: std::marker::PhantomData,
        };
        apply_atlas_pragmas(&store.conn)?;
        set_application_id(&store.conn, application_id::CONTEXT)?;
        store.migrate()?;
        Ok(store)
    }

    /// Rebuild derived chunk/FTS/vocabulary indexes from `.atlas/artifacts/**`
    /// and `.atlas/session_artifacts/**`.
    /// `full` clears existing derived rows first; otherwise indexing is
    /// incremental and unchanged chunks are reused.
    pub fn rebuild_from_markdown(&mut self, full: bool) -> Result<usize> {
        self.rebuild_from_markdown_with_stats(full)
            .map(|(indexed, _)| indexed)
    }

    /// Same as [`Self::rebuild_from_markdown`] but also reports the counters
    /// needed to record an index run with [`Self::finish_indexing`].
    pub fn rebuild_from_markdown_with_stats(
        &mut self,
        full: bool,
    ) -> Result<(usize, IndexingStats)> {
        if full {
            self.conn
                .execute_batch(
                    "DELETE FROM chunks_fts;
                     DELETE FROM chunks_trigram;
                     DELETE FROM chunks;
                     DELETE FROM sources;
                     DELETE FROM vocabulary;",
                )
                .map_err(|error| AtlasError::Db(error.to_string()))?;
        }
        let artifacts = markdown::read_all(&self.markdown)?;
        let present = artifacts
            .iter()
            .map(|artifact| artifact.source_id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        // Markdown truth: drop derived sources whose file was deleted outside
        // the delete path before indexing the remaining files.
        let indexed_ids = {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM sources")
                .map_err(|error| AtlasError::Db(error.to_string()))?;
            stmt.query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| AtlasError::Db(error.to_string()))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| AtlasError::Db(error.to_string()))?
        };
        for source_id in indexed_ids {
            if !present.contains(source_id.as_str()) {
                self.delete_source(&source_id)?;
            }
        }
        let mut stats = IndexingStats::default();
        let mut indexed = 0usize;
        for artifact in artifacts {
            let mut meta = artifact.to_meta();
            if artifact.has_repo_fingerprints {
                // Roots are no longer persisted. Resolve the local roots from
                // the portable fingerprints through the repo registry so the
                // derived content store keeps its scoped display data.
                if meta.repo_roots.is_empty() {
                    meta.repo_roots = self
                        .repo_scope
                        .roots_for_fingerprints(&artifact.repo_fingerprints)
                        .into_iter()
                        .collect();
                }
            }
            meta.repo_root = meta.repo_roots.first().cloned();
            let (chunks_written, chunks_reused) = self.index_artifact_with(
                meta,
                &artifact.body,
                &artifact.content_type,
                artifact.created_at.as_deref(),
                &artifact.repo_fingerprints,
            )?;
            stats.files_indexed += 1;
            stats.chunks_written += chunks_written;
            stats.chunks_reused += chunks_reused;
            indexed += 1;
        }
        Ok((indexed, stats))
    }

    /// Number of artifact truth files currently known to the markdown store.
    pub fn count_artifacts(&self) -> Result<usize> {
        markdown::count_artifacts(&self.markdown)
    }

    /// Read every artifact truth record, including legacy absolute roots.
    ///
    /// Truth files are authoritative; this is used by identity migrations that
    /// rekey artifacts and scrub non-portable payload fields.
    pub fn read_artifacts(&self) -> Result<Vec<ArtifactRecord>> {
        Ok(markdown::read_all(&self.markdown)?
            .into_iter()
            .map(|artifact| ArtifactRecord {
                source_id: artifact.source_id,
                session_id: artifact.session_id,
                agent_id: artifact.agent_id,
                source_type: artifact.source_type,
                label: artifact.label,
                content_type: artifact.content_type,
                identity_kind: artifact.identity_kind,
                identity_value: artifact.identity_value,
                repo_roots: artifact.repo_roots,
                repo_fingerprints: artifact.repo_fingerprints,
                has_repo_fingerprints: artifact.has_repo_fingerprints,
                created_at: artifact.created_at,
                body: artifact.body,
            })
            .collect())
    }

    /// Rewrite one artifact truth file under a new identity and source id.
    ///
    /// Derived rows are left to a following `rebuild_from_markdown` pass so a
    /// failed migration cannot lose the payload: the new truth file is written
    /// before the old one is removed.
    pub fn rekey_artifact_truth(
        &mut self,
        record: &ArtifactRecord,
        new_source_id: &str,
        new_identity_value: &str,
        new_body: &str,
    ) -> Result<()> {
        let mut repo_roots = record.repo_roots.clone();
        if repo_roots.is_empty() {
            repo_roots = self
                .repo_scope
                .roots_for_fingerprints(&record.repo_fingerprints)
                .into_iter()
                .collect();
        }
        let meta = SourceMeta {
            id: new_source_id.to_owned(),
            session_id: record.session_id.clone(),
            agent_id: record.agent_id.clone(),
            source_type: record.source_type.clone(),
            label: record.label.clone(),
            repo_root: repo_roots.first().cloned(),
            repo_roots,
            repo_id: None,
            repo_ids: Vec::new(),
            identity_kind: record.identity_kind.clone(),
            identity_value: new_identity_value.to_owned(),
        };
        let created_at = record.created_at.clone().unwrap_or_else(util::format_now);
        markdown::write_artifact(
            &self.markdown,
            &meta,
            new_body,
            &record.content_type,
            &created_at,
            &record.repo_fingerprints,
        )?;
        if new_source_id != record.source_id {
            // Removes the legacy truth file and any derived rows for the old id.
            self.delete_source(&record.source_id)?;
        }
        Ok(())
    }

    /// Apply any pending schema migrations.
    pub fn migrate(&mut self) -> Result<()> {
        self.migrate_to(LATEST_VERSION)
    }

    pub fn migrate_to(&mut self, target_version: i32) -> Result<()> {
        let current: i32 = self
            .conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM metadata WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if target_version >= current {
            for migration in MIGRATION_SET.migrations.iter().filter(|migration| {
                migration.version > current && migration.version <= target_version
            }) {
                info!(
                    version = migration.version,
                    name = migration.name,
                    "applying content store migration"
                );
            }
        } else {
            info!(
                current,
                target_version, "rebuilding content store schema for downgrade"
            );
        }
        migrate_database_to(&mut self.conn, &MIGRATION_SET, target_version)
    }

    pub fn schema_version(&self) -> Result<i32> {
        self.conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM metadata WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| AtlasError::Db(e.to_string()))
    }
}
