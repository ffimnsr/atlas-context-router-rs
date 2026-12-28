//! Store reads for the `ask` surface.
//!
//! `ask` is a deterministic lexical scorer plus graph traversal; it never uses
//! embeddings or an LLM. These reads expose only the two primitives the scorer
//! and traversal need: candidate nodes matching any term, and the edges that
//! touch a frontier of nodes.

use std::collections::HashSet;

use atlas_core::{AtlasError, Edge, EdgeKind, Node, Result};
use rusqlite::params_from_iter;
use rusqlite::types::Value;

use super::{
    Store,
    helpers::{row_to_edge_hydrated_at, row_to_node_hydrated_at},
};

/// Upper bound on candidate terms accepted by one query.
const MAX_ASK_TERMS: usize = 24;

/// Load nodes whose name, qualified name, file path, or extra JSON contains
/// any of the supplied lower-case terms.
///
/// Matching is case-insensitive `LIKE`; terms are identifier-like tokens and
/// are escaped for `%`/`_` before binding. Results are deterministic
/// (`file_path`, `line_start`, `qualified_name`) and capped by `limit`.
pub fn ask_candidates(
    store: &Store,
    terms: &[String],
    repo_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Node>> {
    let terms: Vec<String> = terms
        .iter()
        .map(|term| term.trim().to_ascii_lowercase())
        .filter(|term| !term.is_empty())
        .take(MAX_ASK_TERMS)
        .collect();
    if terms.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());

    let mut clauses = Vec::with_capacity(terms.len());
    let mut values: Vec<String> = Vec::with_capacity(terms.len() * 4);
    for term in &terms {
        let pattern = format!("%{}%", escape_like(term));
        clauses.push(
            "(LOWER(name) LIKE ? ESCAPE '\\' \
              OR LOWER(qualified_name) LIKE ? ESCAPE '\\' \
              OR LOWER(file_path) LIKE ? ESCAPE '\\' \
              OR LOWER(COALESCE(extra_json, '')) LIKE ? ESCAPE '\\')",
        );
        values.push(pattern.clone());
        values.push(pattern.clone());
        values.push(pattern.clone());
        values.push(pattern);
    }
    let repo_clause = if repo_id.is_some() {
        " AND source_repo_id = ?"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, kind, name, qualified_name, file_path, line_start, line_end,
                language, parent_name, params, return_type, modifiers,
                is_test, file_hash, extra_json, source_repo_id
         FROM nodes
         WHERE ({}){repo_clause}
         ORDER BY file_path, line_start, qualified_name
         LIMIT ?",
        clauses.join(" OR ")
    );
    let mut stmt = store.conn.prepare(&sql).map_err(db_err)?;
    let mut params_vec: Vec<Value> = values.into_iter().map(Value::Text).collect();
    if let Some(repo_id) = repo_id {
        params_vec.push(Value::Text(repo_id.to_owned()));
    }
    let limit_i64 = limit.min(20_000) as i64;
    params_vec.push(Value::Integer(limit_i64));
    store.with_repo_provenance_map(|repo_map| {
        let rows = stmt
            .query_map(params_from_iter(params_vec), |row| {
                row_to_node_hydrated_at(row, 0, repo_map)
            })
            .map_err(db_err)?;
        Ok(rows.filter_map(|row| row.ok()).collect())
    })
}

/// Load every edge touching any node in `qns`, filtered by kind.
///
/// The same edge may touch two frontier nodes; callers dedupe by edge id. The
/// result is deterministic (`source`, `target`, `kind`, `file_path`, `line`,
/// `id`) and capped by `limit`.
pub fn edges_touching(
    store: &Store,
    qns: &[String],
    edge_kinds: &[EdgeKind],
    limit: usize,
) -> Result<Vec<Edge>> {
    if qns.is_empty() || edge_kinds.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
    let mut unique = HashSet::new();
    let qns: Vec<&String> = qns
        .iter()
        .filter(|qn| unique.insert((*qn).clone()))
        .collect();
    let placeholders = vec!["?"; qns.len()].join(",");
    let kinds = edge_kinds
        .iter()
        .map(|kind| format!("'{}'", kind.as_str()))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT id, kind, source_qualified, target_qualified, file_path,
                line, confidence, confidence_tier, extra_json, source_repo_id
         FROM edges
         WHERE (source_qualified IN ({placeholders}) OR target_qualified IN ({placeholders}))
           AND kind IN ({kinds})
         ORDER BY source_qualified, target_qualified, kind, file_path, line, id
         LIMIT ?"
    );
    let mut stmt = store.conn.prepare(&sql).map_err(db_err)?;
    let mut params_vec: Vec<Value> = qns.iter().map(|qn| Value::Text((*qn).clone())).collect();
    params_vec.extend(qns.iter().map(|qn| Value::Text((*qn).clone())));
    let limit_i64 = limit.min(50_000) as i64;
    params_vec.push(Value::Integer(limit_i64));
    store.with_repo_provenance_map(|repo_map| {
        let rows = stmt
            .query_map(params_from_iter(params_vec), |row| {
                row_to_edge_hydrated_at(row, 0, repo_map)
            })
            .map_err(db_err)?;
        Ok(rows.filter_map(|row| row.ok()).collect())
    })
}

fn escape_like(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len());
    for ch in term.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::{EdgeKind, NodeKind, ParsedFile};
    use serde_json::json;

    fn node(qn: &str, name: &str, path: &str, extra: serde_json::Value) -> Node {
        Node {
            id: atlas_core::NodeId::UNSET,
            kind: NodeKind::Function,
            name: name.to_owned(),
            qualified_name: qn.to_owned(),
            file_path: path.to_owned(),
            line_start: 1,
            line_end: 5,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "h".to_owned(),
            extra_json: extra,
            repo_provenance: None,
        }
    }

    fn edge(source: &str, target: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: 0,
            kind,
            source_qn: source.to_owned(),
            target_qn: target.to_owned(),
            file_path: "src/a.rs".to_owned(),
            line: Some(1),
            confidence: 1.0,
            confidence_tier: Some("definite".to_owned()),
            extra_json: serde_json::Value::Null,
            repo_provenance: None,
        }
    }

    fn store() -> Store {
        let mut store = Store::open(":memory:").unwrap();
        store.migrate().unwrap();
        store
            .replace_files_transactional_for_repo(
                "repo_a",
                &[ParsedFile {
                    path: "src/a.rs".to_owned(),
                    language: Some("rust".to_owned()),
                    hash: "h".to_owned(),
                    size: None,
                    nodes: vec![
                        node(
                            "src/a.rs::fn::render_widget",
                            "render_widget",
                            "src/a.rs",
                            json!({}),
                        ),
                        node(
                            "src/a.rs::fn::layout",
                            "layout",
                            "src/a.rs",
                            json!({"rationale": [{"text": "render pipeline boundary"}]}),
                        ),
                    ],
                    edges: vec![
                        edge(
                            "src/a.rs::fn::layout",
                            "src/a.rs::fn::render_widget",
                            EdgeKind::Calls,
                        ),
                        edge(
                            "src/a.rs::fn::layout",
                            "src/a.rs::fn::render_widget",
                            EdgeKind::Contains,
                        ),
                    ],
                }],
            )
            .unwrap();
        store
    }

    #[test]
    fn candidates_match_name_path_and_extra_json() {
        let store = store();
        let by_name = ask_candidates(&store, &["widget".to_owned()], Some("repo_a"), 10).unwrap();
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].name, "render_widget");

        let by_extra =
            ask_candidates(&store, &["pipeline".to_owned()], Some("repo_a"), 10).unwrap();
        assert_eq!(by_extra.len(), 1);
        assert_eq!(by_extra[0].name, "layout");

        let by_path = ask_candidates(&store, &["a.rs".to_owned()], Some("repo_a"), 10).unwrap();
        assert_eq!(by_path.len(), 2);
    }

    #[test]
    fn candidates_respect_limit_and_repo_scope() {
        let store = store();
        assert!(
            ask_candidates(&store, &["src".to_owned()], Some("repo_a"), 1)
                .unwrap()
                .len()
                == 1
        );
        assert!(
            ask_candidates(&store, &["src".to_owned()], Some("other"), 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            ask_candidates(&store, &["%".to_owned()], Some("repo_a"), 10)
                .unwrap()
                .is_empty(),
            "LIKE wildcards must be escaped"
        );
    }

    #[test]
    fn edges_touching_filters_kind_and_dedupes_qns() {
        let store = store();
        let qns = vec![
            "src/a.rs::fn::layout".to_owned(),
            "src/a.rs::fn::layout".to_owned(),
        ];
        let edges = edges_touching(&store, &qns, &[EdgeKind::Calls], 10).unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].kind, EdgeKind::Calls);
        let both =
            edges_touching(&store, &qns, &[EdgeKind::Calls, EdgeKind::Contains], 10).unwrap();
        assert_eq!(both.len(), 2);
    }
}
