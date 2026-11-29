//! Python annotation and receiver-type helpers for call resolution.
//!
//! Extracted from `python_calls.rs` so the walker stays under the module-size
//! threshold. All helpers are pure text/tree helpers with no graph state.

use std::collections::HashMap;

use tree_sitter::Node as TsNode;

use crate::ast_helpers::node_text;

/// Simple class-like type name from an annotation or dotted callee.
///
/// Handles `Foo`, `module.Foo`, `Foo[T]`, `Foo | None`, `Optional[Foo]`, and
/// `"Foo"` string annotations. Returns `None` for containers, primitives, and
/// anything that is not class-like (first character must be uppercase).
pub fn simple_type_name(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if text.is_empty() {
        return None;
    }
    // Optional[Foo] / list[Foo] / dict[str, Foo]: unwrap a single wrapper.
    if let Some((head, inner)) = text.split_once('[')
        && text.ends_with(']')
    {
        let head = head.trim();
        if head == "Optional" || head == "Annotated" {
            let inner = inner[..inner.len() - 1].trim();
            let first = inner.split(',').next().unwrap_or(inner).trim();
            return simple_type_name(first);
        }
        if matches!(
            head,
            "list" | "List" | "dict" | "Dict" | "set" | "Set" | "tuple" | "Tuple" | "type" | "Type"
        ) {
            return None;
        }
        text = &text[..text.find('[')?];
    }
    // Union: first non-None alternative (only when the text is a union, so
    // plain names never re-enter this function).
    if text.contains('|') {
        for part in text.split('|') {
            let candidate = part.trim().trim_matches('"').trim_matches('\'');
            if candidate == "None" || candidate.is_empty() {
                continue;
            }
            if let Some(name) = simple_type_name(candidate) {
                return Some(name);
            }
        }
        return None;
    }
    let tail = text
        .rsplit('.')
        .next()
        .unwrap_or(text)
        .trim()
        .trim_matches('"')
        .trim_matches('\'');
    if matches!(tail, "None" | "Any") {
        return None;
    }
    let first = tail.chars().next()?;
    (first.is_ascii_uppercase()).then(|| tail.to_owned())
}

/// Typed parameters of a function/method definition.
///
/// Returns `(parameter name, simple type name)` pairs for every annotated
/// parameter (`x: Foo`, `x: Foo = default`, `*args: Foo`).
pub(crate) fn parameter_types(parameters: TsNode<'_>, source: &[u8]) -> Vec<(String, String)> {
    let mut types = Vec::new();
    let mut cursor = parameters.walk();
    for child in parameters.children(&mut cursor) {
        if !child.is_named() {
            continue;
        }
        let type_node = child.child_by_field_name("type");
        let Some(type_node) = type_node else {
            continue;
        };
        let name_node = child.child_by_field_name("name").or_else(|| {
            let mut inner = child.walk();
            child
                .children(&mut inner)
                .find(|part| part.kind() == "identifier")
        });
        let Some(name_node) = name_node else {
            continue;
        };
        let name = node_text(name_node, source);
        if let Some(type_name) = simple_type_name(node_text(type_node, source)) {
            types.push((name.to_owned(), type_name));
        }
    }
    types
}

/// Simple type name from a function `return_type` annotation text.
pub fn return_type_name(raw: &str) -> Option<String> {
    simple_type_name(raw)
}

/// Transitive same-file base classes for `class` (depth-first, cycle-safe).
pub(crate) fn base_chain(class: &str, class_bases: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![class.to_owned()];
    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        let Some(bases) = class_bases.get(&current) else {
            continue;
        };
        for base in bases {
            if visited.insert(base.clone()) {
                chain.push(base.clone());
                stack.push(base.clone());
            }
        }
    }
    chain
}
