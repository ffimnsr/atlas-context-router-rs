//! Per-`Store` cached repository provenance map.
//!
//! Instead of duplicating `repo_id`, `repo_root`, and `repo_provenance` JSON
//! inside every `nodes.extra_json` and `edges.extra_json` row, `Store` caches
//! the `source_repo_id -> RepoProvenance` mapping derived from the `repos` and
//! `graph_build_state` tables and hydrates `Node.repo_provenance` /
//! `Edge.repo_provenance` on read when `extra_json` omits it.

use std::collections::HashMap;

use atlas_core::{Edge, Node, RepoProvenance};
use atlas_repo::{stable_repo_fingerprint, stable_repo_id};
use camino::Utf8Path;

use super::Store;

impl Store {
    /// Drop the cached `source_repo_id -> RepoProvenance` map after mutations
    /// to `repos` or `graph_build_state`.
    pub(super) fn invalidate_repo_provenance_cache(&self) {
        *self.repo_provenance_cache.borrow_mut() = None;
    }

    /// Ensure the cached `source_repo_id -> RepoProvenance` map is populated
    /// from `repos` and `graph_build_state`, then invoke `f` with a shared
    /// reference to it.
    pub(super) fn with_repo_provenance_map<R>(
        &self,
        f: impl FnOnce(&HashMap<String, RepoProvenance>) -> R,
    ) -> R {
        if self.repo_provenance_cache.borrow().is_none() {
            let map = load_repo_provenance_map(&self.conn);
            *self.repo_provenance_cache.borrow_mut() = Some(map);
        }
        let guard = self.repo_provenance_cache.borrow();
        let map = guard.as_ref().expect("repo provenance cache initialized");
        f(map)
    }

    /// Resolve `RepoProvenance` for `source_repo_id` from the cached map,
    /// falling back to a synthetic deterministic fingerprint when the repo has
    /// not been registered in `repos` (for example in-memory store unit tests).
    pub(super) fn resolve_repo_provenance(&self, source_repo_id: &str) -> Option<RepoProvenance> {
        if source_repo_id.is_empty() {
            return None;
        }
        self.with_repo_provenance_map(|map| Some(resolve_from_map(map, source_repo_id)))
    }

    /// Hydrate `node.repo_provenance` from `source_repo_id` when not already
    /// populated by an explicit/legacy `extra_json` entry.
    pub(super) fn hydrate_node_provenance(&self, node: &mut Node, source_repo_id: &str) {
        if node.repo_provenance.is_none() && !source_repo_id.is_empty() {
            node.repo_provenance = self.resolve_repo_provenance(source_repo_id);
        }
    }

    /// Hydrate `edge.repo_provenance` from `source_repo_id` when not already
    /// populated by an explicit/legacy `extra_json` entry.
    pub(super) fn hydrate_edge_provenance(&self, edge: &mut Edge, source_repo_id: &str) {
        if edge.repo_provenance.is_none() && !source_repo_id.is_empty() {
            edge.repo_provenance = self.resolve_repo_provenance(source_repo_id);
        }
    }
}

pub(super) fn resolve_from_map(
    map: &HashMap<String, RepoProvenance>,
    source_repo_id: &str,
) -> RepoProvenance {
    if let Some(prov) = map.get(source_repo_id) {
        return prov.clone();
    }
    RepoProvenance::new(source_repo_id.to_owned())
        .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"))
        .normalize()
}

fn load_repo_provenance_map(conn: &rusqlite::Connection) -> HashMap<String, RepoProvenance> {
    let mut map = HashMap::new();

    if let Ok(mut stmt) = conn.prepare("SELECT root_path FROM repos")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for root_path in rows.filter_map(|r| r.ok()) {
            let repo_path = Utf8Path::new(&root_path);
            let repo_id = stable_repo_id(repo_path);
            let prov = RepoProvenance::new(repo_id.clone())
                .with_repo_fingerprint(stable_repo_fingerprint(repo_path, None))
                .with_repo_root(root_path)
                .normalize();
            map.insert(repo_id, prov);
        }
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT repo_root, source_repo_id
         FROM graph_build_state
         WHERE source_repo_id IS NOT NULL AND source_repo_id <> ''",
    ) && let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) {
        for (repo_root, source_repo_id) in rows.filter_map(|r| r.ok()) {
            map.entry(source_repo_id.clone()).or_insert_with(|| {
                let repo_path = Utf8Path::new(&repo_root);
                RepoProvenance::new(source_repo_id)
                    .with_repo_fingerprint(stable_repo_fingerprint(repo_path, None))
                    .with_repo_root(repo_root)
                    .normalize()
            });
        }
    }

    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::bulk_write::prepare_file_write;
    use atlas_core::{EdgeKind, NodeId, NodeKind, ParsedFile};
    use rusqlite::params;
    use serde_json::json;

    #[test]
    fn legacy_embedded_and_compact_rows_hydrate_identically_and_pass_integrity() {
        let repo_root = "/tmp/atlas-compat-repo";
        let repo_id = stable_repo_id(Utf8Path::new(repo_root));
        let expected_fp = stable_repo_fingerprint(Utf8Path::new(repo_root), None);
        let expected_prov = RepoProvenance::new(repo_id.clone())
            .with_repo_fingerprint(expected_fp.clone())
            .with_repo_root(repo_root.to_owned())
            .normalize();

        // 1. Compact store: NULL extra_json on persisted rows, hydrated via repos cache.
        let mut compact = Store::open(":memory:").unwrap();
        compact.upsert_repo(repo_root).unwrap();
        let pf = ParsedFile {
            path: "src/lib.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "h1".to_owned(),
            size: Some(20),
            nodes: vec![Node {
                id: NodeId::UNSET,
                kind: NodeKind::Function,
                name: "run".to_owned(),
                qualified_name: "src/lib.rs::fn::run".to_owned(),
                file_path: "src/lib.rs".to_owned(),
                line_start: 1,
                line_end: 3,
                language: "rust".to_owned(),
                parent_name: None,
                params: None,
                return_type: None,
                modifiers: None,
                is_test: false,
                file_hash: "h1".to_owned(),
                extra_json: serde_json::Value::Null,
                repo_provenance: Some(expected_prov.clone()),
            }],
            edges: vec![Edge {
                id: 0,
                kind: EdgeKind::Calls,
                source_qn: "src/lib.rs::fn::run".to_owned(),
                target_qn: "src/lib.rs::fn::run".to_owned(),
                file_path: "src/lib.rs".to_owned(),
                line: Some(2),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: Some(expected_prov.clone()),
            }],
        };
        compact
            .replace_files_transactional_for_repo(&repo_id, &[pf])
            .unwrap();

        let raw_node_extra: Option<String> = compact
            .conn
            .query_row(
                "SELECT extra_json FROM nodes WHERE qualified_name = 'src/lib.rs::fn::run'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            raw_node_extra.is_none(),
            "compact node must store NULL extra_json, got {raw_node_extra:?}"
        );
        let raw_edge_extra: Option<String> = compact
            .conn
            .query_row("SELECT extra_json FROM edges LIMIT 1", [], |row| row.get(0))
            .unwrap();
        assert!(
            raw_edge_extra.is_none(),
            "compact edge must store NULL extra_json, got {raw_edge_extra:?}"
        );

        let compact_node = compact
            .node_by_qname("src/lib.rs::fn::run")
            .unwrap()
            .unwrap();
        let compact_edge = compact
            .edges_by_file_for_repo(&repo_id, "src/lib.rs")
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(compact_node.repo_provenance.as_ref(), Some(&expected_prov));
        assert_eq!(compact_edge.repo_provenance.as_ref(), Some(&expected_prov));
        assert!(compact.missing_repo_provenance_rows(10).unwrap().is_empty());
        assert!(compact.integrity_check().unwrap().is_empty());

        // 2. Legacy DB row with embedded `repo_id`, `repo_root`, `repo_provenance`.
        let legacy = Store::open(":memory:").unwrap();
        let legacy_extra = json!({
            "repo_id": repo_id,
            "repo_root": repo_root,
            "repo_provenance": {
                "repo_id": repo_id,
                "repo_fingerprint": expected_fp,
                "repo_root": repo_root,
            }
        })
        .to_string();
        legacy
            .conn
            .execute(
                "INSERT INTO files (path, language, hash, indexed_at, source_repo_id)
                 VALUES ('src/lib.rs', 'rust', 'h1', datetime('now'), ?1)",
                params![repo_id],
            )
            .unwrap();
        legacy
            .conn
            .execute(
                "INSERT INTO nodes (kind, name, qualified_name, file_path, line_start, line_end,
                                    language, is_test, file_hash, extra_json, source_repo_id)
                 VALUES ('function', 'run', 'src/lib.rs::fn::run', 'src/lib.rs', 1, 3,
                         'rust', 0, 'h1', ?1, ?2)",
                params![legacy_extra, repo_id],
            )
            .unwrap();
        legacy
            .conn
            .execute(
                "INSERT INTO edges (kind, source_qualified, target_qualified, file_path, line,
                                    confidence, confidence_tier, extra_json, source_repo_id)
                 VALUES ('calls', 'src/lib.rs::fn::run', 'src/lib.rs::fn::run', 'src/lib.rs', 2,
                         1.0, 'definite', ?1, ?2)",
                params![legacy_extra, repo_id],
            )
            .unwrap();

        let legacy_node = legacy
            .node_by_qname("src/lib.rs::fn::run")
            .unwrap()
            .unwrap();
        let legacy_edge = legacy
            .edges_by_file_for_repo(&repo_id, "src/lib.rs")
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(legacy_node.repo_provenance, compact_node.repo_provenance);
        assert_eq!(legacy_edge.repo_provenance, compact_edge.repo_provenance);
        assert!(legacy.missing_repo_provenance_rows(10).unwrap().is_empty());
        assert!(legacy.integrity_check().unwrap().is_empty());
    }

    #[test]
    fn deferred_bulk_indexes_recreate_all_indexes_and_fts_and_skip_nonempty_db() {
        let mut store = Store::open(":memory:").unwrap();
        assert!(store.begin_deferred_bulk_indexes().unwrap());

        let pf = ParsedFile {
            path: "src/a.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "h1".to_owned(),
            size: Some(10),
            nodes: vec![Node {
                id: NodeId::UNSET,
                kind: NodeKind::Function,
                name: "alpha_deferred".to_owned(),
                qualified_name: "src/a.rs::fn::alpha_deferred".to_owned(),
                file_path: "src/a.rs".to_owned(),
                line_start: 1,
                line_end: 2,
                language: "rust".to_owned(),
                parent_name: None,
                params: None,
                return_type: None,
                modifiers: None,
                is_test: false,
                file_hash: "h1".to_owned(),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            }],
            edges: vec![],
        };
        let prepared = prepare_file_write("repo_a", pf).unwrap();
        store.begin_transaction().unwrap();
        store
            .write_prepared_fresh_batch_in_txn_with_fts("repo_a", &[(&prepared, None, None)], true)
            .unwrap();
        store.commit_bulk_write_transaction().unwrap();
        store.finish_deferred_node_indexes(true).unwrap();
        store.create_deferred_edge_order_index().unwrap();
        store.finish_deferred_edge_indexes().unwrap();

        // FTS5 integrity check and search must succeed.
        store
            .conn
            .execute(
                "INSERT INTO nodes_fts(nodes_fts) VALUES('integrity-check')",
                [],
            )
            .unwrap();
        let fts_hits: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM nodes_fts WHERE nodes_fts MATCH 'alpha_deferred'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fts_hits, 1);

        // Non-empty DB must refuse to defer indexes (multi-repo safety).
        assert!(!store.begin_deferred_bulk_indexes().unwrap());
    }

    #[test]
    fn missing_repo_provenance_ignores_literal_string_mentions_but_flags_malformed_key() {
        let store = Store::open(":memory:").unwrap();
        store
            .conn
            .execute(
                "INSERT INTO files (path, language, hash, indexed_at, source_repo_id)
                 VALUES ('src/doc.rs', 'rust', 'h1', datetime('now'), 'repo_a')",
                [],
            )
            .unwrap();
        // Literal mention of `"repo_provenance"` inside another field (e.g. callee_text/path)
        // must not trigger a false positive.
        let benign = json!({
            "path": "repo_provenance",
            "rationale": [{"line": 1, "kind": "doc", "text": "mentions \"repo_provenance\" key"}],
        })
        .to_string();
        store
            .conn
            .execute(
                "INSERT INTO nodes (kind, name, qualified_name, file_path, line_start, line_end,
                                    language, is_test, file_hash, extra_json, source_repo_id)
                 VALUES ('function', 'benign', 'src/doc.rs::fn::benign', 'src/doc.rs', 1, 2,
                         'rust', 0, 'h1', ?1, 'repo_a')",
                params![benign],
            )
            .unwrap();
        assert!(store.missing_repo_provenance_rows(10).unwrap().is_empty());

        // Malformed top-level `repo_provenance` object missing `repo_id` must be flagged.
        let malformed = json!({ "repo_provenance": { "repo_root": "/tmp/x" } }).to_string();
        store
            .conn
            .execute(
                "INSERT INTO nodes (kind, name, qualified_name, file_path, line_start, line_end,
                                    language, is_test, file_hash, extra_json, source_repo_id)
                 VALUES ('function', 'bad', 'src/doc.rs::fn::bad', 'src/doc.rs', 3, 4,
                         'rust', 0, 'h1', ?1, 'repo_a')",
                params![malformed],
            )
            .unwrap();
        let issues = store.missing_repo_provenance_rows(10).unwrap();
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("table=nodes"));
    }
}
