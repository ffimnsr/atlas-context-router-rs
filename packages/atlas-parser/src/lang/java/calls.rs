//! Java call-site extraction with typed receiver metadata.
//!
//! The single-file parser cannot resolve cross-file method targets, so it
//! records the call shape (`receiver_kind`, `receiver_type`, `enclosing_type`)
//! on `text`-tier edges. `atlas-engine`'s Java resolver retargets them against
//! the repo-wide type index in a later pass.
//!
//! Within one file, direct method/constructor targets are emitted immediately
//! as `same_file` edges. Calls inside field initializers are attributed to the
//! field node and calls inside initializer blocks to the file node, matching
//! the answer-key endpoint shapes.

use std::collections::HashMap;

use super::*;

/// Per-file type facts used only while walking call sites.
pub(super) struct LocalType {
    pub(super) qn: String,
    pub(super) methods: HashMap<String, String>,
    pub(super) fields: HashMap<String, String>,
    pub(super) bases: Vec<String>,
}

pub(super) type LocalTypeIndex = HashMap<String, LocalType>;

/// Build the same-file type index from already-emitted nodes.
pub(super) fn local_type_index(rel_path: &str, nodes: &[Node]) -> LocalTypeIndex {
    let mut index: LocalTypeIndex = HashMap::new();
    for node in nodes {
        if type_like_kind(node.kind) {
            let Some(tail) = qn_tail(&node.qualified_name) else {
                continue;
            };
            index.entry(tail.to_owned()).or_insert_with(|| LocalType {
                qn: node.qualified_name.clone(),
                methods: HashMap::new(),
                fields: HashMap::new(),
                bases: Vec::new(),
            });
        }
    }
    for node in nodes {
        if node.kind == NodeKind::Method
            && let Some(tail) = qn_tail(&node.qualified_name)
            && let Some((owner, name)) = tail.rsplit_once('.')
            && let Some(local) = index.get_mut(owner)
        {
            local
                .methods
                .insert(name.to_owned(), node.qualified_name.clone());
        }
        if node.kind == NodeKind::Variable
            && node.extra_json.get("kind").and_then(|value| value.as_str()) == Some("field")
            && let Some(tail) = qn_tail(&node.qualified_name)
            && let Some((owner, name)) = tail.rsplit_once('.')
            && let Some(local) = index.get_mut(owner)
        {
            let field_type = node
                .extra_json
                .get("type")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            local.fields.insert(name.to_owned(), field_type.to_owned());
        }
        if type_like_kind(node.kind)
            && let Some(tail) = qn_tail(&node.qualified_name)
            && let Some(bases) = node.extra_json.get("bases").and_then(|v| v.as_array())
        {
            let names: Vec<String> = bases
                .iter()
                .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                .map(base_type_name)
                .filter(|name| !name.is_empty())
                .collect();
            if let Some(local) = index.get_mut(tail) {
                local.bases = names;
            }
        }
    }
    let _ = rel_path;
    index
}

fn qn_tail(qualified_name: &str) -> Option<&str> {
    let (_, rest) = qualified_name.split_once("::")?;
    let (_, tail) = rest.split_once("::")?;
    Some(tail)
}

#[derive(Default, Clone)]
struct WalkState {
    type_path: Option<String>,
    method_qn: Option<String>,
    field_qn: Option<String>,
    scopes: Vec<HashMap<String, String>>,
}

pub(super) fn emit_call_edges(
    root: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    edges: &mut Vec<Edge>,
) {
    let file_qn = ctx.rel_path.to_owned();
    let mut state = WalkState {
        scopes: vec![HashMap::new()],
        ..WalkState::default()
    };
    walk(root, ctx, index, &file_qn, &mut state, edges);
}

fn walk(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    file_qn: &str,
    state: &mut WalkState,
    edges: &mut Vec<Edge>,
) {
    match node.kind() {
        "class_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "annotation_type_declaration"
        | "record_declaration" => {
            let Some(name) = node
                .child_by_field_name("name")
                .map(|name_node| node_text(name_node, ctx.source).to_owned())
            else {
                return;
            };
            let type_path = match state.type_path.as_deref() {
                Some(owner) => format!("{owner}.{name}"),
                None => name,
            };
            let previous = state.type_path.replace(type_path);
            state.scopes.push(HashMap::new());
            walk_children(node, ctx, index, file_qn, state, edges);
            state.scopes.pop();
            state.type_path = previous;
        }
        "method_declaration" => {
            let Some(name) = node
                .child_by_field_name("name")
                .map(|name_node| node_text(name_node, ctx.source).to_owned())
            else {
                return;
            };
            let Some(type_path) = state.type_path.clone() else {
                return;
            };
            enter_callable(
                node,
                ctx,
                index,
                file_qn,
                state,
                edges,
                format!("{}::method::{type_path}.{name}", ctx.rel_path),
            );
        }
        "constructor_declaration" => {
            let Some(type_path) = state.type_path.clone() else {
                return;
            };
            enter_callable(
                node,
                ctx,
                index,
                file_qn,
                state,
                edges,
                format!("{}::method::{type_path}.<init>", ctx.rel_path),
            );
        }
        "field_declaration" => {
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
                let Some(type_path) = state.type_path.clone() else {
                    continue;
                };
                let previous_method = state.method_qn.take();
                let previous_field = state
                    .field_qn
                    .replace(format!("{}::field::{type_path}.{field_name}", ctx.rel_path));
                let name_id = declarator.child_by_field_name("name").map(|n| n.id());
                let mut inner = declarator.walk();
                for child in declarator.named_children(&mut inner) {
                    if Some(child.id()) == name_id {
                        continue;
                    }
                    walk(child, ctx, index, file_qn, state, edges);
                }
                state.method_qn = previous_method;
                state.field_qn = previous_field;
            }
        }
        "static_initializer" => {
            let previous = state.method_qn.replace(file_qn.to_owned());
            let previous_field = state.field_qn.take();
            walk_children(node, ctx, index, file_qn, state, edges);
            state.method_qn = previous;
            state.field_qn = previous_field;
        }
        "block" if state.method_qn.is_none() && state.field_qn.is_none() => {
            let previous = state.method_qn.replace(file_qn.to_owned());
            state.scopes.push(HashMap::new());
            walk_children(node, ctx, index, file_qn, state, edges);
            state.scopes.pop();
            state.method_qn = previous;
        }
        "block" | "constructor_body" => {
            state.scopes.push(HashMap::new());
            walk_children(node, ctx, index, file_qn, state, edges);
            state.scopes.pop();
        }
        "local_variable_declaration" => {
            record_local_types(node, ctx, state);
            walk_children(node, ctx, index, file_qn, state, edges);
        }
        "method_invocation" => {
            emit_method_call(node, ctx, index, state, edges);
            walk_children(node, ctx, index, file_qn, state, edges);
        }
        "object_creation_expression" => {
            emit_constructor_call(node, ctx, index, state, edges);
            walk_children(node, ctx, index, file_qn, state, edges);
        }
        _ => walk_children(node, ctx, index, file_qn, state, edges),
    }
}

fn walk_children(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    file_qn: &str,
    state: &mut WalkState,
    edges: &mut Vec<Edge>,
) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk(child, ctx, index, file_qn, state, edges);
    }
}

fn enter_callable(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    file_qn: &str,
    state: &mut WalkState,
    edges: &mut Vec<Edge>,
    qn: String,
) {
    let mut scope = HashMap::new();
    if let Some(parameters) = node.child_by_field_name("parameters") {
        collect_parameter_types(parameters, ctx, &mut scope);
    }
    state.scopes.push(scope);
    let previous_method = state.method_qn.replace(qn);
    let previous_field = state.field_qn.take();
    walk_children(node, ctx, index, file_qn, state, edges);
    state.method_qn = previous_method;
    state.field_qn = previous_field;
    state.scopes.pop();
}

fn collect_parameter_types(
    parameters: TsNode<'_>,
    ctx: &ParseContext<'_>,
    scope: &mut HashMap<String, String>,
) {
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        if !matches!(
            parameter.kind(),
            "formal_parameter" | "spread_parameter" | "receiver_parameter" | "inferred_parameter"
        ) {
            continue;
        }
        let Some(type_text) = parameter
            .child_by_field_name("type")
            .map(|type_node| node_text(type_node, ctx.source))
        else {
            continue;
        };
        let Some(name) = parameter
            .child_by_field_name("name")
            .map(|name_node| node_text(name_node, ctx.source).to_owned())
        else {
            continue;
        };
        let declared = base_type_name(type_text);
        if !declared.is_empty() {
            scope.insert(name, declared);
        }
    }
}

fn record_local_types(node: TsNode<'_>, ctx: &ParseContext<'_>, state: &mut WalkState) {
    let Some(type_text) = node
        .child_by_field_name("type")
        .map(|type_node| node_text(type_node, ctx.source))
    else {
        return;
    };
    let declared = base_type_name(type_text);
    if declared.is_empty() {
        return;
    }
    let mut cursor = node.walk();
    let Some(scope) = state.scopes.last_mut() else {
        return;
    };
    for declarator in node.named_children(&mut cursor) {
        if declarator.kind() != "variable_declarator" {
            continue;
        }
        if let Some(name) = declarator
            .child_by_field_name("name")
            .map(|name_node| node_text(name_node, ctx.source).to_owned())
        {
            scope.insert(name, declared.clone());
        }
    }
}

fn emit_method_call(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    state: &WalkState,
    edges: &mut Vec<Edge>,
) {
    let Some(source_qn) = state.method_qn.as_deref().or(state.field_qn.as_deref()) else {
        return;
    };
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let callee = node_text(name_node, ctx.source).to_owned();
    if callee.is_empty() {
        return;
    }
    let object = node.child_by_field_name("object");
    let (receiver_kind, receiver_text, receiver_type) = receiver_info(object, ctx, index, state);
    let target = receiver_type
        .as_deref()
        .and_then(|receiver| resolve_local_type(index, receiver, state.type_path.as_deref()))
        .and_then(|local| local.methods.get(&callee).cloned());
    push_call_edge(
        edges,
        &CallSite {
            source_qn,
            file_path: ctx.rel_path,
            line: start_line(node),
            callee: &callee,
            receiver_kind,
            receiver_text,
            receiver_type,
            enclosing_type: state.type_path.as_deref(),
            direct_target: target.as_deref(),
        },
    );
}

fn emit_constructor_call(
    node: TsNode<'_>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    state: &WalkState,
    edges: &mut Vec<Edge>,
) {
    let Some(source_qn) = state.method_qn.as_deref().or(state.field_qn.as_deref()) else {
        return;
    };
    let Some(type_node) = node.child_by_field_name("type") else {
        return;
    };
    let declared = base_type_name(node_text(type_node, ctx.source));
    if declared.is_empty() {
        return;
    }
    let target = resolve_local_type(index, &declared, state.type_path.as_deref())
        .map(|local| local.qn.clone());
    push_call_edge(
        edges,
        &CallSite {
            source_qn,
            file_path: ctx.rel_path,
            line: start_line(node),
            callee: "<init>",
            receiver_kind: "new",
            receiver_text: Some(declared.clone()),
            receiver_type: Some(declared),
            enclosing_type: state.type_path.as_deref(),
            direct_target: target.as_deref(),
        },
    );
}

struct CallSite<'a> {
    source_qn: &'a str,
    file_path: &'a str,
    line: u32,
    callee: &'a str,
    receiver_kind: &'a str,
    receiver_text: Option<String>,
    receiver_type: Option<String>,
    enclosing_type: Option<&'a str>,
    direct_target: Option<&'a str>,
}

fn push_call_edge(edges: &mut Vec<Edge>, site: &CallSite<'_>) {
    let (target, tier, confidence) = match site.direct_target {
        Some(target) => (target.to_owned(), "same_file", 1.0),
        None => (site.callee.to_owned(), "text", 0.4),
    };
    let mut edge = tier_edge(
        EdgeKind::Calls,
        site.source_qn,
        &target,
        site.file_path,
        site.line,
        tier,
    );
    edge.confidence = confidence;
    edge.extra_json = serde_json::json!({
        "callee_name": site.callee,
        "receiver_text": site.receiver_text,
        "receiver_type": site.receiver_type,
        "receiver_kind": site.receiver_kind,
        "enclosing_type": site.enclosing_type,
    });
    edges.push(edge);
}

fn receiver_info(
    object: Option<TsNode<'_>>,
    ctx: &ParseContext<'_>,
    index: &LocalTypeIndex,
    state: &WalkState,
) -> (&'static str, Option<String>, Option<String>) {
    let Some(object) = object else {
        return ("implicit", None, state.type_path.clone());
    };
    let text = node_text(object, ctx.source).trim().to_owned();
    match object.kind() {
        "this" => ("this", Some("this".to_owned()), state.type_path.clone()),
        "super" => {
            let base = state
                .type_path
                .as_deref()
                .and_then(|type_path| index.get(type_path))
                .and_then(|local| local.bases.first())
                .cloned();
            ("super", Some("super".to_owned()), base)
        }
        "identifier" => {
            if let Some(declared) = lookup_variable(state, &text) {
                return ("identifier", Some(text), Some(declared));
            }
            if let Some(declared) = state
                .type_path
                .as_deref()
                .and_then(|type_path| lookup_field(index, type_path, &text))
            {
                return ("identifier", Some(text), Some(declared));
            }
            if looks_like_type(&text) {
                return ("type", Some(text.clone()), Some(text));
            }
            ("identifier", Some(text), None)
        }
        "field_access" => {
            let object_node = object.child_by_field_name("object");
            let field_node = object.child_by_field_name("field");
            let Some(field_node) = field_node else {
                return ("field", Some(text), None);
            };
            let field = node_text(field_node, ctx.source);
            if let Some(object_node) = object_node
                && object_node.kind() == "this"
                && let Some(declared) = state
                    .type_path
                    .as_deref()
                    .and_then(|type_path| lookup_field(index, type_path, field))
            {
                return ("field", Some(text), Some(declared));
            }
            if let Some(object_node) = object_node
                && object_node.kind() == "identifier"
            {
                let qualifier = node_text(object_node, ctx.source);
                if lookup_variable(state, qualifier).is_some() {
                    return ("field", Some(text), None);
                }
                if looks_like_type(qualifier) {
                    let nested = format!("{qualifier}.{field}");
                    return ("type", Some(text), Some(nested));
                }
            }
            if looks_like_type(&text) {
                return ("type", Some(text.clone()), Some(text));
            }
            ("field", Some(text), None)
        }
        "type_identifier" | "scoped_type_identifier" | "generic_type" => {
            let declared = base_type_name(&text);
            ("type", Some(text), Some(declared))
        }
        "object_creation_expression" => {
            let declared = object
                .child_by_field_name("type")
                .map(|type_node| base_type_name(node_text(type_node, ctx.source)))
                .unwrap_or_default();
            if declared.is_empty() {
                ("expression", Some(text), None)
            } else {
                ("new", Some(text), Some(declared))
            }
        }
        _ => ("expression", Some(text), None),
    }
}

fn lookup_variable(state: &WalkState, name: &str) -> Option<String> {
    for scope in state.scopes.iter().rev() {
        if let Some(declared) = scope.get(name) {
            return Some(declared.clone());
        }
    }
    None
}

fn lookup_field(index: &LocalTypeIndex, type_path: &str, field: &str) -> Option<String> {
    let mut current = Some(type_path);
    while let Some(path) = current {
        if let Some(local) = index.get(path) {
            if let Some(declared) = local.fields.get(field) {
                return Some(declared.clone());
            }
            for base in &local.bases {
                if let Some(base_local) = resolve_local_type(index, base, Some(path))
                    && let Some(declared) = base_local.fields.get(field)
                {
                    return Some(declared.clone());
                }
            }
        }
        current = path.rsplit_once('.').map(|(parent, _)| parent);
    }
    None
}

fn resolve_local_type<'a>(
    index: &'a LocalTypeIndex,
    name: &str,
    caller_type: Option<&str>,
) -> Option<&'a LocalType> {
    if name.is_empty() {
        return None;
    }
    if let Some(local) = index.get(name) {
        return Some(local);
    }
    let candidates: Vec<(&String, &LocalType)> = index
        .iter()
        .filter(|(path, _)| path.ends_with(&format!(".{name}")))
        .collect();
    if candidates.len() == 1 {
        return Some(candidates[0].1);
    }
    if let Some(caller_type) = caller_type {
        for (_, local) in &candidates {
            let tail = local
                .qn
                .split_once("::")
                .and_then(|(_, rest)| rest.split_once("::"))
                .map(|(_, tail)| tail);
            if tail.is_some_and(|tail| tail.starts_with(&format!("{caller_type}."))) {
                return Some(local);
            }
        }
    }
    None
}

fn looks_like_type(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
}
