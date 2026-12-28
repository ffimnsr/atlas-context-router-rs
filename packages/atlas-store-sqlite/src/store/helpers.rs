use std::borrow::Cow;
use std::collections::HashMap;

use atlas_core::{
    AtlasError, Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile, RepoProvenance, Result,
};
use atlas_repo::{CanonicalRepoPath, stable_repo_fingerprint};
use rusqlite::{Row, params};

use super::{Store, provenance_cache::resolve_from_map};

#[derive(Debug, Clone)]
pub(super) struct CanonicalizedGraphData {
    pub(super) path: String,
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
}

pub(super) fn canonicalize_repo_path(path: &str) -> Result<String> {
    // Central gate for any graph-store path used as persisted identity, reuse
    // key, or lookup key. Keep all file-derived graph keys on canonical
    // repo-relative spelling before hashing, persistence, or dedupe.
    CanonicalRepoPath::from_repo_relative(path)
        .map(|path| path.as_str().to_owned())
        .map_err(|err| AtlasError::Other(format!("invalid repo-relative path '{path}': {err}")))
}

/// Validate a `ParsedFile` in place and borrow it without deep-cloning its
/// `nodes` and `edges` when all paths are already canonical.
pub(super) fn ensure_parsed_file_canonical<'a>(
    file: &'a ParsedFile,
) -> Result<Cow<'a, ParsedFile>> {
    let canonical_path = canonicalize_repo_path(&file.path)?;
    if canonical_path == file.path {
        let mut all_canonical = true;
        for node in &file.nodes {
            if node.file_path != canonical_path {
                let normalized_node_path = canonicalize_repo_path(&node.file_path)?;
                if normalized_node_path != canonical_path {
                    return Err(AtlasError::Other(format!(
                        "node file_path '{}' does not match file '{}'",
                        node.file_path, canonical_path
                    )));
                }
                all_canonical = false;
                break;
            }
        }
        if all_canonical {
            for edge in &file.edges {
                if edge.file_path != canonical_path {
                    let normalized_edge_path = canonicalize_repo_path(&edge.file_path)?;
                    if normalized_edge_path != edge.file_path {
                        all_canonical = false;
                        break;
                    }
                }
            }
        }
        if all_canonical {
            return Ok(Cow::Borrowed(file));
        }
    }
    Ok(Cow::Owned(canonicalize_parsed_file(file)?))
}

pub(super) fn canonicalize_graph_slice(
    path: &str,
    nodes: &[Node],
    edges: &[Edge],
) -> Result<CanonicalizedGraphData> {
    let canonical_path = canonicalize_repo_path(path)?;
    let normalized_nodes = nodes
        .iter()
        .map(|node| canonicalize_node(node, path, &canonical_path))
        .collect::<Result<Vec<_>>>()?;
    let normalized_edges = edges
        .iter()
        .map(|edge| canonicalize_edge(edge, path, &canonical_path))
        .collect::<Result<Vec<_>>>()?;

    Ok(CanonicalizedGraphData {
        path: canonical_path,
        nodes: normalized_nodes,
        edges: normalized_edges,
    })
}

pub(super) fn canonicalize_parsed_file(file: &ParsedFile) -> Result<ParsedFile> {
    let normalized = canonicalize_graph_slice(&file.path, &file.nodes, &file.edges)?;
    Ok(ParsedFile {
        path: normalized.path,
        language: file.language.clone(),
        hash: file.hash.clone(),
        size: file.size,
        nodes: normalized.nodes,
        edges: normalized.edges,
    })
}

fn canonicalize_node(node: &Node, raw_path: &str, canonical_path: &str) -> Result<Node> {
    let raw_node_path = node.file_path.as_str();
    let normalized_node_path = canonicalize_repo_path(raw_node_path)?;
    if normalized_node_path != canonical_path {
        return Err(AtlasError::Other(format!(
            "node file_path '{}' does not match file '{}'",
            node.file_path, canonical_path
        )));
    }

    let mut normalized = node.clone();
    normalized.file_path = normalized_node_path;
    normalized.qualified_name = rewrite_known_path_prefixes(
        &node.qualified_name,
        &[(raw_path, canonical_path), (raw_node_path, canonical_path)],
    );
    normalized.parent_name = node.parent_name.as_deref().map(|parent| {
        rewrite_known_path_prefixes(
            parent,
            &[(raw_path, canonical_path), (raw_node_path, canonical_path)],
        )
    });
    Ok(normalized)
}

fn canonicalize_edge(edge: &Edge, raw_path: &str, canonical_path: &str) -> Result<Edge> {
    let raw_edge_path = edge.file_path.as_str();
    let normalized_edge_path = canonicalize_repo_path(raw_edge_path)?;

    let mut normalized = edge.clone();
    normalized.file_path = normalized_edge_path;
    normalized.source_qn = rewrite_known_path_prefixes(
        &edge.source_qn,
        &[
            (raw_path, canonical_path),
            (raw_edge_path, normalized.file_path.as_str()),
        ],
    );
    normalized.target_qn = rewrite_known_path_prefixes(
        &edge.target_qn,
        &[
            (raw_path, canonical_path),
            (raw_edge_path, normalized.file_path.as_str()),
        ],
    );
    Ok(normalized)
}

pub(super) fn parse_repo_provenance(extra_json: &serde_json::Value) -> Option<RepoProvenance> {
    let extra = extra_json.as_object()?;

    let provenance = extra
        .get("repo_provenance")
        .and_then(|value| serde_json::from_value::<RepoProvenance>(value.clone()).ok())
        .map(RepoProvenance::normalize);
    if provenance.is_some() {
        return provenance;
    }

    extra
        .get("repo_id")
        .and_then(|value| value.as_str())
        .map(|repo_id| {
            let repo_root = extra
                .get("repo_root")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            let remote_url = extra
                .get("remote_url")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            let repo_fingerprint = extra
                .get("repo_fingerprint")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                .or_else(|| {
                    repo_root.as_deref().map(|repo_root| {
                        stable_repo_fingerprint(
                            camino::Utf8Path::new(repo_root),
                            remote_url.as_deref(),
                        )
                    })
                })
                .or_else(|| Some(repo_id.to_owned()));
            RepoProvenance {
                repo_fingerprint,
                repo_id: repo_id.to_owned(),
                repo_root,
                remote_url,
            }
            .normalize()
        })
}

fn rewrite_known_path_prefixes(value: &str, mappings: &[(&str, &str)]) -> String {
    for (_, canonical_path) in mappings {
        if value == *canonical_path {
            return (*canonical_path).to_owned();
        }

        let canonical_prefix = format!("{canonical_path}::");
        if value.starts_with(&canonical_prefix) {
            return value.to_owned();
        }
    }

    for (raw_prefix, canonical_path) in mappings {
        if raw_prefix.is_empty() || *raw_prefix == *canonical_path {
            continue;
        }
        if value == *raw_prefix {
            return (*canonical_path).to_owned();
        }
        if let Some(rest) = value.strip_prefix(raw_prefix)
            && rest.starts_with("::")
        {
            return format!("{canonical_path}{rest}");
        }
    }

    value.to_owned()
}

/// Join captured rationale text for the node FTS document.
///
/// Rationale stays stored in `extra_json`; the flat column exists only so the
/// external-content FTS index can match rationale-only terms.
pub(super) fn node_rationale_text(node: &Node) -> Option<String> {
    let entries = node.extra_json.get("rationale")?.as_array()?;
    let text = entries
        .iter()
        .filter_map(|entry| entry.get("text").and_then(|value| value.as_str()))
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

pub(super) fn row_to_node(row: &Row<'_>) -> rusqlite::Result<Node> {
    row_to_node_at(row, 0)
}

/// Decode a node whose column block starts at `base`.
///
/// Used by queries that project a node plus an edge (or other columns) in the
/// same row without changing the sharing column order.
pub(super) fn row_to_node_at(row: &Row<'_>, base: usize) -> rusqlite::Result<Node> {
    let kind_str: String = row.get(base + 1)?;
    let kind = kind_str.parse::<NodeKind>().unwrap_or(NodeKind::Function);

    let extra_str: Option<String> = row.get(base + 14)?;
    let extra_json = extra_str
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(serde_json::Value::Null);

    let repo_provenance = parse_repo_provenance(&extra_json);

    Ok(Node {
        id: NodeId(row.get(base)?),
        kind,
        name: row.get(base + 2)?,
        qualified_name: row.get(base + 3)?,
        file_path: row.get(base + 4)?,
        line_start: row.get(base + 5)?,
        line_end: row.get(base + 6)?,
        language: row.get::<_, Option<String>>(base + 7)?.unwrap_or_default(),
        parent_name: row.get(base + 8)?,
        params: row.get(base + 9)?,
        return_type: row.get(base + 10)?,
        modifiers: row.get(base + 11)?,
        is_test: row.get::<_, i32>(base + 12)? != 0,
        file_hash: row.get::<_, Option<String>>(base + 13)?.unwrap_or_default(),
        extra_json,
        repo_provenance,
    })
}

/// Decode a node whose column block starts at `base` and hydrate
/// `repo_provenance` from `source_repo_id` at column `base + 15` (when
/// selected) via `repo_map` if `extra_json` does not carry embedded provenance.
pub(super) fn row_to_node_hydrated_at(
    row: &Row<'_>,
    base: usize,
    repo_map: &HashMap<String, RepoProvenance>,
) -> rusqlite::Result<Node> {
    let mut node = row_to_node_at(row, base)?;
    if node.repo_provenance.is_none()
        && let Ok(Some(repo_id)) = row.get::<_, Option<String>>(base + 15)
        && !repo_id.is_empty()
    {
        node.repo_provenance = Some(resolve_from_map(repo_map, &repo_id));
    }
    Ok(node)
}

pub(super) fn row_to_edge(row: &Row<'_>) -> rusqlite::Result<Edge> {
    row_to_edge_at(row, 0)
}

/// Decode an edge whose column block starts at `base` and hydrate
/// `repo_provenance` from `source_repo_id` at column `base + 9` (when
/// selected) via `repo_map` if `extra_json` does not carry embedded provenance.
pub(super) fn row_to_edge_hydrated_at(
    row: &Row<'_>,
    base: usize,
    repo_map: &HashMap<String, RepoProvenance>,
) -> rusqlite::Result<Edge> {
    let mut edge = row_to_edge_at(row, base)?;
    if edge.repo_provenance.is_none()
        && let Ok(Some(repo_id)) = row.get::<_, Option<String>>(base + 9)
        && !repo_id.is_empty()
    {
        edge.repo_provenance = Some(resolve_from_map(repo_map, &repo_id));
    }
    Ok(edge)
}

/// Decode an edge whose column block starts at `base`.
pub(super) fn row_to_edge_at(row: &Row<'_>, base: usize) -> rusqlite::Result<Edge> {
    let kind_str: String = row.get(base + 1)?;
    let kind = kind_str.parse::<EdgeKind>().unwrap_or(EdgeKind::References);

    let extra_str: Option<String> = row.get(base + 8)?;
    let extra_json = extra_str
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(serde_json::Value::Null);

    let repo_provenance = parse_repo_provenance(&extra_json);

    Ok(Edge {
        id: row.get(base)?,
        kind,
        source_qn: row.get(base + 2)?,
        target_qn: row.get(base + 3)?,
        file_path: row.get(base + 4)?,
        line: row.get(base + 5)?,
        confidence: row.get(base + 6)?,
        confidence_tier: row.get(base + 7)?,
        extra_json,
        repo_provenance,
    })
}

pub(super) fn repeat_placeholders(n: usize) -> String {
    (0..n).map(|_| "?").collect::<Vec<_>>().join(",")
}

/// FTS5 bare-keyword operators that error when used as bare queries or at
/// query edges (case-sensitive per FTS5; lowercase spellings are plain terms).
const FTS5_BARE_OPERATORS: [&str; 3] = ["AND", "OR", "NOT"];

/// Wrap a user-provided FTS5 query so special characters don't break syntax.
/// Safe queries pass through unchanged; everything else is wrapped as a phrase.
pub(super) fn fts5_escape(input: &str) -> String {
    if looks_like_safe_fts_query(input) {
        return input.to_string();
    }

    format!("\"{}\"", input.replace('"', "\"\""))
}

pub(super) fn looks_like_safe_fts_query(input: &str) -> bool {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let is_operator = |token: &str| FTS5_BARE_OPERATORS.contains(&token);
    tokens.iter().enumerate().all(|(index, token)| {
        if is_operator(token) {
            // Bare operators need real operands on both sides; a bare `OR`,
            // edge operator, or `a OR OR b` is an FTS5 syntax error.
            index > 0
                && index + 1 < tokens.len()
                && !is_operator(tokens[index - 1])
                && !is_operator(tokens[index + 1])
        } else {
            looks_like_safe_fts_term(token)
        }
    })
}

fn looks_like_safe_fts_term(token: &str) -> bool {
    let stem = token.strip_suffix('*').unwrap_or(token);

    !stem.is_empty()
        && stem
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

impl Store {
    /// Run a single-row lookup with a cached prepared statement.
    ///
    /// `sql` is caller-defined constant text, never user input.
    pub(super) fn query_one_row<T>(
        &self,
        sql: &str,
        value: &dyn rusqlite::ToSql,
        row_mapper: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<T>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self.conn.prepare_cached(sql).map_err(db_err)?;
        let mut rows = stmt.query_map(params![value], row_mapper).map_err(db_err)?;
        match rows.next() {
            Some(Ok(row)) => Ok(Some(row)),
            Some(Err(error)) => Err(AtlasError::Db(error.to_string())),
            None => Ok(None),
        }
    }

    /// Run a multi-row query with an optional bound parameter and a cached
    /// prepared statement.
    ///
    /// `sql` is caller-defined constant text, never user input.
    pub(super) fn query_rows<T>(
        &self,
        sql: &str,
        value: Option<&dyn rusqlite::ToSql>,
        row_mapper: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let db_err = |e: rusqlite::Error| AtlasError::Db(e.to_string());
        let mut stmt = self.conn.prepare_cached(sql).map_err(db_err)?;
        let mapped = match value {
            Some(value) => stmt.query_map(params![value], row_mapper),
            None => stmt.query_map([], row_mapper),
        }
        .map_err(db_err)?;
        Ok(mapped.filter_map(|r| r.ok()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::select;
    use proptest::string::string_regex;
    use rusqlite::{Connection, params};

    fn fts_connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("CREATE VIRTUAL TABLE docs USING fts5(content)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO docs(content) VALUES (?1), (?2)",
            params!["alpha beta", "symbols (test) OR escape"],
        )
        .unwrap();
        conn
    }

    fn visible_query_string() -> impl Strategy<Value = String> {
        let alphabet = vec![
            'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q',
            'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H',
            'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y',
            'Z', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ' ', '_', '-', '*', '"', '(',
            ')', '^', '/', ':', '.', 'é',
        ];
        vec(select(alphabet), 1..32)
            .prop_map(|chars| chars.into_iter().collect::<String>())
            .prop_filter(
                "query must contain at least one non-whitespace character",
                |input| !input.trim().is_empty(),
            )
    }

    #[test]
    fn bare_wildcard_is_quoted_as_phrase() {
        assert!(!looks_like_safe_fts_query("*"));
        assert_eq!(fts5_escape("*"), "\"*\"");
    }

    fn safe_fts_query() -> impl Strategy<Value = String> {
        // Terms interleaved with optional `OR`s, guaranteeing every operator
        // has a real term on both sides (bare/edge operators are unsafe).
        let term = string_regex(r"[A-Za-z0-9_]{1,8}\*?")
            .unwrap()
            .prop_filter("term must not be a bare FTS5 operator", |term| {
                !FTS5_BARE_OPERATORS.contains(&term.as_str())
            });
        (
            proptest::collection::vec(term, 2..7),
            proptest::collection::vec(any::<bool>(), 1..6),
        )
            .prop_map(|(terms, ors)| {
                let mut tokens = vec![terms[0].clone()];
                for (index, term) in terms.iter().skip(1).enumerate() {
                    if ors.get(index).copied().unwrap_or(false) {
                        tokens.push("OR".to_owned());
                    }
                    tokens.push(term.clone());
                }
                tokens.join(" ")
            })
    }

    proptest! {
        #[test]
        fn safe_fts_queries_pass_through_unchanged(query in safe_fts_query()) {
            prop_assert!(looks_like_safe_fts_query(&query));
            prop_assert_eq!(fts5_escape(&query), query);
        }

        #[test]
        fn escaped_queries_execute_without_match_syntax_errors(input in visible_query_string()) {
            let query = fts5_escape(&input);
            let conn = fts_connection();
            let result: rusqlite::Result<i64> = conn.query_row(
                "SELECT count(*) FROM docs WHERE docs MATCH ?1",
                params![query],
                |row| row.get(0),
            );
            prop_assert!(result.is_ok(), "escaped query {:?} failed for input {:?}", query, input);
        }
    }
}
