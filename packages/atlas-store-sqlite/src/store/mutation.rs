use std::collections::{HashMap, HashSet};

use atlas_core::{
    AtlasError, Node, PackageOwner, PackageOwnerKind, ParsedFile, RepoProvenance, Result,
};
use rusqlite::{Connection, params};
use tracing::info;

use super::{
    Store,
    helpers::{
        canonicalize_graph_slice, canonicalize_parsed_file, canonicalize_repo_path, row_to_node,
    },
};

/// Exclusive upper bound for a literal prefix range scan.
///
/// Increments the last character that has a successor and drops the trailing
/// maximum scalars, so `[prefix, bound)` contains exactly the strings that
/// start with `prefix`. Returns `None` only when the prefix is all maximum
/// scalars; callers then fall back to a lower-bound-only scan.
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.last_mut() {
        if let Some(next) = char::from_u32(*last as u32 + 1) {
            *last = next;
            return Some(chars.into_iter().collect());
        }
        chars.pop();
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn upsert_repo_provenance_json(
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

/// Resolve the single stable repo identity owning rows for one path.
///
/// Unscoped convenience lookups must never guess between repositories: they
/// resolve only when exactly one stable repo identity owns the path. Legacy
/// and registry pseudo-identities are ignored, and ambiguity yields `None`
/// so callers fail closed instead of reading another repo's rows.
fn single_source_repo_id_for_value(
    conn: &Connection,
    table: &str,
    column: &str,
    value: &str,
) -> Result<Option<String>> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
    let sql = format!(
        "SELECT DISTINCT source_repo_id FROM {table}\n         WHERE {column} = ?1\n           AND source_repo_id NOT IN ('legacy', 'registry')\n         LIMIT 2"
    );
    let mut stmt = conn.prepare(&sql).map_err(db_err)?;
    let ids = stmt
        .query_map([value], |row| row.get::<_, String>(0))
        .map_err(db_err)?
        .filter_map(|row| row.ok())
        .collect::<Vec<_>>();
    if ids.len() == 1 {
        Ok(ids.into_iter().next())
    } else {
        Ok(None)
    }
}

/// Join captured rationale text for the node FTS document.
///
/// Rationale stays stored in `extra_json`; the flat column exists only so the
/// external-content FTS index can match rationale-only terms.
fn node_rationale_text(node: &Node) -> Option<String> {
    let entries = node.extra_json.get("rationale")?.as_array()?;
    let text = entries
        .iter()
        .filter_map(|entry| entry.get("text").and_then(|value| value.as_str()))
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

#[allow(clippy::too_many_arguments)]
fn do_replace_file_graph(
    conn: &Connection,
    source_repo_id: &str,
    path: &str,
    hash: &str,
    language: Option<&str>,
    size: Option<i64>,
    nodes: &[Node],
    edges: &[atlas_core::Edge],
) -> Result<()> {
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

    // Step 2: FTS-unindex old nodes.
    let old_nodes = {
        let mut stmt = conn
            .prepare(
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

    for n in &old_nodes {
        conn.execute(
            "INSERT INTO nodes_fts(nodes_fts, rowid,
                     qualified_name, name, kind, file_path, language,
                     params, return_type, modifiers, rationale)
             VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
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
            ],
        )
        .map_err(db_err)?;
    }

    // Steps 3–4: clear edges and nodes for this file.
    conn.execute(
        "DELETE FROM edges WHERE source_repo_id = ?1 AND file_path = ?2",
        params![source_repo_id, path],
    )
    .map_err(db_err)?;

    // Keep cross-file edges whose endpoint qualified name survives replacement.
    // Incremental updates do not reparse unchanged callers after body-only edits,
    // so deleting those inbound edges would progressively erase graph topology.
    let retained_qnames = nodes
        .iter()
        .map(|node| node.qualified_name.as_str())
        .collect::<HashSet<_>>();
    for old_node in &old_nodes {
        if retained_qnames.contains(old_node.qualified_name.as_str()) {
            continue;
        }
        conn.execute(
            "DELETE FROM edges
             WHERE source_repo_id = ?1
               AND (source_qualified = ?2 OR target_qualified = ?2)",
            params![source_repo_id, old_node.qualified_name],
        )
        .map_err(db_err)?;
    }
    conn.execute(
        "DELETE FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
        params![source_repo_id, path],
    )
    .map_err(db_err)?;

    // Drop retrieval chunks for symbols this replacement removes. Chunks are
    // repo-scoped, so only this repo's rows are touched; retained qnames are
    // refreshed by `replace_chunks_for_parsed_files` afterwards.
    for old_node in &old_nodes {
        if retained_qnames.contains(old_node.qualified_name.as_str()) {
            continue;
        }
        let _ = crate::vec_index::delete_for_node(conn, source_repo_id, &old_node.qualified_name);
        conn.execute(
            "DELETE FROM retrieval_chunks
             WHERE source_repo_id = ?1 AND node_qn = ?2",
            params![source_repo_id, old_node.qualified_name],
        )
        .map_err(db_err)?;
    }

    // Step 5: upsert the file row.
    conn.execute(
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
        params![path, language, hash, size, source_repo_id],
    )
    .map_err(db_err)?;

    let default_repo_provenance = RepoProvenance::new(source_repo_id.to_owned())
        .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));

    // Steps 6a + 6b: insert each node then its FTS row.
    for n in nodes {
        let node_extra_json = upsert_repo_provenance_json(
            &n.extra_json,
            n.repo_provenance
                .as_ref()
                .unwrap_or(&default_repo_provenance),
        );
        let extra = serde_json::to_string(&node_extra_json).map_err(AtlasError::Serde)?;
        conn.execute(
            "INSERT OR REPLACE INTO nodes
                 (kind, name, qualified_name, file_path, line_start, line_end,
                  language, parent_name, params, return_type, modifiers,
                  is_test, file_hash, extra_json, source_repo_id, rationale)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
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
                extra,
                source_repo_id,
                node_rationale_text(n),
            ],
        )
        .map_err(db_err)?;

        let rowid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO nodes_fts (rowid,
                     qualified_name, name, kind, file_path, language,
                     params, return_type, modifiers, rationale)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                rowid,
                n.qualified_name,
                n.name,
                n.kind.as_str(),
                n.file_path,
                n.language,
                n.params,
                n.return_type,
                n.modifiers,
                node_rationale_text(n),
            ],
        )
        .map_err(db_err)?;
    }

    // Step 7: insert edges.
    for e in edges {
        let edge_extra_json = upsert_repo_provenance_json(
            &e.extra_json,
            e.repo_provenance
                .as_ref()
                .unwrap_or(&default_repo_provenance),
        );
        let extra = serde_json::to_string(&edge_extra_json).map_err(AtlasError::Serde)?;
        conn.execute(
            "INSERT INTO edges
                 (kind, source_qualified, target_qualified, file_path,
                  line, confidence, confidence_tier, extra_json, source_repo_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                e.kind.as_str(),
                e.source_qn,
                e.target_qn,
                e.file_path,
                e.line,
                e.confidence,
                e.confidence_tier,
                extra,
                source_repo_id,
            ],
        )
        .map_err(db_err)?;
    }

    Ok(())
}

impl Store {
    /// Resolve the single stable repo identity present in this store.
    ///
    /// Returns `None` when no stable identity exists or when several
    /// identities are present, so callers fail closed instead of guessing
    /// across repositories. Legacy and registry pseudo-identities are ignored.
    pub fn single_source_repo_id(&self) -> Result<Option<String>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DISTINCT source_repo_id FROM files
                 WHERE source_repo_id NOT IN ('legacy', 'registry') LIMIT 2",
            )
            .map_err(db_err)?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(db_err)?
            .filter_map(|row| row.ok())
            .collect::<Vec<_>>();
        if ids.len() == 1 {
            Ok(ids.into_iter().next())
        } else {
            Ok(None)
        }
    }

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

    /// Replace graph slices for multiple parsed files in one transaction.
    ///
    /// Significantly faster than calling `replace_file_graph_for_repo` per
    /// file: the SQLite write-ahead log is flushed once per batch rather than
    /// once per file.  If any file fails the entire batch is rolled back.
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
            .map(canonicalize_parsed_file)
            .collect::<Result<Vec<_>>>()?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        let mut total_nodes = 0usize;
        let mut total_edges = 0usize;
        for f in &normalized_files {
            match do_replace_file_graph(
                &self.conn,
                source_repo_id,
                &f.path,
                &f.hash,
                f.language.as_deref(),
                f.size,
                &f.nodes,
                &f.edges,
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

    /// Returns a map of `qualified_name → content-signature` for every node
    /// stored for `path`.
    ///
    /// The signature encodes the structural attributes that determine whether
    /// dependents of a symbol need re-evaluation: `kind`, `params`,
    /// `return_type`, `modifiers`, and `is_test`.  Line positions are excluded
    /// intentionally — moving a function within a file does not change its
    /// interface and must not trigger unnecessary dependent reparsing.
    pub fn node_signatures_by_file(&self, path: &str) -> Result<HashMap<String, String>> {
        let path = canonicalize_repo_path(path)?;
        match single_source_repo_id_for_value(&self.conn, "nodes", "file_path", path.as_str())? {
            Some(source_repo_id) => {
                self.node_signatures_by_file_for_repo(&source_repo_id, path.as_str())
            }
            None => Ok(HashMap::new()),
        }
    }

    pub fn node_signatures_by_file_for_repo(
        &self,
        source_repo_id: &str,
        path: &str,
    ) -> Result<HashMap<String, String>> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare(
                "SELECT qualified_name, kind, params, return_type, modifiers, is_test
                 FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
            )
            .map_err(db_err)?;
        let map = stmt
            .query_map(params![source_repo_id, path.as_str()], |row| {
                let qn: String = row.get(0)?;
                let kind: String = row.get(1)?;
                let params: Option<String> = row.get(2)?;
                let ret: Option<String> = row.get(3)?;
                let mods: Option<String> = row.get(4)?;
                let is_test: i32 = row.get(5)?;
                let sig = format!(
                    "{kind}|{}|{}|{}|{is_test}",
                    params.as_deref().unwrap_or(""),
                    ret.as_deref().unwrap_or(""),
                    mods.as_deref().unwrap_or(""),
                );
                Ok((qn, sig))
            })
            .map_err(db_err)?
            .filter_map(|r| r.ok())
            .collect();
        Ok(map)
    }

    /// Persist replacement `extra_json` for one node.
    pub fn set_node_extra_json_for_repo(
        &self,
        source_repo_id: &str,
        qualified_name: &str,
        extra_json: &serde_json::Value,
    ) -> Result<()> {
        let encoded = serde_json::to_string(extra_json).map_err(AtlasError::Serde)?;
        self.conn
            .execute(
                "UPDATE nodes SET extra_json = ?1
                 WHERE source_repo_id = ?2 AND qualified_name = ?3",
                params![encoded, source_repo_id, qualified_name],
            )
            .map_err(|e| AtlasError::Db(e.to_string()))?;
        Ok(())
    }

    /// Atomically remove every node, edge and FTS row for `path`.
    pub fn delete_file_graph(&mut self, path: &str) -> Result<()> {
        let path = canonicalize_repo_path(path)?;
        match single_source_repo_id_for_value(&self.conn, "files", "path", path.as_str())? {
            Some(source_repo_id) => self.delete_file_graph_for_repo(&source_repo_id, path.as_str()),
            None => Ok(()),
        }
    }

    pub fn delete_file_graph_for_repo(&mut self, source_repo_id: &str, path: &str) -> Result<()> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        let result: Result<()> = (|| {
            // FTS-unindex first.
            let old_nodes = {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                                language, parent_name, params, return_type, modifiers,
                                is_test, file_hash, extra_json
                         FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
                    )
                    .map_err(db_err)?;
                let rows: Vec<Node> = stmt
                    .query_map(params![source_repo_id, path.as_str()], row_to_node)
                    .map_err(db_err)?
                    .filter_map(|r| r.ok())
                    .collect();
                rows
            };

            for n in &old_nodes {
                self.conn
                    .execute(
                        "INSERT INTO nodes_fts(nodes_fts, rowid,
                                 qualified_name, name, kind, file_path, language,
                                 params, return_type, modifiers, rationale)
                         VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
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
                        ],
                    )
                    .map_err(db_err)?;
            }

            self.conn
                .execute(
                    "DELETE FROM edges WHERE source_repo_id = ?1 AND file_path = ?2",
                    params![source_repo_id, path.as_str()],
                )
                .map_err(db_err)?;
            // Also remove dangling cross-file edges whose source or target
            // qualified name belongs to a node in the deleted file.  These edges
            // originate from other files and would otherwise linger as stale
            // references after the target nodes are gone.
            self.conn
                .execute(
                    "DELETE FROM edges
                     WHERE source_repo_id = ?1
                       AND (source_qualified IN (SELECT qualified_name FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2)
                         OR target_qualified IN (SELECT qualified_name FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2))",
                    params![source_repo_id, path.as_str()],
                )
                .map_err(db_err)?;
            // Retrieval chunks are repo-scoped, so drop this repo's chunks
            // before the node rows disappear or stale chunks outlive the file.
            self.delete_chunks_for_file(source_repo_id, path.as_str())?;
            self.conn
                .execute(
                    "DELETE FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
                    params![source_repo_id, path.as_str()],
                )
                .map_err(db_err)?;
            self.conn
                .execute(
                    "DELETE FROM files WHERE source_repo_id = ?1 AND path = ?2",
                    params![source_repo_id, path.as_str()],
                )
                .map_err(db_err)?;
            Ok(())
        })();

        match result {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                info!(path = path.as_str(), "deleted file graph");
                Ok(())
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Delete every edge in `source_repo_id` whose confidence tier starts with
    /// `prefix`. Used by derived-edge passes that re-emit their own edges on
    /// every build so repeated runs cannot accumulate duplicates.
    pub fn delete_edges_by_tier_prefix_for_repo(
        &mut self,
        source_repo_id: &str,
        prefix: &str,
    ) -> Result<usize> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let pattern = format!("{prefix}%");
        let removed = self
            .conn
            .execute(
                "DELETE FROM edges WHERE source_repo_id = ?1 AND confidence_tier LIKE ?2",
                params![source_repo_id, pattern],
            )
            .map_err(db_err)?;
        Ok(removed)
    }

    /// True when `path` has any graph footprint (file or node row) for
    /// `source_repo_id`. Used by incremental updates so a repeated explicit
    /// deletion of the same path reports a no-op instead of re-counting it.
    pub fn file_graph_exists_for_repo(&self, source_repo_id: &str, path: &str) -> Result<bool> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let exists: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM files WHERE source_repo_id = ?1 AND path = ?2)
                     OR EXISTS(SELECT 1 FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2)",
                params![source_repo_id, path.as_str()],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        Ok(exists)
    }

    /// Returns the stored content hash for `path`, or `None` if the file has
    /// not been indexed yet.
    pub fn file_hash(&self, path: &str) -> Result<Option<String>> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        use rusqlite::OptionalExtension;
        let result = self
            .conn
            .query_row(
                "SELECT hash FROM files WHERE path = ?1",
                [path.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(result)
    }

    pub fn file_hash_for_repo(&self, source_repo_id: &str, path: &str) -> Result<Option<String>> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        use rusqlite::OptionalExtension;
        self.conn
            .query_row(
                "SELECT hash FROM files WHERE source_repo_id = ?1 AND path = ?2",
                params![source_repo_id, path.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)
    }

    /// Returns the stored owner metadata for `path`, if present.
    ///
    /// Resolves the owning repo identity before reading; the lookup fails
    /// closed (`None`) when the path is ambiguous across stable repos and
    /// ignores legacy or registry pseudo-identities.
    pub fn file_owner(&self, path: &str) -> Result<Option<PackageOwner>> {
        let path = canonicalize_repo_path(path)?;
        match single_source_repo_id_for_value(&self.conn, "files", "path", path.as_str())? {
            Some(source_repo_id) => self.file_owner_for_repo(&source_repo_id, path.as_str()),
            None => Ok(None),
        }
    }

    pub fn file_owner_for_repo(
        &self,
        source_repo_id: &str,
        path: &str,
    ) -> Result<Option<PackageOwner>> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        use rusqlite::OptionalExtension;
        let result = self
            .conn
            .query_row(
                "SELECT owner_id, owner_kind, owner_root, owner_manifest_path, owner_name
                 FROM files WHERE source_repo_id = ?1 AND path = ?2",
                params![source_repo_id, path.as_str()],
                |row| {
                    let owner_id: Option<String> = row.get(0)?;
                    let owner_kind: Option<String> = row.get(1)?;
                    let owner_root: Option<String> = row.get(2)?;
                    let owner_manifest_path: Option<String> = row.get(3)?;
                    let owner_name: Option<String> = row.get(4)?;
                    Ok(
                        match (owner_id, owner_kind, owner_root, owner_manifest_path) {
                            (Some(owner_id), Some(owner_kind), Some(root), Some(manifest_path)) => {
                                let kind = match owner_kind.as_str() {
                                    "cargo" => PackageOwnerKind::Cargo,
                                    "npm" => PackageOwnerKind::Npm,
                                    "go" => PackageOwnerKind::Go,
                                    _ => return Ok(None),
                                };
                                Some(PackageOwner {
                                    owner_id,
                                    kind,
                                    root,
                                    manifest_path,
                                    package_name: owner_name,
                                })
                            }
                            _ => None,
                        },
                    )
                },
            )
            .optional()
            .map_err(db_err)?
            .flatten();
        Ok(result)
    }

    pub fn file_owner_id(&self, path: &str) -> Result<Option<String>> {
        Ok(self.file_owner(path)?.map(|owner| owner.owner_id))
    }

    pub fn file_owner_id_for_repo(
        &self,
        source_repo_id: &str,
        path: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .file_owner_for_repo(source_repo_id, path)?
            .map(|owner| owner.owner_id))
    }

    pub fn file_paths_with_prefix_for_repo(
        &self,
        source_repo_id: &str,
        prefix: &str,
    ) -> Result<Vec<String>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

        // Use a half-open range on the PRIMARY KEY `(source_repo_id, path)`
        // instead of `path LIKE 'prefix%'`. The range is index-backed, treats
        // `%`/`_` in paths literally without escaping, and keeps repo-relative
        // path identity case-sensitive (default `LIKE` is case-insensitive).
        let Some(upper) = prefix_upper_bound(prefix) else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT path FROM files WHERE source_repo_id = ?1 AND path >= ?2 ORDER BY path",
                )
                .map_err(db_err)?;
            let paths = stmt
                .query_map(params![source_repo_id, prefix], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(db_err)?
                .filter_map(|row| row.ok())
                .collect();
            return Ok(paths);
        };

        let mut stmt = self
            .conn
            .prepare(
                "SELECT path FROM files
                 WHERE source_repo_id = ?1 AND path >= ?2 AND path < ?3
                 ORDER BY path",
            )
            .map_err(db_err)?;
        let paths = stmt
            .query_map(params![source_repo_id, prefix, upper], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db_err)?
            .filter_map(|row| row.ok())
            .collect();
        Ok(paths)
    }

    /// Upsert owner metadata for a stored file row.
    pub fn upsert_file_owner(&mut self, path: &str, owner: Option<&PackageOwner>) -> Result<()> {
        let path = canonicalize_repo_path(path)?;
        match single_source_repo_id_for_value(&self.conn, "files", "path", path.as_str())? {
            Some(source_repo_id) => {
                self.upsert_file_owner_for_repo(&source_repo_id, path.as_str(), owner)
            }
            None => Ok(()),
        }
    }

    pub fn upsert_file_owner_for_repo(
        &mut self,
        source_repo_id: &str,
        path: &str,
        owner: Option<&PackageOwner>,
    ) -> Result<()> {
        let path = canonicalize_repo_path(path)?;
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let (owner_id, owner_kind, owner_root, owner_manifest_path, owner_name) = match owner {
            Some(owner) => (
                Some(owner.owner_id.as_str()),
                Some(owner.kind.as_str()),
                Some(owner.root.as_str()),
                Some(owner.manifest_path.as_str()),
                owner.package_name.as_deref(),
            ),
            None => (None, None, None, None, None),
        };
        self.conn
            .execute(
                "UPDATE files
                 SET owner_id = ?3,
                     owner_kind = ?4,
                     owner_root = ?5,
                     owner_manifest_path = ?6,
                     owner_name = ?7
                 WHERE source_repo_id = ?1 AND path = ?2",
                params![
                    source_repo_id,
                    path.as_str(),
                    owner_id,
                    owner_kind,
                    owner_root,
                    owner_manifest_path,
                    owner_name,
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Rename a file in the graph, preserving every node's primary-key `id`.
    ///
    /// Updates `file_path` on all nodes and edges owned by `old_path`, moves
    /// the `files` row, and keeps the FTS index consistent.  Used when a git
    /// rename is detected but the content hash is unchanged — the node graph
    /// can simply be retargeted to the new path instead of being deleted and
    /// rebuilt from scratch.
    pub fn rename_file_graph(&mut self, old_path: &str, new_path: &str) -> Result<()> {
        let old_path = canonicalize_repo_path(old_path)?;
        match single_source_repo_id_for_value(&self.conn, "files", "path", old_path.as_str())? {
            Some(source_repo_id) => {
                self.rename_file_graph_for_repo(&source_repo_id, old_path.as_str(), new_path)
            }
            None => Ok(()),
        }
    }

    pub fn rename_file_graph_for_repo(
        &mut self,
        source_repo_id: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<()> {
        let old_path = canonicalize_repo_path(old_path)?;
        let new_path = canonicalize_repo_path(new_path)?;
        if old_path == new_path {
            return Ok(());
        }
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        // Read existing nodes so we can update FTS.
        let old_nodes = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                            language, parent_name, params, return_type, modifiers,
                            is_test, file_hash, extra_json
                     FROM nodes WHERE source_repo_id = ?1 AND file_path = ?2",
                )
                .map_err(db_err)?;
            let rows: Vec<Node> = stmt
                .query_map(params![source_repo_id, old_path.as_str()], row_to_node)
                .map_err(db_err)?
                .filter_map(|r| r.ok())
                .collect();
            rows
        };

        // Chunk ids keyed to this file before the path rewrite, so the trie
        // cache can relink them in O(depth) instead of rebuilding (VR2 DSM MOVE).
        let renamed_chunk_ids: Vec<i64> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rc.id
                     FROM retrieval_chunks rc
                     JOIN nodes n
                       ON n.qualified_name = rc.node_qn
                      AND n.source_repo_id = rc.source_repo_id
                     WHERE n.source_repo_id = ?1 AND n.file_path = ?2",
                )
                .map_err(db_err)?;
            stmt.query_map(params![source_repo_id, old_path.as_str()], |row| row.get(0))
                .map_err(db_err)?
                .filter_map(|row| row.ok())
                .collect()
        };

        // FTS-unindex old file_path entries.
        for n in &old_nodes {
            self.conn
                .execute(
                    "INSERT INTO nodes_fts(nodes_fts, rowid,
                             qualified_name, name, kind, file_path, language,
                             params, return_type, modifiers, rationale)
                     VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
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
                    ],
                )
                .map_err(db_err)?;
        }

        // Update node file_path references.
        self.conn
            .execute(
                "UPDATE nodes SET file_path = ?1
                 WHERE source_repo_id = ?2 AND file_path = ?3",
                params![new_path.as_str(), source_repo_id, old_path.as_str()],
            )
            .map_err(db_err)?;

        // Update edge file_path references.
        self.conn
            .execute(
                "UPDATE edges SET file_path = ?1
                 WHERE source_repo_id = ?2 AND file_path = ?3",
                params![new_path.as_str(), source_repo_id, old_path.as_str()],
            )
            .map_err(db_err)?;

        // Move the files row (path is the PK so we delete + re-insert).
        self.conn
            .execute(
                "INSERT OR REPLACE INTO files
                     (path, language, hash, size, indexed_at, owner_id, owner_kind,
                      owner_root, owner_manifest_path, owner_name, source_repo_id)
                 SELECT ?1, language, hash, size, datetime('now'), owner_id, owner_kind,
                        owner_root, owner_manifest_path, owner_name, source_repo_id
                 FROM files WHERE source_repo_id = ?2 AND path = ?3",
                params![new_path.as_str(), source_repo_id, old_path.as_str()],
            )
            .map_err(db_err)?;
        self.conn
            .execute(
                "DELETE FROM files WHERE source_repo_id = ?1 AND path = ?2",
                params![source_repo_id, old_path.as_str()],
            )
            .map_err(db_err)?;

        // FTS-reindex with the new file_path.
        for n in &old_nodes {
            self.conn
                .execute(
                    "INSERT INTO nodes_fts (rowid,
                             qualified_name, name, kind, file_path, language,
                             params, return_type, modifiers, rationale)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![
                        n.id.0,
                        n.qualified_name,
                        n.name,
                        n.kind.as_str(),
                        new_path.as_str(),
                        n.language,
                        n.params,
                        n.return_type,
                        n.modifiers,
                        node_rationale_text(n),
                    ],
                )
                .map_err(db_err)?;
        }

        self.conn.execute_batch("COMMIT").map_err(db_err)?;

        self.relink_trie_chunks(
            source_repo_id,
            old_path.as_str(),
            new_path.as_str(),
            &renamed_chunk_ids,
        );

        info!(
            old_path = old_path.as_str(),
            new_path = new_path.as_str(),
            nodes = old_nodes.len(),
            "renamed file graph"
        );
        Ok(())
    }
}
