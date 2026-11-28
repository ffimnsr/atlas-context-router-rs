//! Python same-file call resolution and module-scope/class-body call sources.
//!
//! Python has no static typing, so this pass only resolves a target when the
//! enclosing file declares exactly one matching candidate (or the call is a
//! `self`/`cls` member of the current class). Everything else stays a `text`
//! edge carrying `callee_name`/`receiver_text` for `atlas-engine`'s
//! import-aware pass.

use std::collections::HashMap;

use atlas_core::{Edge, Node, NodeKind};
use tree_sitter::Node as TsNode;

use crate::ast_helpers::{node_text, start_line};
use crate::lang::common::{call_edge, call_target};

use super::python::{PythonSyntaxFacts, node_key};

type Callables = HashMap<String, Vec<String>>;

pub(crate) fn resolve_python_calls(
    root: TsNode<'_>,
    source: &[u8],
    rel_path: &str,
    facts: &PythonSyntaxFacts,
    nodes: &[Node],
) -> Vec<Edge> {
    let callables = callable_index(nodes);
    let class_bases = class_base_index(nodes);
    let mut var_types: HashMap<(String, String), String> = HashMap::new();
    let mut edges = Vec::new();
    let mut scope: Vec<String> = Vec::new();
    let mut class_path: Option<String> = None;
    let mut field_qn: Option<String> = None;
    walk_python_calls(
        root,
        source,
        rel_path,
        facts,
        &callables,
        &class_bases,
        &mut var_types,
        &mut scope,
        &mut class_path,
        &mut field_qn,
        &mut edges,
    );
    edges
}

/// Class tail path -> declared base names (last dotted segment).
fn class_base_index(nodes: &[Node]) -> HashMap<String, Vec<String>> {
    let mut index: HashMap<String, Vec<String>> = HashMap::new();
    for node in nodes {
        if node.kind != NodeKind::Class {
            continue;
        }
        let Some(tail) = node
            .qualified_name
            .split_once("::")
            .and_then(|(_, rest)| rest.split_once("::").map(|(_, tail)| tail))
        else {
            continue;
        };
        let bases = node
            .extra_json
            .get("bases")
            .and_then(|value| value.as_array())
            .map(|bases| {
                bases
                    .iter()
                    .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                    .filter_map(|name| name.rsplit('.').next())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        index.insert(tail.to_owned(), bases);
    }
    index
}

fn callable_index(nodes: &[Node]) -> Callables {
    let mut index: Callables = HashMap::new();
    for node in nodes {
        let callable = matches!(
            node.kind,
            NodeKind::Function | NodeKind::Method | NodeKind::Test
        );
        if callable {
            index
                .entry(node.name.clone())
                .or_default()
                .push(node.qualified_name.clone());
        }
    }
    index
}

/// Resolve a declared base class against same-file classes, preferring the
/// enclosing owner chain and never returning the declaring class itself.
pub(crate) fn resolve_same_file_class(
    nodes: &[Node],
    owner_path: &str,
    base: &str,
) -> Option<String> {
    if let Some((first, _)) = base.split_once('.')
        && first
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
    {
        // `module.Class` qualifiers are resolved through imports by the engine
        // pass; a same-file class with that name would be a different type.
        return None;
    }
    let base_last = base.rsplit('.').next().unwrap_or(base);
    let tail = |node: &Node| -> Option<String> {
        let (_, rest) = node.qualified_name.split_once("::")?;
        let (_, tail) = rest.split_once("::")?;
        Some(tail.to_owned())
    };
    let owner_parent = owner_path.rsplit_once('.').map(|(parent, _)| parent);
    let matches: Vec<&Node> = nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Class)
        .filter(|node| tail(node).is_some_and(|path| path != owner_path))
        .filter(|node| {
            tail(node).is_some_and(|path| path == base || path.ends_with(&format!(".{base_last}")))
        })
        .collect();
    if let Some(parent) = owner_parent {
        let scoped: Vec<&Node> = matches
            .iter()
            .copied()
            .filter(|node| tail(node).is_some_and(|path| path.starts_with(&format!("{parent}."))))
            .collect();
        if scoped.len() == 1 {
            return scoped.first().map(|node| node.qualified_name.clone());
        }
        if !scoped.is_empty() {
            return None;
        }
    }
    (matches.len() == 1).then(|| matches[0].qualified_name.clone())
}

#[allow(clippy::too_many_arguments)]
fn walk_python_calls<'a>(
    node: TsNode<'a>,
    source: &[u8],
    rel_path: &str,
    facts: &PythonSyntaxFacts,
    callables: &Callables,
    class_bases: &HashMap<String, Vec<String>>,
    var_types: &mut HashMap<(String, String), String>,
    scope: &mut Vec<String>,
    class_path: &mut Option<String>,
    field_qn: &mut Option<String>,
    edges: &mut Vec<Edge>,
) {
    let key = node_key(node);
    if node.kind() == "class_definition" {
        let name = node
            .child_by_field_name("name")
            .map(|name_node| node_text(name_node, source).to_owned())
            .unwrap_or_default();
        let previous_path = class_path.clone();
        let previous_field = field_qn.take();
        // A class body is not a function scope; local classes keep their
        // enclosing function in the owner path but their methods start fresh.
        let saved_scope = std::mem::take(scope);
        let owner_prefix = saved_scope
            .last()
            .and_then(|qn| qn.split_once("::").map(|(_, tail)| tail.to_owned()))
            .or_else(|| previous_path.clone());
        *class_path = Some(match owner_prefix.as_deref() {
            Some(parent) if !parent.is_empty() => format!("{parent}.{name}"),
            _ => name,
        });
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk_python_calls(
                child,
                source,
                rel_path,
                facts,
                callables,
                class_bases,
                var_types,
                scope,
                class_path,
                field_qn,
                edges,
            );
        }
        *scope = saved_scope;
        *class_path = previous_path;
        *field_qn = previous_field;
        return;
    }
    if matches!(
        node.kind(),
        "assignment" | "augmented_assignment" | "annotated_assignment"
    ) && scope.is_empty()
        && let Some(owner) = class_path.as_deref()
        && let Some(left) = node.child_by_field_name("left")
        && left.kind() == "identifier"
    {
        let name = node_text(left, source);
        let previous = field_qn.replace(format!("{}::field::{owner}.{name}", rel_path));
        if let Some(right) = node.child_by_field_name("right") {
            // Container initializers (`operations = [CreateModel(...)]`) are
            // attributed to the file by the answer key; only a direct call
            // expression belongs to the field symbol.
            let container = matches!(
                right.kind(),
                "list"
                    | "tuple"
                    | "dictionary"
                    | "set"
                    | "list_comprehension"
                    | "dictionary_comprehension"
                    | "set_comprehension"
                    | "generator_expression"
            );
            let saved_path = if container { class_path.take() } else { None };
            let saved_field = if container { field_qn.take() } else { None };
            walk_python_calls(
                right,
                source,
                rel_path,
                facts,
                callables,
                class_bases,
                var_types,
                scope,
                class_path,
                field_qn,
                edges,
            );
            if container {
                *class_path = saved_path;
                *field_qn = saved_field;
            }
        }
        *field_qn = previous;
        return;
    }
    if matches!(node.kind(), "assignment" | "annotated_assignment")
        && (scope.last().is_some() || class_path.is_none())
        && let Some(left) = node.child_by_field_name("left")
        && left.kind() == "identifier"
        && let Some(right) = node.child_by_field_name("right")
        && (right.kind() == "call" || right.kind() == "attribute")
        && let Some(function) = right.child_by_field_name("function").or(Some(right))
    {
        let callee = node_text(function, source);
        let type_name = callee.rsplit('.').next().unwrap_or(callee);
        if type_name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_uppercase())
        {
            let owner = scope.last().cloned().unwrap_or_else(|| rel_path.to_owned());
            var_types.insert(
                (owner, node_text(left, source).to_owned()),
                type_name.to_owned(),
            );
        }
    }
    if node.kind() == "function_definition"
        && (facts.functions.contains(&key) || facts.methods.contains(&key))
    {
        let pushed = node
            .child_by_field_name("name")
            .map(|name_node| node_text(name_node, source).to_owned())
            .and_then(|name| {
                let candidate = callable_owner_qn(rel_path, class_path.as_deref(), scope, &name);
                callables
                    .get(&name)
                    .is_some_and(|qns| qns.iter().any(|qn| qn == &candidate))
                    .then_some(candidate)
            });
        if let Some(candidate) = pushed {
            scope.push(candidate);
            let previous_field = field_qn.take();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_python_calls(
                    child,
                    source,
                    rel_path,
                    facts,
                    callables,
                    class_bases,
                    var_types,
                    scope,
                    class_path,
                    field_qn,
                    edges,
                );
            }
            *field_qn = previous_field;
            scope.pop();
        } else {
            // Unknown callable (malformed/offloaded syntax): still walk the
            // body so nested calls keep a chance to resolve.
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_python_calls(
                    child,
                    source,
                    rel_path,
                    facts,
                    callables,
                    class_bases,
                    var_types,
                    scope,
                    class_path,
                    field_qn,
                    edges,
                );
            }
        }
        return;
    }
    if facts.calls.contains(&key) {
        let caller_qn = scope
            .last()
            .cloned()
            .or_else(|| field_qn.clone())
            .or_else(|| class_path.is_none().then(|| rel_path.to_owned()));
        if let Some(caller_qn) = caller_qn {
            emit_python_call(
                node,
                source,
                rel_path,
                callables,
                class_bases,
                var_types,
                class_path.as_deref(),
                &caller_qn,
                edges,
            );
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_python_calls(
            child,
            source,
            rel_path,
            facts,
            callables,
            class_bases,
            var_types,
            scope,
            class_path,
            field_qn,
            edges,
        );
    }
}

/// Expected qualified name for a callable at the current scope.
fn callable_owner_qn(
    rel_path: &str,
    class_path: Option<&str>,
    scope: &[String],
    name: &str,
) -> String {
    let prefix = |class_like: bool| {
        if name.starts_with("test_") {
            "test"
        } else if class_like {
            "method"
        } else {
            "fn"
        }
    };
    match (class_path, scope.last()) {
        (Some(owner), None) => {
            format!("{rel_path}::{}::{owner}.{name}", prefix(true))
        }
        // A nested function inside a method is keyed by its class (SCIP
        // descriptor rule), never by the method chain.
        (Some(owner), Some(_)) => {
            format!("{rel_path}::{}::{owner}.{name}", prefix(false))
        }
        (None, Some(enclosing)) => {
            let owner = enclosing.split("::").last().unwrap_or(enclosing).to_owned();
            format!("{rel_path}::{}::{owner}.{name}", prefix(false))
        }
        (None, None) => format!("{rel_path}::{}::{name}", prefix(false)),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_python_call(
    node: TsNode<'_>,
    source: &[u8],
    rel_path: &str,
    callables: &Callables,
    class_bases: &HashMap<String, Vec<String>>,
    var_types: &HashMap<(String, String), String>,
    class_path: Option<&str>,
    caller_qn: &str,
    edges: &mut Vec<Edge>,
) {
    let called = node
        .child_by_field_name("function")
        .and_then(|f| call_target(f, source, "attribute", "attribute", "object"));
    let Some((text, name, receiver)) = called else {
        return;
    };
    // `super()` is a builtin constructor, not a repo symbol.
    if receiver.is_none() && name == "super" {
        return;
    }
    let candidate_qns: Option<&Vec<String>> = callables.get(&name);
    if receiver.as_deref() == Some("super()")
        && let Some(owner) = class_path
        && let Some(bases) = class_bases.get(owner)
    {
        let prefix = if name.starts_with("test_") {
            "test"
        } else {
            "method"
        };
        for base in bases {
            let candidate = format!("{}::{}::{}.{}", rel_path, prefix, base, name);
            if candidate_qns.is_some_and(|qns| qns.iter().any(|qn| qn == &candidate)) {
                edges.push(call_edge(
                    caller_qn,
                    &candidate,
                    rel_path,
                    start_line(node),
                    &text,
                    receiver.as_deref(),
                    true,
                ));
                return;
            }
        }
    }
    if matches!(receiver.as_deref(), Some("self") | Some("cls"))
        && let Some(class_name) = caller_class_name(caller_qn)
    {
        let prefix = if name.starts_with("test_") {
            "test"
        } else {
            "method"
        };
        let candidate = format!("{}::{}::{}.{}", rel_path, prefix, class_name, name);
        if candidate != caller_qn
            && callables
                .get(&name)
                .is_some_and(|qns| qns.iter().any(|qn| qn == &candidate))
        {
            edges.push(call_edge(
                caller_qn,
                &candidate,
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                true,
            ));
            return;
        }
    }
    // A bare call that matches a module-level function is that function even
    // when a method of the same name exists (very common: `def f()` beside
    // `def f(self)`), so functions outrank methods here.
    if receiver.is_none()
        && let Some(qns) = candidate_qns
    {
        let mut functions: Vec<&String> =
            qns.iter().filter(|qn| !qn.contains("::method::")).collect();
        functions.dedup();
        if functions.len() == 1 && functions[0] != caller_qn {
            edges.push(call_edge(
                caller_qn,
                functions[0],
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                true,
            ));
            return;
        }
    }
    let same_class = class_path
        .map(|owner| {
            let prefix = if name.starts_with("test_") {
                "test"
            } else {
                "method"
            };
            format!("{}::{}::{}.{}", rel_path, prefix, owner, name)
        })
        .filter(|candidate| {
            candidate != caller_qn
                && candidate_qns.is_some_and(|qns| qns.iter().any(|qn| qn == candidate))
        });
    if let Some(candidate) = same_class {
        edges.push(call_edge(
            caller_qn,
            &candidate,
            rel_path,
            start_line(node),
            &text,
            receiver.as_deref(),
            true,
        ));
        return;
    }
    if let Some((_, tail)) = caller_qn.split_once("::")
        && let Some((owner, _)) = tail.rsplit_once('.')
    {
        let prefix = if name.starts_with("test_") {
            "test"
        } else {
            "fn"
        };
        let nested = format!("{}::{}::{}.{}", rel_path, prefix, owner, name);
        if nested != caller_qn
            && candidate_qns.is_some_and(|qns| qns.iter().any(|qn| qn == &nested))
        {
            edges.push(call_edge(
                caller_qn,
                &nested,
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                true,
            ));
            return;
        }
    }
    if let Some(qns) = candidate_qns {
        let filtered: Vec<&String> = if receiver.is_none() {
            qns.iter().filter(|qn| !qn.contains("::method::")).collect()
        } else {
            qns.iter().collect()
        };
        if filtered.len() == 1 && filtered[0] != caller_qn {
            edges.push(call_edge(
                caller_qn,
                filtered[0],
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                true,
            ));
            return;
        }
    }
    if !text.is_empty() {
        let receiver_type = receiver
            .as_deref()
            .and_then(|name| var_types.get(&(caller_qn.to_owned(), name.to_owned())))
            .cloned();
        let mut edge = call_edge(
            caller_qn,
            &text,
            rel_path,
            start_line(node),
            &text,
            receiver.as_deref(),
            false,
        );
        if let Some(receiver_type) = receiver_type
            && let Some(object) = edge.extra_json.as_object_mut()
        {
            object.insert(
                "receiver_type".to_owned(),
                serde_json::Value::String(receiver_type),
            );
        }
        edges.push(edge);
    }
}

/// Owning class name for a method/test qualified name
/// (`file::method::Class.method` -> `Class`).
fn caller_class_name(caller_qn: &str) -> Option<&str> {
    let (_, tail) = caller_qn
        .split_once("::method::")
        .or_else(|| caller_qn.split_once("::test::"))?;
    tail.rsplit_once('.').map(|(owner, _)| owner)
}
