use std::collections::HashMap;

use atlas_core::{AtlasError, Node, PackageOwner, PackageOwnerKind, Result};
use rusqlite::{Connection, params};
use tracing::info;

use super::{
    Store,
    helpers::{canonicalize_repo_path, node_rationale_text, row_to_node},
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

    /// Atomically remove every file, node, FTS row, edge, and retrieval chunk
    /// belonging to `source_repo_id` in a single transaction.
    ///
    /// Preserves rows owned by sibling repositories in multi-repo databases.
    pub fn clear_repo_graph(&mut self, source_repo_id: &str) -> Result<usize> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;

        let result: Result<usize> = (|| {
            let has_other_repos: bool = self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM nodes WHERE source_repo_id <> ?1)
                         OR EXISTS(SELECT 1 FROM files WHERE source_repo_id <> ?1)
                         OR EXISTS(SELECT 1 FROM edges WHERE source_repo_id <> ?1)
                         OR EXISTS(SELECT 1 FROM retrieval_chunks WHERE source_repo_id <> ?1)",
                    params![source_repo_id],
                    |row| row.get(0),
                )
                .map_err(db_err)?;

            let _ = crate::vec_index::delete_for_repo(&self.conn, source_repo_id);

            let files_removed = if has_other_repos {
                self.conn
                    .execute(
                        "INSERT INTO nodes_fts(nodes_fts, rowid,
                                 qualified_name, name, kind, file_path, language,
                                 params, return_type, modifiers, rationale)
                         SELECT 'delete', id, qualified_name, name, kind, file_path, language,
                                params, return_type, modifiers, rationale
                         FROM nodes
                         WHERE source_repo_id = ?1",
                        params![source_repo_id],
                    )
                    .map_err(db_err)?;
                self.conn
                    .execute(
                        "DELETE FROM retrieval_chunks WHERE source_repo_id = ?1",
                        params![source_repo_id],
                    )
                    .map_err(db_err)?;
                self.conn
                    .execute(
                        "DELETE FROM edges WHERE source_repo_id = ?1",
                        params![source_repo_id],
                    )
                    .map_err(db_err)?;
                self.conn
                    .execute(
                        "DELETE FROM nodes WHERE source_repo_id = ?1",
                        params![source_repo_id],
                    )
                    .map_err(db_err)?;
                self.conn
                    .execute(
                        "DELETE FROM files WHERE source_repo_id = ?1",
                        params![source_repo_id],
                    )
                    .map_err(db_err)?
            } else {
                // Single-repo database: unqualified DELETE triggers SQLite's
                // truncate optimization, dropping table and index B-trees
                // without per-row index removal.
                self.conn
                    .execute("DELETE FROM retrieval_chunks", [])
                    .map_err(db_err)?;
                self.conn.execute("DELETE FROM edges", []).map_err(db_err)?;
                self.conn.execute("DELETE FROM nodes", []).map_err(db_err)?;
                let files_removed = self.conn.execute("DELETE FROM files", []).map_err(db_err)?;
                // External-content FTS5 table is now backed by an empty `nodes`
                // table; `rebuild` clears the entire inverted index in O(1).
                self.conn
                    .execute("INSERT INTO nodes_fts(nodes_fts) VALUES('rebuild')", [])
                    .map_err(db_err)?;
                files_removed
            };

            Ok(files_removed)
        })();

        match result {
            Ok(files_removed) => {
                self.conn.execute_batch("COMMIT").map_err(db_err)?;
                self.invalidate_trie_cache();
                info!(
                    source_repo_id,
                    files_removed, "cleared repository graph in single transaction"
                );
                Ok(files_removed)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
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
        let removed = if prefix.is_empty() {
            let mut stmt = self
                .conn
                .prepare_cached(
                    "DELETE FROM edges WHERE source_repo_id = ?1 AND confidence_tier IS NOT NULL",
                )
                .map_err(db_err)?;
            stmt.execute(params![source_repo_id]).map_err(db_err)?
        } else if let Some(upper) = super::graph::prefix_upper_bound(prefix) {
            let mut stmt = self
                .conn
                .prepare_cached(
                    "DELETE FROM edges
                     WHERE source_repo_id = ?1
                       AND confidence_tier >= ?2
                       AND confidence_tier < ?3",
                )
                .map_err(db_err)?;
            stmt.execute(params![source_repo_id, prefix, upper])
                .map_err(db_err)?
        } else {
            let mut stmt = self
                .conn
                .prepare_cached(
                    "DELETE FROM edges WHERE source_repo_id = ?1 AND confidence_tier >= ?2",
                )
                .map_err(db_err)?;
            stmt.execute(params![source_repo_id, prefix])
                .map_err(db_err)?
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{Edge, EdgeKind, NodeId, NodeKind, ParsedFile};

    fn sample_parsed_file(path: &str, sym: &str, rationale: &str) -> ParsedFile {
        let qn = format!("{path}::fn::{sym}");
        ParsedFile {
            path: path.to_owned(),
            language: Some("rust".to_owned()),
            hash: format!("hash_{sym}"),
            size: Some(64),
            nodes: vec![
                Node {
                    id: NodeId::UNSET,
                    kind: NodeKind::File,
                    name: path.to_owned(),
                    qualified_name: path.to_owned(),
                    file_path: path.to_owned(),
                    line_start: 1,
                    line_end: 10,
                    language: "rust".to_owned(),
                    parent_name: None,
                    params: None,
                    return_type: None,
                    modifiers: None,
                    is_test: false,
                    file_hash: format!("hash_{sym}"),
                    extra_json: serde_json::Value::Null,
                    repo_provenance: None,
                },
                Node {
                    id: NodeId::UNSET,
                    kind: NodeKind::Function,
                    name: sym.to_owned(),
                    qualified_name: qn.clone(),
                    file_path: path.to_owned(),
                    line_start: 2,
                    line_end: 8,
                    language: "rust".to_owned(),
                    parent_name: Some(path.to_owned()),
                    params: Some("()".to_owned()),
                    return_type: None,
                    modifiers: None,
                    is_test: false,
                    file_hash: format!("hash_{sym}"),
                    extra_json: serde_json::json!({
                        "rationale": [{"line": 1, "kind": "doc", "text": rationale}]
                    }),
                    repo_provenance: None,
                },
            ],
            edges: vec![Edge {
                id: 0,
                kind: EdgeKind::Contains,
                source_qn: path.to_owned(),
                target_qn: qn,
                file_path: path.to_owned(),
                line: Some(2),
                confidence: 1.0,
                confidence_tier: Some("definite".to_owned()),
                extra_json: serde_json::Value::Null,
                repo_provenance: None,
            }],
        }
    }

    #[test]
    fn clear_repo_graph_preserves_sibling_repo_and_clears_fts_edges_chunks() {
        let mut store = Store::open(":memory:").unwrap();
        let pf_a = sample_parsed_file("src/a.rs", "alpha_only", "alpha rationale token");
        let pf_b = sample_parsed_file("src/b.rs", "beta_only", "beta rationale token");

        store
            .replace_files_transactional_for_repo("repo_a", std::slice::from_ref(&pf_a))
            .unwrap();
        store
            .replace_chunks_for_parsed_files("repo_a", std::slice::from_ref(&pf_a))
            .unwrap();
        store
            .replace_files_transactional_for_repo("repo_b", std::slice::from_ref(&pf_b))
            .unwrap();
        store
            .replace_chunks_for_parsed_files("repo_b", std::slice::from_ref(&pf_b))
            .unwrap();

        let removed = store.clear_repo_graph("repo_a").unwrap();
        assert_eq!(removed, 1);

        assert!(store.file_hashes_for_repo("repo_a").unwrap().is_empty());
        assert!(
            store
                .nodes_by_file_for_repo("repo_a", "src/a.rs")
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .edges_by_file_for_repo("repo_a", "src/a.rs")
                .unwrap()
                .is_empty()
        );
        let fts_hits = |term: &str| -> i64 {
            store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
                    [term],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(fts_hits("alpha_only"), 0);

        let repo_a_chunks: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM retrieval_chunks WHERE source_repo_id = 'repo_a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(repo_a_chunks, 0);

        // Sibling repo must stay completely intact.
        assert_eq!(store.file_hashes_for_repo("repo_b").unwrap().len(), 1);
        assert_eq!(
            store
                .nodes_by_file_for_repo("repo_b", "src/b.rs")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            store
                .edges_by_file_for_repo("repo_b", "src/b.rs")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(fts_hits("beta_only"), 1);

        let repo_b_chunks: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM retrieval_chunks WHERE source_repo_id = 'repo_b'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(repo_b_chunks, 2);

        store
            .conn
            .execute(
                "INSERT INTO nodes_fts(nodes_fts) VALUES('integrity-check')",
                [],
            )
            .unwrap();
    }

    #[test]
    fn clear_repo_graph_single_repo_fast_rebuild_clears_fts() {
        let mut store = Store::open(":memory:").unwrap();
        let pf = sample_parsed_file("src/only.rs", "solo_fn", "solo rationale");
        store
            .replace_files_transactional_for_repo("repo_only", std::slice::from_ref(&pf))
            .unwrap();
        store
            .replace_chunks_for_parsed_files("repo_only", std::slice::from_ref(&pf))
            .unwrap();

        let removed = store.clear_repo_graph("repo_only").unwrap();
        assert_eq!(removed, 1);
        assert!(store.file_hashes_for_repo("repo_only").unwrap().is_empty());
        let solo_hits: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM nodes_fts WHERE nodes_fts MATCH 'solo_fn'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(solo_hits, 0);
        store
            .conn
            .execute(
                "INSERT INTO nodes_fts(nodes_fts) VALUES('integrity-check')",
                [],
            )
            .unwrap();
    }
}
