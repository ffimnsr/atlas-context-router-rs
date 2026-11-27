//! Example out-of-process parser plugin that imports SCIP index JSON.
//!
//! SCIP (`scip print --json index.scip`) is a language-agnostic code
//! intelligence index. This adapter maps the document for the requested file
//! into the `atlas-parser.v1` plugin protocol so Atlas can ingest SCIP output
//! without linking a SCIP client or grammar:
//!
//! ```toml
//! [[parsers.external]]
//! language_name = "scip"
//! extensions = ["scipfixture"]
//! command = "atlas-scip-plugin"
//! args = ["--scip", "index.scip.json"]
//! ```
//!
//! Only `display_name`/`kind` metadata and definition occurrences are mapped.
//! Unknown symbol kinds are skipped, and no network or database access occurs.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use atlas_core::text_safe::sanitize_model_text;
use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile};
use atlas_parser::ast_helpers::file_node;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct PluginRequest {
    protocol: String,
    language_name: String,
    path: String,
    file_hash: String,
    source_b64: String,
}

#[derive(Debug, Clone)]
struct SymbolInfo {
    qualified_name: String,
    name: String,
    kind: NodeKind,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("atlas-scip-plugin: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let index_path = parse_index_arg()?;
    let index_text = std::fs::read_to_string(&index_path)
        .map_err(|error| format!("cannot read SCIP index '{index_path}': {error}"))?;
    let index: Value = serde_json::from_str(&index_text)
        .map_err(|error| format!("invalid SCIP index JSON: {error}"))?;

    let mut stdin = String::new();
    std::io::stdin()
        .read_to_string(&mut stdin)
        .map_err(|error| format!("cannot read plugin request: {error}"))?;
    let request: PluginRequest = serde_json::from_str(&stdin)
        .map_err(|error| format!("invalid plugin request JSON: {error}"))?;
    if request.protocol != "atlas-parser.v1" {
        return Err(format!(
            "unsupported plugin protocol '{}'; expected atlas-parser.v1",
            request.protocol
        ));
    }

    let source = STANDARD
        .decode(request.source_b64.as_bytes())
        .map_err(|error| format!("invalid source_b64: {error}"))?;
    let parsed = convert_document(
        &index,
        &request.path,
        &request.file_hash,
        &request.language_name,
        source.len(),
    )?;

    let response = serde_json::json!({
        "protocol": request.protocol,
        "parsed_file": parsed,
    });
    let mut stdout = std::io::stdout();
    serde_json::to_writer(&mut stdout, &response)
        .map_err(|error| format!("cannot encode plugin response: {error}"))?;
    stdout
        .flush()
        .map_err(|error| format!("cannot flush plugin response: {error}"))
}

fn parse_index_arg() -> Result<String, String> {
    let mut args = std::env::args().skip(1);
    let Some(arg) = args.next() else {
        return Err("usage: atlas-scip-plugin --scip <index.json>".to_owned());
    };
    match arg.as_str() {
        "--scip" => args
            .next()
            .ok_or_else(|| "--scip requires a path".to_owned()),
        other => Err(format!("unexpected argument '{other}'")),
    }
}

fn convert_document(
    index: &Value,
    path: &str,
    file_hash: &str,
    language: &str,
    source_len: usize,
) -> Result<ParsedFile, String> {
    let document = index
        .get("documents")
        .and_then(Value::as_array)
        .and_then(|documents| {
            documents.iter().find(|document| {
                document
                    .get("relative_path")
                    .and_then(Value::as_str)
                    .is_some_and(|candidate| candidate == path)
            })
        })
        .ok_or_else(|| format!("SCIP index has no document for '{path}'"))?;

    let line_count = document
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(occurrence_range_end_line)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    let mut nodes = vec![file_node(path, file_hash, line_count, language)];
    let mut edge_map: BTreeMap<(String, String, &'static str), Edge> = BTreeMap::new();

    let symbols = symbol_table(document);
    for occurrence in document
        .get("occurrences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(scip_symbol) = occurrence.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        let Some(info) = symbols.get(scip_symbol) else {
            continue;
        };
        let Some((start_line, end_line)) = occurrence_range(occurrence) else {
            continue;
        };
        let is_definition = occurrence
            .get("symbol_roles")
            .and_then(Value::as_u64)
            .is_some_and(|roles| roles & 1 == 1);

        if is_definition {
            nodes.push(Node {
                id: NodeId::UNSET,
                kind: info.kind,
                name: info.name.clone(),
                qualified_name: info.qualified_name.clone(),
                file_path: path.to_owned(),
                line_start: start_line,
                line_end: end_line.max(start_line),
                language: language.to_owned(),
                parent_name: None,
                params: None,
                return_type: None,
                modifiers: None,
                is_test: false,
                file_hash: file_hash.to_owned(),
                extra_json: serde_json::json!({ "scip_symbol": scip_symbol }),
                repo_provenance: None,
            });
            edge_map
                .entry((path.to_owned(), info.qualified_name.clone(), "contains"))
                .or_insert_with(|| Edge {
                    id: 0,
                    kind: EdgeKind::Contains,
                    source_qn: path.to_owned(),
                    target_qn: info.qualified_name.clone(),
                    file_path: path.to_owned(),
                    line: Some(start_line),
                    confidence: 1.0,
                    confidence_tier: Some("definite".to_owned()),
                    extra_json: serde_json::json!({ "relation": "scip_definition" }),
                    repo_provenance: None,
                });
        } else {
            edge_map
                .entry((path.to_owned(), info.qualified_name.clone(), "references"))
                .or_insert_with(|| Edge {
                    id: 0,
                    kind: EdgeKind::References,
                    source_qn: path.to_owned(),
                    target_qn: info.qualified_name.clone(),
                    file_path: path.to_owned(),
                    line: Some(start_line),
                    confidence: 0.9,
                    confidence_tier: Some("definite".to_owned()),
                    extra_json: serde_json::json!({ "relation": "scip_occurrence" }),
                    repo_provenance: None,
                });
        }
    }

    nodes.sort_by(|left, right| {
        left.line_start
            .cmp(&right.line_start)
            .then_with(|| left.qualified_name.cmp(&right.qualified_name))
    });
    nodes.dedup_by(|left, right| left.qualified_name == right.qualified_name);
    let mut edges: Vec<Edge> = edge_map.into_values().collect();
    edges.sort_by(|left, right| {
        left.source_qn
            .cmp(&right.source_qn)
            .then_with(|| left.target_qn.cmp(&right.target_qn))
            .then_with(|| left.kind.as_str().cmp(right.kind.as_str()))
    });

    Ok(ParsedFile {
        path: path.to_owned(),
        language: Some(language.to_owned()),
        hash: file_hash.to_owned(),
        size: Some(source_len as i64),
        nodes,
        edges,
    })
}

fn symbol_table(document: &Value) -> BTreeMap<String, SymbolInfo> {
    let mut table = BTreeMap::new();
    for symbol in document
        .get("symbols")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(raw_symbol) = symbol.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        let name = symbol
            .get("display_name")
            .and_then(Value::as_str)
            .map(|name| sanitize_model_text(name, 200))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| fallback_name(raw_symbol));
        if name.is_empty() {
            continue;
        }
        let Some(kind) = symbol_kind(symbol.get("kind").and_then(Value::as_str), raw_symbol) else {
            continue;
        };
        let owner_path =
            file_path_from_symbol(raw_symbol).unwrap_or_else(|| document_path(document).to_owned());
        table.insert(
            raw_symbol.to_owned(),
            SymbolInfo {
                qualified_name: format!("{}::{}::{}", owner_path, kind_token(kind), name),
                name,
                kind,
            },
        );
    }
    table
}

fn document_path(document: &Value) -> &str {
    document
        .get("relative_path")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// Recover the source file path from a SCIP symbol string.
///
/// SCIP descriptor tokens look like `src/main.rs/main().`; the path is every
/// `/`-separated segment up to the first one that looks like a source file.
fn file_path_from_symbol(raw_symbol: &str) -> Option<String> {
    for token in raw_symbol.split_whitespace() {
        if !token.contains('/') {
            continue;
        }
        let segments: Vec<&str> = token.split('/').collect();
        for (index, segment) in segments.iter().enumerate() {
            if is_source_file_segment(segment) {
                return Some(segments[..=index].join("/"));
            }
        }
    }
    None
}

fn is_source_file_segment(segment: &str) -> bool {
    let Some((stem, extension)) = segment.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || extension.is_empty() {
        return false;
    }
    if extension.contains(['(', ')', '#', ':']) {
        return false;
    }
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "cs"
            | "rb"
            | "php"
            | "scala"
            | "sc"
            | "sql"
            | "md"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "css"
            | "html"
            | "vue"
            | "svelte"
    )
}

fn occurrence_range(occurrence: &Value) -> Option<(u32, u32)> {
    let range = occurrence.get("range")?.as_array()?;
    let start = range.first()?.as_u64()?;
    let end = range.get(2).and_then(Value::as_u64).unwrap_or(start);
    Some((
        u32::try_from(start).ok()?.saturating_add(1),
        u32::try_from(end).ok()?.saturating_add(1),
    ))
}

fn occurrence_range_end_line(occurrence: &Value) -> Option<u32> {
    occurrence_range(occurrence).map(|(_, end)| end)
}

fn symbol_kind(declared: Option<&str>, raw_symbol: &str) -> Option<NodeKind> {
    let declared = declared.unwrap_or_default().to_ascii_lowercase();
    let kind = match declared.as_str() {
        "function" | "constructor" | "getter" | "setter" | "macro" => NodeKind::Function,
        "method" => NodeKind::Method,
        "struct" | "type" | "typealias" => NodeKind::Struct,
        "class" => NodeKind::Class,
        "interface" => NodeKind::Interface,
        "trait" => NodeKind::Trait,
        "enum" | "enummember" => NodeKind::Enum,
        "constant" => NodeKind::Constant,
        "variable" | "field" | "property" | "parameter" | "term" => NodeKind::Variable,
        "module" | "namespace" => NodeKind::Module,
        "package" => NodeKind::Package,
        _ => return descriptor_kind(raw_symbol),
    };
    Some(kind)
}

fn descriptor_kind(raw_symbol: &str) -> Option<NodeKind> {
    if raw_symbol.ends_with("().") || raw_symbol.ends_with(")") {
        Some(NodeKind::Function)
    } else if raw_symbol.ends_with('#') {
        Some(NodeKind::Struct)
    } else if raw_symbol.ends_with('.') {
        Some(NodeKind::Variable)
    } else {
        None
    }
}

fn kind_token(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::File => "file",
        NodeKind::Package => "package",
        NodeKind::Module => "module",
        NodeKind::Import => "import",
        NodeKind::Class => "class",
        NodeKind::Interface => "interface",
        NodeKind::Struct => "struct",
        NodeKind::Enum => "enum",
        NodeKind::Function => "function",
        NodeKind::Method => "method",
        NodeKind::Variable => "variable",
        NodeKind::Constant => "constant",
        NodeKind::Trait => "trait",
        NodeKind::Test => "test",
    }
}

fn fallback_name(raw_symbol: &str) -> String {
    let tail = raw_symbol
        .rsplit('/')
        .next()
        .unwrap_or(raw_symbol)
        .trim_end_matches(['.', '#', ':']);
    let tail = tail.split('(').next().unwrap_or(tail);
    let tail = tail.trim_end_matches(['.', '#', ':']);
    sanitize_model_text(tail, 200)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_index() -> Value {
        serde_json::json!({
            "metadata": { "version": "0.3.0" },
            "documents": [{
                "language": "rust",
                "relative_path": "src/main.rs",
                "occurrences": [
                    { "range": [2, 0, 2, 9], "symbol": "test 0.1 src/main.rs/main().", "symbol_roles": 1 },
                    { "range": [6, 4, 6, 10], "symbol": "test 0.1 src/main.rs/Config#", "symbol_roles": 1 },
                    { "range": [3, 4, 3, 10], "symbol": "test 0.1 src/lib.rs/helper().", "symbol_roles": 0 }
                ],
                "symbols": [
                    { "symbol": "test 0.1 src/main.rs/main().", "display_name": "main", "kind": "Function" },
                    { "symbol": "test 0.1 src/main.rs/Config#", "display_name": "Config", "kind": "Struct" },
                    { "symbol": "test 0.1 src/lib.rs/helper().", "display_name": "helper", "kind": "Function" }
                ]
            }]
        })
    }

    #[test]
    fn converts_definitions_and_references_deterministically() {
        let parsed = convert_document(&fixture_index(), "src/main.rs", "hash-scip", "scip", 120)
            .expect("fixture converts");

        assert_eq!(parsed.hash, "hash-scip");
        assert!(parsed.nodes.iter().any(|node| {
            node.qualified_name == "src/main.rs::function::main"
                && node.kind == NodeKind::Function
                && node.line_start == 3
        }));
        assert!(parsed.nodes.iter().any(|node| {
            node.qualified_name == "src/main.rs::struct::Config" && node.line_start == 7
        }));
        assert!(parsed.edges.iter().any(|edge| {
            edge.kind == EdgeKind::References
                && edge.target_qn == "src/lib.rs::function::helper"
                && edge.line == Some(4)
        }));
        assert!(!parsed.nodes.iter().any(|node| node.name == "helper"));
    }

    #[test]
    fn recovers_owner_path_from_scip_symbol() {
        assert_eq!(
            file_path_from_symbol("test 0.1 src/lib.rs/helper().").as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            file_path_from_symbol("test 0.1 src/main.rs/Config#configure().").as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(file_path_from_symbol("test 0.1 helper()."), None);
    }

    #[test]
    fn missing_document_is_an_error() {
        let error = convert_document(&fixture_index(), "src/other.rs", "hash", "scip", 1)
            .expect_err("missing document");
        assert!(error.contains("no document"));
    }

    #[test]
    fn unknown_kinds_are_skipped() {
        let index = serde_json::json!({
            "documents": [{
                "relative_path": "src/main.rs",
                "occurrences": [
                    { "range": [0, 0, 0, 1], "symbol": "test 0.1 src/main.rs/thing:", "symbol_roles": 1 }
                ],
                "symbols": [
                    { "symbol": "test 0.1 src/main.rs/thing:", "display_name": "thing", "kind": "UnknownKind" }
                ]
            }]
        });
        let parsed = convert_document(&index, "src/main.rs", "hash", "scip", 1).unwrap();
        assert_eq!(parsed.nodes.len(), 1, "only the file node remains");
        assert!(parsed.edges.is_empty());
    }
}
