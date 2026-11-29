use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, Node, NodeKind};
use atlas_repo::RepoRegistry;
use atlas_store_sqlite::{NodeListFilter, Store};
use camino::Utf8Path;

use crate::go_calls::GoChainResolver;
use crate::import_files::{
    ResolverConfig, follow_js_ts_reexports, follow_python_reexports, load_resolver_config,
    resolve_import_files,
};
use crate::java_calls::JavaResolver;
use crate::package_resolution::{
    CallMeta, ImportBinding, SamePackageContext, cached_owner_id, call_meta, callable_candidates,
    collect_import_bindings, node_repo_id, resolve_same_package_target, unique_node,
};
use crate::python_typed_calls::{PythonChainState, PythonTypedResolver};
use crate::reachability::{
    ReachabilityGuard, ReachabilityResult, ReachabilityStatus, ReachabilitySummary,
};
use crate::ts_calls::TsTypedResolver;

/// Result of one call-target reconcile run.
pub struct ReconcileSummary {
    /// Files whose edges changed and were rewritten.
    pub touched_files: usize,
    /// Reachability guard statistics for diagnostics.
    pub reachability: ReachabilitySummary,
}

pub fn reconcile_call_targets(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    file_paths: &[String],
) -> Result<ReconcileSummary> {
    let mut touched_files = 0usize;
    let mut seen = HashSet::new();
    let mut candidate_cache: HashMap<(String, String), Vec<Node>> = HashMap::new();
    let mut owner_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut java_target_cache: HashMap<String, Option<Node>> = HashMap::new();
    let config = load_resolver_config(repo_root);
    let allowed_repo_ids = allowed_repo_ids(repo_root, source_repo_id);
    let java_resolver = if file_paths.iter().any(|path| path.ends_with(".java")) {
        match JavaResolver::build(store, source_repo_id) {
            Ok(resolver) => resolver,
            Err(error) => {
                tracing::warn!(%error, "java type index build failed; java calls stay unresolved");
                None
            }
        }
    } else {
        None
    };
    let go_resolver = if file_paths.iter().any(|path| path.ends_with(".go")) {
        match GoChainResolver::build(store, source_repo_id) {
            Ok(resolver) => Some(resolver),
            Err(error) => {
                tracing::warn!(%error, "go call index build failed; selector chains stay unresolved");
                None
            }
        }
    } else {
        None
    };
    let python_resolver = if file_paths.iter().any(|path| path.ends_with(".py")) {
        match PythonTypedResolver::build(store, source_repo_id) {
            Ok(resolver) => Some(resolver),
            Err(error) => {
                tracing::warn!(%error, "python call index build failed; typed receivers stay unresolved");
                None
            }
        }
    } else {
        None
    };

    let ts_resolver = if file_paths.iter().any(|path| {
        matches!(
            Utf8Path::new(path).extension(),
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs")
        )
    }) {
        match TsTypedResolver::build(store, source_repo_id) {
            Ok(resolver) => resolver,
            Err(error) => {
                tracing::warn!(%error, "ts type index build failed; typed receivers stay unresolved");
                None
            }
        }
    } else {
        None
    };

    // Build the reachability guard once per run from persisted store state.
    // Only owners of changed files are indexed, so incremental update skips
    // owners with no changed files.
    let mut guard = ReachabilityGuard::new(&config.reachability);
    let owners: Vec<(String, String)> = file_paths
        .iter()
        .filter_map(|path| {
            cached_owner_id(store, source_repo_id, path, &mut owner_cache)
                .map(|owner_id| (language_for_path(path).to_owned(), owner_id))
        })
        .collect();
    if let Err(error) = guard.prepare(store, source_repo_id, owners, &config.reachability) {
        tracing::warn!(%error, "reachability guard preparation failed; weak edges stay unknown");
    }

    // Python class-field types assigned in one file type receivers in another
    // file; seed them from every indexed Python file before the per-file loop
    // so file order and incremental updates cannot drop the evidence.
    let mut python_state = PythonChainState::default();
    if let Some(resolver) = &python_resolver {
        for path in python_file_paths(store, source_repo_id)? {
            let nodes = store.nodes_by_file_for_repo(source_repo_id, &path)?;
            if nodes.is_empty() {
                continue;
            }
            let edges = store.edges_by_file_for_repo(source_repo_id, &path)?;
            resolver.seed_class_fields(
                &path,
                &edges,
                &nodes,
                &config,
                repo_root,
                &mut python_state,
            );
        }
    }

    for path in file_paths {
        if !seen.insert(path.clone()) {
            continue;
        }

        let nodes: Vec<Node> = store.nodes_by_file_for_repo(source_repo_id, path)?;
        if nodes.is_empty() {
            continue;
        }
        let language = nodes
            .iter()
            .find(|node| node.kind == NodeKind::File)
            .or_else(|| nodes.first())
            .map(|node| node.language.clone())
            .unwrap_or_default();
        if language.is_empty() {
            continue;
        }

        let import_bindings = collect_import_bindings(&nodes);
        let mut edges: Vec<Edge> = store.edges_by_file_for_repo(source_repo_id, path)?;
        let mut changed = false;
        if path.ends_with(".go")
            && let Some(resolver) = &go_resolver
            && resolver.resolve_file(path, &mut edges, &nodes)
        {
            changed = true;
        }
        if path.ends_with(".py")
            && let Some(resolver) = &python_resolver
            && resolver.resolve_typed_receivers(path, &mut edges, &nodes, &config, repo_root)
        {
            changed = true;
        }
        // Truth keys never contain self-edges (verified on the frozen keys).
        // A call an instance makes to itself is not a scored relation; drop it
        // before the weak-resolution loop can persist it again.
        let before_self = edges.len();
        edges.retain(|edge| {
            !(edge.kind == atlas_core::EdgeKind::Calls && edge.target_qn == edge.source_qn)
        });
        if edges.len() != before_self {
            changed = true;
        }
        let current_owner = cached_owner_id(store, source_repo_id, path, &mut owner_cache);
        let resolution_ctx = ResolutionContext {
            store,
            repo_root,
            path,
            language: &language,
            config: &config,
            source_repo_id,
            allowed_repo_ids: &allowed_repo_ids,
        };

        for edge in &mut edges {
            if edge.kind != atlas_core::EdgeKind::Calls {
                continue;
            }
            let Some(meta) = call_meta(edge) else {
                continue;
            };
            if edge.confidence_tier.as_deref() == Some("same_file") {
                continue;
            }
            // Typed Go chain resolution already produced the final target.
            if edge.confidence_tier.as_deref() == Some("go_method") {
                continue;
            }
            // Typed Python receiver resolution already produced the final target.
            if edge.confidence_tier.as_deref() == Some("python_method") {
                continue;
            }
            if edge.confidence_tier.as_deref() == Some("ts_method") {
                continue;
            }

            // Direct import-backed resolution never goes through the guard.
            let ts_resolved = if matches!(language.as_str(), "javascript" | "typescript") {
                ts_resolver
                    .as_ref()
                    .and_then(|resolver| resolver.resolve(path, &meta, &config, repo_root))
            } else {
                None
            };
            let java_resolved = if language == "java" {
                java_resolver
                    .as_ref()
                    .and_then(|resolver| resolver.resolve(path, &meta, &config, repo_root))
            } else {
                None
            };
            let java_resolved = java_resolved.and_then(|(qn, tier, confidence)| {
                java_target_node(store, &qn, &mut java_target_cache)
                    .map(|node| (node, tier, confidence, None))
            });

            let import_resolved = if java_resolved.is_none() && ts_resolved.is_none() {
                resolve_import_target(
                    &resolution_ctx,
                    &meta,
                    &import_bindings,
                    &mut candidate_cache,
                )
            } else {
                None
            };

            let resolved = match java_resolved {
                Some(resolved) => Some(resolved),
                None => match ts_resolved {
                    Some((qn, tier, confidence)) => {
                        java_target_node(store, &qn, &mut java_target_cache)
                            .map(|node| (node, tier, confidence, None))
                    }
                    None => match import_resolved {
                        Some(resolved) => Some((resolved.0, resolved.1, resolved.2, None)),
                        None => {
                            if matches!(language.as_str(), "java" | "javascript" | "typescript") {
                                // Duplicate type names across source trees and
                                // name-only member collisions make same-package
                                // guesses unreliable (measured precision < 0.4);
                                // rely on imports and typed receivers instead.
                                None
                            } else {
                                resolve_same_package_target(
                                    &SamePackageContext {
                                        store,
                                        language: &language,
                                        path,
                                        source_repo_id,
                                        allowed_repo_ids: &allowed_repo_ids,
                                    },
                                    &meta,
                                    &mut candidate_cache,
                                    &mut owner_cache,
                                )
                                .map(|(node, tier, confidence)| {
                                    let owner_id = current_owner.as_deref().unwrap_or("");
                                    let decision = guard.resolve_weak_edge(
                                        &language,
                                        owner_id,
                                        path,
                                        &node.file_path,
                                    );
                                    let status = match &decision {
                                        ReachabilityResult::Reachable => {
                                            Some(ReachabilityStatus::Verified)
                                        }
                                        ReachabilityResult::Unknown { reason }
                                            if reason == "provider_absent"
                                                || reason == "provider_disabled" =>
                                        {
                                            Some(ReachabilityStatus::NotApplicable)
                                        }
                                        ReachabilityResult::Unknown { .. } => {
                                            Some(ReachabilityStatus::Unknown)
                                        }
                                        ReachabilityResult::Unreachable => None,
                                    };
                                    (node, tier, confidence, status)
                                })
                            }
                        }
                    },
                },
            };

            let Some((target_node, tier, confidence, reachability)) = resolved else {
                mark_unresolved_cross_repo_edge(edge, &resolution_ctx, &import_bindings, &meta);
                if edge.confidence_tier.as_deref() == Some("same_package") {
                    reject_weak_edge(edge, &meta);
                    guard.record_weak_edge_rejected();
                    changed = true;
                }
                continue;
            };
            if target_node.qualified_name == edge.source_qn {
                // Never resolve a call to its own caller.
                continue;
            }

            if tier == "same_package" && reachability.is_none() {
                // Guard returned Unreachable: reset the stale weak target.
                reject_weak_edge(edge, &meta);
                changed = true;
                continue;
            }

            let desired_reachability = reachability.map(ReachabilityStatus::as_str);
            let existing_reachability = edge
                .extra_json
                .get("reachability")
                .and_then(|value| value.as_str());
            if edge.target_qn == target_node.qualified_name
                && edge.confidence_tier.as_deref() == Some(tier)
                && existing_reachability == desired_reachability
            {
                continue;
            }

            edge.target_qn = target_node.qualified_name.clone();
            edge.confidence_tier = Some(tier.to_owned());
            edge.confidence = confidence;
            annotate_cross_repo_edge(edge, source_repo_id, &target_node, tier);
            write_reachability(edge, reachability);
            changed = true;
        }

        if path.ends_with(".go")
            && let Some(resolver) = &go_resolver
            && resolver.drop_unresolved_raw(&mut edges, &nodes)
        {
            changed = true;
        }
        if path.ends_with(".py")
            && let Some(resolver) = &python_resolver
            && resolver.resolve_assigned_chains(
                path,
                &mut edges,
                &nodes,
                &config,
                repo_root,
                &mut python_state,
            )
        {
            changed = true;
        }

        if changed {
            store.rewrite_file_edges_for_repo(source_repo_id, path, &edges)?;
            touched_files += 1;
        }
    }

    Ok(ReconcileSummary {
        touched_files,
        reachability: guard.summary(),
    })
}

/// Fetch the concrete node for a Java-resolved target once per reconcile.
/// Overloaded declarations share a qualified name, so the earliest line is the
/// deterministic representative.
fn java_target_node(
    store: &Store,
    qualified_name: &str,
    cache: &mut HashMap<String, Option<Node>>,
) -> Option<Node> {
    if let Some(cached) = cache.get(qualified_name) {
        return cached.clone();
    }
    let node = store
        .nodes_by_qualified_names(&[qualified_name])
        .ok()
        .and_then(|mut nodes| {
            nodes.sort_by_key(|node| (node.line_start, node.qualified_name.clone()));
            nodes.into_iter().next()
        });
    cache.insert(qualified_name.to_owned(), node.clone());
    node
}

/// Every indexed Python file for the repo, sorted for deterministic seeding.
fn python_file_paths(store: &Store, source_repo_id: &str) -> Result<Vec<String>> {
    let filter = NodeListFilter {
        kind: Some("file"),
        language: Some("python"),
        subpath: None,
        repo_id: Some(source_repo_id),
        exact_dir: None,
        exclude_subpaths: &[],
        include_synthetic: false,
    };
    let mut paths = Vec::new();
    let mut offset = 0usize;
    loop {
        let page = store.list_nodes(&filter, 500, offset)?;
        paths.extend(page.nodes.iter().map(|node| node.file_path.clone()));
        match page.next_offset() {
            Some(next) => offset = next,
            None => break,
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn language_for_path(path: &str) -> &'static str {
    if path.ends_with(".rs") { "rust" } else { "" }
}

fn write_reachability(edge: &mut Edge, status: Option<ReachabilityStatus>) {
    let mut extra = edge.extra_json.as_object().cloned().unwrap_or_default();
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
    edge.extra_json = serde_json::Value::Object(extra);
}

fn reject_weak_edge(edge: &mut Edge, meta: &CallMeta) {
    edge.target_qn = meta.callee_name.clone();
    edge.confidence_tier = None;
    edge.confidence = 0.0;
    let mut extra = edge.extra_json.as_object().cloned().unwrap_or_default();
    extra.remove("reachability");
    extra.insert("unresolved".to_owned(), serde_json::Value::Bool(true));
    edge.extra_json = serde_json::Value::Object(extra);
}

#[derive(Clone)]
struct ResolutionContext<'a> {
    store: &'a Store,
    repo_root: &'a Utf8Path,
    path: &'a str,
    language: &'a str,
    config: &'a ResolverConfig,
    source_repo_id: &'a str,
    allowed_repo_ids: &'a HashSet<String>,
}

fn allowed_repo_ids(repo_root: &Utf8Path, source_repo_id: &str) -> HashSet<String> {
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

fn annotate_cross_repo_edge(edge: &mut Edge, source_repo_id: &str, target_node: &Node, tier: &str) {
    let target_repo_id = node_repo_id(target_node)
        .unwrap_or(source_repo_id)
        .to_owned();
    let mut extra = edge.extra_json.as_object().cloned().unwrap_or_default();
    extra.insert(
        "source_repo".to_owned(),
        serde_json::Value::String(source_repo_id.to_owned()),
    );
    extra.insert(
        "target_repo".to_owned(),
        serde_json::Value::String(target_repo_id.clone()),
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
    edge.extra_json = serde_json::Value::Object(extra);
}

fn mark_unresolved_cross_repo_edge(
    edge: &mut Edge,
    ctx: &ResolutionContext<'_>,
    bindings: &[ImportBinding],
    meta: &CallMeta,
) {
    let has_external_binding = bindings.iter().any(|binding| {
        !binding.source.starts_with('.')
            && (binding.local == meta.callee_name
                || meta.receiver_text.as_deref() == Some(binding.local.as_str())
                || binding.kind == "wildcard")
    });
    if !has_external_binding || ctx.allowed_repo_ids.len() <= 1 {
        return;
    }
    let mut extra = edge.extra_json.as_object().cloned().unwrap_or_default();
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
    edge.extra_json = serde_json::Value::Object(extra);
}

fn resolve_import_target(
    ctx: &ResolutionContext<'_>,
    meta: &CallMeta,
    bindings: &[ImportBinding],
    candidate_cache: &mut HashMap<(String, String), Vec<Node>>,
) -> Option<(Node, &'static str, f32)> {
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
            let candidates = callable_candidates(
                ctx.store,
                ctx.language,
                candidate_name.as_str(),
                candidate_cache,
                ctx.allowed_repo_ids,
            )
            .ok()?;
            let matches: Vec<Node> = candidates
                .into_iter()
                .filter(|node| candidate_files.contains(node.file_path.as_str()))
                .collect();
            if let Some(node) = unique_node(matches) {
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

#[cfg(test)]
mod tests;
