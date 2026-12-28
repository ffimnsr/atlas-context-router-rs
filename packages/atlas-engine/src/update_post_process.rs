//! Scoped post-processing orchestration for incremental `update_graph`.
//!
//! Computes an [`UpdateChangeProfile`] from the files deleted, renamed, and
//! reparsed during an incremental update so unchanged passes skip full-repo
//! SQLite scans and only load a shared [`RepoNodeSnapshot`] when a pass
//! genuinely needs repository-wide symbol context.

use std::collections::{BTreeSet, HashMap};

use atlas_core::{Node, NodeKind, ParsedFile};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::build::{BuildProgressCallback, BuildProgressEvent};
use crate::call_resolution::reconcile_call_targets_with_config;
use crate::doc_mentions::refresh_doc_mentions_with_snapshot;
use crate::heritage::{HeritageSummary, refresh_heritage_edges_with_snapshot};
use crate::import_edges::{ImportEdgeSummary, refresh_import_edges_with_snapshot};
use crate::package_resolution::collect_import_bindings;
use crate::post_process_snapshot::RepoNodeSnapshot;
use crate::reachability::ReachabilitySummary;
use crate::reference_edges::{
    apply_reference_edges_for_files, apply_reference_edges_with_snapshot, has_reference_sources,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileExportSurface {
    default_export: Option<String>,
    bindings: Vec<(String, String, Option<String>, String, bool)>,
}

pub(crate) fn is_markdown_path(path: &str) -> bool {
    matches!(
        Utf8Path::new(path)
            .extension()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("md" | "markdown" | "mdx")
    )
}

fn is_import_resolver_path(path: &str) -> bool {
    matches!(
        Utf8Path::new(path)
            .extension()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "py" | "go" | "java")
    )
}

fn is_import_resolver_lang(lang: &str) -> bool {
    matches!(
        lang,
        "javascript" | "typescript" | "tsx" | "python" | "go" | "java"
    )
}

fn is_js_ts_lang(lang: &str) -> bool {
    matches!(lang, "javascript" | "typescript" | "tsx")
}

fn export_surface_from_nodes(nodes: &[Node]) -> FileExportSurface {
    let default_export = nodes
        .iter()
        .find(|node| node.kind == NodeKind::File)
        .and_then(|node| {
            node.extra_json
                .get("default_export")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        });
    let mut bindings: Vec<(String, String, Option<String>, String, bool)> =
        collect_import_bindings(nodes)
            .into_iter()
            .map(|binding| {
                (
                    binding.kind,
                    binding.source,
                    binding.imported,
                    binding.local,
                    binding.reexport,
                )
            })
            .collect();
    bindings.sort();
    FileExportSurface {
        default_export,
        bindings,
    }
}

/// Snapshot pre-update export/re-export metadata for files in languages whose
/// import or heritage resolvers follow cross-file exports/re-exports.
pub(crate) fn load_old_export_surfaces(
    store: &Store,
    source_repo_id: &str,
    paths: &[String],
) -> HashMap<String, FileExportSurface> {
    let mut surfaces = HashMap::new();
    for path in paths {
        if !is_import_resolver_path(path) {
            continue;
        }
        if let Ok(nodes) = store.nodes_by_file_for_repo(source_repo_id, path)
            && !nodes.is_empty()
        {
            surfaces.insert(path.clone(), export_surface_from_nodes(&nodes));
        }
    }
    surfaces
}

fn sig_kind(sig: &str) -> &str {
    sig.split('|').next().unwrap_or("")
}

fn symbol_inventory_differs(old_sigs: &HashMap<String, String>, nodes: &[Node]) -> bool {
    if old_sigs.is_empty() {
        return !nodes.is_empty();
    }
    if old_sigs.len() != nodes.len() {
        return true;
    }
    for node in nodes {
        match old_sigs.get(&node.qualified_name) {
            Some(old_sig) if sig_kind(old_sig) == node.kind.as_str() => {}
            _ => return true,
        }
    }
    false
}

fn has_heritage_bases(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| {
        node.extra_json
            .get("bases")
            .and_then(|value| value.as_array())
            .is_some_and(|bases| !bases.is_empty())
    })
}

pub(crate) struct UpdateChangeProfile {
    pub(crate) touched_files: Vec<String>,
    pub(crate) code_files_touched: Vec<String>,
    pub(crate) touched_markdown_files: Vec<String>,
    pub(crate) code_symbol_inventory_changed: bool,
    pub(crate) reexport_changed: bool,
    pub(crate) has_touched_import_resolver_lang: bool,
    pub(crate) has_touched_heritage_bases: bool,
    pub(crate) has_touched_reference_sources: bool,
}

impl UpdateChangeProfile {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compute(
        store: &Store,
        repo_root: &Utf8Path,
        source_repo_id: &str,
        to_delete: &[String],
        to_rename: &[(String, String)],
        old_sigs: &HashMap<String, HashMap<String, String>>,
        old_export_surfaces: &HashMap<String, FileExportSurface>,
        parsed_changed: &[ParsedFile],
        parsed_deps: &[ParsedFile],
    ) -> Self {
        let mut touched_set: BTreeSet<String> = BTreeSet::new();
        let mut code_set: BTreeSet<String> = BTreeSet::new();
        let mut md_set: BTreeSet<String> = BTreeSet::new();

        let mut code_symbol_inventory_changed = to_delete.iter().any(|p| !is_markdown_path(p))
            || to_rename
                .iter()
                .any(|(old, new)| !is_markdown_path(old) || !is_markdown_path(new));
        let mut reexport_changed = false;
        let mut has_touched_import_resolver_lang = false;
        let mut has_touched_heritage_bases = false;
        let mut has_touched_reference_sources = false;

        for (_, new_path) in to_rename {
            touched_set.insert(new_path.clone());
            if is_markdown_path(new_path) {
                md_set.insert(new_path.clone());
            } else {
                code_set.insert(new_path.clone());
                if is_import_resolver_path(new_path) {
                    has_touched_import_resolver_lang = true;
                }
            }
        }

        for pf in parsed_changed.iter().chain(parsed_deps.iter()) {
            touched_set.insert(pf.path.clone());
            let lang = pf.language.as_deref().unwrap_or("");
            let is_md = lang == "markdown" || is_markdown_path(&pf.path);
            if is_md {
                md_set.insert(pf.path.clone());
                continue;
            }
            code_set.insert(pf.path.clone());
            if is_import_resolver_lang(lang) {
                has_touched_import_resolver_lang = true;
            }
            if has_heritage_bases(&pf.nodes) {
                has_touched_heritage_bases = true;
            }
            if has_reference_sources(&pf.nodes) {
                has_touched_reference_sources = true;
            }
        }

        let empty_sigs = HashMap::new();
        for pf in parsed_changed {
            let lang = pf.language.as_deref().unwrap_or("");
            if lang == "markdown" || is_markdown_path(&pf.path) {
                continue;
            }
            let old = old_sigs.get(&pf.path).unwrap_or(&empty_sigs);
            if symbol_inventory_differs(old, &pf.nodes) {
                code_symbol_inventory_changed = true;
            }
            if !reexport_changed && is_import_resolver_lang(lang) {
                let new_surface = export_surface_from_nodes(&pf.nodes);
                match old_export_surfaces.get(&pf.path) {
                    Some(old_surface) if old_surface == &new_surface => {}
                    _ => reexport_changed = true,
                }
                // JS/TS local export aliases (`export { local as exported }`)
                // are read from file source rather than AST nodes; conservatively
                // trigger full import refresh when the file carries `export {`
                // or already has symbol dependents.
                if !reexport_changed && is_js_ts_lang(lang) {
                    let has_export_brace = std::fs::read_to_string(repo_root.join(&pf.path))
                        .ok()
                        .is_some_and(|src| src.contains("export {"));
                    if has_export_brace {
                        reexport_changed = true;
                    } else if !old.is_empty() {
                        let old_qns: Vec<&str> = old.keys().map(String::as_str).collect();
                        if store
                            .find_dependents_for_qnames_for_repo(source_repo_id, &old_qns)
                            .is_ok_and(|deps| deps.iter().any(|dep| dep != &pf.path))
                        {
                            reexport_changed = true;
                        }
                    }
                }
            }
        }

        Self {
            touched_files: touched_set.into_iter().collect(),
            code_files_touched: code_set.into_iter().collect(),
            touched_markdown_files: md_set.into_iter().collect(),
            code_symbol_inventory_changed,
            reexport_changed,
            has_touched_import_resolver_lang,
            has_touched_heritage_bases,
            has_touched_reference_sources,
        }
    }
}

pub(crate) struct UpdatePostProcessOutcome {
    pub(crate) import_edges: ImportEdgeSummary,
    pub(crate) heritage: HeritageSummary,
    pub(crate) reachability: ReachabilitySummary,
    pub(crate) call_target_reconcile_failures: usize,
    pub(crate) mention_resolved: usize,
    pub(crate) mention_ambiguous: usize,
    pub(crate) warnings: Vec<String>,
}

fn ensure_snapshot<'a>(
    slot: &'a mut Option<RepoNodeSnapshot>,
    store: &Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
) -> anyhow::Result<&'a RepoNodeSnapshot> {
    if slot.is_none() {
        *slot = Some(RepoNodeSnapshot::load(store, repo_root, source_repo_id)?);
    }
    Ok(slot.as_ref().expect("snapshot initialized"))
}

pub(crate) fn run_update_post_process(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    resolved_paths: &[String],
    profile: &UpdateChangeProfile,
    progress: Option<&BuildProgressCallback>,
) -> UpdatePostProcessOutcome {
    let mut snapshot: Option<RepoNodeSnapshot> = None;
    let mut fold_scope: BTreeSet<String> = profile.touched_files.iter().cloned().collect();
    let mut import_edges = ImportEdgeSummary::default();
    let mut heritage = HeritageSummary::default();
    let mut reachability = ReachabilitySummary::default();
    let mut call_target_reconcile_failures = 0usize;
    let mut mention_resolved = 0usize;
    let mut mention_ambiguous = 0usize;
    let mut warnings = Vec::new();

    if let Some(cb) = progress {
        cb(BuildProgressEvent::PostProcessStarted {
            phase: "import_edges",
        });
    }
    if profile.code_symbol_inventory_changed || profile.reexport_changed {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_import_edges_with_snapshot(store, repo_root, source_repo_id, snap, None)
        }) {
            Ok((summary, rewritten)) => {
                import_edges = summary;
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("import-edge resolution failed during update: {err:#}"),
        }
    } else if profile.has_touched_import_resolver_lang && !profile.code_files_touched.is_empty() {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_import_edges_with_snapshot(
                store,
                repo_root,
                source_repo_id,
                snap,
                Some(&profile.code_files_touched),
            )
        }) {
            Ok((summary, rewritten)) => {
                import_edges = summary;
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("import-edge resolution failed during update: {err:#}"),
        }
    }

    if let Some(cb) = progress {
        cb(BuildProgressEvent::PostProcessStarted { phase: "heritage" });
    }
    if profile.code_symbol_inventory_changed || profile.reexport_changed {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_heritage_edges_with_snapshot(store, repo_root, source_repo_id, snap, None)
        }) {
            Ok((summary, rewritten)) => {
                heritage = summary;
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("heritage-edge resolution failed during update: {err:#}"),
        }
    } else if profile.has_touched_heritage_bases && !profile.code_files_touched.is_empty() {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_heritage_edges_with_snapshot(
                store,
                repo_root,
                source_repo_id,
                snap,
                Some(&profile.code_files_touched),
            )
        }) {
            Ok((summary, rewritten)) => {
                heritage = summary;
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("heritage-edge resolution failed during update: {err:#}"),
        }
    }

    if !resolved_paths.is_empty() {
        if let Some(cb) = progress {
            cb(BuildProgressEvent::PostProcessStarted {
                phase: "call_targets",
            });
        }
        match reconcile_call_targets_with_config(
            store,
            repo_root,
            source_repo_id,
            resolved_paths,
            snapshot.as_ref().map(|snap| &snap.resolver_config),
        ) {
            Ok(reconcile) => {
                tracing::debug!(
                    touched_files = reconcile.touched_files,
                    "call-target reconcile complete"
                );
                reachability = reconcile.reachability;
            }
            Err(err) => {
                call_target_reconcile_failures += 1;
                tracing::warn!("late call-target resolution failed during update: {err:#}");
            }
        }
    }

    if let Some(cb) = progress {
        cb(BuildProgressEvent::PostProcessStarted {
            phase: "reference_edges",
        });
    }
    let reference_enabled = crate::Config::load(&crate::paths::atlas_dir(repo_root.as_str()))
        .map(|config| config.graph.reference_edges)
        .unwrap_or(true);
    if !reference_enabled {
        if let Err(err) =
            store.delete_edges_by_tier_prefix_for_repo(source_repo_id, "type_reference")
        {
            tracing::warn!("reference-edge cleanup failed during update: {err:#}");
        }
    } else if profile.code_symbol_inventory_changed {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            apply_reference_edges_with_snapshot(store, repo_root, source_repo_id, true, snap, None)
        }) {
            Ok((summary, rewritten)) => {
                tracing::debug!(
                    files = summary.files,
                    edges = summary.edges,
                    unresolved = summary.unresolved,
                    "reference edges complete"
                );
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("reference-edge pass failed during update: {err:#}"),
        }
    } else if profile.has_touched_reference_sources && !profile.code_files_touched.is_empty() {
        match apply_reference_edges_for_files(
            store,
            repo_root,
            source_repo_id,
            true,
            &profile.code_files_touched,
        ) {
            Ok((summary, rewritten)) => {
                tracing::debug!(
                    files = summary.files,
                    edges = summary.edges,
                    unresolved = summary.unresolved,
                    "scoped reference edges complete"
                );
                fold_scope.extend(rewritten);
            }
            Err(err) => tracing::warn!("reference-edge pass failed during update: {err:#}"),
        }
    }

    if let Some(cb) = progress {
        cb(BuildProgressEvent::PostProcessStarted {
            phase: "doc_mentions",
        });
    }
    if profile.code_symbol_inventory_changed {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_doc_mentions_with_snapshot(store, repo_root, source_repo_id, snap, None)
        }) {
            Ok((summary, rewritten)) => {
                mention_resolved = summary.resolved;
                mention_ambiguous = summary.ambiguous;
                fold_scope.extend(rewritten);
            }
            Err(err) => warnings.push(format!("doc mention resolution degraded: {err:#}")),
        }
    } else if !profile.touched_markdown_files.is_empty() {
        match ensure_snapshot(&mut snapshot, store, repo_root, source_repo_id).and_then(|snap| {
            refresh_doc_mentions_with_snapshot(
                store,
                repo_root,
                source_repo_id,
                snap,
                Some(&profile.touched_markdown_files),
            )
        }) {
            Ok((summary, rewritten)) => {
                mention_resolved = summary.resolved;
                mention_ambiguous = summary.ambiguous;
                fold_scope.extend(rewritten);
            }
            Err(err) => warnings.push(format!("doc mention resolution degraded: {err:#}")),
        }
    }

    if let Some(cb) = progress {
        cb(BuildProgressEvent::PostProcessStarted {
            phase: "fold_duplicates",
        });
    }
    let fold_paths: Vec<String> = fold_scope.into_iter().collect();
    if !fold_paths.is_empty() {
        match store.fold_duplicate_edges_for_repo_scoped(source_repo_id, Some(&fold_paths)) {
            Ok(fold) => {
                tracing::debug!(
                    groups_folded = fold.groups_folded,
                    rows_removed = fold.rows_removed,
                    "duplicate edge fold complete"
                );
            }
            Err(err) => warnings.push(format!("duplicate edge folding degraded: {err:#}")),
        }
    }

    UpdatePostProcessOutcome {
        import_edges,
        heritage,
        reachability,
        call_target_reconcile_failures,
        mention_resolved,
        mention_ambiguous,
        warnings,
    }
}

#[cfg(test)]
mod tests;
