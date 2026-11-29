use super::*;

pub(super) fn function_value_node<'a>(node: TsNode<'a>, source: &[u8]) -> Option<TsNode<'a>> {
    match node.kind() {
        "function" | "function_expression" | "arrow_function" => Some(node),
        "call_expression" => {
            let function = node.child_by_field_name("function")?;
            if !matches!(
                node_text(function, source),
                "memo" | "forwardRef" | "React.memo"
            ) {
                return None;
            }
            first_function_argument(node)
        }
        _ => None,
    }
}

pub(super) fn first_function_argument(node: TsNode<'_>) -> Option<TsNode<'_>> {
    let args = node.child_by_field_name("arguments")?;
    let mut cursor = args.walk();
    args.children(&mut cursor).find(|child| {
        matches!(
            child.kind(),
            "function" | "function_expression" | "arrow_function"
        )
    })
}

pub(super) fn is_identifier_like(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c == '_' || c == '$' || c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c == '_' || c == '$' || c.is_ascii_alphanumeric())
}

pub(super) fn node_key(node: TsNode<'_>) -> JsTsNodeKey {
    JsTsNodeKey {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
    }
}

pub(super) fn has_captured_variable_declarator(node: TsNode<'_>, facts: &JsTsSyntaxFacts) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        child.kind() == "variable_declarator" && facts.variables.contains(&node_key(child))
    })
}

// ---------------------------------------------------------------------------
// Same-file call resolution (JavaScript / TypeScript)
// ---------------------------------------------------------------------------

fn import_binding_json(local: &str, imported: Option<&str>, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "local": local,
        "imported": imported,
        "kind": kind,
    })
}

pub(super) fn parse_js_import_bindings(statement: &str) -> Vec<serde_json::Value> {
    let trimmed = statement.trim().trim_end_matches(';').trim();
    let Some(rest) = trimmed.strip_prefix("import") else {
        return Vec::new();
    };
    let rest = rest.trim();
    if rest.starts_with('"') || rest.starts_with('\'') || rest.starts_with('`') {
        return Vec::new();
    }
    let clause = rest
        .split_once(" from ")
        .map(|(head, _)| head)
        .unwrap_or(rest);
    let mut bindings = Vec::new();
    let mut remaining = clause.trim();
    // `import type { A } from` / `import typeof { A } from`: drop the modifier
    // before parsing the clause, otherwise the braces are missed.
    for modifier in ["type ", "typeof "] {
        if let Some(stripped) = remaining.strip_prefix(modifier) {
            remaining = stripped.trim();
            break;
        }
    }

    if !remaining.starts_with('{')
        && !remaining.starts_with('*')
        && let Some((default_part, tail)) = remaining.split_once(',')
    {
        let default_local = default_part.trim();
        if !default_local.is_empty() {
            bindings.push(import_binding_json(
                default_local,
                Some("default"),
                "default",
            ));
        }
        remaining = tail.trim();
    }

    if remaining.starts_with("* as ") {
        let local = remaining.trim_start_matches("* as ").trim();
        if !local.is_empty() {
            bindings.push(import_binding_json(local, None, "namespace"));
        }
        return bindings;
    }

    if remaining.starts_with('{') && remaining.ends_with('}') {
        let inner = &remaining[1..remaining.len().saturating_sub(1)];
        for part in inner.split(',') {
            let entry = part.trim();
            if entry.is_empty() {
                continue;
            }
            // Inline type specifiers: `import { type A, b } from`.
            let entry = entry.strip_prefix("type ").unwrap_or(entry).trim();
            let (imported, local) = entry
                .split_once(" as ")
                .map(|(imported, local)| (imported.trim(), local.trim()))
                .unwrap_or((entry, entry));
            bindings.push(import_binding_json(local, Some(imported), "named"));
        }
        return bindings;
    }

    if !remaining.is_empty() {
        bindings.push(import_binding_json(remaining, Some("default"), "default"));
    }

    bindings
}

pub(super) fn merge_bindings(extra: &mut serde_json::Value, additions: Vec<serde_json::Value>) {
    if additions.is_empty() {
        return;
    }
    let Some(object) = extra.as_object_mut() else {
        return;
    };
    let bindings = object
        .entry("bindings")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    let Some(existing) = bindings.as_array_mut() else {
        return;
    };
    for addition in additions {
        let local = addition.get("local").cloned();
        let kind = addition.get("kind").cloned();
        let duplicate = existing.iter().any(|entry| {
            entry.get("local") == local.as_ref() && entry.get("kind") == kind.as_ref()
        });
        if !duplicate {
            existing.push(addition);
        }
    }
}

pub(super) fn parse_js_export_bindings(statement: &str) -> Vec<serde_json::Value> {
    let trimmed = statement.trim().trim_end_matches(';').trim();
    let Some(rest) = trimmed.strip_prefix("export") else {
        return Vec::new();
    };
    let rest = rest.trim();
    let mut bindings = Vec::new();
    if rest.starts_with("*") {
        let local = rest.strip_prefix("* as ").map(str::trim).unwrap_or("*");
        bindings.push(import_binding_json(local, None, "wildcard"));
        return bindings;
    }
    let Some(open) = rest.find('{') else {
        return bindings;
    };
    let Some(close) = rest[open..].find('}') else {
        return bindings;
    };
    let inner = &rest[open + 1..open + close];
    for part in inner.split(',') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        let entry = entry.strip_prefix("type ").unwrap_or(entry).trim();
        let (imported, local) = entry
            .split_once(" as ")
            .map(|(imported, local)| (imported.trim(), local.trim()))
            .unwrap_or((entry, entry));
        bindings.push(import_binding_json(local, Some(imported), "named"));
    }
    bindings
}

pub(super) fn resolve_js_calls(
    root: TsNode<'_>,
    source: &[u8],
    rel_path: &str,
    facts: &JsTsSyntaxFacts,
    nodes: &[Node],
) -> Vec<Edge> {
    let callables = callable_qn_map(nodes, true);
    let functions = function_qn_map(nodes);
    let members = member_qn_map(nodes);
    let class_fields = class_field_type_map(nodes);
    let mut edges = Vec::new();
    let mut scope: Vec<String> = Vec::new();
    let mut var_types: Vec<HashMap<String, String>> = Vec::new();
    walk_js_calls(
        root,
        source,
        rel_path,
        facts,
        &callables,
        &functions,
        &members,
        &class_fields,
        &mut scope,
        &mut var_types,
        &mut edges,
    );
    edges
}

/// (owner, member) -> qualified name for class members and object-literal
/// function members (`ShapeCache.delete`, `Debug.setupInterval`).
fn member_qn_map(nodes: &[Node]) -> HashMap<(String, String), String> {
    let mut map = HashMap::new();
    for node in nodes {
        if !matches!(node.kind, NodeKind::Function | NodeKind::Method) {
            continue;
        }
        let Some((_, rest)) = node.qualified_name.split_once("::") else {
            continue;
        };
        let Some((_, tail)) = rest.split_once("::") else {
            continue;
        };
        let Some((owner, name)) = tail.rsplit_once('.') else {
            continue;
        };
        map.insert(
            (owner.to_owned(), name.to_owned()),
            node.qualified_name.clone(),
        );
    }
    map
}

fn property_function<'a>(node: TsNode<'a>, source: &[u8]) -> Option<(String, TsNode<'a>)> {
    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("property"))?;
    let name = node_text(name_node, source).to_owned();
    if name.is_empty() || name.starts_with('[') {
        return None;
    }
    let value = node.child_by_field_name("value")?;
    let function = function_value_node(value, source)?;
    Some((name, function))
}

/// Owner name of a function-valued class property or object-literal member.
fn function_member_owner(node: TsNode<'_>, source: &[u8]) -> Option<String> {
    let parent = node.parent()?;
    match parent.kind() {
        "class_body" => parent
            .parent()
            .and_then(|class| class.child_by_field_name("name"))
            .map(|name| node_text(name, source).to_owned()),
        "object" => parent
            .parent()
            .filter(|declarator| declarator.kind() == "variable_declarator")
            .and_then(|declarator| declarator.child_by_field_name("name"))
            .map(|name| node_text(name, source).to_owned()),
        _ => None,
    }
}

fn caller_member_owner(qualified_name: &str) -> Option<&str> {
    let (_, rest) = qualified_name.split_once("::")?;
    let (_, tail) = rest.split_once("::")?;
    tail.rsplit_once('.').map(|(owner, _)| owner)
}

/// Receiver root for qualified member lookup (`ShapeCache.cache` -> `ShapeCache`,
/// `this.foo` -> the current class).
fn receiver_owner(receiver: &str, caller_qn: &str) -> Option<String> {
    if receiver == "this" {
        return caller_member_owner(caller_qn).map(str::to_owned);
    }
    let root = receiver
        .split(['.', '[', '(', ')'])
        .next()
        .unwrap_or(receiver)
        .trim();
    (!root.is_empty() && root != "this").then(|| root.to_owned())
}

fn qualified_member(
    members: &HashMap<(String, String), String>,
    receiver: Option<&str>,
    name: &str,
    caller_qn: &str,
) -> Option<String> {
    let owner = receiver_owner(receiver?, caller_qn)?;
    members.get(&(owner, name.to_owned())).cloned()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_js_calls<'a>(
    node: TsNode<'a>,
    source: &[u8],
    rel_path: &str,
    facts: &JsTsSyntaxFacts,
    callables: &HashMap<String, String>,
    functions: &HashMap<String, String>,
    members: &HashMap<(String, String), String>,
    class_fields: &HashMap<(String, String), String>,
    scope: &mut Vec<String>,
    var_types: &mut Vec<HashMap<String, String>>,
    edges: &mut Vec<Edge>,
) {
    let kind = node.kind();
    let key = node_key(node);
    let is_function_scope = facts.functions.contains(&key) || facts.methods.contains(&key);
    if std::env::var("ATLAS_DEBUG_TSTYPE").is_ok() && kind == "function_declaration" {
        eprintln!(
            "FN SCOPE? {} contains={}",
            node_text(node, source).split('{').next().unwrap_or(""),
            is_function_scope
        );
    }

    if is_function_scope {
        let pushed = if let Some(name_node) = node.child_by_field_name("name") {
            let name = node_text(name_node, source);
            let lookup = if name == "constructor" {
                "<constructor>"
            } else {
                name
            };
            if let Some(qn) = callables.get(lookup) {
                scope.push(qn.clone());
                true
            } else {
                false
            }
        } else {
            false
        };
        let mut locals = HashMap::new();
        if let Some(parameters) = node.child_by_field_name("parameters") {
            collect_parameter_types(parameters, source, &mut locals);
        }
        var_types.push(locals);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk_js_calls(
                child,
                source,
                rel_path,
                facts,
                callables,
                functions,
                members,
                class_fields,
                scope,
                var_types,
                edges,
            );
        }
        var_types.pop();
        if pushed {
            scope.pop();
        }
        return;
    }

    if matches!(kind, "public_field_definition" | "field_definition")
        && let Some((name, function)) = property_function(node, source)
    {
        let pushed = function_member_owner(node, source)
            .and_then(|owner| members.get(&(owner, name)).cloned())
            .map(|qn| {
                scope.push(qn);
            })
            .is_some();
        let mut locals = HashMap::new();
        if let Some(parameters) = function.child_by_field_name("parameters") {
            collect_parameter_types(parameters, source, &mut locals);
        }
        var_types.push(locals);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk_js_calls(
                child,
                source,
                rel_path,
                facts,
                callables,
                functions,
                members,
                class_fields,
                scope,
                var_types,
                edges,
            );
        }
        var_types.pop();
        if pushed {
            scope.pop();
        }
        return;
    }

    if matches!(kind, "public_field_definition" | "field_definition")
        && let Some(name_node) = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("property"))
    {
        let name = node_text(name_node, source);
        if !name.is_empty()
            && !name.starts_with('[')
            && let Some(owner) = function_member_owner(node, source)
        {
            // Value-property initializer calls attribute to the field.
            scope.push(format!("{}::field::{owner}.{name}", rel_path));
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_js_calls(
                    child,
                    source,
                    rel_path,
                    facts,
                    callables,
                    functions,
                    members,
                    class_fields,
                    scope,
                    var_types,
                    edges,
                );
            }
            scope.pop();
            return;
        }
    }

    if kind == "pair"
        && let Some(key_node) = node.child_by_field_name("key")
    {
        let key_text = node_text(key_node, source).trim_matches(['"', '\'']);
        let function = node
            .child_by_field_name("value")
            .and_then(|value| function_value_node(value, source));
        if let Some(function) = function
            && is_identifier_like(key_text)
        {
            let pushed = function_member_owner(node, source)
                .and_then(|owner| members.get(&(owner, key_text.to_owned())).cloned())
                .map(|qn| {
                    scope.push(qn);
                })
                .is_some();
            let mut locals = HashMap::new();
            if let Some(parameters) = function.child_by_field_name("parameters") {
                collect_parameter_types(parameters, source, &mut locals);
            }
            var_types.push(locals);
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_js_calls(
                    child,
                    source,
                    rel_path,
                    facts,
                    callables,
                    functions,
                    members,
                    class_fields,
                    scope,
                    var_types,
                    edges,
                );
            }
            var_types.pop();
            if pushed {
                scope.pop();
            }
            return;
        }
    }

    if facts.variables.contains(&key) {
        let value = node.child_by_field_name("value");
        // Record local/field types for receiver narrowing.
        if let Some(name_node) = node.child_by_field_name("name")
            && let Some(value) = value
            && let Some(declared) = declared_value_type(node, value, source)
        {
            let name = node_text(name_node, source).to_owned();
            if let Some(locals) = var_types.last_mut() {
                locals.insert(name, declared);
            }
        }
        if let Some(value) = value
            && function_value_node(value, source).is_some()
        {
            let name = node
                .child_by_field_name("name")
                .map(|name_node| node_text(name_node, source).to_owned());
            let pushed = name
                .as_ref()
                .and_then(|name| callables.get(name).cloned())
                .map(|qn| {
                    scope.push(qn);
                })
                .is_some();
            let mut locals = HashMap::new();
            if let Some(function) = function_value_node(value, source)
                && let Some(parameters) = function.child_by_field_name("parameters")
            {
                collect_parameter_types(parameters, source, &mut locals);
            }
            var_types.push(locals);
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                walk_js_calls(
                    child,
                    source,
                    rel_path,
                    facts,
                    callables,
                    functions,
                    members,
                    class_fields,
                    scope,
                    var_types,
                    edges,
                );
            }
            var_types.pop();
            if pushed {
                scope.pop();
            }
            return;
        }
    }

    if kind == "new_expression" {
        let caller_qn = scope.last().cloned().unwrap_or_else(|| rel_path.to_owned());
        if let Some(ctor_node) = node.child_by_field_name("constructor") {
            let text = node_text(ctor_node, source).trim().to_owned();
            if !text.is_empty() {
                let last = text.rsplit('.').next().unwrap_or(&text).to_owned();
                let receiver = text
                    .rsplit_once('.')
                    .map(|(receiver, _)| receiver.to_owned())
                    .unwrap_or_else(|| last.clone());
                let target = members
                    .get(&(last.clone(), "<constructor>".to_owned()))
                    .cloned();
                let (callee, same_file) = match target {
                    Some(qn) => (qn, true),
                    None => ("<constructor>".to_owned(), false),
                };
                if callee != caller_qn {
                    let mut edge = call_edge(
                        &caller_qn,
                        &callee,
                        rel_path,
                        start_line(node),
                        &text,
                        Some(receiver.as_str()),
                        same_file,
                    );
                    if let Some(extra) = edge.extra_json.as_object_mut() {
                        extra.insert("receiver_type".to_owned(), serde_json::Value::String(last));
                        extra.insert(
                            "receiver_kind".to_owned(),
                            serde_json::Value::String("new".to_owned()),
                        );
                    }
                    edges.push(edge);
                }
            }
        }
    }

    if facts.calls.contains(&key) && kind == "call_expression" {
        // Module-scope and anonymous callback calls attribute to the file.
        let caller_qn = scope.last().cloned().unwrap_or_else(|| rel_path.to_owned());
        let called = node
            .child_by_field_name("function")
            .and_then(|f| call_target(f, source, "member_expression", "property", "object"));
        if let Some((text, name, receiver)) = called
            && !is_self_call(&caller_qn, &name, receiver.as_deref())
        {
            let receiver_type = receiver.as_deref().and_then(|receiver| {
                receiver_declared_type(receiver, &caller_qn, var_types, class_fields)
            });
            let mut target = qualified_member(members, receiver.as_deref(), &name, &caller_qn);
            let mut typed_unresolved = None;
            if target.is_none()
                && let Some(ref receiver_type) = receiver_type
            {
                target = members.get(&(receiver_type.clone(), name.clone())).cloned();
                if target.is_none() {
                    typed_unresolved = Some(receiver_type.clone());
                }
            }
            if target.is_none() && receiver.is_none() {
                target = functions.get(&name).cloned();
            }
            if target.is_none() && typed_unresolved.is_none() {
                target = callables.get(&name).cloned();
            }
            if let Some(callee_qn) = target
                && callee_qn != caller_qn
            {
                edges.push(call_edge(
                    &caller_qn,
                    &callee_qn,
                    rel_path,
                    start_line(node),
                    &text,
                    receiver.as_deref(),
                    true,
                ));
            } else if let Some(receiver_type) = typed_unresolved {
                let mut edge = call_edge(
                    &caller_qn,
                    &name,
                    rel_path,
                    start_line(node),
                    &text,
                    receiver.as_deref(),
                    false,
                );
                if let Some(extra) = edge.extra_json.as_object_mut() {
                    extra.insert(
                        "receiver_type".to_owned(),
                        serde_json::Value::String(receiver_type),
                    );
                    extra.insert(
                        "receiver_kind".to_owned(),
                        serde_json::Value::String("typed".to_owned()),
                    );
                }
                edges.push(edge);
            } else if !text.is_empty() {
                edges.push(call_edge(
                    &caller_qn,
                    &text,
                    rel_path,
                    start_line(node),
                    &text,
                    receiver.as_deref(),
                    false,
                ));
            }
        }
    }

    if matches!(kind, "jsx_opening_element" | "jsx_self_closing_element")
        && let Some((text, name, receiver)) = jsx_call_target(node, source)
    {
        let caller_qn = scope.last().cloned().unwrap_or_else(|| rel_path.to_owned());
        let target = qualified_member(members, receiver.as_deref(), &name, &caller_qn)
            .or_else(|| callables.get(&name).cloned());
        if let Some(callee_qn) = target
            && callee_qn != caller_qn
        {
            edges.push(call_edge(
                &caller_qn,
                &callee_qn,
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                true,
            ));
        } else if !text.is_empty() {
            edges.push(call_edge(
                &caller_qn,
                &text,
                rel_path,
                start_line(node),
                &text,
                receiver.as_deref(),
                false,
            ));
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_js_calls(
            child,
            source,
            rel_path,
            facts,
            callables,
            functions,
            members,
            class_fields,
            scope,
            var_types,
            edges,
        );
    }
}

fn function_qn_map(nodes: &[Node]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for node in nodes {
        if node.kind == NodeKind::Function {
            map.insert(node.name.clone(), node.qualified_name.clone());
        }
    }
    map
}

fn class_field_type_map(nodes: &[Node]) -> HashMap<(String, String), String> {
    let mut map = HashMap::new();
    for node in nodes {
        if node.kind != NodeKind::Variable {
            continue;
        }
        let Some((_, rest)) = node.qualified_name.split_once("::field::") else {
            continue;
        };
        let Some((owner, name)) = rest.rsplit_once('.') else {
            continue;
        };
        let Some(declared) = node.extra_json.get("type").and_then(|value| value.as_str()) else {
            continue;
        };
        if !declared.is_empty() {
            map.insert((owner.to_owned(), name.to_owned()), declared.to_owned());
        }
    }
    map
}

fn collect_parameter_types(
    parameters: TsNode<'_>,
    source: &[u8],
    scope: &mut HashMap<String, String>,
) {
    let mut cursor = parameters.walk();
    for parameter in parameters.named_children(&mut cursor) {
        if !matches!(
            parameter.kind(),
            "required_parameter" | "optional_parameter" | "identifier"
        ) {
            continue;
        }
        let text = node_text(parameter, source);
        let declared = parameter
            .child_by_field_name("type")
            .map(|type_node| ts_declared_type(node_text(type_node, source)))
            .or_else(|| text.split_once(':').map(|(_, ty)| ts_declared_type(ty)))
            .unwrap_or_default();
        let name = parameter
            .child_by_field_name("name")
            .or_else(|| parameter.child_by_field_name("pattern"))
            .map(|name_node| node_text(name_node, source).to_owned())
            .or_else(|| text.split(':').next().map(str::to_owned))
            .unwrap_or_default();
        let name = name
            .trim()
            .trim_start_matches("...")
            .trim_start_matches("readonly ")
            .trim()
            .to_owned();
        if !declared.is_empty() && is_identifier_like(&name) {
            scope.insert(name, declared);
        }
    }
}

fn declared_value_type(declarator: TsNode<'_>, value: TsNode<'_>, source: &[u8]) -> Option<String> {
    if let Some(annotation) = declarator.child_by_field_name("type") {
        let declared = ts_declared_type(node_text(annotation, source));
        if !declared.is_empty() {
            return Some(declared);
        }
    }
    if value.kind() == "new_expression"
        && let Some(ctor) = value.child_by_field_name("constructor")
    {
        let declared = ts_declared_type(node_text(ctor, source));
        if !declared.is_empty() {
            return Some(declared);
        }
    }
    None
}

/// Strip TS type wrappers down to a single repo type name.
fn ts_declared_type(text: &str) -> String {
    let mut text = text.trim();
    if let Some(rest) = text.strip_prefix("readonly ") {
        text = rest.trim();
    }
    let text = text.split('<').next().unwrap_or(text);
    let text = text.split('|').next().unwrap_or(text);
    let text = text.trim().trim_end_matches("[]").trim();
    let text = text.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '.' && ch != '_');
    if matches!(
        text,
        "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "void"
            | "null"
            | "undefined"
            | "boolean[]"
    ) {
        return String::new();
    }
    text.to_owned()
}

fn receiver_declared_type(
    receiver: &str,
    caller_qn: &str,
    var_types: &[HashMap<String, String>],
    class_fields: &HashMap<(String, String), String>,
) -> Option<String> {
    let parts: Vec<&str> = receiver.split('.').collect();
    let first = *parts.first()?;
    let mut declared = if first == "this" {
        caller_member_owner(caller_qn)?.to_owned()
    } else {
        var_types
            .iter()
            .rev()
            .find_map(|scope| scope.get(first).cloned())?
    };
    for part in parts.iter().skip(1) {
        declared = class_fields
            .get(&(declared.clone(), (*part).to_owned()))?
            .clone();
    }
    Some(declared)
}

fn jsx_call_target(node: TsNode<'_>, source: &[u8]) -> Option<(String, String, Option<String>)> {
    let name_node = node.child_by_field_name("name").or_else(|| {
        let mut cursor = node.walk();
        node.children(&mut cursor).find(|child| {
            matches!(
                child.kind(),
                "identifier" | "nested_identifier" | "member_expression" | "jsx_identifier"
            )
        })
    })?;
    let text = node_text(name_node, source).to_owned();
    if text.is_empty() || text.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
        return None;
    }
    if let Some((receiver, name)) = text.rsplit_once('.') {
        return Some((text.clone(), name.to_owned(), Some(receiver.to_owned())));
    }
    Some((text.clone(), text, None))
}

pub(super) fn is_self_call(caller_qn: &str, callee_name: &str, receiver: Option<&str>) -> bool {
    if receiver.is_some() {
        return false;
    }
    caller_simple_name(caller_qn) == callee_name
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
