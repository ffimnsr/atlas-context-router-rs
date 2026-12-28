//! Reference-category call edges (`type_reference`).
//!
//! SCIP-based answer keys score type/annotation references as `CALLS` (for
//! example `vectorAdd -> types.ts::Vector` where `Vector` only appears in the
//! signature). This pass emits deterministic reference edges from
//! parameter/return annotations, class-field types, and TS type aliases when
//! the name resolves to exactly one repo type. Edges use the `type_reference`
//! tier so consumers can filter them out of call-graph traversal.
//!
//! Gated by `[graph] reference_edges` (default on). Disabling removes every
//! `type_reference` edge, restoring the non-reference scores exactly.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node, NodeKind};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{
    ResolverConfig, load_resolver_config_for_languages, resolve_import_files,
};
use crate::package_resolution::{ImportBinding, collect_import_bindings};
use crate::post_process_snapshot::RepoNodeSnapshot;

const TIER: &str = "type_reference";

/// Summary of the reference pass for build/update reporting.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ReferenceSummary {
    pub(crate) files: usize,
    pub(crate) edges: usize,
    pub(crate) unresolved: usize,
}

#[derive(Default)]
struct TypeIndex {
    by_file: HashMap<String, HashMap<String, Vec<String>>>,
}

impl TypeIndex {
    fn add(&mut self, node: &Node) {
        let Some(tail) = qn_tail(&node.qualified_name) else {
            return;
        };
        let simple = tail.rsplit('.').next().unwrap_or(tail);
        self.by_file
            .entry(node.file_path.clone())
            .or_default()
            .entry(simple.to_owned())
            .or_default()
            .push(node.qualified_name.clone());
    }

    fn in_file(&self, file: &str, name: &str) -> Vec<&str> {
        self.by_file
            .get(file)
            .and_then(|types| types.get(name))
            .map(|qns| qns.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
}

fn is_reference_type_node(node: &Node) -> bool {
    matches!(
        node.kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    ) || (node.kind == NodeKind::Variable && node.qualified_name.contains("::type::"))
}

/// True when any node in `nodes` carries capitalized type identifiers that can
/// emit `type_reference` edges.
pub(crate) fn has_reference_sources(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| {
        reference_sources(node)
            .into_iter()
            .any(|(_, text)| !type_identifiers(&text).is_empty())
    })
}

/// Emit or remove reference edges for the whole repo.
#[allow(dead_code)]
pub(crate) fn apply_reference_edges(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    enabled: bool,
) -> Result<ReferenceSummary> {
    if !enabled {
        store.delete_edges_by_tier_prefix_for_repo(source_repo_id, TIER)?;
        return Ok(ReferenceSummary::default());
    }
    let snapshot = RepoNodeSnapshot::load(store, repo_root, source_repo_id)?;
    let (summary, _) = apply_reference_edges_with_snapshot(
        store,
        repo_root,
        source_repo_id,
        enabled,
        &snapshot,
        None,
    )?;
    Ok(summary)
}

/// Emit or remove reference edges using a preloaded [`RepoNodeSnapshot`].
///
/// When `scope_files` is `Some`, only those files are refreshed.
pub(crate) fn apply_reference_edges_with_snapshot(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    enabled: bool,
    snapshot: &RepoNodeSnapshot,
    scope_files: Option<&[String]>,
) -> Result<(ReferenceSummary, Vec<String>)> {
    let target_paths: &[String] = match scope_files {
        Some(files) => {
            store.delete_edges_by_tier_prefix_for_files(source_repo_id, TIER, files)?;
            files
        }
        None => {
            store.delete_edges_by_tier_prefix_for_repo(source_repo_id, TIER)?;
            &snapshot.paths
        }
    };
    if !enabled {
        return Ok((ReferenceSummary::default(), Vec::new()));
    }
    let config = &snapshot.resolver_config;
    let mut index = TypeIndex::default();
    for (file_path, nodes) in &snapshot.nodes_by_file {
        if file_path.starts_with(".atlas/synthetic/") {
            continue;
        }
        for node in nodes {
            if is_reference_type_node(node) {
                index.add(node);
            }
        }
    }
    if index.by_file.is_empty() {
        return Ok((ReferenceSummary::default(), Vec::new()));
    }

    let mut summary = ReferenceSummary::default();
    let mut rewritten_files = Vec::new();
    for path in target_paths {
        let nodes = snapshot.nodes_for_file(path);
        if nodes.is_empty() {
            continue;
        }
        let additions = file_reference_edges(path, nodes, &index, config, repo_root);
        summary.unresolved += additions.unresolved;
        if additions.edges.is_empty() {
            continue;
        }
        let added =
            persist_reference_additions_count(store, source_repo_id, path, additions.edges)?;
        if added > 0 {
            summary.files += 1;
            summary.edges += added;
            rewritten_files.push(path.clone());
        }
    }
    Ok((summary, rewritten_files))
}

/// Fast scoped refresh for incremental updates when no repo type inventory
/// changed: loads only `files` and their directly imported target files instead
/// of scanning every node in the repository.
pub(crate) fn apply_reference_edges_for_files(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    enabled: bool,
    files: &[String],
) -> Result<(ReferenceSummary, Vec<String>)> {
    if files.is_empty() {
        return Ok((ReferenceSummary::default(), Vec::new()));
    }
    store.delete_edges_by_tier_prefix_for_files(source_repo_id, TIER, files)?;
    if !enabled {
        return Ok((ReferenceSummary::default(), Vec::new()));
    }

    let mut loaded_nodes: HashMap<String, Vec<Node>> = HashMap::with_capacity(files.len());
    let mut need_ts = false;
    let mut need_go = false;
    let mut need_java = false;
    for path in files {
        let nodes = store.nodes_by_file_for_repo(source_repo_id, path)?;
        if let Some(lang) = nodes
            .iter()
            .find(|node| node.kind == NodeKind::File)
            .or_else(|| nodes.first())
            .map(|node| node.language.as_str())
        {
            match lang {
                "javascript" | "typescript" | "tsx" => need_ts = true,
                "go" => need_go = true,
                "java" => need_java = true,
                _ => {}
            }
        }
        loaded_nodes.insert(path.clone(), nodes);
    }

    let config = load_resolver_config_for_languages(repo_root, need_ts, need_go, need_java);
    let mut imported_files: HashSet<String> = HashSet::new();
    for path in files {
        let Some(nodes) = loaded_nodes.get(path) else {
            continue;
        };
        let language = nodes
            .iter()
            .find(|node| node.kind == NodeKind::File)
            .or_else(|| nodes.first())
            .map(|node| node.language.as_str())
            .unwrap_or("");
        if language.is_empty() {
            continue;
        }
        for binding in collect_import_bindings(nodes) {
            if binding.reexport {
                continue;
            }
            if let Some(targets) =
                resolve_import_files(&config, repo_root, path, language, &binding)
            {
                for target in targets {
                    if !loaded_nodes.contains_key(&target) {
                        imported_files.insert(target);
                    }
                }
            }
        }
    }

    let mut index = TypeIndex::default();
    for (file_path, nodes) in &loaded_nodes {
        if file_path.starts_with(".atlas/synthetic/") {
            continue;
        }
        for node in nodes {
            if is_reference_type_node(node) {
                index.add(node);
            }
        }
    }
    for target in imported_files {
        if target.starts_with(".atlas/synthetic/") {
            continue;
        }
        for node in store.nodes_by_file_for_repo(source_repo_id, &target)? {
            if is_reference_type_node(&node) {
                index.add(&node);
            }
        }
    }
    if index.by_file.is_empty() {
        return Ok((ReferenceSummary::default(), Vec::new()));
    }

    let mut summary = ReferenceSummary::default();
    let mut rewritten_files = Vec::new();
    for path in files {
        let Some(nodes) = loaded_nodes.get(path) else {
            continue;
        };
        if nodes.is_empty() {
            continue;
        }
        let additions = file_reference_edges(path, nodes, &index, &config, repo_root);
        summary.unresolved += additions.unresolved;
        if additions.edges.is_empty() {
            continue;
        }
        let added =
            persist_reference_additions_count(store, source_repo_id, path, additions.edges)?;
        if added > 0 {
            summary.files += 1;
            summary.edges += added;
            rewritten_files.push(path.clone());
        }
    }
    Ok((summary, rewritten_files))
}

fn persist_reference_additions_count(
    store: &mut Store,
    source_repo_id: &str,
    path: &str,
    additions: Vec<Edge>,
) -> Result<usize> {
    let mut edges = store.edges_by_file_for_repo(source_repo_id, path)?;
    let mut existing: HashSet<(String, String)> = edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .map(|edge| (edge.source_qn.clone(), edge.target_qn.clone()))
        .collect();
    let mut emitted = 0usize;
    for edge in additions {
        if existing.insert((edge.source_qn.clone(), edge.target_qn.clone())) {
            edges.push(edge);
            emitted += 1;
        }
    }
    if emitted > 0 {
        store.rewrite_file_edges_for_repo(source_repo_id, path, &edges)?;
    }
    Ok(emitted)
}

struct FileAdditions {
    edges: Vec<Edge>,
    unresolved: usize,
}

fn file_reference_edges(
    path: &str,
    nodes: &[Node],
    index: &TypeIndex,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
) -> FileAdditions {
    let bindings = collect_import_bindings(nodes);
    let language = nodes
        .iter()
        .find(|node| node.kind == NodeKind::File)
        .or_else(|| nodes.first())
        .map(|node| node.language.clone())
        .unwrap_or_default();
    if language.is_empty() {
        return FileAdditions {
            edges: Vec::new(),
            unresolved: 0,
        };
    }
    let mut edges = Vec::new();
    let mut unresolved = 0usize;

    for node in nodes {
        let sources = reference_sources(node);
        for (source_qn, text) in sources {
            for name in type_identifiers(&text) {
                match resolve_type(path, &name, index, &bindings, &language, config, repo_root) {
                    Some(target) if target != source_qn => {
                        edges.push(reference_edge(&source_qn, &target, path, node.line_start))
                    }
                    Some(_) => {}
                    None => unresolved += 1,
                }
            }
        }
    }
    FileAdditions { edges, unresolved }
}

fn reference_sources(node: &Node) -> Vec<(String, String)> {
    let mut sources = Vec::new();
    if matches!(
        node.kind,
        NodeKind::Function | NodeKind::Method | NodeKind::Test
    ) {
        for text in [node.params.as_deref(), node.return_type.as_deref()]
            .into_iter()
            .flatten()
        {
            if !text.is_empty() {
                sources.push((node.qualified_name.clone(), text.to_owned()));
            }
        }
    }
    if node.kind == NodeKind::Variable
        && let Some(declared) = node.extra_json.get("type").and_then(|value| value.as_str())
        && !declared.is_empty()
    {
        sources.push((node.qualified_name.clone(), declared.to_owned()));
    }
    // TS type aliases reference other types from the enclosing file.
    if let Some(annotation) = node
        .extra_json
        .get("annotation")
        .and_then(|value| value.as_str())
        && !annotation.is_empty()
    {
        sources.push((node.file_path.clone(), annotation.to_owned()));
    }
    sources
}

/// Capitalized identifier-like names in an annotation text (skips one-letter
/// generic parameters). Inline object-type bodies (`{ elements: Foo[] }`) are
/// removed: answer keys score direct type positions, not nested shape members.
fn type_identifiers(text: &str) -> Vec<String> {
    let text = strip_braced(text);
    let mut names = Vec::new();
    for token in text.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '.')) {
        let name = token.rsplit('.').next().unwrap_or(token);
        if name.len() < 2 {
            continue;
        }
        if name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_uppercase())
            && !names.iter().any(|existing| existing == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

/// Remove balanced `{...}` regions from an annotation text.
fn strip_braced(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn resolve_type(
    caller_file: &str,
    name: &str,
    index: &TypeIndex,
    bindings: &[ImportBinding],
    language: &str,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
) -> Option<String> {
    let same_file = index.in_file(caller_file, name);
    if same_file.len() == 1 {
        return Some(same_file[0].to_owned());
    }

    let mut imported: Vec<String> = Vec::new();
    for binding in bindings {
        if binding.reexport {
            continue;
        }
        let matches = binding.local == name
            || binding.imported.as_deref() == Some(name)
            || binding.kind == "wildcard";
        if !matches {
            continue;
        }
        let Some(files) = resolve_import_files(config, repo_root, caller_file, language, binding)
        else {
            continue;
        };
        for file in files {
            for candidate in index.in_file(&file, name) {
                imported.push(candidate.to_owned());
            }
        }
    }
    imported.sort();
    imported.dedup();
    if imported.len() == 1 {
        return imported.pop();
    }
    // No repo-unique fallback: a capitalized annotation name that is neither
    // declared nor imported in the file is not evidence of a reference.
    None
}

fn reference_edge(source_qn: &str, target_qn: &str, path: &str, line: u32) -> Edge {
    Edge {
        id: 0,
        kind: EdgeKind::Calls,
        source_qn: source_qn.to_owned(),
        target_qn: target_qn.to_owned(),
        file_path: path.to_owned(),
        line: Some(line),
        confidence: 0.9,
        confidence_tier: Some(TIER.to_owned()),
        extra_json: serde_json::json!({ "reference": "type" }),
        repo_provenance: None,
    }
}

fn qn_tail(qualified_name: &str) -> Option<&str> {
    let (_, rest) = qualified_name.split_once("::")?;
    let (_, tail) = rest.split_once("::")?;
    Some(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_identifiers_skip_generic_params_and_primitives() {
        let names = type_identifiers(
            "<T extends GlobalPoint>(points: readonly GlobalPoint[], cb: (e: ExcalidrawElement) => void): Vector",
        );
        assert!(names.contains(&"GlobalPoint".to_owned()));
        assert!(names.contains(&"ExcalidrawElement".to_owned()));
        assert!(names.contains(&"Vector".to_owned()));
        assert!(!names.contains(&"T".to_owned()));
    }

    #[test]
    fn type_identifiers_skip_inline_object_bodies() {
        let names = type_identifiers(
            "opts: { elements: readonly ExcalidrawElement[] }, appState: AppState",
        );
        assert_eq!(names, vec!["AppState".to_owned()]);
    }
}
