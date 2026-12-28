//! Helper functions for call-target reconciliation (import target matching,
//! cross-repo edge annotation, reachability metadata updates, and fast JSON
//! pre-filtering).

use std::collections::HashSet;

use atlas_core::Edge;
use atlas_repo::RepoRegistry;
use atlas_store_sqlite::CallLookupNode;
use camino::Utf8Path;

use crate::import_files::{
    ResolverConfig, follow_js_ts_reexports, follow_python_reexports, resolve_import_files,
};
use crate::package_resolution::{CallMeta, CallTargetIndex, ImportBinding, unique_ref};
use crate::reachability::ReachabilityStatus;

#[derive(Clone)]
pub(super) struct ResolutionContext<'a> {
    pub(super) target_index: &'a CallTargetIndex,
    pub(super) repo_root: &'a Utf8Path,
    pub(super) path: &'a str,
    pub(super) language: &'a str,
    pub(super) config: &'a ResolverConfig,
    pub(super) source_repo_id: &'a str,
    pub(super) allowed_repo_ids: &'a HashSet<String>,
}

pub(super) fn language_for_path(path: &str) -> &'static str {
    if path.ends_with(".rs") { "rust" } else { "" }
}

fn ensure_object_mut(
    value: &mut serde_json::Value,
) -> &mut serde_json::Map<String, serde_json::Value> {
    if !value.is_object() {
        *value = serde_json::Value::Object(serde_json::Map::new());
    }
    value.as_object_mut().expect("value is an object")
}

pub(super) fn write_reachability(edge: &mut Edge, status: Option<ReachabilityStatus>) {
    let extra = ensure_object_mut(&mut edge.extra_json);
    extra.remove("reachability");
    match status {
        Some(status) => {
            extra.insert(
                "reachability".to_owned(),
                serde_json::Value::String(status.as_str().to_owned()),
            );
            extra.remove("unresolved");
        }
        None => {
            extra.remove("reachability");
        }
    }
}

pub(super) fn reject_weak_edge(edge: &mut Edge, meta: &CallMeta) {
    edge.target_qn = meta.callee_name.clone();
    edge.confidence_tier = None;
    edge.confidence = 0.0;
    let extra = ensure_object_mut(&mut edge.extra_json);
    extra.remove("reachability");
    extra.insert("unresolved".to_owned(), serde_json::Value::Bool(true));
}

pub(super) fn allowed_repo_ids(repo_root: &Utf8Path, source_repo_id: &str) -> HashSet<String> {
    let mut allowed = HashSet::from([source_repo_id.to_owned()]);
    let Some(registry) = load_nearest_registry(repo_root) else {
        return allowed;
    };
    for entry in &registry.registrations {
        if entry.repo_id == source_repo_id {
            for dependency in &entry.dependencies {
                allowed.insert(dependency.repo_id.clone());
            }
            if let Some(parent_repo_id) = &entry.relationship.parent_repo_id {
                allowed.insert(parent_repo_id.clone());
            }
        }
        if entry
            .dependencies
            .iter()
            .any(|dependency| dependency.repo_id == source_repo_id)
            || entry.relationship.parent_repo_id.as_deref() == Some(source_repo_id)
        {
            allowed.insert(entry.repo_id.clone());
        }
    }
    allowed
}

fn load_nearest_registry(repo_root: &Utf8Path) -> Option<RepoRegistry> {
    for ancestor in repo_root.ancestors() {
        let path = atlas_repo::registry_path(ancestor);
        if path.exists() {
            return RepoRegistry::load(ancestor).ok();
        }
    }
    None
}

pub(super) fn annotate_cross_repo_edge(
    edge: &mut Edge,
    source_repo_id: &str,
    target_node: &CallLookupNode,
    tier: &str,
) {
    let target_repo_id = if target_node.repo_id.is_empty() {
        source_repo_id
    } else {
        target_node.repo_id.as_str()
    };
    let extra = ensure_object_mut(&mut edge.extra_json);
    extra.insert(
        "source_repo".to_owned(),
        serde_json::Value::String(source_repo_id.to_owned()),
    );
    extra.insert(
        "target_repo".to_owned(),
        serde_json::Value::String(target_repo_id.to_owned()),
    );
    let relationship_reason = if target_repo_id == source_repo_id {
        "import"
    } else {
        "dependency"
    };
    extra.insert(
        "relationship_reason".to_owned(),
        serde_json::Value::String(relationship_reason.to_owned()),
    );
    extra.insert(
        "confidence_tier_label".to_owned(),
        serde_json::Value::String(tier.to_owned()),
    );
}

pub(super) fn mark_unresolved_cross_repo_edge(
    edge: &mut Edge,
    ctx: &ResolutionContext<'_>,
    bindings: &[ImportBinding],
    meta: &CallMeta,
) -> bool {
    let has_external_binding = bindings.iter().any(|binding| {
        !binding.source.starts_with('.')
            && (binding.local == meta.callee_name
                || meta.receiver_text.as_deref() == Some(binding.local.as_str())
                || binding.kind == "wildcard")
    });
    if !has_external_binding || ctx.allowed_repo_ids.len() <= 1 {
        return false;
    }
    let extra = ensure_object_mut(&mut edge.extra_json);
    extra.insert(
        "source_repo".to_owned(),
        serde_json::Value::String(ctx.source_repo_id.to_owned()),
    );
    extra.insert(
        "relationship_reason".to_owned(),
        serde_json::Value::String("import".to_owned()),
    );
    extra.insert(
        "confidence_tier_label".to_owned(),
        serde_json::Value::String("unresolved_cross_repo".to_owned()),
    );
    extra.insert(
        "unresolved_cross_repo".to_owned(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "allowed_target_repos".to_owned(),
        serde_json::json!(ctx.allowed_repo_ids),
    );
    true
}

pub(super) fn resolve_import_target<'a>(
    ctx: &ResolutionContext<'a>,
    meta: &CallMeta,
    bindings: &[ImportBinding],
) -> Option<(&'a CallLookupNode, &'static str, f32)> {
    let matching_bindings: Vec<&ImportBinding> = if let Some(receiver) = &meta.receiver_text {
        bindings
            .iter()
            .filter(|binding| binding.local == *receiver)
            .collect()
    } else {
        bindings
            .iter()
            .filter(|binding| binding.local == meta.callee_name || binding.kind == "wildcard")
            .collect()
    };

    for binding in matching_bindings {
        let imported_name = imported_symbol_name(binding, meta)?;
        let resolution_options = import_resolution_options(ctx, binding, imported_name)?;
        for (candidate_files, candidate_name) in resolution_options {
            let (funcs, types) = ctx
                .target_index
                .candidate_slices(ctx.language, candidate_name.as_str());
            if let Some(node) = unique_ref(
                funcs
                    .iter()
                    .chain(types.iter())
                    .filter(|node| candidate_files.contains(node.file_path.as_str())),
            ) {
                return Some((node, "imports", 0.75));
            }
        }
    }

    None
}

fn import_resolution_options(
    ctx: &ResolutionContext<'_>,
    binding: &ImportBinding,
    imported_name: &str,
) -> Option<Vec<(HashSet<String>, String)>> {
    let candidate_files =
        resolve_import_files(ctx.config, ctx.repo_root, ctx.path, ctx.language, binding)?;
    let mut options = vec![(candidate_files.clone(), imported_name.to_owned())];

    if matches!(ctx.language, "javascript" | "typescript") {
        let mut visited = HashSet::new();
        options.extend(follow_js_ts_reexports(
            ctx.config,
            ctx.repo_root,
            ctx.language,
            &candidate_files,
            imported_name,
            0,
            &mut visited,
        ));
    }
    if ctx.language == "python" {
        let mut visited = HashSet::new();
        options.extend(follow_python_reexports(
            ctx.config,
            ctx.repo_root,
            &candidate_files,
            imported_name,
            0,
            &mut visited,
        ));
    }

    Some(options)
}

fn imported_symbol_name<'a>(binding: &'a ImportBinding, meta: &'a CallMeta) -> Option<&'a str> {
    if meta.receiver_text.is_some() {
        return Some(meta.callee_name.as_str());
    }
    match binding.kind.as_str() {
        "wildcard" => Some(meta.callee_name.as_str()),
        "named" | "from" => binding.imported.as_deref().or(Some(binding.local.as_str())),
        "module" => None,
        "namespace" => None,
        "package" => None,
        "default" => None,
        _ => binding.imported.as_deref().or(Some(binding.local.as_str())),
    }
}

/// Fast zero-alloc extractor for unescaped JSON string values (e.g.
/// `"callee_name":"foo"`). Returns `None` if escaped characters appear so the
/// caller falls back to full `serde_json::from_str`.
pub(super) fn fast_extract_json_str<'a>(raw: &'a str, needle: &str) -> Option<&'a str> {
    let start = raw.find(needle)? + needle.len();
    let rest = &raw[start..];
    let end = rest.find('"')?;
    let slice = &rest[..end];
    if slice.contains('\\') {
        return None;
    }
    Some(slice)
}
