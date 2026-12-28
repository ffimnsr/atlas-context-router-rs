//! Duplicate-edge folding and provenance aggregation.
//!
//! Parser output can emit the same `(source, target, kind)` relation from
//! several sites (call sites, re-exports, repeated imports). Persisting each
//! row makes path confidence and neighbor evidence noisy, so a post-write fold
//! keeps the strongest row and records the other sites in
//! `extra_json.also_seen`. The fold is idempotent: a second pass finds only
//! single-row groups and leaves stored evidence untouched.

use std::collections::{BTreeSet, HashMap};

use atlas_core::{
    AtlasError, ConfidenceMix, Edge, EdgeEvidence, RepoProvenance, Result, edge_evidence,
};
use rusqlite::params;
use serde_json::Value;

use super::Store;
use super::helpers::repeat_placeholders;

/// Maximum number of folded evidence copies retained per edge.
pub const MAX_ALSO_SEEN: usize = 8;

/// Summary of one duplicate-edge fold pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FoldSummary {
    /// Relation groups that had more than one row before folding.
    pub groups_folded: usize,
    /// Duplicate rows removed.
    pub rows_removed: usize,
}

struct EdgeMeta {
    id: i64,
    confidence: f32,
    confidence_tier: Option<String>,
    file_path: String,
    line: Option<u32>,
}

struct ScopedEdgeRow {
    meta: EdgeMeta,
    extra_json_raw: Option<String>,
}

/// Chunk size for PK `IN (...)` batch queries and deletes during folding.
const FOLD_PK_CHUNK_SIZE: usize = 500;

/// Maximum number of scoped file paths before `fold_duplicate_edges_for_repo_scoped`
/// switches to the full-repo SQL duplicate-group scan.
const SCOPED_FOLD_FILE_THRESHOLD: usize = 200;

impl Store {
    /// Delete edges in `source_repo_id` whose `file_path` is in `file_paths`
    /// and whose `confidence_tier` starts with `prefix`, using indexed lookups
    /// in a single transaction.
    pub fn delete_edges_by_tier_prefix_for_files(
        &mut self,
        source_repo_id: &str,
        prefix: &str,
        file_paths: &[String],
    ) -> Result<usize> {
        if file_paths.is_empty() {
            return Ok(0);
        }
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let canonical: Vec<String> = file_paths
            .iter()
            .map(|path| super::helpers::canonicalize_repo_path(path))
            .collect::<Result<Vec<_>>>()?;
        let upper = if prefix.is_empty() {
            None
        } else {
            super::graph::prefix_upper_bound(prefix)
        };

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let result = (|| -> Result<usize> {
            let mut removed = 0usize;
            if prefix.is_empty() {
                let mut stmt = self
                    .conn
                    .prepare_cached(
                        "DELETE FROM edges
                         WHERE source_repo_id = ?1
                           AND file_path = ?2
                           AND confidence_tier IS NOT NULL",
                    )
                    .map_err(db_err)?;
                for path in &canonical {
                    removed += stmt
                        .execute(params![source_repo_id, path])
                        .map_err(db_err)?;
                }
            } else if let Some(upper) = upper.as_deref() {
                let mut stmt = self
                    .conn
                    .prepare_cached(
                        "DELETE FROM edges
                         WHERE source_repo_id = ?1
                           AND file_path = ?2
                           AND confidence_tier >= ?3
                           AND confidence_tier < ?4",
                    )
                    .map_err(db_err)?;
                for path in &canonical {
                    removed += stmt
                        .execute(params![source_repo_id, path, prefix, upper])
                        .map_err(db_err)?;
                }
            } else {
                let mut stmt = self
                    .conn
                    .prepare_cached(
                        "DELETE FROM edges
                         WHERE source_repo_id = ?1
                           AND file_path = ?2
                           AND confidence_tier >= ?3",
                    )
                    .map_err(db_err)?;
                for path in &canonical {
                    removed += stmt
                        .execute(params![source_repo_id, path, prefix])
                        .map_err(db_err)?;
                }
            }
            Ok(removed)
        })();
        match result {
            Ok(removed) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(removed)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// True when every row in `edges` belongs to `source_repo_id`, enabling
    /// covering-index scans over `idx_edges_order` without reading table rows.
    fn edges_has_only_repo(&self, source_repo_id: &str) -> Result<bool> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached("SELECT DISTINCT source_repo_id FROM edges LIMIT 2")
            .map_err(db_err)?;
        let ids: Vec<Option<String>> = stmt
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .map_err(db_err)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db_err)?;
        Ok(ids.len() == 1 && ids[0].as_deref() == Some(source_repo_id))
    }

    /// Fold duplicate `(source, target, kind)` edges for one repository.
    ///
    /// Keeps the highest-confidence row (lowest id on ties), merges every
    /// other site into `extra_json.also_seen` weakest-first capped at
    /// [`MAX_ALSO_SEEN`], and deletes the duplicate rows in one transaction.
    pub fn fold_duplicate_edges_for_repo(&mut self, source_repo_id: &str) -> Result<FoldSummary> {
        self.fold_duplicate_edges_for_repo_scoped(source_repo_id, None)
    }

    /// Fold duplicate `(source, target, kind)` edges for one repository,
    /// optionally scoped to relation triples touched by `file_paths`.
    ///
    /// When `file_paths` is `Some`, only `(source_qualified, target_qualified,
    /// kind)` tuples present in those files are checked across the repository
    /// (preserving cross-file duplicate merges while skipping untouched edges).
    pub fn fold_duplicate_edges_for_repo_scoped(
        &mut self,
        source_repo_id: &str,
        file_paths: Option<&[String]>,
    ) -> Result<FoldSummary> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut updates: Vec<(i64, String)> = Vec::new();
        let mut deletions: Vec<i64> = Vec::new();
        let mut summary = FoldSummary::default();

        if let Some(paths) = file_paths {
            if paths.is_empty() {
                return Ok(FoldSummary::default());
            }
            if paths.len() <= SCOPED_FOLD_FILE_THRESHOLD {
                let mut triples: BTreeSet<(String, String, String)> = BTreeSet::new();
                {
                    let mut stmt = self
                        .conn
                        .prepare_cached(
                            "SELECT DISTINCT source_qualified, target_qualified, kind
                             FROM edges
                             WHERE source_repo_id = ?1 AND file_path = ?2",
                        )
                        .map_err(db_err)?;
                    for raw_path in paths {
                        let path = super::helpers::canonicalize_repo_path(raw_path)?;
                        let rows = stmt
                            .query_map(params![source_repo_id, path], |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, String>(2)?,
                                ))
                            })
                            .map_err(db_err)?;
                        for row in rows {
                            triples.insert(row.map_err(db_err)?);
                        }
                    }
                }
                if triples.is_empty() {
                    return Ok(FoldSummary::default());
                }
                let mut fetch = self
                    .conn
                    .prepare_cached(
                        "SELECT id, file_path, line, confidence, confidence_tier, extra_json
                         FROM edges
                         WHERE source_qualified = ?1
                           AND target_qualified = ?2
                           AND kind = ?3
                           AND source_repo_id = ?4",
                    )
                    .map_err(db_err)?;
                for (source_qn, target_qn, kind) in triples {
                    let mut rows: Vec<ScopedEdgeRow> = fetch
                        .query_map(params![source_qn, target_qn, kind, source_repo_id], |row| {
                            Ok(ScopedEdgeRow {
                                meta: EdgeMeta {
                                    id: row.get(0)?,
                                    file_path: row.get(1)?,
                                    line: row.get(2)?,
                                    confidence: row.get(3)?,
                                    confidence_tier: row.get(4)?,
                                },
                                extra_json_raw: row.get(5)?,
                            })
                        })
                        .map_err(db_err)?
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(db_err)?;
                    if rows.len() < 2 {
                        continue;
                    }
                    let winner_idx = pick_winner_index(&rows, |r| &r.meta);
                    let winner = rows.swap_remove(winner_idx);
                    let losers: Vec<&EdgeMeta> = rows.iter().map(|r| &r.meta).collect();
                    if let Some(new_extra) = merge_winner_extra_json(
                        winner.extra_json_raw.as_deref(),
                        &winner.meta,
                        &losers,
                    )? {
                        updates.push((winner.meta.id, new_extra));
                    }
                    deletions.extend(rows.iter().map(|row| row.meta.id));
                    summary.groups_folded += 1;
                    summary.rows_removed += rows.len();
                }
            }
        }

        if file_paths.is_none_or(|paths| paths.len() > SCOPED_FOLD_FILE_THRESHOLD) {
            let single_repo = self.edges_has_only_repo(source_repo_id)?;
            // Covering index scan over `idx_edges_order` returns only duplicate
            // rowid groups without reading the `edges` table or parsing JSON.
            let id_groups: Vec<Vec<i64>> = {
                let mut groups = Vec::new();
                if single_repo {
                    let mut stmt = self
                        .conn
                        .prepare_cached(
                            "SELECT GROUP_CONCAT(id)
                             FROM edges
                             GROUP BY source_qualified, target_qualified, kind
                             HAVING COUNT(*) > 1",
                        )
                        .map_err(db_err)?;
                    let rows = stmt
                        .query_map([], |row| row.get::<_, String>(0))
                        .map_err(db_err)?;
                    for row in rows {
                        let csv = row.map_err(db_err)?;
                        let ids: Vec<i64> = csv
                            .split(',')
                            .filter_map(|token| token.parse::<i64>().ok())
                            .collect();
                        if ids.len() >= 2 {
                            groups.push(ids);
                        }
                    }
                } else {
                    let mut stmt = self
                        .conn
                        .prepare_cached(
                            "SELECT GROUP_CONCAT(id)
                             FROM edges
                             WHERE source_repo_id = ?1
                             GROUP BY source_qualified, target_qualified, kind
                             HAVING COUNT(*) > 1",
                        )
                        .map_err(db_err)?;
                    let rows = stmt
                        .query_map(params![source_repo_id], |row| row.get::<_, String>(0))
                        .map_err(db_err)?;
                    for row in rows {
                        let csv = row.map_err(db_err)?;
                        let ids: Vec<i64> = csv
                            .split(',')
                            .filter_map(|token| token.parse::<i64>().ok())
                            .collect();
                        if ids.len() >= 2 {
                            groups.push(ids);
                        }
                    }
                }
                groups
            };

            if id_groups.is_empty() {
                return Ok(FoldSummary::default());
            }

            let mut all_ids: Vec<i64> = Vec::with_capacity(id_groups.iter().map(Vec::len).sum());
            for group in &id_groups {
                all_ids.extend_from_slice(group);
            }
            all_ids.sort_unstable();

            // Fetch lightweight metadata (excluding `extra_json`) by PK in
            // ascending id order for sequential B-tree locality.
            let mut meta_by_id: HashMap<i64, EdgeMeta> = HashMap::with_capacity(all_ids.len());
            for chunk in all_ids.chunks(FOLD_PK_CHUNK_SIZE) {
                let sql = format!(
                    "SELECT id, file_path, line, confidence, confidence_tier
                     FROM edges
                     WHERE id IN ({})",
                    repeat_placeholders(chunk.len())
                );
                let mut stmt = self.conn.prepare_cached(&sql).map_err(db_err)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                        Ok(EdgeMeta {
                            id: row.get(0)?,
                            file_path: row.get(1)?,
                            line: row.get(2)?,
                            confidence: row.get(3)?,
                            confidence_tier: row.get(4)?,
                        })
                    })
                    .map_err(db_err)?;
                for row in rows {
                    let meta = row.map_err(db_err)?;
                    meta_by_id.insert(meta.id, meta);
                }
            }

            // Pick winners and losers before loading `extra_json` only for winners.
            let mut resolved_groups: Vec<(i64, Vec<i64>)> = Vec::with_capacity(id_groups.len());
            let mut winner_ids: Vec<i64> = Vec::with_capacity(id_groups.len());
            for ids in id_groups {
                let mut group_metas: Vec<&EdgeMeta> =
                    ids.iter().filter_map(|id| meta_by_id.get(id)).collect();
                if group_metas.len() < 2 {
                    continue;
                }
                let winner_idx = pick_winner_index(&group_metas, |m| m);
                let winner = group_metas.swap_remove(winner_idx);
                winner_ids.push(winner.id);
                let loser_ids: Vec<i64> = group_metas.iter().map(|m| m.id).collect();
                resolved_groups.push((winner.id, loser_ids));
            }
            winner_ids.sort_unstable();

            let mut winner_extras: HashMap<i64, Option<String>> =
                HashMap::with_capacity(winner_ids.len());
            for chunk in winner_ids.chunks(FOLD_PK_CHUNK_SIZE) {
                let sql = format!(
                    "SELECT id, extra_json FROM edges WHERE id IN ({})",
                    repeat_placeholders(chunk.len())
                );
                let mut stmt = self.conn.prepare_cached(&sql).map_err(db_err)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    let (id, extra) = row.map_err(db_err)?;
                    winner_extras.insert(id, extra);
                }
            }

            for (winner_id, loser_ids) in resolved_groups {
                let Some(winner_meta) = meta_by_id.get(&winner_id) else {
                    continue;
                };
                let losers: Vec<&EdgeMeta> = loser_ids
                    .iter()
                    .filter_map(|id| meta_by_id.get(id))
                    .collect();
                let raw_extra = winner_extras.get(&winner_id).and_then(|opt| opt.as_deref());
                if let Some(new_extra) = merge_winner_extra_json(raw_extra, winner_meta, &losers)? {
                    updates.push((winner_id, new_extra));
                }
                deletions.extend_from_slice(&loser_ids);
                summary.groups_folded += 1;
                summary.rows_removed += loser_ids.len();
            }
        }

        if updates.is_empty() && deletions.is_empty() {
            return Ok(summary);
        }

        updates.sort_unstable_by_key(|(id, _)| *id);
        deletions.sort_unstable();

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let finish = (|| -> Result<()> {
            let mut update_stmt = self
                .conn
                .prepare_cached("UPDATE edges SET extra_json = ?1 WHERE id = ?2")
                .map_err(db_err)?;
            for (id, extra) in &updates {
                update_stmt.execute(params![extra, id]).map_err(db_err)?;
            }
            for chunk in deletions.chunks(FOLD_PK_CHUNK_SIZE) {
                let sql = format!(
                    "DELETE FROM edges WHERE id IN ({})",
                    repeat_placeholders(chunk.len())
                );
                let mut delete_stmt = self.conn.prepare_cached(&sql).map_err(db_err)?;
                delete_stmt
                    .execute(rusqlite::params_from_iter(chunk.iter()))
                    .map_err(db_err)?;
            }
            Ok(())
        })();
        match finish {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(summary)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Replace doc-mention `References` edges for one Markdown file.
    ///
    /// Only edges with the doc-mention confidence tiers are removed, so the
    /// Markdown parser's heading/code/link edges survive the refresh.
    pub fn replace_doc_mention_edges_for_repo(
        &mut self,
        source_repo_id: &str,
        doc_path: &str,
        edges: &[Edge],
    ) -> Result<usize> {
        self.replace_doc_mention_edges_batch_for_repo(source_repo_id, &[(doc_path, edges)])
    }

    /// Replace doc-mention `References` edges for multiple Markdown files in
    /// one SQLite transaction.
    pub fn replace_doc_mention_edges_batch_for_repo(
        &mut self,
        source_repo_id: &str,
        entries: &[(&str, &[Edge])],
    ) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let canonical_entries: Vec<(String, &[Edge])> = entries
            .iter()
            .map(|(doc_path, edges)| {
                super::helpers::canonicalize_repo_path(doc_path).map(|path| (path, *edges))
            })
            .collect::<Result<Vec<_>>>()?;
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = super::mutation_replace::ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let finish = (|| -> Result<usize> {
            let mut delete_edge = self
                .conn
                .prepare_cached(
                    "DELETE FROM edges
                     WHERE source_repo_id = ?1 AND file_path = ?2 AND kind = 'references'
                       AND confidence_tier IN ('markdown_mention', 'markdown_mention_path')",
                )
                .map_err(db_err)?;
            let mut insert_edge = self
                .conn
                .prepare_cached(
                    "INSERT INTO edges
                         (kind, source_qualified, target_qualified, file_path,
                          line, confidence, confidence_tier, extra_json, source_repo_id)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                )
                .map_err(db_err)?;
            let mut inserted = 0usize;
            for (path, edges) in &canonical_entries {
                delete_edge
                    .execute(params![source_repo_id, path])
                    .map_err(db_err)?;
                for edge in *edges {
                    let extra = prov_ctx
                        .serialize_extra(&edge.extra_json, edge.repo_provenance.as_ref())?;
                    insert_edge
                        .execute(params![
                            edge.kind.as_str(),
                            edge.source_qn,
                            edge.target_qn,
                            path,
                            edge.line,
                            edge.confidence,
                            edge.confidence_tier,
                            extra.as_deref(),
                            source_repo_id,
                        ])
                        .map_err(db_err)?;
                    inserted += 1;
                }
            }
            Ok(inserted)
        })();
        match finish {
            Ok(count) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(count)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Replace all `markdown_mention` / `markdown_mention_path` edges for
    /// `source_repo_id` in one transaction with a single repo-wide delete
    /// followed by batched inserts (used by full-repo builds).
    pub fn replace_all_doc_mention_edges_for_repo(
        &mut self,
        source_repo_id: &str,
        entries: &[(&str, &[Edge])],
    ) -> Result<usize> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let canonical_entries: Vec<(String, &[Edge])> = entries
            .iter()
            .map(|(doc_path, edges)| {
                super::helpers::canonicalize_repo_path(doc_path).map(|path| (path, *edges))
            })
            .collect::<Result<Vec<_>>>()?;
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = super::mutation_replace::ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let finish = (|| -> Result<usize> {
            let mut delete_all = self
                .conn
                .prepare_cached(
                    "DELETE FROM edges
                     WHERE source_repo_id = ?1 AND kind = 'references'
                       AND confidence_tier IN ('markdown_mention', 'markdown_mention_path')",
                )
                .map_err(db_err)?;
            delete_all
                .execute(params![source_repo_id])
                .map_err(db_err)?;
            let mut insert_edge = self
                .conn
                .prepare_cached(
                    "INSERT INTO edges
                         (kind, source_qualified, target_qualified, file_path,
                          line, confidence, confidence_tier, extra_json, source_repo_id)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                )
                .map_err(db_err)?;
            let mut inserted = 0usize;
            for (path, edges) in &canonical_entries {
                for edge in *edges {
                    let extra = prov_ctx
                        .serialize_extra(&edge.extra_json, edge.repo_provenance.as_ref())?;
                    insert_edge
                        .execute(params![
                            edge.kind.as_str(),
                            edge.source_qn,
                            edge.target_qn,
                            path,
                            edge.line,
                            edge.confidence,
                            edge.confidence_tier,
                            extra.as_deref(),
                            source_repo_id,
                        ])
                        .map_err(db_err)?;
                    inserted += 1;
                }
            }
            Ok(inserted)
        })();
        match finish {
            Ok(count) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(count)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Persist the per-language parser cache key for one file.
    pub fn set_file_parser_key_for_repo(
        &self,
        source_repo_id: &str,
        path: &str,
        parser_key: &str,
    ) -> Result<()> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        self.conn
            .execute(
                "UPDATE files SET parser_key = ?1 WHERE source_repo_id = ?2 AND path = ?3",
                params![parser_key, source_repo_id, path],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Return stored parser cache keys keyed by file path for one repo.
    pub fn file_parser_keys_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, String>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT path, parser_key FROM files
                 WHERE source_repo_id = ?1 AND parser_key IS NOT NULL",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_err)?;
        Ok(rows.filter_map(|row| row.ok()).collect())
    }

    /// Count files whose stored parser key differs from the supplied expected
    /// key for their language (next build would re-extract them).
    pub fn count_parser_key_drift(
        &self,
        source_repo_id: &str,
        expected: &HashMap<String, String>,
    ) -> Result<usize> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT language, parser_key FROM files
                 WHERE source_repo_id = ?1 AND language IS NOT NULL",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(db_err)?;
        let mut drift = 0usize;
        for (language, parser_key) in rows.filter_map(|row| row.ok()) {
            if let Some(expected_key) = expected.get(&language)
                && parser_key.as_deref() != Some(expected_key.as_str())
            {
                drift += 1;
            }
        }
        Ok(drift)
    }

    /// Return the row plus its folded `also_seen` copies.
    ///
    /// The edge is expected to have been loaded from this store; evidence is
    /// derived from `extra_json` and never re-queried.
    pub fn edge_evidence(&self, edge: &Edge) -> Vec<EdgeEvidence> {
        edge_evidence(edge)
    }

    /// Count edges by provenance label and confidence tier for one repo.
    ///
    /// Synthetic owner/workspace rows are excluded to match `graph_stats()`.
    pub fn confidence_mix_for_repo(&self, source_repo_id: &str) -> Result<ConfidenceMix> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT confidence_tier, confidence, COUNT(*)
                 FROM edges
                 WHERE source_repo_id = ?1
                   AND (file_path IS NULL OR file_path NOT LIKE '.atlas/synthetic/%')
                 GROUP BY confidence_tier, confidence",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, f32>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(db_err)?;
        let mut mix = ConfidenceMix::default();
        for (tier, confidence, count) in rows.filter_map(|row| row.ok()) {
            for _ in 0..count {
                mix.record(confidence, tier.as_deref());
            }
        }
        Ok(mix)
    }
}

/// Select the winning row index: highest confidence, breaking ties by lowest
/// edge `id` deterministically.
fn pick_winner_index<T>(rows: &[T], meta_of: impl Fn(&T) -> &EdgeMeta) -> usize {
    rows.iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| {
            let lm = meta_of(left);
            let rm = meta_of(right);
            lm.confidence
                .total_cmp(&rm.confidence)
                .then_with(|| rm.id.cmp(&lm.id))
        })
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// Merge `losers` into `winner`'s `extra_json.also_seen`.
///
/// Fast path: when `raw_extra` has no pre-existing `"also_seen"` field, splice
/// the serialized array directly onto the JSON object string without parsing
/// and re-serializing the rest of `extra_json`. Returns `Ok(None)` when the
/// winner's `extra_json` does not need to change.
fn merge_winner_extra_json(
    raw_extra: Option<&str>,
    winner: &EdgeMeta,
    losers: &[&EdgeMeta],
) -> Result<Option<String>> {
    let has_prior_also_seen = raw_extra.is_some_and(|raw| raw.contains("\"also_seen\""));
    let mut copies = Vec::new();
    let mut parsed_extra: Option<Value> = None;
    if has_prior_also_seen {
        let value = parse_extra(raw_extra.map(str::to_owned));
        collect_evidence(&value, &mut copies);
        parsed_extra = Some(value);
    }

    for row in losers {
        push_evidence(
            &mut copies,
            EdgeEvidence {
                file_path: row.file_path.clone(),
                line: row.line,
                confidence: row.confidence,
                confidence_tier: row.confidence_tier.clone(),
                primary: false,
            },
        );
    }
    // The winner is the primary row; never duplicate it in also_seen.
    copies.retain(|copy| {
        copy.file_path != winner.file_path
            || copy.line != winner.line
            || (copy.confidence - winner.confidence).abs() > f32::EPSILON
    });
    capsort(&mut copies);

    if !has_prior_also_seen {
        if copies.is_empty() {
            return Ok(None);
        }
        let also_seen_val = Value::Array(copies.iter().map(evidence_json).collect());
        let also_seen_json = serde_json::to_string(&also_seen_val).map_err(AtlasError::Serde)?;
        if let Some(trimmed) = raw_extra.map(str::trim)
            && trimmed.starts_with('{')
            && trimmed.ends_with('}')
        {
            let prefix = trimmed[..trimmed.len() - 1].trim_end();
            let merged = if prefix == "{" {
                format!(r#"{{"also_seen":{also_seen_json}}}"#)
            } else {
                format!(r#"{prefix},"also_seen":{also_seen_json}}}"#)
            };
            return Ok(Some(merged));
        }
        if raw_extra.is_none_or(|raw| {
            let trimmed = raw.trim();
            trimmed.is_empty() || trimmed == "null"
        }) {
            return Ok(Some(format!(r#"{{"also_seen":{also_seen_json}}}"#)));
        }
    }

    let winner_value = parsed_extra.unwrap_or_else(|| parse_extra(raw_extra.map(str::to_owned)));
    let mut extra = winner_value.as_object().cloned().unwrap_or_default();
    if copies.is_empty() {
        extra.remove("also_seen");
    } else {
        extra.insert(
            "also_seen".to_owned(),
            Value::Array(copies.iter().map(evidence_json).collect()),
        );
    }
    serde_json::to_string(&Value::Object(extra))
        .map(Some)
        .map_err(AtlasError::Serde)
}

fn parse_extra(raw: Option<String>) -> Value {
    raw.and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

fn collect_evidence(extra: &Value, out: &mut Vec<EdgeEvidence>) {
    let Some(copies) = extra.get("also_seen").and_then(|value| value.as_array()) else {
        return;
    };
    for copy in copies {
        let Some(file_path) = copy.get("file_path").and_then(|v| v.as_str()) else {
            continue;
        };
        push_evidence(
            out,
            EdgeEvidence {
                file_path: file_path.to_owned(),
                line: copy
                    .get("line")
                    .and_then(|v| v.as_u64())
                    .map(|v| v.min(u32::MAX as u64) as u32),
                confidence: copy
                    .get("confidence")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
                    .unwrap_or(0.0),
                confidence_tier: copy
                    .get("confidence_tier")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                primary: false,
            },
        );
    }
}

fn push_evidence(out: &mut Vec<EdgeEvidence>, evidence: EdgeEvidence) {
    let duplicate = out.iter().any(|existing| {
        existing.file_path == evidence.file_path
            && existing.line == evidence.line
            && (existing.confidence - evidence.confidence).abs() < f32::EPSILON
            && existing.confidence_tier == evidence.confidence_tier
    });
    if !duplicate {
        out.push(evidence);
    }
}

fn capsort(copies: &mut Vec<EdgeEvidence>) {
    copies.sort_by(|left, right| {
        left.confidence
            .total_cmp(&right.confidence)
            .then_with(|| left.file_path.cmp(&right.file_path))
            .then_with(|| left.line.cmp(&right.line))
            .then_with(|| left.confidence_tier.cmp(&right.confidence_tier))
    });
    copies.truncate(MAX_ALSO_SEEN);
}

fn evidence_json(evidence: &EdgeEvidence) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "file_path".to_owned(),
        Value::String(evidence.file_path.clone()),
    );
    if let Some(line) = evidence.line {
        map.insert("line".to_owned(), Value::from(line));
    }
    map.insert("confidence".to_owned(), Value::from(evidence.confidence));
    if let Some(tier) = &evidence.confidence_tier {
        map.insert("confidence_tier".to_owned(), Value::String(tier.clone()));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests;
