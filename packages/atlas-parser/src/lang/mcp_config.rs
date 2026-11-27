//! MCP server config ingestion.
//!
//! Recognized by exact basename: `.mcp.json`, `claude_desktop_config.json`,
//! `mcp.json`, `mcp_servers.json`. Env var **values are never read** — only key
//! names become nodes. Server args are not persisted.

use std::collections::BTreeSet;

use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile, sanitize_model_text};
use serde_json::Value;

use crate::ast_helpers::file_node;
use crate::lang::common::contains_edge;
use crate::traits::{LangParser, ParseContext};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const SERVER_BASENAMES: &[&str] = &[
    ".mcp.json",
    "claude_desktop_config.json",
    "mcp.json",
    "mcp_servers.json",
];

pub struct McpConfigParser;

/// Bump when MCP config extraction rules change; reason: initial revision.
pub const EXTRACTOR_REVISION: u32 = 1;

impl LangParser for McpConfigParser {
    fn language_name(&self) -> std::borrow::Cow<'static, str> {
        "mcp_config".into()
    }

    fn supports(&self, path: &str) -> bool {
        SERVER_BASENAMES
            .iter()
            .any(|basename| path == *basename || path.ends_with(&format!("/{basename}")))
    }

    fn parse(&self, ctx: &ParseContext<'_>) -> (ParsedFile, Option<tree_sitter::Tree>) {
        let line_count = ctx.source.iter().filter(|&&b| b == b'\n').count() as u32 + 1;
        let mut nodes = vec![file_node(
            ctx.rel_path,
            ctx.file_hash,
            line_count,
            "mcp_config",
        )];
        let mut edges = Vec::new();

        if ctx.source.len() <= MAX_CONFIG_BYTES
            && let Ok(root) = serde_json::from_slice::<Value>(ctx.source)
        {
            emit_servers(ctx, &root, &mut nodes, &mut edges);
        }

        (
            ParsedFile {
                path: ctx.rel_path.to_owned(),
                language: Some("mcp_config".to_owned()),
                hash: ctx.file_hash.to_owned(),
                size: Some(ctx.source.len() as i64),
                nodes,
                edges,
            },
            None,
        )
    }
}

fn emit_servers(
    ctx: &ParseContext<'_>,
    root: &Value,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let Some(servers) = root
        .get("mcpServers")
        .or_else(|| root.get("mcp_servers"))
        .or_else(|| root.get("servers"))
        .or_else(|| root.as_object().map(|_| root))
        .and_then(Value::as_object)
    else {
        return;
    };
    let mut commands: BTreeSet<String> = BTreeSet::new();
    let mut packages: BTreeSet<String> = BTreeSet::new();
    let mut env_names: BTreeSet<String> = BTreeSet::new();

    for (server_name, config) in servers {
        let Some(config) = config.as_object() else {
            continue;
        };
        if !looks_like_server(config) {
            continue;
        }
        let label = sanitize_model_text(server_name, 120);
        let server_qn = format!("{}::mcp_server::{}", ctx.rel_path, slug(&label));
        let transport = config
            .get("type")
            .or_else(|| config.get("transport"))
            .and_then(Value::as_str)
            .map(|value| sanitize_model_text(value, 40))
            .unwrap_or_else(|| {
                if config.contains_key("url") {
                    "http".to_owned()
                } else {
                    "stdio".to_owned()
                }
            });
        nodes.push(Node {
            id: NodeId::UNSET,
            kind: NodeKind::Module,
            name: label.clone(),
            qualified_name: server_qn.clone(),
            file_path: ctx.rel_path.to_owned(),
            line_start: 1,
            line_end: 1,
            language: "mcp_config".to_owned(),
            parent_name: Some(ctx.rel_path.to_owned()),
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: ctx.file_hash.to_owned(),
            extra_json: serde_json::json!({
                "kind": "mcp_server",
                "transport": transport,
            }),
            repo_provenance: None,
        });
        edges.push(contains_edge(ctx.rel_path, &server_qn, ctx.rel_path, 1));

        if let Some(command) = config.get("command").and_then(Value::as_str) {
            let command = command.rsplit('/').next().unwrap_or(command);
            let command = sanitize_model_text(command, 120);
            if !command.is_empty() && commands.insert(command.clone()) {
                let qn = format!("mcp::command::{}", command);
                nodes.push(global_node(
                    NodeKind::Import,
                    &command,
                    &qn,
                    ctx,
                    "mcp_command",
                ));
            }
            if commands.contains(&command) {
                edges.push(reference_edge(
                    &server_qn,
                    &format!("mcp::command::{}", command),
                    ctx.rel_path,
                    1,
                    "definite",
                ));
            }
            if let Some(arguments) = config.get("args").and_then(Value::as_array) {
                for argument in arguments {
                    let Some(argument) = argument.as_str() else {
                        continue;
                    };
                    let package = sanitize_model_text(argument, 160);
                    if !looks_like_package(&package) {
                        continue;
                    }
                    let qn = format!("mcp::package::{}", package);
                    if packages.insert(package.clone()) {
                        nodes.push(global_node(
                            NodeKind::Package,
                            &package,
                            &qn,
                            ctx,
                            "mcp_package",
                        ));
                    }
                    edges.push(reference_edge(&server_qn, &qn, ctx.rel_path, 1, "definite"));
                }
            }
        }

        if let Some(env) = config.get("env").and_then(Value::as_object) {
            for key in env.keys() {
                let key = sanitize_model_text(key, 120);
                if key.is_empty() {
                    continue;
                }
                let qn = format!("mcp::env::{}", key);
                if env_names.insert(key.clone()) {
                    nodes.push(global_node(NodeKind::Constant, &key, &qn, ctx, "env_var"));
                }
                let mut edge = reference_edge(&server_qn, &qn, ctx.rel_path, 1, "mcp_env");
                edge.extra_json = serde_json::json!({ "relation": "requires_env" });
                edges.push(edge);
            }
        }
    }
}

fn looks_like_server(config: &serde_json::Map<String, Value>) -> bool {
    config.contains_key("command")
        || config.contains_key("url")
        || config.contains_key("transport")
        || config.contains_key("type")
}

fn looks_like_package(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('/')
        && value
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '@' | '/' | '.' | '_' | '-'))
}

fn global_node(kind: NodeKind, name: &str, qn: &str, ctx: &ParseContext<'_>, marker: &str) -> Node {
    Node {
        id: NodeId::UNSET,
        kind,
        name: name.to_owned(),
        qualified_name: qn.to_owned(),
        file_path: ctx.rel_path.to_owned(),
        line_start: 1,
        line_end: 1,
        language: "mcp_config".to_owned(),
        parent_name: None,
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::json!({ "kind": marker }),
        repo_provenance: None,
    }
}

fn reference_edge(
    source_qn: &str,
    target_qn: &str,
    file_path: &str,
    line: u32,
    tier: &str,
) -> Edge {
    Edge {
        id: 0,
        kind: EdgeKind::References,
        source_qn: source_qn.to_owned(),
        target_qn: target_qn.to_owned(),
        file_path: file_path.to_owned(),
        line: Some(line),
        confidence: 1.0,
        confidence_tier: Some(tier.to_owned()),
        extra_json: Value::Null,
        repo_provenance: None,
    }
}

fn slug(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(path: &str, source: &str) -> ParsedFile {
        let (file, _) = McpConfigParser.parse(&ParseContext {
            rel_path: path,
            file_hash: "hash",
            source: source.as_bytes(),
            old_tree: None,
        });
        file
    }

    #[test]
    fn supports_exact_basenames_only() {
        for path in SERVER_BASENAMES {
            assert!(McpConfigParser.supports(path), "{path}");
            assert!(
                McpConfigParser.supports(&format!("nested/{path}")),
                "{path}"
            );
        }
        assert!(!McpConfigParser.supports("config/other.json"));
    }

    #[test]
    fn emits_server_command_package_and_env_nodes_without_values() {
        let file = parse(
            ".mcp.json",
            r#"{
              "mcpServers": {
                "atlas": {
                  "command": "npx",
                  "args": ["-y", "@atlas/mcp-server"],
                  "env": {"ATLAS_DB": "postgres://user:secret@host/db"}
                }
              }
            }"#,
        );
        assert!(
            file.nodes
                .iter()
                .any(|node| node.qualified_name.ends_with("::mcp_server::atlas"))
        );
        assert!(
            file.nodes
                .iter()
                .any(|node| node.qualified_name == "mcp::command::npx")
        );
        assert!(
            file.nodes
                .iter()
                .any(|node| node.qualified_name == "mcp::package::@atlas/mcp-server")
        );
        assert!(
            file.nodes
                .iter()
                .any(|node| node.qualified_name == "mcp::env::ATLAS_DB")
        );
        assert!(
            !serde_json::to_string(&file.nodes)
                .unwrap()
                .contains("postgres://user:secret")
        );
        assert!(
            serde_json::to_string(&file.nodes)
                .unwrap()
                .contains("ATLAS_DB")
        );
        assert!(file.edges.iter().any(|edge| {
            edge.extra_json["relation"] == "requires_env"
                && edge.confidence_tier.as_deref() == Some("mcp_env")
        }));
    }

    #[test]
    fn shared_package_and_env_share_global_nodes() {
        let first = parse(
            "a/mcp.json",
            r#"{"mcpServers":{"one":{"command":"npx","args":["@atlas/mcp"],"env":{"TOKEN":"x"}}}}"#,
        );
        let second = parse(
            "b/mcp.json",
            r#"{"mcpServers":{"two":{"command":"npx","args":["@atlas/mcp"],"env":{"TOKEN":"y"}}}}"#,
        );
        let shared_package = second
            .nodes
            .iter()
            .find(|node| node.qualified_name == "mcp::package::@atlas/mcp")
            .unwrap();
        assert_eq!(shared_package.qualified_name, "mcp::package::@atlas/mcp");
        assert!(
            first
                .nodes
                .iter()
                .any(|node| node.qualified_name == shared_package.qualified_name)
        );
        assert!(
            second
                .nodes
                .iter()
                .any(|node| node.qualified_name == "mcp::env::TOKEN")
        );
    }

    #[test]
    fn oversize_and_malformed_inputs_return_file_node_without_panic() {
        let malformed = parse("mcp.json", "{not json");
        assert_eq!(malformed.nodes.len(), 1);
        assert_eq!(malformed.nodes[0].kind, NodeKind::File);

        let oversize = format!(
            "{{\"mcpServers\":{{\"x\":\"{}\"}}}}",
            "a".repeat(MAX_CONFIG_BYTES)
        );
        let file = parse(".mcp.json", &oversize);
        assert_eq!(file.nodes.len(), 1);
        assert_eq!(file.nodes[0].kind, NodeKind::File);
    }
}
