//! SQL schema/profile parser shipped as an external extractor profile.
//!
//! Enabled only through `[[parsers.external]] extractor = "sql"`, so the
//! default install does not link a SQL grammar. Extraction is a deterministic
//! line scan: tables/views become `Struct`, columns become `Variable` with
//! `Contains`, and foreign keys plus routine reads/writes become
//! `References` edges with the `sql_table` tier.

use std::borrow::Cow;
use std::sync::LazyLock;

use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile};
use regex::Regex;
use tree_sitter::Tree;

use crate::ast_helpers::file_node;
use crate::lang::common::contains_edge;
use crate::traits::{LangParser, ParseContext};

static TABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\bcreate\s+(?:or\s+replace\s+)?(table|view)\s+(?:if\s+not\s+exists\s+)?["`\[]?([A-Za-z_][A-Za-z0-9_$]*)"#,
    )
    .expect("static SQL table regex")
});

static REFERENCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\breferences\s+["`\[]?([A-Za-z_][A-Za-z0-9_$]*)"#)
        .expect("static SQL reference regex")
});

static MUTATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:from|join|into|update|delete\s+from)\s+["`\[]?([A-Za-z_][A-Za-z0-9_$]*)"#,
    )
    .expect("static SQL routine regex")
});

/// Line-scanning SQL parser for the external `sql` extractor profile.
pub struct SqlParser {
    extensions: Vec<String>,
}

impl SqlParser {
    pub fn new(extensions: Vec<String>) -> Self {
        Self { extensions }
    }
}

impl LangParser for SqlParser {
    fn language_name(&self) -> Cow<'static, str> {
        Cow::Borrowed("sql")
    }

    fn supports(&self, path: &str) -> bool {
        crate::external::supports_extension(path, &self.extensions)
    }

    fn parse(&self, ctx: &ParseContext<'_>) -> (ParsedFile, Option<Tree>) {
        let source = String::from_utf8_lossy(ctx.source);
        let line_count = source.lines().count().max(1) as u32;
        let mut nodes = vec![file_node(ctx.rel_path, ctx.file_hash, line_count, "sql")];
        let mut edges: Vec<Edge> = Vec::new();

        let mut seen_tables: Vec<(String, u32)> = Vec::new();
        for capture in TABLE_RE.captures_iter(&source) {
            let Some(name) = capture.get(2) else {
                continue;
            };
            let line = line_of(&source, capture.get(0).map(|m| m.start()).unwrap_or(0));
            if seen_tables
                .iter()
                .any(|(existing, _)| existing == name.as_str())
            {
                continue;
            }
            seen_tables.push((name.as_str().to_owned(), line));
            let qn = format!("{}::struct::{}", ctx.rel_path, name.as_str());
            nodes.push(make_node(
                NodeKind::Struct,
                name.as_str(),
                &qn,
                ctx,
                line,
                Some(ctx.rel_path),
            ));
            edges.push(contains_edge(ctx.rel_path, &qn, ctx.rel_path, line));

            let body = table_body(&source, capture.get(0).map(|m| m.end()).unwrap_or(0));
            for (column, column_line) in columns(body, line) {
                let column_qn = format!("{qn}::variable::{column}");
                nodes.push(make_node(
                    NodeKind::Variable,
                    &column,
                    &column_qn,
                    ctx,
                    column_line,
                    Some(&qn),
                ));
                edges.push(contains_edge(&qn, &column_qn, ctx.rel_path, column_line));
            }
        }

        for capture in REFERENCE_RE.captures_iter(&source) {
            let Some(name) = capture.get(1) else {
                continue;
            };
            let line = line_of(&source, capture.get(0).map(|m| m.start()).unwrap_or(0));
            push_reference(
                &mut edges,
                ctx.rel_path,
                name.as_str(),
                ctx.rel_path,
                line,
                0.9,
            );
        }
        for capture in MUTATION_RE.captures_iter(&source) {
            let Some(name) = capture.get(1) else {
                continue;
            };
            let line = line_of(&source, capture.get(0).map(|m| m.start()).unwrap_or(0));
            push_reference(
                &mut edges,
                ctx.rel_path,
                name.as_str(),
                ctx.rel_path,
                line,
                0.8,
            );
        }

        nodes.sort_by(|left, right| {
            left.line_start
                .cmp(&right.line_start)
                .then_with(|| left.qualified_name.cmp(&right.qualified_name))
        });
        nodes.dedup_by(|left, right| left.qualified_name == right.qualified_name);
        edges.sort_by(|left, right| {
            left.source_qn
                .cmp(&right.source_qn)
                .then_with(|| left.target_qn.cmp(&right.target_qn))
                .then_with(|| left.kind.as_str().cmp(right.kind.as_str()))
        });
        edges.dedup_by(|left, right| {
            left.source_qn == right.source_qn
                && left.target_qn == right.target_qn
                && left.kind == right.kind
        });

        (
            ParsedFile {
                path: ctx.rel_path.to_owned(),
                language: Some("sql".to_owned()),
                hash: ctx.file_hash.to_owned(),
                size: Some(ctx.source.len() as i64),
                nodes,
                edges,
            },
            None,
        )
    }
}

fn make_node(
    kind: NodeKind,
    name: &str,
    qn: &str,
    ctx: &ParseContext<'_>,
    line: u32,
    parent: Option<&str>,
) -> Node {
    Node {
        id: NodeId::UNSET,
        kind,
        name: name.to_owned(),
        qualified_name: qn.to_owned(),
        file_path: ctx.rel_path.to_owned(),
        line_start: line,
        line_end: line,
        language: "sql".to_owned(),
        parent_name: parent.map(str::to_owned),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    }
}

fn push_reference(
    edges: &mut Vec<Edge>,
    source_qn: &str,
    table: &str,
    file_path: &str,
    line: u32,
    confidence: f32,
) {
    edges.push(Edge {
        id: 0,
        kind: EdgeKind::References,
        source_qn: source_qn.to_owned(),
        target_qn: format!("{file_path}::struct::{table}"),
        file_path: file_path.to_owned(),
        line: Some(line),
        confidence,
        confidence_tier: Some("sql_table".to_owned()),
        extra_json: serde_json::json!({ "relation": "sql_table" }),
        repo_provenance: None,
    });
}

fn table_body(source: &str, start: usize) -> &str {
    let rest = &source[start..];
    let Some(open) = rest.find('(') else {
        return "";
    };
    let mut depth = 0usize;
    for (index, ch) in rest[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &rest[open + 1..open + index];
                }
            }
            _ => {}
        }
    }
    &rest[open + 1..]
}

fn columns(body: &str, start_line: u32) -> Vec<(String, u32)> {
    const CONSTRAINTS: &[&str] = &[
        "primary",
        "foreign",
        "unique",
        "constraint",
        "check",
        "key",
        "index",
    ];
    let mut columns = Vec::new();
    for (offset, raw) in body.lines().enumerate() {
        let trimmed = raw.trim().trim_start_matches(',').trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let first = trimmed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim_matches(['"', '`', '[', ']'])
            .to_owned();
        if first.is_empty()
            || CONSTRAINTS
                .iter()
                .any(|constraint| first.eq_ignore_ascii_case(constraint))
        {
            continue;
        }
        let line = start_line + offset as u32;
        columns.push((first, line));
    }
    columns
}

fn line_of(source: &str, byte: usize) -> u32 {
    source[..byte.min(source.len())]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count() as u32
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_sql_regexes_match_expected_constructs() {
        assert!(TABLE_RE.is_match("CREATE TABLE users (id INT);"));
        assert!(TABLE_RE.is_match("create view active_users as select 1;"));
        assert!(TABLE_RE.is_match("CREATE TABLE IF NOT EXISTS [accounts] (id INT);"));
        assert!(REFERENCE_RE.is_match("FOREIGN KEY (user_id) REFERENCES users(id)"));
        assert!(MUTATION_RE.is_match("SELECT * FROM users"));
        assert!(MUTATION_RE.is_match("UPDATE accounts SET val = 1"));
        assert!(MUTATION_RE.is_match("DELETE FROM sessions WHERE expired = 1"));
    }

    #[test]
    fn parse_sql_extracts_schema_and_references() {
        let parser = SqlParser::new(vec!["sql".to_owned()]);
        let sql = r#"
            CREATE TABLE users (
                id INT PRIMARY KEY,
                name TEXT NOT NULL
            );
            CREATE TABLE posts (
                id INT PRIMARY KEY,
                user_id INT REFERENCES users(id)
            );
            SELECT * FROM users JOIN posts ON users.id = posts.user_id;
        "#;
        let (pf, _) = parser.parse(&ParseContext {
            rel_path: "schema.sql",
            file_hash: "hash",
            source: sql.as_bytes(),
            old_tree: None,
        });
        assert_eq!(pf.path, "schema.sql");
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.name == "users" && n.kind == NodeKind::Struct)
        );
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.name == "posts" && n.kind == NodeKind::Struct)
        );
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.name == "id" && n.kind == NodeKind::Variable)
        );
        assert!(
            pf.edges
                .iter()
                .any(|e| e.kind == EdgeKind::References && e.target_qn.contains("users"))
        );
    }
}
