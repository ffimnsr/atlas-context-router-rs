//! Weak same-package call-target resolution.
//!
//! Extracted from `call_resolution.rs` so that file stays below the 1,000 LOC
//! threshold and reachability guard work can build on the same helpers without
//! duplicating heuristics.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Node, NodeKind};
use atlas_store_sqlite::{CallLookupNode, Store};
use camino::Utf8Path;

/// Call-site metadata captured by the parser in `Edge.extra_json`.
#[derive(Debug, Clone)]
pub(crate) struct CallMeta {
    pub(crate) callee_name: String,
    pub(crate) receiver_text: Option<String>,
    pub(crate) receiver_type: Option<String>,
    /// `implicit`, `this`, `super`, `identifier`, `field`, `type`, `new`, or
    /// `expression`; Java resolution uses it to pick a receiver strategy.
    pub(crate) receiver_kind: Option<String>,
    /// Dotted owner path of the declaring type (`Outer.Inner`), used when the
    /// call has an implicit receiver.
    pub(crate) enclosing_type: Option<String>,
    /// True when the nearest enclosing callable is `static`; anonymous bodies
    /// then have no enclosing instance and may only reach static members.
    pub(crate) enclosing_static: Option<bool>,
}

/// Import binding captured from an `Import` node.
#[derive(Debug, Clone)]
pub(crate) struct ImportBinding {
    pub(crate) source: String,
    pub(crate) local: String,
    pub(crate) imported: Option<String>,
    pub(crate) kind: String,
    pub(crate) relative_level: usize,
    /// True when the declaration is an `export {..} from` re-export rather
    /// than an import; re-exports resolve symbols but do not create direct
    /// `IMPORTS_FROM` file edges.
    pub(crate) reexport: bool,
}

pub(crate) fn call_meta(edge: &atlas_core::Edge) -> Option<CallMeta> {
    let extra = edge.extra_json.as_object()?;
    let callee_name = extra.get("callee_name")?.as_str()?.to_owned();
    let receiver_text = extra
        .get("receiver_text")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    let receiver_type = extra
        .get("receiver_type")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    let receiver_kind = extra
        .get("receiver_kind")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    let enclosing_type = extra
        .get("enclosing_type")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    let enclosing_static = extra
        .get("enclosing_static")
        .and_then(|value| value.as_bool());
    Some(CallMeta {
        callee_name,
        receiver_text,
        receiver_type,
        receiver_kind,
        enclosing_type,
        enclosing_static,
    })
}

pub(crate) fn collect_import_bindings(nodes: &[Node]) -> Vec<ImportBinding> {
    let mut bindings = Vec::new();
    for node in nodes {
        if node.kind != NodeKind::Import {
            continue;
        }
        let Some(extra) = node.extra_json.as_object() else {
            continue;
        };
        let Some(source) = extra.get("source").and_then(|value| value.as_str()) else {
            continue;
        };
        let Some(items) = extra.get("bindings").and_then(|value| value.as_array()) else {
            continue;
        };
        for item in items {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            let Some(local) = item_obj.get("local").and_then(|value| value.as_str()) else {
                continue;
            };
            let imported = item_obj
                .get("imported")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            let kind = item_obj
                .get("kind")
                .and_then(|value| value.as_str())
                .unwrap_or("module")
                .to_owned();
            let relative_level = extra
                .get("relative_level")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as usize;
            bindings.push(ImportBinding {
                source: source.to_owned(),
                local: local.to_owned(),
                imported,
                kind,
                relative_level,
                reexport: node.qualified_name.contains("::reexport::"),
            });
        }
    }
    bindings
}

/// Preloaded, read-only callable/type index shared across Rayon workers during
/// `reconcile_call_targets`.
///
/// Uses nested `language -> name -> Vec<CallLookupNode>` maps so lookups borrow
/// slices without allocating key tuples or cloning `Node`/`extra_json` values.
#[derive(Debug, Default)]
pub(crate) struct CallTargetIndex {
    callables: HashMap<String, HashMap<String, Vec<CallLookupNode>>>,
    types: HashMap<String, HashMap<String, Vec<CallLookupNode>>>,
    by_qname: HashMap<String, CallLookupNode>,
}

impl CallTargetIndex {
    pub(crate) fn load(
        store: &Store,
        allowed_repo_ids: &HashSet<String>,
        include_typed_values: bool,
    ) -> Result<Self> {
        let rows = store.call_lookup_nodes_for_repos(allowed_repo_ids, include_typed_values)?;
        let mut callables: HashMap<String, HashMap<String, Vec<CallLookupNode>>> = HashMap::new();
        let mut types: HashMap<String, HashMap<String, Vec<CallLookupNode>>> = HashMap::new();
        let mut by_qname: HashMap<String, CallLookupNode> = HashMap::new();

        for node in rows {
            match by_qname.get(&node.qualified_name) {
                Some(existing)
                    if (existing.line_start, existing.qualified_name.as_str())
                        <= (node.line_start, node.qualified_name.as_str()) => {}
                _ => {
                    by_qname.insert(node.qualified_name.clone(), node.clone());
                }
            }
            match node.kind {
                NodeKind::Function | NodeKind::Method | NodeKind::Test => {
                    callables
                        .entry(node.language.clone())
                        .or_default()
                        .entry(node.name.clone())
                        .or_default()
                        .push(node);
                }
                NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Enum => {
                    types
                        .entry(node.language.clone())
                        .or_default()
                        .entry(node.name.clone())
                        .or_default()
                        .push(node);
                }
                _ => {}
            }
        }

        Ok(Self {
            callables,
            types,
            by_qname,
        })
    }

    pub(crate) fn by_qname(&self, qname: &str) -> Option<&CallLookupNode> {
        self.by_qname.get(qname)
    }

    pub(crate) fn has_candidate(&self, language: &str, callee_name: &str) -> bool {
        let (funcs, types) = self.candidate_slices(language, callee_name);
        !funcs.is_empty() || !types.is_empty()
    }

    /// Borrow all callable candidates (plus type constructors for Python/JS/TS)
    /// matching `(language, callee_name)` with zero heap allocation.
    pub(crate) fn candidate_slices<'a>(
        &'a self,
        language: &str,
        callee_name: &str,
    ) -> (&'a [CallLookupNode], &'a [CallLookupNode]) {
        let funcs = self
            .callables
            .get(language)
            .and_then(|by_name| by_name.get(callee_name))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let types = if matches!(language, "python" | "javascript" | "typescript") {
            self.types
                .get(language)
                .and_then(|by_name| by_name.get(callee_name))
                .map(Vec::as_slice)
                .unwrap_or(&[])
        } else {
            &[]
        };
        (funcs, types)
    }
}

/// Inputs for weak same-package resolution.
pub(crate) struct SamePackageContext<'a> {
    pub(crate) index: &'a CallTargetIndex,
    pub(crate) owner_map: &'a HashMap<String, Option<String>>,
    pub(crate) language: &'a str,
    pub(crate) path: &'a str,
}

/// Resolve a call from a weak same-package fallback without cloning `Node`s.
pub(crate) fn resolve_same_package_target<'a>(
    ctx: &SamePackageContext<'a>,
    meta: &CallMeta,
) -> Option<(&'a CallLookupNode, &'static str, f32)> {
    // An unknown Python receiver (`self._r`, `jar`) gives no evidence that a
    // repo-unique method with the same name is the target; never guess.
    if ctx.language == "python" && meta.receiver_text.is_some() && meta.receiver_type.is_none() {
        return None;
    }

    let (funcs, types) = ctx.index.candidate_slices(ctx.language, &meta.callee_name);
    if funcs.is_empty() && types.is_empty() {
        return None;
    }

    let mut candidates: Vec<&'a CallLookupNode> = Vec::with_capacity(funcs.len() + types.len());
    for node in funcs.iter().chain(types.iter()) {
        // Interface method specs are declarations, not implementations. A weak
        // name-only guess must prefer the concrete method; interface-typed calls
        // are resolved by the typed pass instead.
        if node.is_interface_method {
            continue;
        }
        // A bare Python call cannot reach a method of an unrelated class; only
        // module functions and type constructors are plausible targets.
        if ctx.language == "python" && meta.receiver_text.is_none() && node.kind == NodeKind::Method
        {
            continue;
        }
        candidates.push(node);
    }

    if let Some(receiver_hint) = meta
        .receiver_type
        .as_deref()
        .or_else(|| meta.receiver_text.as_deref().and_then(receiver_type_hint))
    {
        let receiver_matches: Vec<&'a CallLookupNode> = candidates
            .iter()
            .copied()
            .filter(|node| matches_receiver_hint(node, receiver_hint))
            .collect();
        if !receiver_matches.is_empty() {
            candidates = receiver_matches;
        }
    }

    let current_owner = ctx.owner_map.get(ctx.path).and_then(|o| o.as_deref());
    let current_dir = Utf8Path::new(ctx.path)
        .parent()
        .unwrap_or_else(|| Utf8Path::new(""));

    if let Some(current_owner) = current_owner {
        if ctx.language == "go" {
            // Go packages are directories. A repo-unique name in another
            // directory is a different package, so only same-directory
            // candidates are evidence.
            return unique_ref(
                candidates
                    .into_iter()
                    .filter(|node| node.file_path != ctx.path)
                    .filter(|node| same_dir(current_dir, &node.file_path)),
            )
            .map(|node| (node, "same_package", 0.65));
        }

        if let Some(node) = unique_ref(
            candidates
                .iter()
                .copied()
                .filter(|node| node.file_path != ctx.path)
                .filter(|node| {
                    ctx.owner_map
                        .get(&node.file_path)
                        .and_then(|o| o.as_deref())
                        == Some(current_owner)
                }),
        ) {
            return Some((node, "same_package", 0.65));
        }

        // A registered dependency repo's unique target is the only remaining
        // owner-scoped evidence before directory proximity.
        if let Some(node) = unique_ref(
            candidates
                .iter()
                .copied()
                .filter(|node| node.file_path != ctx.path)
                .filter(|node| {
                    ctx.owner_map
                        .get(&node.file_path)
                        .and_then(|o| o.as_deref())
                        .is_some_and(|owner| owner != current_owner)
                }),
        ) {
            return Some((node, "same_package", 0.65));
        }

        return unique_ref(
            candidates
                .into_iter()
                .filter(|node| node.file_path != ctx.path)
                .filter(|node| same_dir(current_dir, &node.file_path)),
        )
        .map(|node| (node, "same_package", 0.65));
    }

    unique_ref(
        candidates
            .into_iter()
            .filter(|node| node.file_path != ctx.path)
            .filter(|node| same_dir(current_dir, &node.file_path)),
    )
    .map(|node| (node, "same_package", 0.65))
}

fn receiver_type_hint(receiver: &str) -> Option<&str> {
    let receiver = receiver.trim();
    if receiver.is_empty() {
        return None;
    }

    let receiver = receiver
        .split('<')
        .next()
        .unwrap_or(receiver)
        .trim_matches('&')
        .trim();

    receiver
        .rsplit("::")
        .next()
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
}

fn matches_receiver_hint(node: &CallLookupNode, receiver_hint: &str) -> bool {
    method_receiver_name(node).is_some_and(|candidate| candidate == receiver_hint)
}

fn method_receiver_name(node: &CallLookupNode) -> Option<&str> {
    node.parent_name
        .as_deref()
        .and_then(|parent| parent.contains("::impl::").then_some(parent))
        .and_then(|parent| parent.rsplit("::impl::").next())
        .and_then(|tail| tail.rsplit("::").next())
        .or_else(|| {
            let (_, tail) = node.qualified_name.split_once("::method::")?;
            tail.rsplit_once("::")
                .map(|(receiver, _)| receiver)
                .or_else(|| tail.rsplit_once('.').map(|(receiver, _)| receiver))
        })
}

fn same_dir(current_dir: &Utf8Path, candidate_path: &str) -> bool {
    Utf8Path::new(candidate_path)
        .parent()
        .map(|parent| parent == current_dir)
        .unwrap_or(false)
}

pub(crate) fn unique_ref<'a>(
    mut iter: impl Iterator<Item = &'a CallLookupNode>,
) -> Option<&'a CallLookupNode> {
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    Some(first)
}
