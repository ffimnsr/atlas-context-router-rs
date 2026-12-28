use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node, NodeKind};
use atlas_store_sqlite::{EdgeMutationBatch, EdgeUpdate, NodeListFilter, RawCallEdge, Store};
use camino::Utf8Path;
use rayon::prelude::*;

use crate::go_calls::GoChainResolver;
use crate::import_files::{ResolverConfig, load_resolver_config_for_languages};
use crate::java_calls::JavaResolver;
use crate::package_resolution::{
    CallTargetIndex, SamePackageContext, call_meta, collect_import_bindings,
    resolve_same_package_target,
};
use crate::python_typed_calls::{PythonChainState, PythonTypedResolver};
use crate::reachability::{
    ReachabilityDelta, ReachabilityGuard, ReachabilityResult, ReachabilityStatus,
    ReachabilitySummary,
};
use crate::ts_calls::TsTypedResolver;

mod helpers;
use helpers::{
    ResolutionContext, allowed_repo_ids, annotate_cross_repo_edge, fast_extract_json_str,
    language_for_path, mark_unresolved_cross_repo_edge, reject_weak_edge, resolve_import_target,
    write_reachability,
};

/// Bulk-load all nodes/edges for the repo once when reconciling at least this
/// many files instead of issuing two per-file SQLite queries per path.
const BULK_LOAD_THRESHOLD: usize = 32;

/// Result of one call-target reconcile run.
pub struct ReconcileSummary {
    /// Files whose edges changed and were rewritten.
    pub touched_files: usize,
    /// Reachability guard statistics for diagnostics.
    pub reachability: ReachabilitySummary,
}

#[derive(Clone)]
struct EdgeSnapshot {
    target_qn: String,
    confidence_bits: u32,
    confidence_tier: Option<String>,
    extra_json: serde_json::Value,
}

impl EdgeSnapshot {
    fn from_edge(edge: &Edge) -> Self {
        Self {
            target_qn: edge.target_qn.clone(),
            confidence_bits: edge.confidence.to_bits(),
            confidence_tier: edge.confidence_tier.clone(),
            extra_json: edge.extra_json.clone(),
        }
    }

    fn differs_from(&self, edge: &Edge) -> bool {
        self.target_qn != edge.target_qn
            || self.confidence_bits != edge.confidence.to_bits()
            || self.confidence_tier != edge.confidence_tier
            || self.extra_json != edge.extra_json
    }
}

struct FileReconcileOutput {
    path: String,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    orig_ids: Vec<i64>,
    orig_call_snapshots: Option<HashMap<i64, EdgeSnapshot>>,
    mutated_ids: HashSet<i64>,
    changed: bool,
    reachability_delta: ReachabilityDelta,
}

pub(crate) fn reconcile_call_targets_with_config(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    file_paths: &[String],
    shared_config: Option<&ResolverConfig>,
) -> Result<ReconcileSummary> {
    let mut seen = HashSet::with_capacity(file_paths.len());
    let unique_paths: Vec<String> = file_paths
        .iter()
        .filter(|path| seen.insert((*path).clone()))
        .cloned()
        .collect();
    if unique_paths.is_empty() {
        let owned_config;
        let config = match shared_config {
            Some(config) => config,
            None => {
                owned_config = load_resolver_config_for_languages(repo_root, false, false, false);
                &owned_config
            }
        };
        let guard = ReachabilityGuard::new(&config.reachability);
        return Ok(ReconcileSummary {
            touched_files: 0,
            reachability: guard.summary(),
        });
    }

    let allowed_repo_ids = allowed_repo_ids(repo_root, source_repo_id);
    let has_java = unique_paths.iter().any(|path| path.ends_with(".java"));
    let has_go = unique_paths.iter().any(|path| path.ends_with(".go"));
    let has_python = unique_paths.iter().any(|path| path.ends_with(".py"));
    let has_ts = unique_paths.iter().any(|path| {
        matches!(
            Utf8Path::new(path).extension(),
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs")
        )
    });
    let owned_config;
    let config = match shared_config {
        Some(config) => config,
        None => {
            owned_config = load_resolver_config_for_languages(repo_root, has_ts, has_go, has_java);
            &owned_config
        }
    };

    let java_resolver = if has_java {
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
    let go_resolver = if has_go {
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
    let python_resolver = if has_python {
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
    let ts_resolver = if has_ts {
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

    let owner_map = store.file_owners_for_repo(source_repo_id)?;
    let target_index = CallTargetIndex::load(store, &allowed_repo_ids, has_java || has_ts)?;

    // Build the reachability guard once per run from persisted store state.
    // Only owners of changed files are indexed, so incremental update skips
    // owners with no changed files.
    let mut guard = ReachabilityGuard::new(&config.reachability);
    let owners: Vec<(String, String)> = unique_paths
        .iter()
        .filter_map(|path| {
            owner_map
                .get(path)
                .and_then(|o| o.as_ref())
                .map(|owner_id| (language_for_path(path).to_owned(), owner_id.clone()))
        })
        .collect();
    if let Err(error) = guard.prepare(store, source_repo_id, owners, &config.reachability) {
        tracing::warn!(%error, "reachability guard preparation failed; weak edges stay unknown");
    }

    enum FileEdgesInput {
        Parsed(Vec<Edge>),
        Raw(Vec<RawCallEdge>),
    }

    // Load per-file nodes & candidate call edges on the store thread before
    // parallel resolution. Bulk path defers edge JSON parsing to Rayon workers.
    let mut bulk_nodes_by_file: Option<HashMap<String, Vec<Node>>> = None;
    let mut bulk_raw_edges_by_file: Option<HashMap<String, Vec<RawCallEdge>>> = None;
    let mut work: Vec<(String, Vec<Node>, FileEdgesInput)> =
        if unique_paths.len() >= BULK_LOAD_THRESHOLD {
            let mut nodes_map = store.reconcile_nodes_by_file_for_repo(source_repo_id)?;
            let mut edges_map = store.reconcile_call_edges_by_file_for_repo(source_repo_id)?;
            let mut items = Vec::with_capacity(unique_paths.len());
            for path in &unique_paths {
                let raw_edges = edges_map.remove(path).unwrap_or_default();
                if raw_edges.is_empty() {
                    continue;
                }
                let nodes = nodes_map.remove(path).unwrap_or_default();
                if nodes.is_empty() {
                    continue;
                }
                items.push((path.clone(), nodes, FileEdgesInput::Raw(raw_edges)));
            }
            if python_resolver.is_some() {
                bulk_nodes_by_file = Some(nodes_map);
                bulk_raw_edges_by_file = Some(edges_map);
            }
            items
        } else {
            let mut items = Vec::with_capacity(unique_paths.len());
            for path in &unique_paths {
                let nodes = store.nodes_by_file_for_repo(source_repo_id, path)?;
                if nodes.is_empty() {
                    continue;
                }
                let edges = store.edges_by_file_for_repo(source_repo_id, path)?;
                items.push((path.clone(), nodes, FileEdgesInput::Parsed(edges)));
            }
            items
        };

    // Python class-field types assigned in one file type receivers in another
    // file; seed them from every indexed Python file before the per-file loop
    // so file order and incremental updates cannot drop the evidence.
    let mut python_state = PythonChainState::default();
    if let Some(resolver) = &python_resolver {
        work.par_iter_mut()
            .filter(|(path, _, _)| path.ends_with(".py"))
            .for_each(|(_, _, edges_input)| {
                if let FileEdgesInput::Raw(raw) = edges_input {
                    let parsed: Vec<Edge> = std::mem::take(raw)
                        .into_iter()
                        .map(RawCallEdge::into_edge)
                        .collect();
                    *edges_input = FileEdgesInput::Parsed(parsed);
                }
            });

        let work_by_path: HashMap<&str, (&[Node], &[Edge])> = work
            .iter()
            .filter(|(path, _, _)| path.ends_with(".py"))
            .filter_map(|(path, nodes, edges_input)| match edges_input {
                FileEdgesInput::Parsed(edges) => {
                    Some((path.as_str(), (nodes.as_slice(), edges.as_slice())))
                }
                FileEdgesInput::Raw(_) => None,
            })
            .collect();
        for path in python_file_paths(store, source_repo_id)? {
            if let Some((nodes, edges)) = work_by_path.get(path.as_str()) {
                resolver.seed_class_fields(
                    &path,
                    edges,
                    nodes,
                    config,
                    repo_root,
                    &mut python_state,
                );
            } else if let (Some(nodes_map), Some(edges_map)) =
                (&bulk_nodes_by_file, &bulk_raw_edges_by_file)
            {
                if let Some(nodes) = nodes_map.get(&path)
                    && !nodes.is_empty()
                {
                    let edges: Vec<Edge> = edges_map
                        .get(&path)
                        .map(|raw| raw.iter().cloned().map(RawCallEdge::into_edge).collect())
                        .unwrap_or_default();
                    resolver.seed_class_fields(
                        &path,
                        &edges,
                        nodes,
                        config,
                        repo_root,
                        &mut python_state,
                    );
                }
            } else {
                let nodes = store.nodes_by_file_for_repo(source_repo_id, &path)?;
                if nodes.is_empty() {
                    continue;
                }
                let edges = store.edges_by_file_for_repo(source_repo_id, &path)?;
                resolver.seed_class_fields(
                    &path,
                    &edges,
                    &nodes,
                    config,
                    repo_root,
                    &mut python_state,
                );
            }
        }
    }
    drop(bulk_nodes_by_file);
    drop(bulk_raw_edges_by_file);

    // Parallel per-file call resolution over read-only shared indexes.
    let shared = SharedReconcileContext {
        target_index: &target_index,
        owner_map: &owner_map,
        guard: &guard,
        config,
        repo_root,
        source_repo_id,
        allowed_repo_ids: &allowed_repo_ids,
        java_resolver: java_resolver.as_ref(),
        go_resolver: go_resolver.as_ref(),
        python_resolver: python_resolver.as_ref(),
        ts_resolver: ts_resolver.as_ref(),
    };

    let mut outputs: Vec<FileReconcileOutput> = work
        .into_par_iter()
        .map(|(path, nodes, edges_input)| {
            let mut dropped_self_loop_ids = Vec::new();
            let edges = match edges_input {
                FileEdgesInput::Parsed(edges) => edges,
                FileEdgesInput::Raw(raw) => {
                    let language = nodes
                        .iter()
                        .find(|node| node.kind == NodeKind::File)
                        .or_else(|| nodes.first())
                        .map(|node| node.language.as_str())
                        .unwrap_or("");
                    let fast_filter = !path.ends_with(".go")
                        && !path.ends_with(".py")
                        && !matches!(language, "java" | "javascript" | "typescript" | "")
                        && shared.allowed_repo_ids.len() <= 1;
                    let alias_locals: HashSet<String> = if fast_filter {
                        collect_import_bindings(&nodes)
                            .into_iter()
                            .filter(|b| b.imported.as_deref().is_some_and(|imp| imp != b.local))
                            .map(|b| b.local)
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    let mut out = Vec::with_capacity(raw.len());
                    for raw_edge in raw {
                        if raw_edge.source_qn == raw_edge.target_qn {
                            if raw_edge.id > 0 {
                                dropped_self_loop_ids.push(raw_edge.id);
                            }
                            continue;
                        }
                        if fast_filter
                            && raw_edge.confidence_tier.as_deref() != Some("same_package")
                            && let Some(raw_json) = raw_edge.extra_json_raw.as_deref()
                            && let Some(callee) =
                                fast_extract_json_str(raw_json, "\"callee_name\":\"")
                            && !shared.target_index.has_candidate(language, callee)
                            && !alias_locals.contains(callee)
                        {
                            continue;
                        }
                        out.push(raw_edge.into_edge());
                    }
                    out
                }
            };
            let mut output = reconcile_single_file(path, nodes, edges, &shared);
            if !dropped_self_loop_ids.is_empty() {
                output.orig_ids.extend(dropped_self_loop_ids);
                output.changed = true;
            }
            output
        })
        .collect();

    // Merge reachability counters and run sequential Python assigned-chain
    // propagation in deterministic file order, then diff into one DB batch.
    let mut touched_files = 0usize;
    let mut mutation_batch = EdgeMutationBatch::default();

    for output in &mut outputs {
        let delta = std::mem::take(&mut output.reachability_delta);
        guard.merge_delta(delta);

        if output.path.ends_with(".py")
            && let Some(resolver) = &python_resolver
            && resolver.resolve_assigned_chains(
                &output.path,
                &mut output.edges,
                &output.nodes,
                config,
                repo_root,
                &mut python_state,
            )
        {
            output.changed = true;
        }

        if !output.changed {
            continue;
        }
        touched_files += 1;
        collect_file_mutations(output, &mut mutation_batch);
    }

    store.apply_edge_mutations_transactional_for_repo(source_repo_id, &mutation_batch)?;

    Ok(ReconcileSummary {
        touched_files,
        reachability: guard.summary(),
    })
}

struct SharedReconcileContext<'a> {
    target_index: &'a CallTargetIndex,
    owner_map: &'a HashMap<String, Option<String>>,
    guard: &'a ReachabilityGuard,
    config: &'a ResolverConfig,
    repo_root: &'a Utf8Path,
    source_repo_id: &'a str,
    allowed_repo_ids: &'a HashSet<String>,
    java_resolver: Option<&'a JavaResolver>,
    go_resolver: Option<&'a GoChainResolver>,
    python_resolver: Option<&'a PythonTypedResolver>,
    ts_resolver: Option<&'a TsTypedResolver>,
}

fn reconcile_single_file(
    path: String,
    nodes: Vec<Node>,
    mut edges: Vec<Edge>,
    shared: &SharedReconcileContext<'_>,
) -> FileReconcileOutput {
    let orig_ids: Vec<i64> = edges.iter().map(|edge| edge.id).collect();
    let mut reachability_delta = ReachabilityDelta::default();
    let mut mutated_ids: HashSet<i64> = HashSet::new();

    let language = nodes
        .iter()
        .find(|node| node.kind == NodeKind::File)
        .or_else(|| nodes.first())
        .map(|node| node.language.as_str())
        .unwrap_or("");
    if language.is_empty() {
        return FileReconcileOutput {
            path,
            nodes,
            edges,
            orig_ids,
            orig_call_snapshots: None,
            mutated_ids,
            changed: false,
            reachability_delta,
        };
    }

    let track_snapshots = (path.ends_with(".go") && shared.go_resolver.is_some())
        || (path.ends_with(".py") && shared.python_resolver.is_some());
    let orig_call_snapshots = if track_snapshots {
        Some(
            edges
                .iter()
                .filter(|edge| edge.kind == EdgeKind::Calls && edge.id > 0)
                .map(|edge| (edge.id, EdgeSnapshot::from_edge(edge)))
                .collect(),
        )
    } else {
        None
    };

    let import_bindings = collect_import_bindings(&nodes);
    let mut changed = false;

    if path.ends_with(".go")
        && let Some(resolver) = shared.go_resolver
        && resolver.resolve_file(&path, &mut edges, &nodes)
    {
        changed = true;
    }
    if path.ends_with(".py")
        && let Some(resolver) = shared.python_resolver
        && resolver.resolve_typed_receivers(
            &path,
            &mut edges,
            &nodes,
            shared.config,
            shared.repo_root,
        )
    {
        changed = true;
    }

    // Truth keys never contain self-edges (verified on the frozen keys).
    // A call an instance makes to itself is not a scored relation; drop it
    // before the weak-resolution loop can persist it again.
    let before_self = edges.len();
    edges.retain(|edge| !(edge.kind == EdgeKind::Calls && edge.target_qn == edge.source_qn));
    if edges.len() != before_self {
        changed = true;
    }

    let current_owner = shared.owner_map.get(&path).and_then(|o| o.as_deref());
    let resolution_ctx = ResolutionContext {
        target_index: shared.target_index,
        repo_root: shared.repo_root,
        path: &path,
        language,
        config: shared.config,
        source_repo_id: shared.source_repo_id,
        allowed_repo_ids: shared.allowed_repo_ids,
    };

    for edge in &mut edges {
        if edge.kind != EdgeKind::Calls {
            continue;
        }
        let Some(meta) = call_meta(edge) else {
            continue;
        };
        if matches!(
            edge.confidence_tier.as_deref(),
            Some("same_file" | "go_method" | "python_method" | "ts_method")
        ) {
            continue;
        }

        // Direct import-backed resolution never goes through the guard.
        let ts_resolved = if matches!(language, "javascript" | "typescript") {
            shared.ts_resolver.and_then(|resolver| {
                resolver.resolve(&path, &meta, shared.config, shared.repo_root)
            })
        } else {
            None
        };
        let java_resolved = if language == "java" {
            shared.java_resolver.and_then(|resolver| {
                resolver.resolve(&path, &meta, shared.config, shared.repo_root)
            })
        } else {
            None
        };
        let java_resolved = java_resolved.and_then(|(qn, tier, confidence)| {
            shared
                .target_index
                .by_qname(&qn)
                .map(|node| (node, tier, confidence, None))
        });

        let import_resolved = if java_resolved.is_none() && ts_resolved.is_none() {
            resolve_import_target(&resolution_ctx, &meta, &import_bindings)
        } else {
            None
        };

        let resolved = match java_resolved {
            Some(resolved) => Some(resolved),
            None => match ts_resolved {
                Some((qn, tier, confidence)) => shared
                    .target_index
                    .by_qname(&qn)
                    .map(|node| (node, tier, confidence, None)),
                None => match import_resolved {
                    Some(resolved) => Some((resolved.0, resolved.1, resolved.2, None)),
                    None => {
                        if matches!(language, "java" | "javascript" | "typescript") {
                            // Duplicate type names across source trees and
                            // name-only member collisions make same-package
                            // guesses unreliable (measured precision < 0.4);
                            // rely on imports and typed receivers instead.
                            None
                        } else {
                            resolve_same_package_target(
                                &SamePackageContext {
                                    index: shared.target_index,
                                    owner_map: shared.owner_map,
                                    language,
                                    path: &path,
                                },
                                &meta,
                            )
                            .map(|(node, tier, confidence)| {
                                let owner_id = current_owner.unwrap_or("");
                                let decision = shared.guard.is_reachable_from_same_root(
                                    language,
                                    owner_id,
                                    &path,
                                    &node.file_path,
                                );
                                reachability_delta.record_decision(&decision);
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
            if mark_unresolved_cross_repo_edge(edge, &resolution_ctx, &import_bindings, &meta)
                && edge.id > 0
            {
                mutated_ids.insert(edge.id);
            }
            if edge.confidence_tier.as_deref() == Some("same_package") {
                reject_weak_edge(edge, &meta);
                reachability_delta.record_rejected();
                if edge.id > 0 {
                    mutated_ids.insert(edge.id);
                }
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
            if edge.id > 0 {
                mutated_ids.insert(edge.id);
            }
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
        annotate_cross_repo_edge(edge, shared.source_repo_id, target_node, tier);
        write_reachability(edge, reachability);
        if edge.id > 0 {
            mutated_ids.insert(edge.id);
        }
        changed = true;
    }

    if path.ends_with(".go")
        && let Some(resolver) = shared.go_resolver
        && resolver.drop_unresolved_raw(&mut edges, &nodes)
    {
        changed = true;
    }

    FileReconcileOutput {
        path,
        nodes,
        edges,
        orig_ids,
        orig_call_snapshots,
        mutated_ids,
        changed,
        reachability_delta,
    }
}

fn collect_file_mutations(output: &FileReconcileOutput, batch: &mut EdgeMutationBatch) {
    let surviving_ids: HashSet<i64> = output
        .edges
        .iter()
        .filter(|edge| edge.id > 0)
        .map(|edge| edge.id)
        .collect();

    for &orig_id in &output.orig_ids {
        if orig_id > 0 && !surviving_ids.contains(&orig_id) {
            batch.delete_ids.push(orig_id);
        }
    }

    for edge in &output.edges {
        if edge.id <= 0 {
            batch.inserts.push(edge.clone());
            continue;
        }
        let snapshot_differs = output
            .orig_call_snapshots
            .as_ref()
            .and_then(|snaps| snaps.get(&edge.id))
            .is_some_and(|snap| snap.differs_from(edge));
        if output.mutated_ids.contains(&edge.id) || snapshot_differs {
            batch.updates.push(EdgeUpdate {
                id: edge.id,
                target_qn: edge.target_qn.clone(),
                confidence: edge.confidence,
                confidence_tier: edge.confidence_tier.clone(),
                extra_json: edge.extra_json.clone(),
                repo_provenance: edge.repo_provenance.clone(),
            });
        }
    }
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

#[cfg(test)]
mod tests;
