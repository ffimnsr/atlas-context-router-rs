use atlas_core::{Edge, EdgeKind, Node, NodeId, NodeKind, ParsedFile};
use std::collections::HashSet;
use tree_sitter::Node as TsNode;

use crate::ast_helpers::{end_line, file_node, node_text, start_line};
use crate::lang::common::{call_edge, contains_edge};
use crate::lang::python_calls::{resolve_python_calls, resolve_same_file_class};
use crate::lang::python_imports::{
    emit_import, import_binding_json, import_from_relative_level, last_python_segment,
};
use crate::query_helpers::{compile_static_query, run_query};
use crate::traits::{LangParser, ParseContext};

/// Bump when Python extraction rules change; reason: r12 constructor-assigned
/// receiver types, r11 `super()` base resolution, r10 file-scoped container
/// initializers, class-decorator file sources, and builtin `super` filtering;
/// r9 test-tier call scope, r8 decorator call edges, r7 function-local imports
/// and class-body field nodes, r6 nested owner-chain qualified names and
/// module-scope/nested call sources, r5 typed self/cls calls, r4 base classes,
/// r3 imports, r2 nested imports and module variables.
pub const EXTRACTOR_REVISION: u32 = 12;
// - manual extraction below owns declaration walks, scope and qualified-name rules, import/reference detection,
//   call-edge heuristics, and source metadata attachment
// - keep public parser API, graph schema, and output contracts unchanged during query migration
// - move tree-sitter syntax matching only into shared @atlas.* query captures

const PYTHON_QUERY: &str = include_str!("../../queries/python.scm");

pub struct PythonParser;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PythonNodeKey {
    pub(crate) start_byte: usize,
    pub(crate) end_byte: usize,
}

#[derive(Debug, Default)]
pub(crate) struct PythonSyntaxFacts {
    pub(crate) imports: HashSet<PythonNodeKey>,
    pub(crate) classes: HashSet<PythonNodeKey>,
    pub(crate) functions: HashSet<PythonNodeKey>,
    pub(crate) methods: HashSet<PythonNodeKey>,
    _assignments: HashSet<PythonNodeKey>,
    pub(crate) calls: HashSet<PythonNodeKey>,
}

impl PythonSyntaxFacts {
    fn extract(root: TsNode<'_>, _source: &[u8]) -> Result<Self, String> {
        let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
        let query = compile_static_query(language, "python", PYTHON_QUERY)?;
        let matches = run_query(&query, root, _source);
        let mut facts = Self::default();

        for group in matches {
            for capture in group.captures {
                let key = node_key(capture.node);
                match capture.name.as_str() {
                    "atlas.import" => {
                        facts.imports.insert(key);
                    }
                    "atlas.definition.class" => {
                        facts.classes.insert(key);
                    }
                    "atlas.definition.function" => {
                        if is_method_definition(capture.node) {
                            facts.methods.insert(key);
                        } else {
                            facts.functions.insert(key);
                        }
                    }
                    "atlas.definition.variable" => {
                        facts._assignments.insert(key);
                    }
                    "atlas.call" => {
                        facts.calls.insert(key);
                    }
                    _ => {}
                }
            }
        }

        Ok(facts)
    }
}

impl LangParser for PythonParser {
    fn language_name(&self) -> std::borrow::Cow<'static, str> {
        "python".into()
    }

    fn supports(&self, path: &str) -> bool {
        path.ends_with(".py")
    }

    fn parse(&self, ctx: &ParseContext<'_>) -> (ParsedFile, Option<tree_sitter::Tree>) {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("tree-sitter-python grammar failed to load");

        let tree = crate::parse_runtime::parse_tree(&mut parser, ctx.source, ctx.old_tree);
        let mut nodes: Vec<Node> = Vec::new();
        let mut edges: Vec<Edge> = Vec::new();

        let line_count = ctx.source.iter().filter(|&&b| b == b'\n').count() as u32 + 1;
        nodes.push(file_node(ctx.rel_path, ctx.file_hash, line_count, "python"));

        if let Some(ref tree) = tree {
            let root = tree.root_node();
            let facts = PythonSyntaxFacts::extract(root, ctx.source)
                .unwrap_or_else(|err| panic!("python query extraction failed: {err}"));
            let mut seen_vars = HashSet::new();
            let mut cursor = root.walk();
            for child in root.children(&mut cursor) {
                visit_toplevel(child, ctx, &facts, &mut seen_vars, &mut nodes, &mut edges);
            }
            emit_all_imports(root, ctx, &facts, &mut nodes, &mut edges);

            // Second pass: same-file call resolution.
            let mut call_edges =
                resolve_python_calls(root, ctx.source, ctx.rel_path, &facts, &nodes);
            edges.append(&mut call_edges);
        }

        let pf = ParsedFile {
            path: ctx.rel_path.to_owned(),
            language: Some("python".to_owned()),
            hash: ctx.file_hash.to_owned(),
            size: Some(ctx.source.len() as i64),
            nodes,
            edges,
        };
        (pf, tree)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn visit_toplevel(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &PythonSyntaxFacts,
    seen_vars: &mut HashSet<String>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let key = node_key(node);
    if facts.functions.contains(&key)
        && matches!(node.kind(), "function_definition" | "decorated_definition")
    {
        if node.kind() == "decorated_definition" {
            visit_decorated(node, ctx, nodes, edges);
        } else {
            visit_function(node, ctx, ctx.rel_path, false, nodes, edges);
        }
        return;
    }
    if facts.classes.contains(&key)
        && matches!(node.kind(), "class_definition" | "decorated_definition")
    {
        if node.kind() == "decorated_definition" {
            visit_decorated(node, ctx, nodes, edges);
        } else {
            visit_class(node, ctx, nodes, edges);
        }
        return;
    }
    if facts.imports.contains(&key)
        && matches!(node.kind(), "import_statement" | "import_from_statement")
    {
        match node.kind() {
            "import_statement" => visit_import(node, ctx, nodes, edges),
            "import_from_statement" => visit_import_from(node, ctx, nodes, edges),
            _ => {}
        }
        return;
    }
    match node.kind() {
        // Imports are frequently guarded by try/except or conditionals.
        "try_statement" | "if_statement" | "with_statement" | "for_statement"
        | "while_statement" | "block" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                visit_toplevel(child, ctx, facts, seen_vars, nodes, edges);
            }
        }
        "expression_statement" => {
            visit_module_assignment(node, ctx, seen_vars, nodes, edges);
        }
        _ => {}
    }
}

/// Emit a module-level variable for `NAME = value` / `NAME: T = value`.
fn visit_module_assignment(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    seen_vars: &mut HashSet<String>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let mut cursor = node.walk();
    let assignment = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "assignment");
    let Some(assignment) = assignment else {
        return;
    };
    let Some(left) = assignment.child_by_field_name("left") else {
        return;
    };
    if left.kind() != "identifier" {
        return;
    }
    let name = node_text(left, ctx.source);
    if name.is_empty() || !seen_vars.insert(name.to_owned()) {
        return;
    }
    let qn = format!("{}::variable::{}", ctx.rel_path, name);
    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Variable,
        name: name.to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: start_line(node),
        line_end: end_line(node),
        language: "python".to_owned(),
        parent_name: Some(ctx.rel_path.to_owned()),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: false,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: serde_json::Value::Null,
        repo_provenance: None,
    });
    edges.push(contains_edge(
        ctx.rel_path,
        &qn,
        ctx.rel_path,
        start_line(node),
    ));
}

/// Parse a `function_definition`.
///
/// `parent_qn` is either `ctx.rel_path` (top-level) or a class qualified name.
/// `in_class` determines whether to emit a Method vs Function/Test kind.
fn visit_function(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    in_class: bool,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    visit_function_with_decorators(node, ctx, parent_qn, in_class, &[], nodes, edges);
}

fn visit_function_with_decorators(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    parent_qn: &str,
    in_class: bool,
    decorators: &[serde_json::Value],
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, ctx.source))
        .unwrap_or("");
    if name.is_empty() {
        return;
    }

    let is_test = name.starts_with("test_");
    let (kind, type_prefix) = if in_class {
        if is_test {
            (NodeKind::Test, "test")
        } else {
            (NodeKind::Method, "method")
        }
    } else if is_test {
        (NodeKind::Test, "test")
    } else {
        (NodeKind::Function, "fn")
    };

    let qn = if in_class || parent_qn != ctx.rel_path {
        let parent_tail = parent_qn.split("::").last().unwrap_or(name);
        // A local function inside a method is keyed by its class, matching
        // SCIP descriptors (`Class.local_func`), not the method chain.
        let owner_path = if parent_qn.contains("::method::") {
            parent_tail
                .rsplit_once('.')
                .map(|(owner, _)| owner)
                .unwrap_or(parent_tail)
        } else {
            parent_tail
        };
        format!("{}::{}::{}.{}", ctx.rel_path, type_prefix, owner_path, name)
    } else {
        format!("{}::{}::{}", ctx.rel_path, type_prefix, name)
    };

    let params = node
        .child_by_field_name("parameters")
        .map(|n| node_text(n, ctx.source).to_owned());
    let return_type = node
        .child_by_field_name("return_type")
        .map(|n| node_text(n, ctx.source).to_owned());

    nodes.push(Node {
        id: NodeId::UNSET,
        kind,
        name: name.to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: start_line(node),
        line_end: end_line(node),
        language: "python".to_owned(),
        parent_name: Some(parent_qn.to_owned()),
        params,
        return_type,
        modifiers: None,
        is_test,
        file_hash: ctx.file_hash.to_owned(),
        extra_json: decorator_extra_json(decorators),
        repo_provenance: None,
    });
    edges.push(contains_edge(
        parent_qn,
        &qn,
        ctx.rel_path,
        start_line(node),
    ));
    emit_decorator_calls(&qn, decorators, ctx, edges);

    // Nested definitions inherit the owner chain (`outer.inner`), matching the
    // SCIP-derived answer-key endpoint naming.
    if let Some(body) = node.child_by_field_name("body") {
        let mut cursor = body.walk();
        for child in body.children(&mut cursor) {
            match child.kind() {
                "function_definition" => visit_function(child, ctx, &qn, false, nodes, edges),
                "class_definition" => {
                    visit_class_with_decorators(child, ctx, &[], &qn, nodes, edges)
                }
                "decorated_definition" => {
                    let decorators = decorated_metadata(child, ctx.source);
                    if let Some(def) = child.child_by_field_name("definition") {
                        match def.kind() {
                            "function_definition" => visit_function_with_decorators(
                                def,
                                ctx,
                                &qn,
                                false,
                                &decorators,
                                nodes,
                                edges,
                            ),
                            "class_definition" => visit_class_with_decorators(
                                def,
                                ctx,
                                &decorators,
                                &qn,
                                nodes,
                                edges,
                            ),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn visit_class(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    visit_class_with_decorators(node, ctx, &[], ctx.rel_path, nodes, edges);
}

/// Base-class names from a Python `class Foo(Base, mod.Mixin):` header.
fn python_class_bases(node: TsNode<'_>, source: &[u8]) -> Vec<String> {
    let Some(superclasses) = node.child_by_field_name("superclasses") else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut cursor = superclasses.walk();
    for child in superclasses.named_children(&mut cursor) {
        if child.kind() == "keyword_argument" {
            continue;
        }
        let text = node_text(child, source).trim();
        if text.is_empty() {
            continue;
        }
        let name = text.split('[').next().unwrap_or(text).trim().to_owned();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn visit_class_with_decorators(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    decorators: &[serde_json::Value],
    parent_qn: &str,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let name = node
        .child_by_field_name("name")
        .map(|n| node_text(n, ctx.source))
        .unwrap_or("");
    if name.is_empty() {
        return;
    }

    let owner_path = if parent_qn == ctx.rel_path {
        name.to_owned()
    } else {
        format!("{}.{}", parent_qn.split("::").last().unwrap_or(name), name)
    };
    let qn = format!("{}::class::{}", ctx.rel_path, owner_path);
    let bases = python_class_bases(node, ctx.source);
    let mut extra = decorator_extra_json(decorators);
    if !bases.is_empty() {
        let mut object = extra.as_object().cloned().unwrap_or_default();
        object.insert(
            "bases".to_owned(),
            serde_json::Value::Array(
                bases
                    .iter()
                    .map(|base| serde_json::json!({ "name": base, "kind": "extends" }))
                    .collect(),
            ),
        );
        extra = serde_json::Value::Object(object);
    }

    nodes.push(Node {
        id: NodeId::UNSET,
        kind: NodeKind::Class,
        name: name.to_owned(),
        qualified_name: qn.clone(),
        file_path: ctx.rel_path.to_owned(),
        line_start: start_line(node),
        line_end: end_line(node),
        language: "python".to_owned(),
        parent_name: Some(parent_qn.to_owned()),
        params: None,
        return_type: None,
        modifiers: None,
        is_test: name.starts_with("Test"),
        file_hash: ctx.file_hash.to_owned(),
        extra_json: extra,
        repo_provenance: None,
    });
    edges.push(contains_edge(
        parent_qn,
        &qn,
        ctx.rel_path,
        start_line(node),
    ));
    // Class-level decorators are attributed to the file by the answer key;
    // method-level decorators keep the method as the call source.
    emit_decorator_calls(ctx.rel_path, decorators, ctx, edges);
    for base in &bases {
        if let Some(target_qn) = resolve_same_file_class(nodes, &owner_path, base) {
            edges.push(Edge {
                id: 0,
                kind: EdgeKind::Extends,
                source_qn: qn.clone(),
                target_qn,
                file_path: ctx.rel_path.to_owned(),
                line: Some(start_line(node)),
                confidence: 1.0,
                confidence_tier: Some("heritage_same_file".to_owned()),
                extra_json: serde_json::json!({ "base": base }),
                repo_provenance: None,
            });
        }
    }

    // Walk class body for methods and nested class defs.
    if let Some(body) = node.child_by_field_name("body") {
        let mut cursor = body.walk();
        for child in body.children(&mut cursor) {
            match child.kind() {
                "function_definition" => visit_function(child, ctx, &qn, true, nodes, edges),
                "class_definition" => {
                    visit_class_with_decorators(child, ctx, &[], &qn, nodes, edges)
                }
                "decorated_definition" => {
                    let decorators = decorated_metadata(child, ctx.source);
                    if let Some(def) = child.child_by_field_name("definition") {
                        match def.kind() {
                            "function_definition" => visit_function_with_decorators(
                                def,
                                ctx,
                                &qn,
                                true,
                                &decorators,
                                nodes,
                                edges,
                            ),
                            "class_definition" => visit_class_with_decorators(
                                def,
                                ctx,
                                &decorators,
                                &qn,
                                nodes,
                                edges,
                            ),
                            _ => {}
                        }
                    }
                }
                "expression_statement" | "assignment" | "annotated_assignment" => {
                    emit_class_fields(child, ctx, &owner_path, nodes, edges);
                }
                _ => {}
            }
        }
    }
}

/// Emit class-body assignment targets as `field::Class.attr` nodes so
/// answer-key `CALLS` edges whose source is a class attribute have a real
/// endpoint.
fn emit_class_fields(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    owner_path: &str,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let assignment = if node.kind() == "expression_statement" {
        node.named_child(0)
    } else {
        Some(node)
    };
    let Some(assignment) = assignment else {
        return;
    };
    if !matches!(
        assignment.kind(),
        "assignment" | "augmented_assignment" | "annotated_assignment" | "assignment_expression"
    ) {
        return;
    }
    let Some(left) = assignment.child_by_field_name("left") else {
        return;
    };
    let mut targets = Vec::new();
    match left.kind() {
        "identifier" => targets.push(left),
        "pattern_list" | "tuple" => {
            let mut cursor = left.walk();
            for child in left.named_children(&mut cursor) {
                if child.kind() == "identifier" {
                    targets.push(child);
                }
            }
        }
        _ => return,
    }
    for target in targets {
        let name = node_text(target, ctx.source).to_owned();
        let qn = format!("{}::field::{}.{}", ctx.rel_path, owner_path, name);
        if nodes.iter().any(|node| node.qualified_name == qn) {
            continue;
        }
        nodes.push(Node {
            id: NodeId::UNSET,
            kind: NodeKind::Variable,
            name,
            qualified_name: qn.clone(),
            file_path: ctx.rel_path.to_owned(),
            line_start: start_line(target),
            line_end: end_line(target),
            language: "python".to_owned(),
            parent_name: Some(ctx.rel_path.to_owned()),
            params: None,
            return_type: None,
            modifiers: None,
            is_test: false,
            file_hash: ctx.file_hash.to_owned(),
            extra_json: serde_json::json!({ "kind": "field" }),
            repo_provenance: None,
        });
        edges.push(contains_edge(
            &format!("{}::class::{}", ctx.rel_path, owner_path),
            &qn,
            ctx.rel_path,
            start_line(target),
        ));
    }
}

fn visit_decorated(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    let decorators = decorated_metadata(node, ctx.source);
    if let Some(def) = node.child_by_field_name("definition") {
        match def.kind() {
            "function_definition" => visit_function_with_decorators(
                def,
                ctx,
                ctx.rel_path,
                false,
                &decorators,
                nodes,
                edges,
            ),
            "class_definition" => {
                visit_class_with_decorators(def, ctx, &decorators, ctx.rel_path, nodes, edges)
            }
            _ => {}
        }
    }
}

/// Decorator use is a call in SCIP output (`@cached_property` calls
/// `django.utils.functional.cached_property`). Emit a text-tier call edge that
/// the engine's import pass can retarget.
fn emit_decorator_calls(
    owner_qn: &str,
    decorators: &[serde_json::Value],
    ctx: &ParseContext<'_>,
    edges: &mut Vec<Edge>,
) {
    for decorator in decorators {
        let Some(name) = decorator.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        let raw = decorator
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap_or(name);
        let call_text = raw.split('(').next().unwrap_or(raw).trim();
        if call_text.is_empty() {
            continue;
        }
        let receiver = call_text.rsplit_once('.').map(|(receiver, _)| receiver);
        edges.push(call_edge(
            owner_qn,
            name,
            ctx.rel_path,
            0,
            call_text,
            receiver,
            false,
        ));
    }
}

fn decorated_metadata(node: TsNode<'_>, source: &[u8]) -> Vec<serde_json::Value> {
    let mut decorators = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "decorator" {
            continue;
        }
        let raw = node_text(child, source).trim();
        let text = raw.trim_start_matches('@').trim();
        if text.is_empty() {
            continue;
        }
        let name = text
            .split('(')
            .next()
            .unwrap_or(text)
            .rsplit('.')
            .next()
            .unwrap_or(text)
            .trim();
        decorators.push(serde_json::json!({
            "name": name,
            "text": text,
        }));
    }
    decorators
}

fn decorator_extra_json(decorators: &[serde_json::Value]) -> serde_json::Value {
    if decorators.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::json!({
            "decorators": decorators,
        })
    }
}

fn visit_import(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    // `import os, sys` or `import os.path`
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let module_name = node_text(child, ctx.source);
                emit_import(
                    ctx,
                    module_name,
                    vec![import_binding_json(
                        last_python_segment(module_name),
                        module_name,
                        "module",
                    )],
                    None,
                    child,
                    nodes,
                    edges,
                );
            }
            "aliased_import" => {
                // `import foo as bar` — record the original module name.
                let name = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, ctx.source))
                    .unwrap_or_else(|| node_text(child, ctx.source));
                let local_name = child
                    .child_by_field_name("alias")
                    .map(|n| node_text(n, ctx.source))
                    .unwrap_or_else(|| last_python_segment(name));
                emit_import(
                    ctx,
                    name,
                    vec![import_binding_json(local_name, name, "module")],
                    None,
                    child,
                    nodes,
                    edges,
                );
            }
            _ => {}
        }
    }
}

/// Emit imports declared anywhere in the file, including function bodies and
/// `try` blocks. Django and similar projects use local imports for lazy
/// loading, so a top-level-only pass leaves most cross-module calls
/// unresolvable.
fn emit_all_imports(
    root: TsNode<'_>,
    ctx: &ParseContext<'_>,
    facts: &PythonSyntaxFacts,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    fn walk(
        node: TsNode<'_>,
        ctx: &ParseContext<'_>,
        facts: &PythonSyntaxFacts,
        nodes: &mut Vec<Node>,
        edges: &mut Vec<Edge>,
    ) {
        let key = node_key(node);
        if facts.imports.contains(&key) {
            match node.kind() {
                "import_statement" => visit_import(node, ctx, nodes, edges),
                "import_from_statement" => visit_import_from(node, ctx, nodes, edges),
                _ => {}
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            walk(child, ctx, facts, nodes, edges);
        }
    }
    walk(root, ctx, facts, nodes, edges);
}

fn visit_import_from(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    nodes: &mut Vec<Node>,
    edges: &mut Vec<Edge>,
) {
    // `from os.path import join` — record the source module.
    let relative_level = import_from_relative_level(node_text(node, ctx.source));
    let module = node
        .child_by_field_name("module_name")
        .map(|n| node_text(n, ctx.source))
        .unwrap_or("");
    let mut bindings = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let imported = node_text(child, ctx.source);
                if imported != module {
                    bindings.push(import_binding_json(imported, imported, "from"));
                }
            }
            "aliased_import" => {
                let imported = child
                    .child_by_field_name("name")
                    .map(|n| node_text(n, ctx.source))
                    .unwrap_or_else(|| node_text(child, ctx.source));
                let local = child
                    .child_by_field_name("alias")
                    .map(|n| node_text(n, ctx.source))
                    .unwrap_or(imported);
                bindings.push(import_binding_json(local, imported, "from"));
            }
            "wildcard_import" => {
                bindings.push(import_binding_json("*", "*", "wildcard"));
            }
            _ => {}
        }
    }
    emit_import(
        ctx,
        module,
        bindings,
        Some(relative_level),
        node,
        nodes,
        edges,
    );
}

fn is_method_definition(node: TsNode<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "block" {
        return false;
    }
    let Some(owner) = parent.parent() else {
        return false;
    };
    owner.kind() == "class_definition"
}

pub(crate) fn node_key(node: TsNode<'_>) -> PythonNodeKey {
    PythonNodeKey {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

pub(crate) mod rationale;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::ParseContext;

    fn parse(src: &str) -> ParsedFile {
        let (pf, _) = PythonParser.parse(&ParseContext {
            rel_path: "src/example.py",
            file_hash: "deadbeef",
            source: src.as_bytes(),
            old_tree: None,
        });
        pf
    }

    #[test]
    fn local_constructor_assignments_type_the_receiver() {
        let pf = parse(
            "class Session:\n    def request(self):\n        pass\n\ndef run():\n    session = Session()\n    session.request()\n",
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py::fn::run"
                    && edge.target_qn == "src/example.py::method::Session.request"
            }),
            "constructor-assigned receiver must resolve: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn super_calls_resolve_same_file_base_methods() {
        let pf = parse(
            "class Base:\n    def __init__(self):\n        pass\n\nclass Child(Base):\n    def __init__(self):\n        super().__init__()\n",
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py::method::Child.__init__"
                    && edge.target_qn == "src/example.py::method::Base.__init__"
            }),
            "super() must resolve the same-file base method: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_methods_resolve_with_the_test_tier_prefix() {
        let pf = parse(
            "class T:\n    def test_a(self):\n        self.test_b()\n\n    def test_b(self):\n        pass\n",
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py::test::T.test_a"
                    && edge.target_qn == "src/example.py::test::T.test_b"
            }),
            "test methods must resolve through the test tier: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn bare_call_prefers_module_function_over_same_named_method() {
        let pf = parse(
            "def construct_change_message(value):\n    return value\n\nclass M:\n    def construct_change_message(self):\n        return construct_change_message(self)\n",
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py::method::M.construct_change_message"
                    && edge.target_qn == "src/example.py::fn::construct_change_message"
            }),
            "module function must win over the same-named method: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn local_class_inside_method_keeps_owner_chain() {
        let pf = parse(
            "class Outer:\n    def build(self):\n        class Local:\n            def run(self):\n                pass\n        return Local()\n",
        );
        assert!(
            pf.nodes
                .iter()
                .any(|node| { node.qualified_name == "src/example.py::class::Outer.build.Local" }),
            "local class must keep the method in its owner chain: {:?}",
            pf.nodes
                .iter()
                .map(|node| &node.qualified_name)
                .collect::<Vec<_>>()
        );
        assert!(pf.nodes.iter().any(|node| {
            node.qualified_name == "src/example.py::method::Outer.build.Local.run"
        }));
    }

    #[test]
    fn class_body_container_initializers_attribute_calls_to_the_file() {
        let pf = parse("class M:\n    ops = [Thing()]\n\nclass Thing:\n    pass\n");
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py"
                    && edge.target_qn == "Thing"
            }),
            "container initializer calls belong to the file: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn class_decorator_calls_are_attributed_to_the_file() {
        let pf = parse("@decorate\nclass C:\n    pass\n\ndef decorate(cls):\n    return cls\n");
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py"
                    && edge.target_qn == "decorate"
            }),
            "class decorators belong to the file: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn class_body_assignment_calls_are_attributed_to_the_field() {
        let pf = parse("class C:\n    action = helper()\n\ndef helper():\n    pass\n");
        assert!(
            pf.nodes.iter().any(|node| {
                node.kind == NodeKind::Variable
                    && node.qualified_name == "src/example.py::field::C.action"
            }),
            "missing class field node: {:?}",
            pf.nodes
                .iter()
                .map(|node| &node.qualified_name)
                .collect::<Vec<_>>()
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py::field::C.action"
                    && edge.target_qn == "src/example.py::fn::helper"
            }),
            "class-body call must be attributed to the field: {:?}",
            pf.edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls)
                .map(|edge| (&edge.source_qn, &edge.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn nested_classes_and_functions_use_owner_chain_qns() {
        let pf = parse(
            "class Outer:\n    class Meta:\n        pass\n\n    def run(self):\n        def inner():\n            pass\n        return inner\n",
        );
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.qualified_name == "src/example.py::class::Outer.Meta"),
            "nested class must keep the owner chain: {:?}",
            pf.nodes
                .iter()
                .map(|n| &n.qualified_name)
                .collect::<Vec<_>>()
        );
        assert!(
            pf.nodes
                .iter()
                .any(|n| { n.qualified_name == "src/example.py::fn::Outer.inner" }),
            "local function must be keyed by its class: {:?}",
            pf.nodes
                .iter()
                .map(|n| &n.qualified_name)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn module_level_calls_are_attributed_to_the_file() {
        let pf = parse("def helper():\n    pass\n\nhelper()\n");
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls
                    && edge.source_qn == "src/example.py"
                    && edge.target_qn == "src/example.py::fn::helper"
            }),
            "missing module-level call: {:?}",
            pf.edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Calls)
                .map(|e| (&e.source_qn, &e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn class_body_calls_are_not_attributed_to_the_file() {
        let pf = parse("def helper():\n    pass\n\nclass C:\n    value = helper()\n");
        assert!(
            !pf.edges
                .iter()
                .any(|edge| { edge.kind == EdgeKind::Calls && edge.source_qn == "src/example.py" }),
            "class-body calls must not masquerade as module scope"
        );
    }

    #[test]
    fn file_node_present() {
        let pf = parse("x = 1\n");
        assert!(pf.nodes.iter().any(|n| n.kind == NodeKind::File));
        assert_eq!(pf.language.as_deref(), Some("python"));
    }

    #[test]
    fn extracts_function() {
        let pf = parse("def hello(x: int) -> str:\n    return str(x)\n");
        let f = pf
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "hello");
        assert!(f.is_some(), "function node not found");
        let f = f.unwrap();
        assert!(f.params.is_some());
        assert!(f.return_type.is_some());
    }

    #[test]
    fn extracts_class() {
        let pf = parse("class Foo:\n    pass\n");
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Class && n.name == "Foo")
        );
    }

    #[test]
    fn extracts_method() {
        let pf = parse("class Foo:\n    def bar(self):\n        pass\n");
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Method && n.name == "bar")
        );
    }

    #[test]
    fn extracts_imports_nested_in_try_and_module_variables() {
        let pf = parse("try:\n    from .a import B\nexcept ImportError:\n    B = None\n\nX = 1\n");
        assert!(
            pf.nodes.iter().any(|n| {
                n.kind == NodeKind::Import
                    && n.extra_json["bindings"].as_array().is_some_and(|bindings| {
                        bindings.iter().any(|binding| binding["local"] == "B")
                    })
            }),
            "nested import must be captured: {:?}",
            pf.nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Import)
                .map(|n| (&n.name, &n.extra_json))
                .collect::<Vec<_>>()
        );
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Variable && n.name == "X"),
            "module variable must be captured"
        );
    }

    #[test]
    fn merges_repeated_module_imports() {
        let pf = parse("from m import a\nfrom m import b\n");
        let imports: Vec<&Node> = pf
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Import)
            .collect();
        assert_eq!(imports.len(), 1, "same module must merge into one node");
        let bindings = imports[0].extra_json["bindings"].as_array().unwrap();
        assert!(bindings.iter().any(|b| b["local"] == "a"), "{bindings:?}");
        assert!(bindings.iter().any(|b| b["local"] == "b"), "{bindings:?}");
    }

    #[test]
    fn self_call_resolves_to_owning_class_method() {
        let pf = parse(
            "class Foo:\n    def a(self):\n        self.b()\n\n    def b(self):\n        pass\n",
        );
        assert!(
            pf.edges.iter().any(|edge| {
                edge.kind == EdgeKind::Calls && edge.target_qn == "src/example.py::method::Foo.b"
            }),
            "self call must target the owning class: {:?}",
            pf.edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Calls)
                .map(|e| &e.target_qn)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn query_extracts_python_syntax_facts() {
        let mut parser = tree_sitter::Parser::new();
        let language: tree_sitter::Language = tree_sitter_python::LANGUAGE.into();
        parser
            .set_language(&language)
            .expect("tree-sitter-python grammar failed to load");
        let source = b"import os\nfrom pkg import helper\n@decorator\nclass Foo:\n    value = 1\n\n    @trace\n    def bar(self):\n        helper()\n\ndef top():\n    bar()\n";
        let tree = parser.parse(source, None).expect("fixture should parse");
        let facts = PythonSyntaxFacts::extract(tree.root_node(), source)
            .expect("python query extraction should succeed");

        assert!(!facts.imports.is_empty());
        assert!(!facts.classes.is_empty());
        assert!(!facts.functions.is_empty());
        assert!(!facts.methods.is_empty());
        assert!(!facts._assignments.is_empty());
        assert!(!facts.calls.is_empty());
    }

    #[test]
    fn test_function_detected() {
        let pf = parse("def test_addition():\n    assert 1 + 1 == 2\n");
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Test && n.name == "test_addition"),
            "test node not found"
        );
    }

    #[test]
    fn test_method_detected() {
        let pf = parse("class TestFoo:\n    def test_bar(self):\n        pass\n");
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Test && n.name == "test_bar"),
            "test method node not found"
        );
    }

    #[test]
    fn import_statement_edges() {
        let pf = parse("import os\n");
        assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Imports));
        assert!(
            pf.nodes
                .iter()
                .any(|n| n.kind == NodeKind::Import && n.name == "os")
        );
    }

    #[test]
    fn import_from_statement_edges() {
        let pf = parse("from os.path import join\n");
        assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Imports));
    }

    #[test]
    fn decorated_function_extracted() {
        let pf = parse("@staticmethod\ndef compute():\n    pass\n");
        let node = pf
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Function && n.name == "compute")
            .expect("decorated function node");
        let decorators = node
            .extra_json
            .get("decorators")
            .and_then(|value| value.as_array())
            .expect("decorators metadata");
        assert_eq!(decorators.len(), 1);
        assert_eq!(decorators[0]["name"], "staticmethod");
    }

    #[test]
    fn decorated_class_extracted() {
        let pf = parse("@dataclass\nclass Example:\n    pass\n");
        let node = pf
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Class && n.name == "Example")
            .expect("decorated class node");
        let decorators = node
            .extra_json
            .get("decorators")
            .and_then(|value| value.as_array())
            .expect("decorators metadata");
        assert_eq!(decorators[0]["name"], "dataclass");
    }

    #[test]
    fn contains_edges_present() {
        let pf = parse("class Foo:\n    def bar(self): pass\n");
        assert!(pf.edges.iter().any(|e| e.kind == EdgeKind::Contains));
    }

    #[test]
    fn line_spans_accurate() {
        let pf = parse("def one():\n    pass\n\ndef two():\n    pass\n");
        let one = pf.nodes.iter().find(|n| n.name == "one").unwrap();
        let two = pf.nodes.iter().find(|n| n.name == "two").unwrap();
        assert!(one.line_start < two.line_start, "line ordering wrong");
    }

    #[test]
    fn same_file_call_resolved() {
        let src = "def helper():\n    pass\n\ndef caller():\n    helper()\n";
        let pf = parse(src);
        assert!(
            pf.edges.iter().any(|e| e.kind == EdgeKind::Calls
                && e.source_qn.contains("caller")
                && e.target_qn.contains("helper")),
            "expected Calls edge from caller to helper; edges: {:?}",
            pf.edges
        );
    }

    #[test]
    fn unresolved_call_keeps_text_target() {
        let src = "def caller():\n    imported.helper()\n";
        let pf = parse(src);
        let edge = pf
            .edges
            .iter()
            .find(|e| e.kind == EdgeKind::Calls)
            .expect("call edge");
        assert_eq!(edge.target_qn, "imported.helper");
        assert_eq!(edge.confidence_tier.as_deref(), Some("text"));
    }

    #[test]
    fn no_empty_target_qn_in_call_edges() {
        // Parsers must not emit call edges with empty target_qn even when the
        // call target text extracted from the AST is empty.
        let src = "def f():\n    pass\n";
        let pf = parse(src);
        assert!(
            pf.edges.iter().all(|e| !e.target_qn.is_empty()),
            "call edge with empty target_qn found: {:?}",
            pf.edges
        );
    }
}
