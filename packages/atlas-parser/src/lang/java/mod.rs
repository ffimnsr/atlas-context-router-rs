//! Java parser backed by `tree-sitter-java`.
//! Grammar source: `tree-sitter/tree-sitter-java`.

use std::collections::HashSet;

use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile};
use tree_sitter::Node as TsNode;

use crate::ast_helpers::{end_line, file_node, node_text, start_line};
use crate::lang::common::{contains_edge, tier_edge};
use crate::query_helpers::{compile_static_query, run_query};
use crate::traits::{LangParser, ParseContext};

// SQ1 migration checklist:
// - manual extraction below owns declaration walks, scope and qualified-name rules, import/reference detection,
//   call-edge heuristics, and source metadata attachment
// - keep public parser API, graph schema, and output contracts unchanged during query migration
// - move tree-sitter syntax matching only into shared @atlas.* query captures

const JAVA_QUERY: &str = include_str!("../../../queries/java.scm");

mod calls;

/// Bump when Java extraction rules change; reason: r7 captures interface
/// extends clauses, r6 owner-chain qualified names, field/constructor nodes,
/// and typed call-site metadata, r5 call metadata, r4 import bindings, r3
/// superclass names, r2 base types.
pub const EXTRACTOR_REVISION: u32 = 7;

pub struct JavaParser {
    language: tree_sitter::Language,
}

impl JavaParser {
    pub fn new(language: tree_sitter::Language) -> Self {
        Self { language }
    }
}

pub(crate) fn validate_query(language: &tree_sitter::Language) -> Result<(), String> {
    compile_static_query(language.clone(), "java", JAVA_QUERY).map(|_| ())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct JavaNodeKey {
    start_byte: usize,
    end_byte: usize,
}

#[derive(Debug, Default)]
struct JavaSyntaxFacts {
    packages: HashSet<JavaNodeKey>,
    imports: HashSet<JavaNodeKey>,
    classes: HashSet<JavaNodeKey>,
    interfaces: HashSet<JavaNodeKey>,
    enums: HashSet<JavaNodeKey>,
    annotation_types: HashSet<JavaNodeKey>,
    methods: HashSet<JavaNodeKey>,
    constructors: HashSet<JavaNodeKey>,
    fields: HashSet<JavaNodeKey>,
    calls: HashSet<JavaNodeKey>,
    creations: HashSet<JavaNodeKey>,
}

impl JavaSyntaxFacts {
    fn extract(
        root: TsNode<'_>,
        source: &[u8],
        language: &tree_sitter::Language,
    ) -> Result<Self, String> {
        let query = compile_static_query(language.clone(), "java", JAVA_QUERY)?;
        let matches = run_query(&query, root, source);
        let mut facts = Self::default();

        for group in matches {
            for capture in group.captures {
                let key = node_key(capture.node);
                match capture.name.as_str() {
                    "atlas.definition.module" => {
                        facts.packages.insert(key);
                    }
                    "atlas.import" => {
                        facts.imports.insert(key);
                    }
                    "atlas.definition.class" => {
                        facts.classes.insert(key);
                    }
                    "atlas.definition.interface" => {
                        if capture.node.kind() == "annotation_type_declaration" {
                            facts.annotation_types.insert(key);
                        } else {
                            facts.interfaces.insert(key);
                        }
                    }
                    "atlas.definition.enum" => {
                        facts.enums.insert(key);
                    }
                    "atlas.definition.method" => {
                        facts.methods.insert(key);
                    }
                    "atlas.definition.constructor" => {
                        facts.constructors.insert(key);
                    }
                    "atlas.definition.variable" => {
                        facts.fields.insert(key);
                    }
                    "atlas.call" => {
                        facts.calls.insert(key);
                    }
                    "atlas.call.constructor" => {
                        facts.creations.insert(key);
                    }
                    _ => {}
                }
            }
        }

        Ok(facts)
    }
}

impl LangParser for JavaParser {
    fn language_name(&self) -> std::borrow::Cow<'static, str> {
        "java".into()
    }

    fn supports(&self, path: &str) -> bool {
        path.ends_with(".java")
    }

    fn parse(&self, ctx: &ParseContext<'_>) -> (ParsedFile, Option<tree_sitter::Tree>) {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&self.language)
            .expect("tree-sitter-java grammar failed to load");

        let tree = crate::parse_runtime::parse_tree(&mut parser, ctx.source, ctx.old_tree);
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        let line_count = ctx.source.iter().filter(|&&b| b == b'\n').count() as u32 + 1;
        nodes.push(file_node(ctx.rel_path, ctx.file_hash, line_count, "java"));

        if let Some(ref tree) = tree {
            let root = tree.root_node();
            let facts = JavaSyntaxFacts::extract(root, ctx.source, &self.language)
                .unwrap_or_else(|err| panic!("java query extraction failed: {err}"));
            let package_qn = emit_package(root, ctx, &facts, &mut nodes, &mut edges);
            let parent_qn = package_qn.as_deref().unwrap_or(ctx.rel_path).to_owned();
            let mut import_index = 0usize;
            let mut annotation_index = 0usize;

            let mut cursor = root.walk();
            for child in root.named_children(&mut cursor) {
                visit_java_node(
                    child,
                    ctx,
                    &facts,
                    &parent_qn,
                    None,
                    &mut import_index,
                    &mut annotation_index,
                    &mut nodes,
                    &mut edges,
                );
            }

            let method_map = calls::local_type_index(ctx.rel_path, &nodes);
            let mut call_edges = Vec::new();
            calls::emit_call_edges(root, ctx, &method_map, &mut call_edges);
            edges.extend(call_edges);
        }

        (
            ParsedFile {
                path: ctx.rel_path.to_owned(),
                language: Some("java".to_owned()),
                hash: ctx.file_hash.to_owned(),
                size: Some(ctx.source.len() as i64),
                nodes,
                edges,
            },
            tree,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_java_node(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
    parent_qn: &str,
    type_path: Option<&str>,
    import_index: &mut usize,
    annotation_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let key = node_key(node);

    if facts.packages.contains(&key) {
        return;
    }
    if facts.imports.contains(&key) {
        emit_import(node, ctx, parent_qn, import_index, nodes, edges);
        return;
    }
    if facts.fields.contains(&key) {
        if let Some(owner_path) = type_path {
            emit_field(node, ctx, parent_qn, owner_path, nodes, edges);
        }
        return;
    }
    if facts.classes.contains(&key) {
        emit_type(
            node,
            ctx,
            facts,
            parent_qn,
            type_path,
            "class",
            NodeKind::Class,
            import_index,
            annotation_index,
            nodes,
            edges,
        );
        return;
    }
    if facts.interfaces.contains(&key) {
        emit_type(
            node,
            ctx,
            facts,
            parent_qn,
            type_path,
            "interface",
            NodeKind::Interface,
            import_index,
            annotation_index,
            nodes,
            edges,
        );
        return;
    }
    if facts.enums.contains(&key) {
        emit_type(
            node,
            ctx,
            facts,
            parent_qn,
            type_path,
            "enum",
            NodeKind::Enum,
            import_index,
            annotation_index,
            nodes,
            edges,
        );
        return;
    }
    if facts.annotation_types.contains(&key) {
        emit_type(
            node,
            ctx,
            facts,
            parent_qn,
            type_path,
            "annotation_type",
            NodeKind::Interface,
            import_index,
            annotation_index,
            nodes,
            edges,
        );
        return;
    }
    if facts.methods.contains(&key)
        && let Some(owner_path) = type_path
    {
        emit_method(
            node,
            ctx,
            parent_qn,
            owner_path,
            annotation_index,
            nodes,
            edges,
        );
        return;
    }
    if facts.constructors.contains(&key)
        && let Some(owner_path) = type_path
    {
        emit_constructor(node, ctx, parent_qn, owner_path, nodes, edges);
        return;
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        visit_java_node(
            child,
            ctx,
            facts,
            parent_qn,
            type_path,
            import_index,
            annotation_index,
            nodes,
            edges,
        );
    }
}

fn emit_package(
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

fn type_like_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
}

fn java_type_bases(node: TsNode<'_>, source: &[u8]) -> Vec<(String, String)> {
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

fn collect_java_types(node: TsNode<'_>, source: &[u8], names: &mut Vec<String>) {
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
fn emit_type(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
    parent_qn: &str,
    enclosing_type: Option<&str>,
    qn_prefix: &str,
    kind: NodeKind,
    import_index: &mut usize,
    annotation_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let Some(name) = node
        .child_by_field_name("name")
        .map(|name_node| node_text(name_node, ctx.source).to_owned())
    else {
        return;
    };
    // SCIP-derived answer keys qualify nested types by owner chain
    // (`Outer.Inner`), so QNs keep the same dotted path.
    let type_path = match enclosing_type {
        Some(owner) => format!("{owner}.{name}"),
        None => name.clone(),
    };
    let qn = format!("{}::{}::{}", ctx.rel_path, qn_prefix, type_path);
    let line = start_line(node);
    let bases = java_type_bases(node, ctx.source);
    let mut extra = serde_json::Value::Null;
    if !bases.is_empty() {
        extra = serde_json::json!({
            "bases": bases
                .iter()
                .map(|(base, kind)| serde_json::json!({ "name": base, "kind": kind }))
                .collect::<Vec<_>>(),
        });
    }
    nodes.push(Node {
        id: NodeId::UNSET,
        kind,
        name: name.clone(),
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
        extra_json: extra,
        repo_provenance: None,
    });
    edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
    for (base, kind) in &bases {
        if let Some(target) = resolve_same_file_type(nodes, &type_path, base) {
            edges.push(Edge {
                id: 0,
                kind: if kind == "implements" {
                    EdgeKind::Implements
                } else {
                    EdgeKind::Extends
                },
                source_qn: qn.clone(),
                target_qn: target.qualified_name.clone(),
                file_path: ctx.rel_path.to_owned(),
                line: Some(line),
                confidence: 1.0,
                confidence_tier: Some("heritage_same_file".to_owned()),
                extra_json: serde_json::json!({ "base": base }),
                repo_provenance: None,
            });
        }
    }
    emit_annotations(node, ctx, &qn, annotation_index, nodes, edges);

    if let Some(body) = node.child_by_field_name("body") {
        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            visit_java_node(
                child,
                ctx,
                facts,
                &qn,
                Some(&type_path),
                import_index,
                annotation_index,
                nodes,
                edges,
            );
        }
    }
}

/// Resolve a declared base type against already-emitted same-file types.
///
/// Nested bases prefer the enclosing type chain, and the type itself is never
/// a candidate (that was the source of self-loop heritage edges).
fn resolve_same_file_type<'a>(nodes: &'a [Node], owner_path: &str, base: &str) -> Option<&'a Node> {
    let base = base.trim();
    if base.is_empty() {
        return None;
    }
    let type_tail = |node: &Node| -> Option<String> {
        let (_, rest) = node.qualified_name.split_once("::")?;
        let (_, tail) = rest.split_once("::")?;
        Some(tail.to_owned())
    };
    let owner_parent = owner_path.rsplit_once('.').map(|(parent, _)| parent);
    let matches: Vec<&Node> = nodes
        .iter()
        .filter(|node| type_like_kind(node.kind))
        .filter(|node| type_tail(node).is_some_and(|tail| tail != owner_path))
        .filter(|node| {
            type_tail(node).is_some_and(|tail| tail == base || tail.ends_with(&format!(".{base}")))
        })
        .collect();
    if let Some(parent) = owner_parent {
        let scoped: Vec<&Node> = matches
            .iter()
            .copied()
            .filter(|node| {
                type_tail(node).is_some_and(|tail| tail.starts_with(&format!("{parent}.")))
            })
            .collect();
        if scoped.len() == 1 {
            return scoped.into_iter().next();
        }
        if !scoped.is_empty() {
            return None;
        }
    }
    if matches.len() == 1 {
        return matches.into_iter().next();
    }
    None
}

fn emit_method(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    owner_path: &str,
    annotation_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let Some(name) = node
        .child_by_field_name("name")
        .map(|name_node| node_text(name_node, ctx.source).to_owned())
    else {
        return;
    };
    let qn = format!("{}::method::{}.{}", ctx.rel_path, owner_path, name);
    let line = start_line(node);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Method,
        name,
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: line,
        line_end: end_line(node),
        language: "java".to_owned(),
        parent_name: Some(parent_qn.to_owned()),
        params: node
            .child_by_field_name("parameters")
            .map(|params| node_text(params, ctx.source).to_owned()),
        return_type: node
            .child_by_field_name("type")
            .map(|ret| node_text(ret, ctx.source).to_owned()),
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    });
    edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
    emit_annotations(node, ctx, &qn, annotation_index, nodes, edges);
}

fn emit_constructor(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    owner_path: &str,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let qn = format!("{}::method::{}.<init>", ctx.rel_path, owner_path);
    let line = start_line(node);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Method,
        name: "<init>".to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: line,
        line_end: end_line(node),
        language: "java".to_owned(),
        parent_name: Some(parent_qn.to_owned()),
        params: node
            .child_by_field_name("parameters")
            .map(|params| node_text(params, ctx.source).to_owned()),
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::json!({ "constructor": true }),
        repo_provenance: None,
    });
    edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
}

fn emit_field(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    owner_path: &str,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let declared_type = node
        .child_by_field_name("type")
        .map(|type_node| base_type_name(node_text(type_node, ctx.source)))
        .unwrap_or_default();
    let mut cursor = node.walk();
    for declarator in node.named_children(&mut cursor) {
        if declarator.kind() != "variable_declarator" {
            continue;
        }
        let Some(field_name) = declarator
            .child_by_field_name("name")
            .map(|name_node| node_text(name_node, ctx.source).to_owned())
        else {
            continue;
        };
        let qn = format!("{}::field::{}.{}", ctx.rel_path, owner_path, field_name);
        let line = start_line(declarator);
        nodes.push(Node {
            id: NodeId::UNSET,
            kind: NodeKind::Variable,
            name: field_name,
            qualified_name: qn.clone(),
            file_path: ctx.rel_path.to_owned(),
            line_start: line,
            line_end: end_line(declarator),
            language: "java".to_owned(),
            parent_name: Some(parent_qn.to_owned()),
            params: None,
            return_type: Some(declared_type.clone()),
            modifiers: None,
            is_test: false,
            file_hash: ctx.file_hash.to_owned(),
            extra_json: serde_json::json!({
                "kind": "field",
                "type": declared_type,
            }),
            repo_provenance: None,
        });
        edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
    }
}

/// Strip generics, array suffixes, annotations, and varargs from a declared
/// type so the receiver hint is a plain (possibly dotted) type name.
pub(super) fn base_type_name(text: &str) -> String {
    let mut cleaned = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => cleaned.push(ch),
            _ => {}
        }
    }
    let cleaned = cleaned
        .split('[')
        .next()
        .unwrap_or("")
        .replace("...", "")
        .replace("@", " ");
    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    tokens
        .last()
        .map(|token| {
            token
                .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '.')
                .to_owned()
        })
        .unwrap_or_default()
}

fn emit_import(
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

fn emit_annotations(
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

fn child_name_or_text(node: TsNode<'_>, source: &[u8], kinds: &[&str]) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            return Some(node_text(child, source).to_owned());
        }
    }
    None
}

fn node_key(node: TsNode<'_>) -> JavaNodeKey {
    JavaNodeKey {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> ParsedFile {
        let language: tree_sitter::Language = tree_sitter_java::LANGUAGE.into();
        let (pf, _) = JavaParser::new(language).parse(&ParseContext {
            rel_path: "src/Main.java",
            file_hash: "deadbeef",
            source: src.as_bytes(),
            old_tree: None,
        });
        pf
    }

    #[test]
    fn extracts_package_types_methods_imports_and_calls() {
        let pf = parse(
            "package demo.app;\nimport java.util.List;\n@Svc\nclass Main {\n  @Trace\n  void run() { helper(); }\n  void helper() {}\n}\ninterface Api { void ping(); }\nenum Mode { ON }\n",
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.qualified_name == "src/Main.java::package::demo.app")
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.qualified_name == "src/Main.java::class::Main")
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.qualified_name == "src/Main.java::interface::Api")
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.qualified_name == "src/Main.java::enum::Mode")
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.kind == NodeKind::Import && node.name == "java.util.List")
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| node.kind == NodeKind::Variable && node.name == "Svc")
        );
        assert!(pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls && edge.target_qn == "src/Main.java::method::Main.helper"
        }));
    }

    #[test]
    fn interface_extends_clauses_are_captured() {
        let pf = parse(
            "package demo;\ninterface A {}\ninterface B extends A {}\ninterface C extends A, B {}\n",
        );
        let bases = |name: &str| -> Vec<String> {
            pf.nodes
                .iter()
                .find(|node| node.name == name && node.kind == NodeKind::Interface)
                .and_then(|node| node.extra_json.get("bases"))
                .and_then(|value| value.as_array())
                .map(|bases| {
                    bases
                        .iter()
                        .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(bases("B"), vec!["A"]);
        assert_eq!(bases("C"), vec!["A", "B"]);
    }

    #[test]
    fn bundled_query_validates() {
        let language: tree_sitter::Language = tree_sitter_java::LANGUAGE.into();
        validate_query(&language).expect("java query should validate");
    }

    #[test]
    fn nested_types_use_owner_chain_qns_and_resolve_same_file_calls() {
        let pf = parse(
            "package demo;\nclass Outer {\n  static class Inner { void m() {} }\n  void run() { new Inner().m(); }\n}\n",
        );
        assert!(pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Class
                && node.qualified_name == "src/Main.java::class::Outer.Inner"
        }));
        assert!(pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Method
                && node.qualified_name == "src/Main.java::method::Outer.Inner.m"
        }));
        assert!(pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java::method::Outer.run"
                && edge.target_qn == "src/Main.java::class::Outer.Inner"
                && edge.confidence_tier.as_deref() == Some("same_file")
        }));
        assert!(pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java::method::Outer.run"
                && edge.target_qn == "src/Main.java::method::Outer.Inner.m"
        }));
    }

    #[test]
    fn fields_and_constructors_carry_receiver_metadata() {
        let pf = parse(
            "class A {\n  B b = new B();\n  A() { helper(); }\n  void helper() {}\n  void use(B p) { b.g(); p.g(); }\n}\nclass B { void g() {} }\n",
        );
        assert!(pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Variable
                && node.qualified_name == "src/Main.java::field::A.b"
                && node.extra_json.get("type").and_then(|v| v.as_str()) == Some("B")
        }));
        assert!(pf.nodes.iter().any(|node| {
            node.kind == NodeKind::Method
                && node.qualified_name == "src/Main.java::method::A.<init>"
        }));
        // Field initializer constructor call is attributed to the field.
        assert!(pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java::field::A.b"
                && edge.target_qn == "src/Main.java::class::B"
        }));
        // Constructor body call is attributed to `<init>`.
        assert!(pf.edges.iter().any(|edge| {
            edge.kind == EdgeKind::Calls
                && edge.source_qn == "src/Main.java::method::A.<init>"
                && edge.target_qn == "src/Main.java::method::A.helper"
        }));
        // Field and parameter receivers resolve to B.g; implicit receiver in A
        // stays typed to A for the engine to reject.
        let g_calls: Vec<&Edge> = pf
            .edges
            .iter()
            .filter(|edge| {
                edge.kind == EdgeKind::Calls && edge.target_qn.ends_with("::method::B.g")
            })
            .collect();
        assert_eq!(g_calls.len(), 2);
        assert!(pf.edges.iter().any(|edge| {
            edge.extra_json
                .get("receiver_kind")
                .and_then(|v| v.as_str())
                == Some("new")
                && edge
                    .extra_json
                    .get("receiver_type")
                    .and_then(|v| v.as_str())
                    == Some("B")
        }));
    }
}
