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

mod declarations;

use declarations::{emit_annotations, emit_import, emit_package, java_type_bases};

/// Bump when Java extraction rules change; reason: r7 captures interface
/// extends clauses, r6 owner-chain qualified names, field/constructor nodes,
/// and typed call-site metadata, r5 call metadata, r4 import bindings, r3
/// superclass names, r2 base types.
pub const EXTRACTOR_REVISION: u32 = 8;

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
    enum_constants: HashSet<JavaNodeKey>,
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
                    "atlas.definition.enum_constant" => {
                        facts.enum_constants.insert(key);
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
    if facts.enum_constants.contains(&key) {
        if let Some(owner_path) = type_path {
            emit_enum_constant(node, ctx, parent_qn, owner_path, nodes, edges);
        }
        // Enum constant class bodies still contain nested definitions.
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
        return;
    }
    if facts.methods.contains(&key)
        && let Some(owner_path) = type_path
    {
        emit_method(
            node,
            ctx,
            facts,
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
        emit_constructor(
            node,
            ctx,
            facts,
            parent_qn,
            owner_path,
            annotation_index,
            nodes,
            edges,
        );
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

fn type_like_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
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
        modifiers: java_modifiers(node, ctx.source),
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

#[allow(clippy::too_many_arguments)]
fn emit_method(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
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
        modifiers: java_modifiers(node, ctx.source),
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    });
    edges.push(contains_edge(parent_qn, &qn, ctx.rel_path, line));
    emit_annotations(node, ctx, &qn, annotation_index, nodes, edges);
    // Local classes are keyed under the enclosing method path
    // (`Owner.method.Local`), matching the SCIP-derived answer key.
    if let Some(body) = node.child_by_field_name("body") {
        emit_local_types(
            body,
            ctx,
            facts,
            &qn,
            &format!(
                "{owner_path}.{name}",
                name = qn.rsplit('.').next().unwrap_or(owner_path)
            ),
            annotation_index,
            nodes,
            edges,
        );
    }
}

/// Visit class-like declarations inside a method body (through blocks and
/// statements, but not through nested anonymous bodies, which the enclosing
/// type visitor already walks).
#[allow(clippy::too_many_arguments)]
fn emit_local_types(
    body: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
    parent_qn: &str,
    owner_path: &str,
    annotation_index: &mut usize,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration" => {
                let (prefix, kind) = match child.kind() {
                    "interface_declaration" => ("interface", NodeKind::Interface),
                    "enum_declaration" => ("enum", NodeKind::Enum),
                    _ => ("class", NodeKind::Class),
                };
                let mut import_index = 0usize;
                emit_type(
                    child,
                    ctx,
                    facts,
                    parent_qn,
                    Some(owner_path),
                    prefix,
                    kind,
                    &mut import_index,
                    annotation_index,
                    nodes,
                    edges,
                );
            }
            "object_creation_expression" | "class_body" => {}
            _ => emit_local_types(
                child,
                ctx,
                facts,
                parent_qn,
                owner_path,
                annotation_index,
                nodes,
                edges,
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_constructor(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &JavaSyntaxFacts,
    parent_qn: &str,
    owner_path: &str,
    annotation_index: &mut usize,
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
    if let Some(body) = node.child_by_field_name("body") {
        emit_local_types(
            body,
            ctx,
            facts,
            &qn,
            &format!("{owner_path}.<init>"),
            annotation_index,
            nodes,
            edges,
        );
    }
}

/// Enum constants are fields of their enum type and ctor-category call
/// sources; the call edge itself is emitted by the call-site walker.
fn emit_enum_constant(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    owner_path: &str,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let Some(name) = node
        .child_by_field_name("name")
        .map(|name_node| node_text(name_node, ctx.source).to_owned())
    else {
        return;
    };
    let qn = format!("{}::field::{}.{}", ctx.rel_path, owner_path, name);
    if nodes.iter().any(|existing| existing.qualified_name == qn) {
        return;
    }
    let line = start_line(node);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Variable,
        name,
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
            "kind": "field",
            "type": owner_path.rsplit('.').next().unwrap_or(owner_path),
        }),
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

fn java_modifiers(node: TsNode<'_>, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|child| child.kind() == "modifiers")
        .map(|child| node_text(child, source).to_owned())
}

fn node_key(node: TsNode<'_>) -> JavaNodeKey {
    JavaNodeKey {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests;
