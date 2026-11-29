//! Duplicate-edge folding and provenance aggregation.
//!
//! Parser output can emit the same `(source, target, kind)` relation from
//! several sites (call sites, re-exports, repeated imports). Persisting each
//! row makes path confidence and neighbor evidence noisy, so a post-write fold
//! keeps the strongest row and records the other sites in
//! `extra_json.also_seen`. The fold is idempotent: a second pass finds only
//! single-row groups and leaves stored evidence untouched.

use std::collections::{BTreeMap, HashMap};

use atlas_core::{
    AtlasError, ConfidenceMix, Edge, EdgeEvidence, RepoProvenance, Result, edge_evidence,
};
use rusqlite::params;
use serde_json::Value;

use super::Store;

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

struct EdgeRow {
    id: i64,
    confidence: f32,
    confidence_tier: Option<String>,
    file_path: String,
    line: Option<u32>,
    extra_json: Value,
}

impl Store {
    /// Fold duplicate `(source, target, kind)` edges for one repository.
    ///
    /// Keeps the highest-confidence row (lowest id on ties), merges every
    /// other site into `extra_json.also_seen` weakest-first capped at
    /// [`MAX_ALSO_SEEN`], and deletes the duplicate rows in one transaction.
    pub fn fold_duplicate_edges_for_repo(&mut self, source_repo_id: &str) -> Result<FoldSummary> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut groups: BTreeMap<(String, String, String), Vec<EdgeRow>> = BTreeMap::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, source_qualified, target_qualified, file_path,
                            line, confidence, confidence_tier, extra_json
                     FROM edges
                     WHERE source_repo_id = ?1
                     ORDER BY source_qualified, target_qualified, kind, confidence DESC, id ASC",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![source_repo_id], |row| {
                    Ok((
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        EdgeRow {
                            id: row.get(0)?,
                            confidence: row.get(6)?,
                            confidence_tier: row.get(7)?,
                            file_path: row.get(4)?,
                            line: row.get(5)?,
                            extra_json: parse_extra(row.get::<_, Option<String>>(8)?),
                        },
                    ))
                })
                .map_err(db_err)?;
            for row in rows.filter_map(|row| row.ok()) {
                groups.entry((row.1, row.2, row.0)).or_default().push(row.3);
            }
        }

        let mut summary = FoldSummary::default();
        let mut updates: Vec<(i64, Value)> = Vec::new();
        let mut deletions: Vec<i64> = Vec::new();
        for (_, mut rows) in groups {
            if rows.len() < 2 {
                continue;
            }
            // Highest confidence wins; SQL order already puts it first, but the
            // explicit comparison keeps the rule local and testable.
            let winner_index = rows
                .iter()
                .enumerate()
                .max_by(|(left_index, left), (right_index, right)| {
                    left.confidence
                        .total_cmp(&right.confidence)
                        // Lower id is the deterministic tie-break, so later
                        // rows must never win a tie.
                        .then_with(|| right_index.cmp(left_index))
                })
                .map(|(index, _)| index)
                .unwrap_or(0);
            let winner = rows.remove(winner_index);

            let mut copies = Vec::new();
            collect_evidence(&winner.extra_json, &mut copies);
            for row in &rows {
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

            let mut extra = winner.extra_json.as_object().cloned().unwrap_or_default();
            if copies.is_empty() {
                extra.remove("also_seen");
            } else {
                extra.insert(
                    "also_seen".to_owned(),
                    Value::Array(copies.iter().map(evidence_json).collect()),
                );
            }
            updates.push((winner.id, Value::Object(extra)));
            deletions.extend(rows.iter().map(|row| row.id));
            summary.groups_folded += 1;
            summary.rows_removed += rows.len();
        }

        if updates.is_empty() {
            return Ok(summary);
        }

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let finish = (|| -> Result<()> {
            for (id, extra) in &updates {
                self.conn
                    .execute(
                        "UPDATE edges SET extra_json = ?1 WHERE id = ?2",
                        params![serde_json::to_string(extra).map_err(AtlasError::Serde)?, id],
                    )
                    .map_err(db_err)?;
            }
            let mut stmt = self
                .conn
                .prepare("DELETE FROM edges WHERE id = ?1")
                .map_err(db_err)?;
            for id in &deletions {
                stmt.execute(params![id]).map_err(db_err)?;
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
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let path = super::helpers::canonicalize_repo_path(doc_path)?;
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = super::mutation_replace::ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let finish = (|| -> Result<usize> {
            self.conn
                .execute(
                    "DELETE FROM edges
                     WHERE source_repo_id = ?1 AND file_path = ?2 AND kind = 'references'
                       AND confidence_tier IN ('markdown_mention', 'markdown_mention_path')",
                    params![source_repo_id, path],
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
            for edge in edges {
                let extra =
                    prov_ctx.serialize_extra(&edge.extra_json, edge.repo_provenance.as_ref())?;
                insert_edge
                    .execute(params![
                        edge.kind.as_str(),
                        edge.source_qn,
                        edge.target_qn,
                        path,
                        edge.line,
                        edge.confidence,
                        edge.confidence_tier,
                        extra.as_ref(),
                        source_repo_id,
                    ])
                    .map_err(db_err)?;
            }
            Ok(edges.len())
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
mod tests {
    use super::*;
    use atlas_core::{EdgeKind, ParsedFile};

    fn parsed(path: &str, edges: Vec<Edge>) -> ParsedFile {
        ParsedFile {
            path: path.to_owned(),
            language: Some("rust".to_owned()),
            hash: "hash".to_owned(),
            size: None,
            nodes: vec![],
            edges,
        }
    }

    fn edge(source: &str, target: &str, confidence: f32, tier: &str) -> Edge {
        Edge {
            id: 0,
            kind: EdgeKind::Calls,
            source_qn: source.to_owned(),
            target_qn: target.to_owned(),
            file_path: "src/a.rs".to_owned(),
            line: Some(10),
            confidence,
            confidence_tier: Some(tier.to_owned()),
            extra_json: Value::Null,
            repo_provenance: None,
        }
    }

    fn store_with(files: Vec<ParsedFile>) -> Store {
        let mut store = Store::open(":memory:").unwrap();
        store.migrate().unwrap();
        store
            .replace_files_transactional_for_repo("repo_a", &files)
            .unwrap();
        store
    }

    #[test]
    fn folds_duplicates_into_strongest_row_weakest_first() {
        let mut weak = edge("a::fn::a", "b::fn::b", 0.4, "text");
        weak.file_path = "src/b.rs".to_owned();
        weak.line = Some(30);
        let mut mid = edge("a::fn::a", "b::fn::b", 0.65, "same_package");
        mid.file_path = "src/c.rs".to_owned();
        mid.line = Some(20);
        let strong = edge("a::fn::a", "b::fn::b", 1.0, "definite");
        let mut store = store_with(vec![
            parsed("src/a.rs", vec![strong]),
            parsed("src/b.rs", vec![weak]),
            parsed("src/c.rs", vec![mid]),
        ]);

        let summary = store.fold_duplicate_edges_for_repo("repo_a").unwrap();
        assert_eq!(summary.groups_folded, 1);
        assert_eq!(summary.rows_removed, 2);

        let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
        assert_eq!(edges.len(), 1);
        let evidence = store.edge_evidence(&edges[0]);
        assert_eq!(evidence.len(), 3);
        assert!(evidence[0].primary);
        assert_eq!(evidence[0].confidence, 1.0);
        assert_eq!(evidence[1].confidence, 0.4);
        assert_eq!(evidence[2].confidence, 0.65);
    }

    #[test]
    fn fold_is_idempotent_for_already_folded_rows() {
        let mut store = store_with(vec![
            parsed(
                "src/a.rs",
                vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
            ),
            parsed(
                "src/b.rs",
                vec![edge("a::fn::a", "b::fn::b", 0.6, "same_package")],
            ),
        ]);
        store.fold_duplicate_edges_for_repo("repo_a").unwrap();
        let second = store.fold_duplicate_edges_for_repo("repo_a").unwrap();
        assert_eq!(second, FoldSummary::default());
        let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(store.edge_evidence(&edges[0]).len(), 2);
    }

    #[test]
    fn fold_merges_new_copy_with_existing_evidence() {
        let mut store = store_with(vec![
            parsed(
                "src/a.rs",
                vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
            ),
            parsed(
                "src/b.rs",
                vec![edge("a::fn::a", "b::fn::b", 0.6, "same_package")],
            ),
        ]);
        store.fold_duplicate_edges_for_repo("repo_a").unwrap();
        // A later update adds one more call site.
        let mut newer = edge("a::fn::a", "b::fn::b", 0.3, "text");
        newer.file_path = "src/d.rs".to_owned();
        newer.line = Some(40);
        store
            .replace_files_transactional_for_repo("repo_a", &[parsed("src/d.rs", vec![newer])])
            .unwrap();
        store.fold_duplicate_edges_for_repo("repo_a").unwrap();

        let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
        let evidence = store.edge_evidence(&edges[0]);
        assert_eq!(evidence.len(), 3, "existing copies must survive refold");
        assert_eq!(evidence[1].file_path, "src/d.rs");
    }

    #[test]
    fn fold_caps_evidence_at_eight_sites() {
        let mut files = vec![parsed(
            "src/a.rs",
            vec![edge("a::fn::a", "b::fn::b", 1.0, "definite")],
        )];
        for index in 0..12 {
            let mut copy = edge(
                "a::fn::a",
                "b::fn::b",
                0.9 - (index as f32 / 100.0),
                "same_file",
            );
            copy.file_path = format!("src/copy{index}.rs");
            copy.line = Some(index + 1);
            let path = copy.file_path.clone();
            files.push(parsed(&path, vec![copy]));
        }
        let mut store = store_with(files);
        store.fold_duplicate_edges_for_repo("repo_a").unwrap();
        let edges = store.edges_by_file_for_repo("repo_a", "src/a.rs").unwrap();
        let evidence = store.edge_evidence(&edges[0]);
        assert_eq!(evidence.len(), MAX_ALSO_SEEN + 1);
        // Weakest first after the primary.
        assert!(evidence[1].confidence <= evidence[evidence.len() - 1].confidence);
    }

    #[test]
    fn confidence_mix_for_repo_matches_recorded_tiers() {
        let store = store_with(vec![parsed(
            "src/a.rs",
            vec![
                edge("a::fn::a", "b::fn::b", 1.0, "definite"),
                edge("a::fn::a", "c::fn::c", 0.65, "same_package"),
                edge("a::fn::a", "d::fn::d", 0.3, "text"),
            ],
        )]);
        let mix = store.confidence_mix_for_repo("repo_a").unwrap();
        assert_eq!(mix.extracted, 1);
        assert_eq!(mix.inferred, 1);
        assert_eq!(mix.ambiguous, 1);
        assert_eq!(mix.by_tier.get("definite"), Some(&1));
    }
}
