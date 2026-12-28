//! Bulk lightweight lookups and batched edge mutation types for
//! `reconcile_call_targets`.

use std::collections::{HashMap, HashSet};

use atlas_core::{AtlasError, Edge, Node, NodeKind, RepoProvenance, Result};
use rusqlite::params;

use super::{
    Store,
    helpers::{row_to_edge, row_to_node},
};

/// Lightweight callable/type projection for call-target resolution.
///
/// Avoids deserializing full `extra_json` payloads across tens of thousands of
/// rows during reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallLookupNode {
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    pub file_path: String,
    pub line_start: u32,
    pub language: String,
    pub parent_name: Option<String>,
    pub repo_id: String,
    pub is_interface_method: bool,
}

/// In-place update for an existing edge row identified by `id`.
#[derive(Debug, Clone)]
pub struct EdgeUpdate {
    pub id: i64,
    pub target_qn: String,
    pub confidence: f32,
    pub confidence_tier: Option<String>,
    pub extra_json: serde_json::Value,
    pub repo_provenance: Option<RepoProvenance>,
}

/// Raw call-edge row loaded on the SQLite thread with unparsed `extra_json`.
///
/// Deferring `serde_json::from_str` to Rayon workers parallelizes JSON parsing
/// across cores during `reconcile_call_targets`.
#[derive(Debug, Clone)]
pub struct RawCallEdge {
    pub id: i64,
    pub source_qn: String,
    pub target_qn: String,
    pub file_path: String,
    pub line: Option<u32>,
    pub confidence: f32,
    pub confidence_tier: Option<String>,
    pub extra_json_raw: Option<String>,
}

impl RawCallEdge {
    pub fn into_edge(self) -> Edge {
        let extra_json = self
            .extra_json_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(serde_json::Value::Null);
        Edge {
            id: self.id,
            kind: atlas_core::EdgeKind::Calls,
            source_qn: self.source_qn,
            target_qn: self.target_qn,
            file_path: self.file_path,
            line: self.line,
            confidence: self.confidence,
            confidence_tier: self.confidence_tier,
            extra_json,
            repo_provenance: None,
        }
    }
}

/// Batched edge mutations applied in a single SQLite transaction.
#[derive(Debug, Default, Clone)]
pub struct EdgeMutationBatch {
    pub updates: Vec<EdgeUpdate>,
    pub delete_ids: Vec<i64>,
    pub inserts: Vec<Edge>,
}

impl EdgeMutationBatch {
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.delete_ids.is_empty() && self.inserts.is_empty()
    }
}

impl Store {
    /// Load lightweight callable and type symbols across `allowed_repo_ids` in
    /// one SQL query without deserializing `extra_json` blobs.
    ///
    /// When `include_typed_values` is true (e.g. Java/JS/TS repos), `variable`
    /// and `constant` nodes for those languages are also included so QN-based
    /// field/constant target lookups hit the same index.
    pub fn call_lookup_nodes_for_repos(
        &self,
        allowed_repo_ids: &HashSet<String>,
        include_typed_values: bool,
    ) -> Result<Vec<CallLookupNode>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let sql = if include_typed_values {
            "SELECT kind, name, qualified_name, file_path, line_start, language,
                    parent_name, source_repo_id,
                    CASE WHEN language = 'go' AND kind = 'method'
                              AND extra_json LIKE '%\"interface_method\":true%'
                         THEN 1 ELSE 0 END
             FROM nodes
             WHERE kind IN ('function', 'method', 'test', 'class', 'struct', 'interface', 'trait', 'enum')
                OR (language IN ('java', 'javascript', 'typescript') AND kind IN ('variable', 'constant'))
             ORDER BY file_path, line_start, qualified_name"
        } else {
            "SELECT kind, name, qualified_name, file_path, line_start, language,
                    parent_name, source_repo_id,
                    CASE WHEN language = 'go' AND kind = 'method'
                              AND extra_json LIKE '%\"interface_method\":true%'
                         THEN 1 ELSE 0 END
             FROM nodes
             WHERE kind IN ('function', 'method', 'test', 'class', 'struct', 'interface', 'trait', 'enum')
             ORDER BY file_path, line_start, qualified_name"
        };

        let mut stmt = self.conn.prepare_cached(sql).map_err(db_err)?;
        let rows = stmt
            .query_map([], |row| {
                let kind_str: String = row.get(0)?;
                let kind = kind_str.parse::<NodeKind>().unwrap_or(NodeKind::Function);
                let repo_id: String = row.get::<_, Option<String>>(7)?.unwrap_or_default();
                let is_interface_method: i32 = row.get(8)?;
                Ok(CallLookupNode {
                    kind,
                    name: row.get(1)?,
                    qualified_name: row.get(2)?,
                    file_path: row.get(3)?,
                    line_start: row.get(4)?,
                    language: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    parent_name: row.get(6)?,
                    repo_id,
                    is_interface_method: is_interface_method != 0,
                })
            })
            .map_err(db_err)?;

        let mut out = Vec::new();
        for row in rows {
            let item = row.map_err(db_err)?;
            if !allowed_repo_ids.is_empty()
                && !item.repo_id.is_empty()
                && !allowed_repo_ids.contains(&item.repo_id)
            {
                continue;
            }
            out.push(item);
        }
        Ok(out)
    }

    /// Load `path -> owner_id` for every indexed file in `source_repo_id` in one query.
    pub fn file_owners_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, Option<String>>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached("SELECT path, owner_id FROM files WHERE source_repo_id = ?1")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(db_err)?;
        let mut map = HashMap::new();
        for row in rows {
            let (path, owner_id) = row.map_err(db_err)?;
            map.insert(path, owner_id);
        }
        Ok(map)
    }

    /// Load all nodes for `source_repo_id` grouped by `file_path` in one query.
    pub fn all_nodes_by_file_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, Vec<Node>>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                        language, parent_name, params, return_type, modifiers,
                        is_test, file_hash, extra_json
                 FROM nodes
                 WHERE source_repo_id = ?1
                 ORDER BY file_path, line_start, qualified_name",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], row_to_node)
            .map_err(db_err)?;
        let mut by_file: HashMap<String, Vec<Node>> = HashMap::new();
        for row in rows {
            let mut node = row.map_err(db_err)?;
            self.hydrate_node_provenance(&mut node, source_repo_id);
            by_file
                .entry(node.file_path.clone())
                .or_default()
                .push(node);
        }
        Ok(by_file)
    }

    /// Load all edges for `source_repo_id` grouped by `file_path` in one query.
    pub fn all_edges_by_file_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, Vec<Edge>>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, kind, source_qualified, target_qualified, file_path,
                        line, confidence, confidence_tier, extra_json
                 FROM edges
                 WHERE source_repo_id = ?1",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], row_to_edge)
            .map_err(db_err)?;
        let mut by_file: HashMap<String, Vec<Edge>> = HashMap::new();
        for row in rows {
            let mut edge = row.map_err(db_err)?;
            self.hydrate_edge_provenance(&mut edge, source_repo_id);
            by_file
                .entry(edge.file_path.clone())
                .or_default()
                .push(edge);
        }
        Ok(by_file)
    }

    /// Load only nodes needed by `reconcile_call_targets`: `File` and `Import`
    /// nodes for all languages, plus full node sets for Go and Python files.
    pub fn reconcile_nodes_by_file_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, Vec<Node>>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                        language, parent_name, params, return_type, modifiers,
                        is_test, file_hash, extra_json
                 FROM nodes
                 WHERE source_repo_id = ?1
                   AND (kind IN ('file', 'import') OR language IN ('go', 'python'))
                 ORDER BY file_path, line_start",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], row_to_node)
            .map_err(db_err)?;
        let mut by_file: HashMap<String, Vec<Node>> = HashMap::new();
        for row in rows {
            let mut node = row.map_err(db_err)?;
            self.hydrate_node_provenance(&mut node, source_repo_id);
            by_file
                .entry(node.file_path.clone())
                .or_default()
                .push(node);
        }
        Ok(by_file)
    }

    /// Load only candidate `Calls` edges for `reconcile_call_targets` without
    /// parsing `extra_json` on the SQLite thread.
    ///
    /// Skips non-call edges and non-self-loop `same_file` edges for languages
    /// whose resolvers do not inspect them, keeping full `Calls` sets for Go
    /// and Python files.
    pub fn reconcile_call_edges_by_file_for_repo(
        &self,
        source_repo_id: &str,
    ) -> Result<HashMap<String, Vec<RawCallEdge>>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT id, source_qualified, target_qualified, file_path,
                        line, confidence, confidence_tier, extra_json
                 FROM edges
                 WHERE source_repo_id = ?1
                   AND kind = 'calls'
                   AND (
                        confidence_tier IS NULL
                     OR confidence_tier <> 'same_file'
                     OR source_qualified = target_qualified
                     OR file_path LIKE '%.py'
                     OR file_path LIKE '%.go'
                   )",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![source_repo_id], |row| {
                Ok(RawCallEdge {
                    id: row.get(0)?,
                    source_qn: row.get(1)?,
                    target_qn: row.get(2)?,
                    file_path: row.get(3)?,
                    line: row.get(4)?,
                    confidence: row.get(5)?,
                    confidence_tier: row.get(6)?,
                    extra_json_raw: row.get(7)?,
                })
            })
            .map_err(db_err)?;
        let mut by_file: HashMap<String, Vec<RawCallEdge>> = HashMap::new();
        for row in rows {
            let edge = row.map_err(db_err)?;
            by_file
                .entry(edge.file_path.clone())
                .or_default()
                .push(edge);
        }
        Ok(by_file)
    }
}
