//! Python import-node emission shared by the parser walk.

use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind};
use tree_sitter::Node as TsNode;

use crate::ast_helpers::{end_line, start_line};
use crate::traits::ParseContext;

pub(crate) fn import_binding_json(local: &str, imported: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "local": local,
        "imported": imported,
        "kind": kind,
    })
}

pub(crate) fn last_python_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

pub(crate) fn import_from_relative_level(statement: &str) -> usize {
    let trimmed = statement.trim();
    let Some(rest) = trimmed.strip_prefix("from") else {
        return 0;
    };
    rest.trim_start()
        .chars()
        .take_while(|ch| *ch == '.')
        .count()
}

pub(crate) fn emit_import(
    ctx: &ParseContext<'_>,
    module_name: &str,
    bindings: Vec<serde_json::Value>,
    relative_level: Option<usize>,
    anchor: TsNode<'_>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let qn = format!("{}::import::{}", ctx.rel_path, module_name);
    if let Some(existing) = nodes
        .iter_mut()
        .find(|existing| existing.qualified_name == qn)
    {
        if let Some(array) = existing
            .extra_json
            .get_mut("bindings")
            .and_then(|value| value.as_array_mut())
        {
            for binding in bindings {
                let local = binding.get("local").cloned();
                let duplicate = array
                    .iter()
                    .any(|entry| entry.get("local") == local.as_ref());
                if !duplicate {
                    array.push(binding);
                }
            }
        }
        return;
    }
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Import,
        name: module_name.to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: start_line(anchor),
        line_end: end_line(anchor),
        language: "python".to_owned(),
        parent_name: Some(ctx.rel_path.to_owned()),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::json!({
            "source": module_name,
            "bindings": bindings,
            "relative_level": relative_level.unwrap_or(0),
        }),
        repo_provenance: None,
    });
    edges.push(Edge {
        id: 0,
        kind: EdgeKind::Imports,
        source_qn: ctx.rel_path.to_owned(),
        target_qn: qn,
        file_path: ctx.rel_path.to_owned(),
        line: Some(start_line(anchor)),
        confidence: 1.0,
        confidence_tier: Some("definite".to_owned()),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    });
}
