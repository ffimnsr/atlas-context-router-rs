use rusqlite::params;
use tracing::debug;

use atlas_core::{AtlasError, Result};

use super::repo_scope::RepoScope;
use super::util::{canonical_scope, fts5_escape, proximity_rerank, rrf_merge, scope_upper_bound};
use super::{ChunkResult, ContentStore, SearchFilters};

/// Bind `value` as the next positional parameter and return its `?N` index.
///
/// `base` is the number of parameters that precede the caller's own vector
/// (for example `1` when the FTS query already occupies `?1`).
fn bind_param(params: &mut Vec<String>, base: usize, value: String) -> usize {
    params.push(value);
    params.len() + base
}

/// Append the repo-scope predicates for the requested roots.
///
/// The singular `repo_root` and the `repo_roots` list are applied as separate
/// predicates (AND), preserving the filter semantics callers already rely on.
/// Each request is resolved into portable fingerprints and any alias roots the
/// repo registry knows for the same repo.
///
/// Matching accepts:
///
/// - `repo_root = root` / `repo_roots_json` contains `root`, a compatibility
///   fallback for rows written before fingerprints existed;
/// - `repo_fingerprints_json` contains a resolved fingerprint, which survives
///   a move between machines or checkout paths.
///
/// Empty requests add no predicate; callers that intentionally search across
/// repos leave both fields unset.
pub(super) fn push_repo_filters(
    repo_scope: &RepoScope,
    where_parts: &mut Vec<String>,
    extra_params: &mut Vec<String>,
    base: usize,
    alias: &str,
    filters: &SearchFilters,
) {
    if let Some(root) = filters.repo_root.as_deref() {
        push_repo_predicate(
            repo_scope,
            where_parts,
            extra_params,
            base,
            alias,
            std::iter::once(root),
        );
    }
    if !filters.repo_roots.is_empty() {
        push_repo_predicate(
            repo_scope,
            where_parts,
            extra_params,
            base,
            alias,
            filters.repo_roots.iter().map(String::as_str),
        );
    }
}

fn push_repo_predicate<'a>(
    repo_scope: &RepoScope,
    where_parts: &mut Vec<String>,
    extra_params: &mut Vec<String>,
    base: usize,
    alias: &str,
    requested_roots: impl IntoIterator<Item = &'a str>,
) {
    let expansion = repo_scope.expand(requested_roots);
    if expansion.roots.is_empty() && expansion.fingerprints.is_empty() {
        return;
    }

    let mut predicates = Vec::new();
    for root in &expansion.roots {
        let index = bind_param(extra_params, base, root.clone());
        predicates.push(format!("{alias}repo_root = ?{index}"));
        let index = bind_param(extra_params, base, root.clone());
        predicates.push(format!(
            "EXISTS (SELECT 1 FROM json_each(COALESCE({alias}repo_roots_json, '[]')) WHERE value = ?{index})"
        ));
    }
    for fingerprint in &expansion.fingerprints {
        let index = bind_param(extra_params, base, fingerprint.clone());
        predicates.push(format!(
            "EXISTS (SELECT 1 FROM json_each(COALESCE({alias}repo_fingerprints_json, '[]')) WHERE value = ?{index})"
        ));
    }
    where_parts.push(format!("({})", predicates.join(" OR ")));
}

/// Push DSQ scope predicates before FTS/BM25 scoring.
///
/// Recursive scope uses the canonical `(repo_root, relative_path)` range
/// bounds; non-recursive scope matches `parent_dir`; exclusions subtract the
/// same range from the candidate set.
fn push_scope_filters(
    where_parts: &mut Vec<String>,
    extra_params: &mut Vec<String>,
    base: usize,
    filters: &SearchFilters,
) -> Result<()> {
    if let Some(prefix) = filters.subpath_prefix.as_deref() {
        let prefix = canonical_scope(prefix)?;
        let upper = scope_upper_bound(&prefix);
        let low = bind_param(extra_params, base, prefix);
        where_parts.push(format!("s.relative_path >= ?{low}"));
        let high = bind_param(extra_params, base, upper);
        where_parts.push(format!("s.relative_path < ?{high}"));
    }
    if let Some(dir) = filters.exact_dir.as_deref() {
        let dir = canonical_scope(dir)?;
        let index = bind_param(extra_params, base, dir);
        where_parts.push(format!("s.parent_dir = ?{index}"));
    }
    for prefix in &filters.exclude_prefixes {
        let prefix = canonical_scope(prefix)?;
        let upper = scope_upper_bound(&prefix);
        let low = bind_param(extra_params, base, prefix);
        let high = bind_param(extra_params, base, upper);
        where_parts.push(format!(
            "(s.relative_path IS NULL OR NOT (s.relative_path >= ?{low} AND s.relative_path < ?{high}))"
        ));
    }
    Ok(())
}

impl ContentStore {
    /// Keyword search over indexed chunks using FTS5 with BM25 title weighting.
    pub fn search(&self, query: &str, filters: &SearchFilters) -> Result<Vec<ChunkResult>> {
        let fts_query = fts5_escape(query);

        let mut where_parts = vec!["chunks_fts MATCH ?1".to_string()];
        let mut extra_params: Vec<String> = Vec::new();

        if let Some(ref sid) = filters.session_id {
            extra_params.push(sid.clone());
            where_parts.push(format!("s.session_id = ?{}", extra_params.len() + 1));
        }
        if let Some(ref agent_id) = filters.agent_id {
            extra_params.push(agent_id.clone());
            where_parts.push(format!("s.agent_id = ?{}", extra_params.len() + 1));
        }
        if let Some(ref source_type) = filters.source_type {
            extra_params.push(source_type.clone());
            where_parts.push(format!("s.source_type = ?{}", extra_params.len() + 1));
        }
        push_repo_filters(
            &self.repo_scope,
            &mut where_parts,
            &mut extra_params,
            1,
            "s.",
            filters,
        );
        push_scope_filters(&mut where_parts, &mut extra_params, 1, filters)?;
        let limit = filters.effective_limit();
        let limit_index = bind_param(&mut extra_params, 1, limit.to_string());

        let sql = format!(
            "SELECT c.source_id, c.chunk_id, c.chunk_index, c.title, c.content, c.content_type
             FROM chunks_fts
             JOIN chunks c ON chunks_fts.rowid = c.id
             JOIN sources s ON c.source_id = s.id
             WHERE {}
             ORDER BY bm25(chunks_fts, 10.0, 1.0)
             LIMIT ?{limit_index}",
            where_parts.join(" AND ")
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut rows = stmt
            .query(rusqlite::params_from_iter(
                std::iter::once(fts_query).chain(extra_params),
            ))
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut results = Vec::new();
        while let Some(row) = rows.next().map_err(|e| AtlasError::Db(e.to_string()))? {
            results.push(ChunkResult {
                source_id: row.get(0).map_err(|e| AtlasError::Db(e.to_string()))?,
                chunk_id: row.get(1).map_err(|e| AtlasError::Db(e.to_string()))?,
                chunk_index: row
                    .get::<_, i64>(2)
                    .map_err(|e| AtlasError::Db(e.to_string()))?
                    as usize,
                title: row.get(3).map_err(|e| AtlasError::Db(e.to_string()))?,
                content: row.get(4).map_err(|e| AtlasError::Db(e.to_string()))?,
                content_type: row.get(5).map_err(|e| AtlasError::Db(e.to_string()))?,
            });
        }
        Ok(results)
    }

    /// Trigram search over indexed chunks using `chunks_trigram`.
    pub(super) fn search_trigram(
        &self,
        query: &str,
        filters: &SearchFilters,
    ) -> Result<Vec<ChunkResult>> {
        let trigram_query = query.to_string();

        let mut where_parts = vec!["chunks_trigram MATCH ?1".to_string()];
        let mut extra_params: Vec<String> = Vec::new();

        if let Some(ref sid) = filters.session_id {
            extra_params.push(sid.clone());
            where_parts.push(format!("s.session_id = ?{}", extra_params.len() + 1));
        }
        if let Some(ref agent_id) = filters.agent_id {
            extra_params.push(agent_id.clone());
            where_parts.push(format!("s.agent_id = ?{}", extra_params.len() + 1));
        }
        if let Some(ref source_type) = filters.source_type {
            extra_params.push(source_type.clone());
            where_parts.push(format!("s.source_type = ?{}", extra_params.len() + 1));
        }
        push_repo_filters(
            &self.repo_scope,
            &mut where_parts,
            &mut extra_params,
            1,
            "s.",
            filters,
        );
        push_scope_filters(&mut where_parts, &mut extra_params, 1, filters)?;
        let limit = filters.effective_limit();
        let limit_index = bind_param(&mut extra_params, 1, limit.to_string());

        let sql = format!(
            "SELECT c.source_id, c.chunk_id, c.chunk_index, c.title, c.content, c.content_type
             FROM chunks_trigram
             JOIN chunks c ON chunks_trigram.rowid = c.id
             JOIN sources s ON c.source_id = s.id
             WHERE {}
             ORDER BY bm25(chunks_trigram, 10.0, 1.0)
             LIMIT ?{limit_index}",
            where_parts.join(" AND ")
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut rows = stmt
            .query(rusqlite::params_from_iter(
                std::iter::once(trigram_query).chain(extra_params),
            ))
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut results = Vec::new();
        while let Some(row) = rows.next().map_err(|e| AtlasError::Db(e.to_string()))? {
            results.push(ChunkResult {
                source_id: row.get(0).map_err(|e| AtlasError::Db(e.to_string()))?,
                chunk_id: row.get(1).map_err(|e| AtlasError::Db(e.to_string()))?,
                chunk_index: row
                    .get::<_, i64>(2)
                    .map_err(|e| AtlasError::Db(e.to_string()))?
                    as usize,
                title: row.get(3).map_err(|e| AtlasError::Db(e.to_string()))?,
                content: row.get(4).map_err(|e| AtlasError::Db(e.to_string()))?,
                content_type: row.get(5).map_err(|e| AtlasError::Db(e.to_string()))?,
            });
        }
        Ok(results)
    }

    /// Vocabulary-based fuzzy correction for a single term.
    pub(super) fn suggest_correction(&self, term: &str) -> Result<Option<String>> {
        let term_low = term.to_lowercase();
        let min_len = term_low.len().saturating_sub(2) as i64;
        let max_len = (term_low.len() + 2) as i64;

        let mut stmt = self
            .conn
            .prepare(
                "SELECT term, doc_freq FROM vocabulary
                 WHERE length(term) BETWEEN ?1 AND ?2
                 ORDER BY doc_freq DESC
                 LIMIT 1000",
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut rows = stmt
            .query(params![min_len, max_len])
            .map_err(|e| AtlasError::Db(e.to_string()))?;

        let mut best: Option<(String, u32, usize)> = None;
        while let Some(row) = rows.next().map_err(|e| AtlasError::Db(e.to_string()))? {
            let candidate: String = row.get(0).map_err(|e| AtlasError::Db(e.to_string()))?;
            let freq: i64 = row.get(1).map_err(|e| AtlasError::Db(e.to_string()))?;

            if candidate == term_low {
                return Ok(None);
            }

            let dist = strsim::levenshtein(&term_low, &candidate);
            if dist <= 2 {
                let better = best.as_ref().is_none_or(|(_, best_freq, best_dist)| {
                    dist < *best_dist || (dist == *best_dist && freq as u32 > *best_freq)
                });
                if better {
                    best = Some((candidate, freq as u32, dist));
                }
            }
        }

        Ok(best.map(|(term, _, _)| term))
    }

    /// Search with automatic trigram fallback and reciprocal-rank fusion.
    pub fn search_with_fallback(
        &self,
        query: &str,
        filters: &SearchFilters,
    ) -> Result<Vec<ChunkResult>> {
        let fts_results = self.search(query, filters)?;
        let needs_fallback = fts_results.len() < self.config.fallback_min_results;

        let trigram_results = if needs_fallback {
            debug!(
                "FTS returned {} results; trying trigram fallback",
                fts_results.len()
            );
            self.search_trigram(query, filters).unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut merged = rrf_merge(&fts_results, &trigram_results);

        if !merged.is_empty() {
            let terms: Vec<&str> = query.split_whitespace().collect();
            if terms.len() > 1 {
                proximity_rerank(&mut merged, &terms);
            }
        }

        if merged.is_empty() {
            debug!(
                "no results for '{}'; attempting vocabulary correction",
                query
            );
            let terms: Vec<&str> = query.split_whitespace().collect();
            let mut corrected_parts: Vec<String> = Vec::new();
            let mut corrected = false;
            for term in &terms {
                if let Ok(Some(suggestion)) = self.suggest_correction(term) {
                    corrected_parts.push(suggestion);
                    corrected = true;
                } else {
                    corrected_parts.push(term.to_string());
                }
            }
            if corrected {
                let corrected_query = corrected_parts.join(" ");
                debug!("retrying with corrected query: '{}'", corrected_query);
                let fts_retry = self.search(&corrected_query, filters)?;
                let trigram_retry = self
                    .search_trigram(&corrected_query, filters)
                    .unwrap_or_default();
                merged = rrf_merge(&fts_retry, &trigram_retry);
                if !merged.is_empty() {
                    let corrected_terms: Vec<&str> = corrected_query.split_whitespace().collect();
                    if corrected_terms.len() > 1 {
                        proximity_rerank(&mut merged, &corrected_terms);
                    }
                }
            }
        }

        Ok(merged)
    }
}
