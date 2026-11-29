use super::*;

pub(super) fn emit_package(
    root: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) -> Option<String> {
    let mut cursor = root.walk();
    let package = root
        .named_children(&mut cursor)
        .find(|child| facts.packages.contains(&node_key(*child)))?;
    let name = child_name_or_text(package, ctx.source, &["scoped_identifier", "identifier"])?;
    let qn = format!("{}::package::{}", ctx.rel_path, name);
    let line = start_line(package);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Package,
        name,
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: line,
        line_end: end_line(package),
        language: "java".to_owned(),
        parent_name: Some(ctx.rel_path.to_owned()),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    });
    edges.push(contains_edge(ctx.rel_path, &qn, ctx.rel_path, line));
    Some(qn)
}

pub(super) fn java_type_bases(node: TsNode<'_>, source: &[u8]) -> Vec<(String, String)> {
    let mut bases: Vec<(String, String)> = Vec::new();
    let mut push = |name: String, kind: &str| {
        if name.is_empty() || bases.iter().any(|(existing, _)| existing == &name) {
            return;
        }
        bases.push((name, kind.to_owned()));
    };

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "superclass" => {
                let text = node_text(child, source)
                    .trim()
                    .trim_start_matches("extends")
                    .trim()
                    .split('<')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                push(text, "extends");
            }
            "super_interfaces" => {
                let mut names = Vec::new();
                collect_java_types(child, source, &mut names);
                for name in names {
                    push(name, "implements");
                }
            }
            "extends_interfaces" => {
                let mut names = Vec::new();
                collect_java_types(child, source, &mut names);
                for name in names {
                    push(name, "extends");
                }
            }
            _ => {}
        }
    }
    bases
}

pub(super) fn collect_java_types(node: TsNode<'_>, source: &[u8], names: &mut Vec<String>) {
    match node.kind() {
        "type_identifier" | "scoped_type_identifier" | "generic_type" => {
            let name = node_text(node, source)
                .split('<')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_java_types(child, source, names);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_import(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    import_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let full = node_text(node, ctx.source)
        .trim()
        .trim_start_matches("import")
        .trim()
        .trim_start_matches("static")
        .trim()
        .trim_end_matches(';')
        .trim();
    if full.is_empty() {
        return;
    }
    let static_import = node_text(node, ctx.source).contains("import static");
    let wildcard = full.ends_with(".*");
    let (source, bindings) = if wildcard {
        (
            full.trim_end_matches(".*").to_owned(),
            serde_json::json!([{"local": "*", "imported": serde_json::Value::Null, "kind": "wildcard"}]),
        )
    } else {
        let local = full.rsplit('.').next().unwrap_or(full);
        let source = if static_import {
            full.rsplit_once('.')
                .map(|(owner, _)| owner)
                .unwrap_or(full)
        } else {
            full
        };
        (
            source.to_owned(),
            serde_json::json!([{"local": local, "imported": local, "kind": "from"}]),
        )
    };
    *import_index += 1;
    let qn = format!("{}::import::java:{}", ctx.rel_path, *import_index);
    let line = start_line(node);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Import,
        name: full.to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: line,
        line_end: end_line(node),
        language: "java".to_owned(),
        parent_name: Some(parent_qn.to_owned()),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::json!({
            "imported": full,
            "source": source,
            "bindings": bindings,
        }),
        repo_provenance: None,
    });
    edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
    edges.push(tier_edge(
        EdgeKind::Imports,
        parent_qn,
        &qn,
        ctx.rel_path,
        line,
        "explicit_import",
    ));
}

pub(super) fn emit_annotations(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    owner_qn: &str,
    annotation_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "modifiers" {
            emit_annotations(child, ctx, owner_qn, annotation_index, nodes, edges);
            continue;
        }
        if child.kind() != "annotation" && child.kind() != "marker_annotation" {
            continue;
        }
        let Some(name) =
            child_name_or_text(child, ctx.source, &["identifier", "scoped_identifier"])
        else {
            continue;
        };
        *annotation_index += 1;
        let qn = format!(
            "{}::annotation::{}#{}",
            ctx.rel_path, owner_qn, *annotation_index
        );
        let line = start_line(child);
        nodes.push(Node {
            id: NodeId::UNSET,
            kind: NodeKind::Variable,
            name: name.clone(),
            qualified_name: qn.clone(),
            file_path: ctx.rel_path.to_owned(),
            line_start: line,
            line_end: end_line(child),
            language: "java".to_owned(),
            parent_name: Some(owner_qn.to_owned()),
            params: None,
            return_type: None,
            modifiers: Some("annotation".to_owned()),
            is_test: false,
            file_hash: ctx.file_hash.to_owned(),
            extra_json: serde_json::json!({ "kind": "annotation" }),
            repo_provenance: None,
        });
        edges.push(contains_edge(owner_qn, &qn, ctx.rel_path, line));
    }
}

/// Modifier text (`public static final ...`) of a declaration, if any.
pub(super) fn child_name_or_text(
    node: TsNode<'_>,
    source: &[u8],
    kinds: &[&str],
) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            return Some(node_text(child, source).to_owned());
        }
    }
    None
}
