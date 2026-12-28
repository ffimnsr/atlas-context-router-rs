use std::borrow::Cow;
use std::collections::HashSet;

use atlas_core::{AtlasError, Edge, Node, ParsedFile, RepoProvenance, Result};
use rusqlite::{Connection, params};
use tracing::info;

use super::{
    Store,
    call_lookup::EdgeMutationBatch,
    helpers::{
        canonicalize_graph_slice, canonicalize_repo_path, ensure_parsed_file_canonical,
        node_rationale_text, row_to_node,
    },
};

#[derive(Debug)]
pub(super) struct ProvenanceContext<'a> {
    default_provenance: &'a RepoProvenance,
    default_prov_val: serde_json::Value,
    default_extra_json_str: String,
}

impl<'a> ProvenanceContext<'a> {
    pub(super) fn new(default_provenance: &'a RepoProvenance) -> Self {
        let default_prov_val =
            serde_json::to_value(default_provenance).unwrap_or(serde_json::Value::Null);
        let mut default_extra = serde_json::Map::new();
        default_extra.insert(
            "repo_id".to_owned(),
            serde_json::Value::String(default_provenance.repo_id.clone()),
        );
        default_extra.insert("repo_provenance".to_owned(), default_prov_val.clone());
        let default_extra_json_str =
            serde_json::to_string(&serde_json::Value::Object(default_extra))
                .unwrap_or_else(|_| "{}".to_owned());

        Self {
            default_provenance,
            default_prov_val,
            default_extra_json_str,
        }
    }

    pub(super) fn serialize_extra(
        &self,
        extra_json: &serde_json::Value,
        item_provenance: Option<&RepoProvenance>,
    ) -> Result<Cow<'_, str>> {
        let is_default_prov = item_provenance.is_none()
            || matches!(item_provenance, Some(p) if p == self.default_provenance);

        let is_empty_extra =
            extra_json.is_null() || extra_json.as_object().is_some_and(|m| m.is_empty());

        if is_default_prov && is_empty_extra {
            return Ok(Cow::Borrowed(&self.default_extra_json_str));
        }

        let prov = item_provenance.unwrap_or(self.default_provenance);
        if let Some(map) = extra_json.as_object()
            && map.contains_key("repo_id")
            && map.contains_key("repo_provenance")
        {
            return serde_json::to_string(extra_json)
                .map(Cow::Owned)
                .map_err(AtlasError::Serde);
        }

        let mut extra = extra_json.as_object().cloned().unwrap_or_default();
        if !extra.contains_key("repo_id") {
            extra.insert(
                "repo_id".to_owned(),
                serde_json::Value::String(prov.repo_id.clone()),
            );
        }
        if !extra.contains_key("repo_provenance") {
            let prov_val = if is_default_prov {
                self.default_prov_val.clone()
            } else {
                serde_json::to_value(prov).unwrap_or(serde_json::Value::Null)
            };
            extra.insert("repo_provenance".to_owned(), prov_val);
        }

        serde_json::to_string(&serde_json::Value::Object(extra))
            .map(Cow::Owned)
            .map_err(AtlasError::Serde)
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
pub(super) fn upsert_repo_provenance_json(
    extra_json: &serde_json::Value,
    provenance: &RepoProvenance,
) -> serde_json::Value {
    let mut extra = extra_json.as_object().cloned().unwrap_or_default();
    extra
        .entry("repo_id".to_owned())
        .or_insert_with(|| serde_json::Value::String(provenance.repo_id.clone()));
    extra
        .entry("repo_provenance".to_owned())
        .or_insert_with(|| serde_json::to_value(provenance).unwrap_or(serde_json::Value::Null));
    serde_json::Value::Object(extra)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn do_replace_file_graph(
    conn: &Connection,
    source_repo_id: &str,
    path: &str,
    hash: &str,
    language: Option<&str>,
    size: Option<i64>,
    nodes: &[Node],
    edges: &[atlas_core::Edge],
    prov_ctx: &ProvenanceContext<'_>,
) -> Result<()> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

    // Step 2: FTS-unindex old nodes.
    let old_nodes = {
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                        language, parent_name, params, return_type, modifiers,
                        is_test, file_hash, extra_json
                 FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
            )
            .map_err(db_err)?;
        let rows: Vec<Node> = stmt
            .query_map(params![source_repo_id, path], row_to_node)
            .map_err(db_err)?
            .filter_map(|r| r.ok())
            .collect();
        rows
    };

    if !old_nodes.is_empty() {
        let mut unindex_fts = conn
            .prepare_cached(
                "INSERT INTO nodes_fts(nodes_fts, rowid,
                         qualified_name, name, kind, file_path, language,
                         params, return_type, modifiers, rationale)
                 VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .map_err(db_err)?;
        for n in &old_nodes {
            unindex_fts
                .execute(params![
                    n.id.0,
                    n.qualified_name,
                    n.name,
                    n.kind.as_str(),
                    n.file_path,
                    n.language,
                    n.params,
                    n.return_type,
                    n.modifiers,
                    node_rationale_text(n),
                ])
                .map_err(db_err)?;
        }
    }

    // Steps 3–4: clear edges and nodes for this file.
    {
        let mut del_edges = conn
            .prepare_cached("DELETE FROM edges WHERE source_repo_id = ?1 AND file_path = ?2")
            .map_err(db_err)?;
        del_edges
            .execute(params![source_repo_id, path])
            .map_err(db_err)?;
    }

    // Keep cross-file edges whose endpoint qualified name survives replacement.
    // Incremental updates do not reparse unchanged callers after body-only edits,
    // so deleting those inbound edges would progressively erase graph topology.
    let retained_qnames = nodes
        .iter()
        .map(|node| node.qualified_name.as_str())
        .collect::<HashSet<_>>();

    {
        let mut del_cross_edges = conn
            .prepare_cached(
                "DELETE FROM edges
                 WHERE source_repo_id = ?1
                   AND (source_qualified = ?2 OR target_qualified = ?2)",
            )
            .map_err(db_err)?;
        for old_node in &old_nodes {
            if retained_qnames.contains(old_node.qualified_name.as_str()) {
                continue;
            }
            del_cross_edges
                .execute(params![source_repo_id, old_node.qualified_name])
                .map_err(db_err)?;
        }
    }

    {
        let mut del_nodes = conn
            .prepare_cached("DELETE FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2")
            .map_err(db_err)?;
        del_nodes
            .execute(params![source_repo_id, path])
            .map_err(db_err)?;
    }

    // Drop retrieval chunks for symbols this replacement removes. Chunks are
    // repo-scoped, so only this repo's rows are touched; retained qnames are
    // refreshed by `replace_chunks_for_parsed_files` afterwards.
    {
        let mut del_chunks = conn
            .prepare_cached(
                "DELETE FROM retrieval_chunks
                 WHERE source_repo_id = ?1 AND node_qn = ?2",
            )
            .map_err(db_err)?;
        for old_node in &old_nodes {
            if retained_qnames.contains(old_node.qualified_name.as_str()) {
                continue;
            }
            let _ =
                crate::vec_index::delete_for_node(conn, source_repo_id, &old_node.qualified_name);
            del_chunks
                .execute(params![source_repo_id, old_node.qualified_name])
                .map_err(db_err)?;
        }
    }

    // Step 5: upsert the file row.
    {
        let mut upsert_file = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO files
                     (path, language, hash, size, indexed_at, owner_id, owner_kind,
                      owner_root, owner_manifest_path, owner_name, source_repo_id)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'),
                         (SELECT owner_id FROM files WHERE source_repo_id = ?5 AND path = ?1),
                         (SELECT owner_kind FROM files WHERE source_repo_id = ?5 AND path = ?1),
                         (SELECT owner_root FROM files WHERE source_repo_id = ?5 AND path = ?1),
                         (SELECT owner_manifest_path FROM files WHERE source_repo_id = ?5 AND path = ?1),
                         (SELECT owner_name FROM files WHERE source_repo_id = ?5 AND path = ?1),
                         ?5)",
            )
            .map_err(db_err)?;
        upsert_file
            .execute(params![path, language, hash, size, source_repo_id])
            .map_err(db_err)?;
    }

    insert_nodes_and_edges(conn, source_repo_id, nodes, edges, prov_ctx)?;
    Ok(())
}

/// Insert nodes (plus FTS5 rows) and edges inside an active transaction using
/// cached prepared statements.
pub(super) fn insert_nodes_and_edges(
    conn: &Connection,
    source_repo_id: &str,
    nodes: &[Node],
    edges: &[atlas_core::Edge],
    prov_ctx: &ProvenanceContext<'_>,
) -> Result<()> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

    // Steps 6a + 6b: insert each node then its FTS row.
    if !nodes.is_empty() {
        let mut insert_node = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO nodes
                     (kind, name, qualified_name, file_path, line_start, line_end,
                      language, parent_name, params, return_type, modifiers,
                      is_test, file_hash, extra_json, source_repo_id, rationale)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            )
            .map_err(db_err)?;

        let mut insert_node_fts = conn
            .prepare_cached(
                "INSERT INTO nodes_fts (rowid,
                         qualified_name, name, kind, file_path, language,
                         params, return_type, modifiers, rationale)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            )
            .map_err(db_err)?;

        for n in nodes {
            let extra = prov_ctx.serialize_extra(&n.extra_json, n.repo_provenance.as_ref())?;
            let rationale = node_rationale_text(n);
            insert_node
                .execute(params![
                    n.kind.as_str(),
                    n.name,
                    n.qualified_name,
                    n.file_path,
                    n.line_start,
                    n.line_end,
                    n.language,
                    n.parent_name,
                    n.params,
                    n.return_type,
                    n.modifiers,
                    n.is_test as i32,
                    n.file_hash,
                    extra.as_ref(),
                    source_repo_id,
                    rationale.as_deref(),
                ])
                .map_err(db_err)?;

            let rowid = conn.last_insert_rowid();
            insert_node_fts
                .execute(params![
                    rowid,
                    n.qualified_name,
                    n.name,
                    n.kind.as_str(),
                    n.file_path,
                    n.language,
                    n.params,
                    n.return_type,
                    n.modifiers,
                    rationale.as_deref(),
                ])
                .map_err(db_err)?;
        }
    }

    // Step 7: insert edges.
    if !edges.is_empty() {
        let mut insert_edge = conn
            .prepare_cached(
                "INSERT INTO edges
                     (kind, source_qualified, target_qualified, file_path,
                      line, confidence, confidence_tier, extra_json, source_repo_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )
            .map_err(db_err)?;

        for e in edges {
            let extra = prov_ctx.serialize_extra(&e.extra_json, e.repo_provenance.as_ref())?;
            insert_edge
                .execute(params![
                    e.kind.as_str(),
                    e.source_qn,
                    e.target_qn,
                    e.file_path,
                    e.line,
                    e.confidence,
                    e.confidence_tier,
                    extra.as_ref(),
                    source_repo_id,
                ])
                .map_err(db_err)?;
        }
    }

    Ok(())
}

impl Store {
    #[allow(clippy::too_many_arguments)]
    pub fn replace_file_graph_for_repo(
        &mut self,
        source_repo_id: &str,
        path: &str,
        hash: &str,
        language: Option<&str>,
        size: Option<i64>,
        nodes: &[Node],
        edges: &[atlas_core::Edge],
    ) -> Result<()> {
        let normalized = canonicalize_graph_slice(path, nodes, edges)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        match do_replace_file_graph(
            &self.conn,
            source_repo_id,
            &normalized.path,
            hash,
            language,
            size,
            &normalized.nodes,
            &normalized.edges,
            &prov_ctx,
        ) {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                info!(
                    path = normalized.path.as_str(),
                    nodes = normalized.nodes.len(),
                    edges = normalized.edges.len(),
                    "replaced file graph"
                );
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Apply targeted edge updates, deletions, and insertions in a single
    /// transaction.
    ///
    /// Used by `reconcile_call_targets` to update only modified edges by `id`
    /// instead of deleting and re-inserting every edge in every touched file.
    pub fn apply_edge_mutations_transactional_for_repo(
        &mut self,
        source_repo_id: &str,
        batch: &EdgeMutationBatch,
    ) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let result = (|| -> Result<()> {
            if !batch.updates.is_empty() {
                let mut update_edge = self
                    .conn
                    .prepare_cached(
                        "UPDATE edges
                         SET target_qualified = ?1,
                             confidence = ?2,
                             confidence_tier = ?3,
                             extra_json = ?4
                         WHERE id = ?5 AND source_repo_id = ?6",
                    )
                    .map_err(db_err)?;
                for upd in &batch.updates {
                    let extra =
                        prov_ctx.serialize_extra(&upd.extra_json, upd.repo_provenance.as_ref())?;
                    update_edge
                        .execute(params![
                            upd.target_qn,
                            upd.confidence,
                            upd.confidence_tier,
                            extra.as_ref(),
                            upd.id,
                            source_repo_id,
                        ])
                        .map_err(db_err)?;
                }
            }

            if !batch.delete_ids.is_empty() {
                let mut delete_edge = self
                    .conn
                    .prepare_cached("DELETE FROM edges WHERE id = ?1 AND source_repo_id = ?2")
                    .map_err(db_err)?;
                for id in &batch.delete_ids {
                    delete_edge
                        .execute(params![id, source_repo_id])
                        .map_err(db_err)?;
                }
            }

            if !batch.inserts.is_empty() {
                let mut insert_edge = self
                    .conn
                    .prepare_cached(
                        "INSERT INTO edges
                             (kind, source_qualified, target_qualified, file_path,
                              line, confidence, confidence_tier, extra_json, source_repo_id)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    )
                    .map_err(db_err)?;
                for edge in &batch.inserts {
                    let canonical_path = canonicalize_repo_path(&edge.file_path)?;
                    let extra = prov_ctx
                        .serialize_extra(&edge.extra_json, edge.repo_provenance.as_ref())?;
                    insert_edge
                        .execute(params![
                            edge.kind.as_str(),
                            edge.source_qn,
                            edge.target_qn,
                            canonical_path,
                            edge.line,
                            edge.confidence,
                            edge.confidence_tier,
                            extra.as_ref(),
                            source_repo_id,
                        ])
                        .map_err(db_err)?;
                }
            }

            Ok(())
        })();

        match result {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn rewrite_file_edges_for_repo(
        &mut self,
        source_repo_id: &str,
        path: &str,
        edges: &[Edge],
    ) -> Result<()> {
        let normalized = canonicalize_graph_slice(path, &[], edges)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
        let result = (|| -> Result<()> {
            self.conn
                .execute(
                    "DELETE FROM edges WHERE source_repo_id = ?1 AND file_path = ?2",
                    params![source_repo_id, normalized.path],
                )
                .map_err(db_err)?;

            if !normalized.edges.is_empty() {
                let mut insert_edge = self
                    .conn
                    .prepare_cached(
                        "INSERT INTO edges
                             (kind, source_qualified, target_qualified, file_path,
                              line, confidence, confidence_tier, extra_json, source_repo_id)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    )
                    .map_err(db_err)?;

                for edge in &normalized.edges {
                    let extra = prov_ctx
                        .serialize_extra(&edge.extra_json, edge.repo_provenance.as_ref())?;
                    insert_edge
                        .execute(params![
                            edge.kind.as_str(),
                            edge.source_qn,
                            edge.target_qn,
                            edge.file_path,
                            edge.line,
                            edge.confidence,
                            edge.confidence_tier,
                            extra.as_ref(),
                            source_repo_id,
                        ])
                        .map_err(db_err)?;
                }
            }
            Ok(())
        })();

        match result {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                Ok(())
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Replace graph slices for multiple parsed files in one transaction.
    ///
    /// Significantly faster than calling `replace_file_graph_for_repo` per
    /// file: the SQLite write-ahead log is flushed once per batch rather than
    /// once per file. If any file fails the entire batch is rolled back.
    ///
    /// Returns `(total_nodes, total_edges)` inserted.
    pub fn replace_files_transactional_for_repo(
        &mut self,
        source_repo_id: &str,
        files: &[ParsedFile],
    ) -> Result<(usize, usize)> {
        if files.is_empty() {
            return Ok((0, 0));
        }
        let normalized_files = files
            .iter()
            .map(ensure_parsed_file_canonical)
            .collect::<Result<Vec<_>>>()?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
            .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
        let prov_ctx = ProvenanceContext::new(&default_repo_provenance);

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        let mut total_nodes = 0usize;
        let mut total_edges = 0usize;
        for f in &normalized_files {
            let f = f.as_ref();
            match do_replace_file_graph(
                &self.conn,
                source_repo_id,
                &f.path,
                &f.hash,
                f.language.as_deref(),
                f.size,
                &f.nodes,
                &f.edges,
                &prov_ctx,
            ) {
                Ok(()) => {
                    total_nodes += f.nodes.len();
                    total_edges += f.edges.len();
                    info!(
                        path = f.path.as_str(),
                        nodes = f.nodes.len(),
                        edges = f.edges.len(),
                        "replaced file graph"
                    );
                }
                Err(e) => {
                    let _ = self.conn.execute_batch("ROLLBACK");
                    return Err(e);
                }
            }
        }
        self.conn.execute_batch("COMMIT").map_err(db_err)?;
        Ok((total_nodes, total_edges))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{NodeId, NodeKind};
    use serde_json::json;

    #[test]
    fn provenance_context_empty_matches_upsert_repo_provenance_json() {
        let prov =
            RepoProvenance::new("test_repo".to_owned()).with_repo_fingerprint("repo_fp_test_repo");
        let ctx = ProvenanceContext::new(&prov);

        let empty = json!(null);
        let expected = upsert_repo_provenance_json(&empty, &prov);
        let serialized = ctx.serialize_extra(&empty, None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(parsed, expected);

        let empty_obj = json!({});
        let expected_obj = upsert_repo_provenance_json(&empty_obj, &prov);
        let serialized_obj = ctx.serialize_extra(&empty_obj, None).unwrap();
        let parsed_obj: serde_json::Value = serde_json::from_str(&serialized_obj).unwrap();
        assert_eq!(parsed_obj, expected_obj);
    }

    #[test]
    fn provenance_context_preserves_custom_fields_and_overrides() {
        let prov =
            RepoProvenance::new("default_repo".to_owned()).with_repo_fingerprint("fp_default");
        let ctx = ProvenanceContext::new(&prov);

        let custom_extra = json!({
            "rationale": [{"text": "why this exists"}],
            "custom_tag": 42
        });
        let serialized = ctx.serialize_extra(&custom_extra, None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(parsed["custom_tag"], 42);
        assert_eq!(parsed["repo_id"], "default_repo");
        assert_eq!(parsed["rationale"][0]["text"], "why this exists");

        // Custom provenance override
        let override_prov =
            RepoProvenance::new("override_repo".to_owned()).with_repo_fingerprint("fp_override");
        let serialized_override = ctx
            .serialize_extra(&custom_extra, Some(&override_prov))
            .unwrap();
        let parsed_override: serde_json::Value =
            serde_json::from_str(&serialized_override).unwrap();
        assert_eq!(parsed_override["repo_id"], "override_repo");
    }

    #[test]
    fn prepared_statement_replace_multiple_files_succeeds() {
        let mut store = Store::open(":memory:").unwrap();
        let node1 = Node {
            id: NodeId(1),
            kind: NodeKind::Function,
            name: "foo".to_owned(),
            qualified_name: "src/a.rs::fn::foo".to_owned(),
            file_path: "src/a.rs".to_owned(),
            line_start: 1,
            line_end: 10,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "hash_a".to_owned(),
            extra_json: json!(null),
            repo_provenance: None,
        };
        let file1 = ParsedFile {
            path: "src/a.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "hash_a".to_owned(),
            size: Some(100),
            nodes: vec![node1],
            edges: vec![],
        };

        let node2 = Node {
            id: NodeId(2),
            kind: NodeKind::Function,
            name: "bar".to_owned(),
            qualified_name: "src/b.rs::fn::bar".to_owned(),
            file_path: "src/b.rs".to_owned(),
            line_start: 1,
            line_end: 5,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "hash_b".to_owned(),
            extra_json: json!(null),
            repo_provenance: None,
        };
        let file2 = ParsedFile {
            path: "src/b.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "hash_b".to_owned(),
            size: Some(50),
            nodes: vec![node2],
            edges: vec![],
        };

        let (nodes, edges) = store
            .replace_files_transactional_for_repo("test_repo", &[file1, file2])
            .unwrap();
        assert_eq!(nodes, 2);
        assert_eq!(edges, 0);

        let found = store
            .node_signatures_by_file_for_repo("test_repo", "src/a.rs")
            .unwrap();
        assert_eq!(found.len(), 1);
        assert!(found.contains_key("src/a.rs::fn::foo"));
    }

    #[test]
    fn apply_edge_mutations_updates_deletes_and_inserts_in_one_txn() {
        let mut store = Store::open(":memory:").unwrap();
        let pf = ParsedFile {
            path: "src/a.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "h".to_owned(),
            size: Some(20),
            nodes: vec![],
            edges: vec![
                Edge {
                    id: 0,
                    kind: atlas_core::EdgeKind::Calls,
                    source_qn: "src/a.rs::fn::f".to_owned(),
                    target_qn: "helper".to_owned(),
                    file_path: "src/a.rs".to_owned(),
                    line: Some(3),
                    confidence: 0.3,
                    confidence_tier: Some("text".to_owned()),
                    extra_json: json!({"callee_name": "helper"}),
                    repo_provenance: None,
                },
                Edge {
                    id: 0,
                    kind: atlas_core::EdgeKind::Calls,
                    source_qn: "src/a.rs::fn::f".to_owned(),
                    target_qn: "src/a.rs::fn::f".to_owned(),
                    file_path: "src/a.rs".to_owned(),
                    line: Some(4),
                    confidence: 0.8,
                    confidence_tier: Some("same_file".to_owned()),
                    extra_json: json!({}),
                    repo_provenance: None,
                },
            ],
        };
        store
            .replace_files_transactional_for_repo("repo_1", &[pf])
            .unwrap();
        let before = store.edges_by_file_for_repo("repo_1", "src/a.rs").unwrap();
        assert_eq!(before.len(), 2);
        let update_target = before.iter().find(|e| e.target_qn == "helper").unwrap();
        let delete_target = before
            .iter()
            .find(|e| e.target_qn == "src/a.rs::fn::f")
            .unwrap();

        let batch = EdgeMutationBatch {
            updates: vec![super::super::call_lookup::EdgeUpdate {
                id: update_target.id,
                target_qn: "src/b.rs::fn::helper".to_owned(),
                confidence: 0.65,
                confidence_tier: Some("same_package".to_owned()),
                extra_json: json!({"callee_name": "helper", "reachability": "verified"}),
                repo_provenance: None,
            }],
            delete_ids: vec![delete_target.id],
            inserts: vec![Edge {
                id: 0,
                kind: atlas_core::EdgeKind::Calls,
                source_qn: "src/a.rs::fn::f".to_owned(),
                target_qn: "src/c.rs::fn::chain".to_owned(),
                file_path: "src/a.rs".to_owned(),
                line: Some(5),
                confidence: 0.9,
                confidence_tier: Some("go_method".to_owned()),
                extra_json: json!({}),
                repo_provenance: None,
            }],
        };
        store
            .apply_edge_mutations_transactional_for_repo("repo_1", &batch)
            .unwrap();

        let after = store.edges_by_file_for_repo("repo_1", "src/a.rs").unwrap();
        assert_eq!(after.len(), 2);
        let updated = after
            .iter()
            .find(|e| e.id == update_target.id)
            .expect("updated edge must keep its id");
        assert_eq!(updated.target_qn, "src/b.rs::fn::helper");
        assert_eq!(updated.confidence_tier.as_deref(), Some("same_package"));
        assert_eq!(updated.extra_json["reachability"], "verified");
        assert!(after.iter().any(|e| e.target_qn == "src/c.rs::fn::chain"
            && e.confidence_tier.as_deref() == Some("go_method")));
        assert!(!after.iter().any(|e| e.target_qn == "src/a.rs::fn::f"));
    }
}
