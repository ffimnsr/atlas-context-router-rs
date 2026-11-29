//! Rationale capture post-pass shared by every language parser.
//!
//! The pass reads source lines, never a second parse. Comments that explain
//! intent (`NOTE:`, `WHY:`, `HACK:`, `RATIONALE:`) and doc comments attached to
//! a declaration are stored on the owning node as
//! `extra_json.rationale: [{ line, kind, text }]`. Text is redacted before the
//! 300-character cap so truncation can never cut a secret in half.
//!
//! Auto-generated files are skipped entirely for docstring-as-rationale; their
//! comments are boilerplate, not decisions.

use atlas_core::{NodeKind, model::ParsedFile, redact_secrets_before_truncate};
use serde_json::{Value, json};

const MAX_ENTRIES_PER_NODE: usize = 8;
const MAX_COMMENT_LINES: usize = 16;
const MAX_TEXT_CHARS: usize = 300;

/// Attach captured rationale to every applicable node in `file`.
pub fn attach_rationale(file: &mut ParsedFile, source: &[u8]) {
    attach_rationale_from_source(file, source);
}

/// Dispatch to the per-language rationale module, falling back to the shared
/// scanner for languages without a dedicated module.
pub(crate) fn attach_for_language(file: &mut ParsedFile, source: &[u8]) {
    match file.language.as_deref() {
        Some("rust") => super::rust::rationale::attach(file, source),
        Some("python") => super::python::rationale::attach(file, source),
        Some("javascript" | "typescript") => super::javascript::rationale::attach(file, source),
        Some("go") => super::go::rationale::attach(file, source),
        _ => attach_rationale(file, source),
    }
}

fn attach_rationale_from_source(file: &mut ParsedFile, source: &[u8]) {
    if is_generated(source) {
        return;
    }
    let text = String::from_utf8_lossy(source);
    let lines: Vec<&str> = text.lines().collect();
    let language = file.language.clone().unwrap_or_default();
    for node in &mut file.nodes {
        if matches!(node.kind, NodeKind::Import | NodeKind::Package) {
            continue;
        }
        let mut entries = Vec::new();
        if node.kind == NodeKind::File {
            collect_leading(&lines, 2, &mut entries);
        } else {
            collect_preceding(&lines, node.line_start, &mut entries);
            if entries.is_empty()
                && matches!(language.as_str(), "python" | "javascript" | "typescript")
            {
                collect_docstring(&lines, node.line_start, node.line_end, &mut entries);
            }
        }
        if entries.is_empty() {
            continue;
        }
        let rationale: Vec<Value> = entries
            .into_iter()
            .take(MAX_ENTRIES_PER_NODE)
            .map(|entry| {
                json!({
                    "line": entry.line,
                    "kind": entry.kind,
                    "text": redact_secrets_before_truncate(&entry.text, MAX_TEXT_CHARS),
                })
            })
            .collect();
        if !rationale.is_empty() {
            if let Some(extra) = node.extra_json.as_object_mut() {
                extra.insert("rationale".to_owned(), Value::Array(rationale));
            } else {
                let mut extra = serde_json::Map::new();
                extra.insert("rationale".to_owned(), Value::Array(rationale));
                node.extra_json = Value::Object(extra);
            }
        }
    }
}

struct Entry {
    line: u32,
    kind: &'static str,
    text: String,
}

fn collect_leading(lines: &[&str], start_line: u32, entries: &mut Vec<Entry>) {
    for (index, line) in lines.iter().enumerate().take(MAX_COMMENT_LINES) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((kind, text)) = parse_comment(trimmed, &["//!", "///", "#", "//"]) {
            entries.push(Entry {
                line: start_line + index as u32,
                kind,
                text,
            });
            continue;
        }
        break;
    }
}

fn collect_preceding(lines: &[&str], node_line: u32, entries: &mut Vec<Entry>) {
    if node_line <= 1 {
        return;
    }
    let node_index = node_line.saturating_sub(1) as usize;
    let mut collected: Vec<Entry> = Vec::new();
    let mut index = node_index.min(lines.len());
    let mut inspected = 0usize;
    while index > 0 && inspected < MAX_COMMENT_LINES {
        index -= 1;
        inspected += 1;
        let trimmed = lines[index].trim();
        if trimmed.is_empty() {
            break;
        }
        let Some((kind, text)) = parse_comment(trimmed, &["///", "//!", "/**", "*", "//", "#"])
        else {
            break;
        };
        collected.push(Entry {
            line: (index + 1) as u32,
            kind,
            text,
        });
    }
    collected.reverse();
    entries.extend(collected);
}

fn collect_docstring(lines: &[&str], line_start: u32, line_end: u32, entries: &mut Vec<Entry>) {
    let start = line_start.saturating_sub(1) as usize;
    let end = (line_end as usize).min(lines.len());
    if start >= end {
        return;
    }
    let Some((open_line, quote)) =
        lines[start..end]
            .iter()
            .enumerate()
            .find_map(|(offset, line)| {
                let trimmed = line.trim();
                let quote = if trimmed.starts_with("\"\"\"") {
                    "\"\"\""
                } else if trimmed.starts_with("'''") {
                    "'''"
                } else {
                    return None;
                };
                Some((start + offset, quote))
            })
    else {
        return;
    };
    let mut text = String::new();
    for (offset, line) in lines[open_line..end].iter().enumerate() {
        let trimmed = line.trim();
        let body = if offset == 0 {
            let body = trimmed.trim_start_matches(quote);
            body.strip_suffix(quote).unwrap_or(body)
        } else if let Some(body) = trimmed.strip_suffix(quote) {
            body
        } else {
            trimmed
        };
        if !body.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(body);
        }
        if offset > 0 && trimmed.ends_with(quote) {
            break;
        }
    }
    if !text.trim().is_empty() {
        entries.push(Entry {
            line: (open_line + 1) as u32,
            kind: "doc",
            text: text.trim().to_owned(),
        });
    }
}

fn parse_comment(trimmed: &str, prefixes: &[&str]) -> Option<(&'static str, String)> {
    let (prefix, rest) = prefixes
        .iter()
        .find_map(|prefix| trimmed.strip_prefix(prefix).map(|rest| (*prefix, rest)))?;
    let rest = rest.trim_start_matches('/').trim_start_matches('*').trim();
    let upper = rest.to_ascii_uppercase();
    let kind = if upper.starts_with("NOTE:") {
        "note"
    } else if upper.starts_with("WHY:") {
        "why"
    } else if upper.starts_with("HACK:") {
        "hack"
    } else if upper.starts_with("RATIONALE:") {
        "rationale"
    } else if matches!(prefix, "///" | "//!" | "/**" | "*") {
        "doc"
    } else {
        return None;
    };
    let text = rest
        .split_once(':')
        .map(|(_, body)| body.trim())
        .unwrap_or(rest);
    (!text.is_empty()).then(|| (kind, text.to_owned()))
}

fn is_generated(source: &[u8]) -> bool {
    let text = String::from_utf8_lossy(source);
    [
        "DO NOT EDIT",
        "@generated",
        "Code generated by",
        "Generated by the protocol buffer compiler",
        "This file was generated",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atlas_core::NodeId;

    fn node(kind: NodeKind, qn: &str, line_start: u32, line_end: u32) -> atlas_core::Node {
        atlas_core::Node {
            id: NodeId::UNSET,
            kind,
            name: qn.rsplit("::").next().unwrap_or(qn).to_owned(),
            qualified_name: qn.to_owned(),
            file_path: "src/lib.rs".to_owned(),
            line_start,
            line_end,
            language: "rust".to_owned(),
            parent_name: None,
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: "h".to_owned(),
            extra_json: Value::Null,
            repo_provenance: None,
        }
    }

    fn parsed(nodes: Vec<atlas_core::Node>) -> ParsedFile {
        ParsedFile {
            path: "src/lib.rs".to_owned(),
            language: Some("rust".to_owned()),
            hash: "h".to_owned(),
            size: None,
            nodes,
            edges: Vec::new(),
        }
    }

    #[test]
    fn language_dispatch_reaches_per_language_modules() {
        let rust_source = b"// WHY: rust adapter\nfn load() {}\n";
        let mut rust_file = parsed(vec![node(NodeKind::Function, "src/lib.rs::fn::load", 2, 2)]);
        attach_for_language(&mut rust_file, rust_source);
        assert_eq!(rust_file.nodes[0].extra_json["rationale"][0]["kind"], "why");

        let python_source = b"def load():\n    \"\"\"Python adapter docstring.\"\"\"\n    pass\n";
        let mut python_file = parsed(vec![node(NodeKind::Function, "src/lib.py::fn::load", 1, 3)]);
        python_file.language = Some("python".to_owned());
        attach_for_language(&mut python_file, python_source);
        assert_eq!(
            python_file.nodes[0].extra_json["rationale"][0]["kind"],
            "doc"
        );
    }

    #[test]
    fn captures_preceding_markers_and_doc_comments() {
        let source =
            b"// NOTE: cache is invalidated by writers\n// WHY: readers use WAL\nfn load() {}\n";
        let mut file = parsed(vec![node(NodeKind::Function, "src/lib.rs::fn::load", 3, 3)]);
        attach_rationale_from_source(&mut file, source);
        let rationale = file.nodes[0].extra_json["rationale"].as_array().unwrap();
        assert_eq!(rationale.len(), 2);
        assert_eq!(rationale[0]["kind"], "note");
        assert_eq!(rationale[1]["kind"], "why");
        assert_eq!(rationale[0]["line"], 1);
    }

    #[test]
    fn captures_python_docstrings() {
        let source = b"def load():\n    \"\"\"Load config lazily.\n\n    Second line.\n    \"\"\"\n    pass\n";
        let mut file = parsed(vec![node(NodeKind::Function, "src/lib.rs::fn::load", 1, 6)]);
        file.language = Some("python".to_owned());
        attach_rationale_from_source(&mut file, source);
        let rationale = file.nodes[0].extra_json["rationale"].as_array().unwrap();
        assert_eq!(rationale[0]["kind"], "doc");
        assert!(
            rationale[0]["text"]
                .as_str()
                .unwrap()
                .contains("Load config")
        );
    }

    #[test]
    fn skips_generated_files() {
        let source = b"// DO NOT EDIT\n// NOTE: generated\nfn load() {}\n";
        let mut file = parsed(vec![node(NodeKind::Function, "src/lib.rs::fn::load", 3, 3)]);
        attach_rationale_from_source(&mut file, source);
        assert!(file.nodes[0].extra_json.get("rationale").is_none());
    }

    #[test]
    fn redacts_before_truncating() {
        let source = "// NOTE: token=sk-abcdefghijklmnop\nfn load() {}\n".to_string();
        let mut file = parsed(vec![node(NodeKind::Function, "src/lib.rs::fn::load", 2, 2)]);
        attach_rationale_from_source(&mut file, source.as_bytes());
        let text = file.nodes[0].extra_json["rationale"][0]["text"]
            .as_str()
            .unwrap();
        assert!(!text.contains("sk-abcdefgh"));
        assert!(text.contains("[redacted]"));
    }
}
