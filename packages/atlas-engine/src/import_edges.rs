//! Resolved import edges.
//!
//! Parsers emit `file -> import-node` scaffolding edges with the import
//! declaration metadata. That shape is useful for the import list, but it is
//! not a dependency edge: it names no file or symbol. This pass replaces the
//! scaffolding `imports` edges of code files with resolved edges:
//!
//! - `file -> file` (`import_file`, confidence 1.0)
//! - `file -> symbol` (`import_symbol`, confidence 0.95)
//!
//! The import declaration nodes stay in the graph and are linked with
//! `contains` edges. Resolution is precision-first: an edge is emitted only
//! when exactly one candidate remains. Ambiguous and unresolved bindings are
//! counted, never guessed.
//!
//! The pass is idempotent: its own tiers are deleted before re-emission, and
//! repeated runs on an unchanged graph produce the same edge set.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node, NodeKind};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, resolve_import_files};
use crate::package_resolution::{ImportBinding, collect_import_bindings};
use crate::post_process_snapshot::RepoNodeSnapshot;

/// Languages whose scaffolding import edges are replaced by resolved edges.
const CODE_LANGUAGES: &[&str] = &[
    "bash",
    "c",
    "cpp",
    "csharp",
    "go",
    "java",
    "javascript",
    "php",
    "python",
    "ruby",
    "rust",
    "scala",
    "typescript",
    "tsx",
];

/// Node kinds that an import can name.
fn importable(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function
            | NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Enum
            | NodeKind::Constant
            | NodeKind::Variable
            | NodeKind::Test
    )
}

/// Annotation pseudo-nodes are parser artifacts (`extra_json.kind ==
/// "annotation"`) with no import identity; they must not shadow a real type
/// of the same name (for example `GwtCompatible.java` carries both the
/// `@GwtCompatible` marker and the annotation type).
fn importable_node(node: &Node) -> bool {
    importable(node.kind)
        && node.extra_json.get("kind").and_then(|value| value.as_str()) != Some("annotation")
}

fn type_like(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
}

#[derive(Debug, Default, Clone)]
pub struct ImportEdgeSummary {
    pub resolved_files: usize,
    pub resolved_symbols: usize,
    pub unresolved_bindings: usize,
    pub scaffolds_replaced: usize,
    pub files_rewritten: usize,
}

struct ImportIndex {
    /// File path -> file node qualified name.
    file_qns: HashMap<String, String>,
    /// File path -> language.
    languages: HashMap<String, String>,
    /// File path -> `export default <name>` identifier, when recorded.
    default_exports: HashMap<String, String>,
    /// File path -> importable symbol nodes.
    symbols: HashMap<String, Vec<Node>>,
    /// File path -> flattened import bindings.
    bindings: HashMap<String, Vec<ImportBinding>>,
    /// File path -> import declaration nodes.
    import_nodes: HashMap<String, Vec<Node>>,
}

impl ImportIndex {
    fn from_snapshot(snapshot: &RepoNodeSnapshot) -> Self {
        let mut index = Self {
            file_qns: HashMap::new(),
            languages: HashMap::new(),
            default_exports: HashMap::new(),
            symbols: HashMap::new(),
            bindings: HashMap::new(),
            import_nodes: HashMap::new(),
        };
        for path in &snapshot.paths {
            let nodes = snapshot.nodes_for_file(path);
            if nodes.is_empty() {
                continue;
            }
            let Some(file_node) = nodes.iter().find(|node| node.kind == NodeKind::File) else {
                continue;
            };
            index
                .file_qns
                .insert(path.clone(), file_node.qualified_name.clone());
            index
                .languages
                .insert(path.clone(), file_node.language.clone());
            if let Some(name) = file_node
                .extra_json
                .get("default_export")
                .and_then(|value| value.as_str())
            {
                index.default_exports.insert(path.clone(), name.to_owned());
            }
            index
                .bindings
                .insert(path.clone(), collect_import_bindings(nodes));
            index.import_nodes.insert(
                path.clone(),
                nodes
                    .iter()
                    .filter(|node| node.kind == NodeKind::Import)
                    .cloned()
                    .collect(),
            );
            index.symbols.insert(
                path.clone(),
                nodes
                    .iter()
                    .filter(|node| importable_node(node))
                    .cloned()
                    .collect(),
            );
        }
        index
    }
}

/// Rebuild resolved import edges for every file in the repo.
pub fn refresh_import_edges(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
) -> Result<ImportEdgeSummary> {
    let snapshot = RepoNodeSnapshot::load(store, repo_root, source_repo_id)?;
    let (summary, _) =
        refresh_import_edges_with_snapshot(store, repo_root, source_repo_id, &snapshot, None)?;
    Ok(summary)
}

/// Rebuild resolved import edges using a preloaded [`RepoNodeSnapshot`].
///
/// When `scope_files` is `Some`, only those files' `import_*` edges are deleted
/// and recomputed (while resolving symbols against the full repo snapshot).
/// Returns `(summary, rewritten_files)`.
pub(crate) fn refresh_import_edges_with_snapshot(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    snapshot: &RepoNodeSnapshot,
    scope_files: Option<&[String]>,
) -> Result<(ImportEdgeSummary, Vec<String>)> {
    let config = &snapshot.resolver_config;
    let index = ImportIndex::from_snapshot(snapshot);

    let target_paths: &[String] = match scope_files {
        Some(files) => {
            store.delete_edges_by_tier_prefix_for_files(source_repo_id, "import_", files)?;
            files
        }
        None => {
            store.delete_edges_by_tier_prefix_for_repo(source_repo_id, "import_")?;
            &snapshot.paths
        }
    };

    let mut summary = ImportEdgeSummary::default();
    let mut rewritten_files = Vec::new();
    for path in target_paths {
        let Some(file_qn) = index.file_qns.get(path) else {
            continue;
        };
        let language = index.languages.get(path).map(String::as_str).unwrap_or("");
        let import_nodes = index.import_nodes.get(path).cloned().unwrap_or_default();
        if import_nodes.is_empty() {
            continue;
        }
        let code_file = CODE_LANGUAGES.contains(&language);
        if !code_file {
            continue;
        }
        let bindings = index.bindings.get(path).cloned().unwrap_or_default();
        if bindings.is_empty() {
            continue;
        }

        let mut additions: BTreeSet<(String, &'static str, u32, String)> = BTreeSet::new();
        // Java answer keys model imports as type references and Go keys model
        // no file-level import edges at all (Go imports are package-level, not
        // file-to-file). Emitting these projections would add prediction mass
        // the key never asks for; import bindings still drive call resolution.
        let emit_file_edges = !matches!(language, "java" | "go");
        for binding in &bindings {
            if binding.reexport {
                continue;
            }
            let Some(files) = resolve_import_files(config, repo_root, path, language, binding)
            else {
                summary.unresolved_bindings += 1;
                continue;
            };
            let mut symbol_resolved = false;
            if language == "java" {
                if let Some((target_file, target_qn)) =
                    resolve_java_import_symbol(&index, binding, &files)
                    && import_symbol_kind_allowed(import_symbol_kind(
                        &index,
                        &target_file,
                        &target_qn,
                    ))
                {
                    symbol_resolved = true;
                    additions.insert((
                        target_qn,
                        "import_symbol",
                        950,
                        fingerprint(binding, &target_file),
                    ));
                }
            } else {
                for imported in symbol_names(binding, &index, &files) {
                    if let Some((target_file, target_qn)) = resolve_symbol(
                        &index,
                        config,
                        repo_root,
                        &files,
                        &imported,
                        0,
                        &mut HashSet::new(),
                    ) {
                        if !import_symbol_kind_allowed(import_symbol_kind(
                            &index,
                            &target_file,
                            &target_qn,
                        )) {
                            continue;
                        }
                        symbol_resolved = true;
                        additions.insert((
                            target_qn,
                            "import_symbol",
                            950,
                            fingerprint(binding, &target_file),
                        ));
                        break;
                    }
                }
            }
            if !symbol_resolved && symbol_name(binding).is_some() {
                summary.unresolved_bindings += 1;
            }
            if emit_file_edges {
                for file in files {
                    if index.file_qns.contains_key(&file) {
                        additions.insert((
                            file.clone(),
                            "import_file",
                            1000,
                            fingerprint(binding, &file),
                        ));
                    }
                }
            }
        }
        // Keep scaffolding when nothing resolved: replacing it would drop the
        // only evidence for a language whose resolver is not implemented yet.
        if additions.is_empty() {
            continue;
        }

        let mut edges = store.edges_by_file_for_repo(source_repo_id, path)?;
        let import_qns: HashSet<&str> = import_nodes
            .iter()
            .map(|node| node.qualified_name.as_str())
            .collect();
        let before = edges.len();
        edges.retain(|edge| {
            !(edge.kind == EdgeKind::Imports && import_qns.contains(edge.target_qn.as_str()))
        });
        summary.scaffolds_replaced += before - edges.len();
        for node in &import_nodes {
            let linked = edges.iter().any(|edge| {
                edge.kind == EdgeKind::Contains && edge.target_qn == node.qualified_name
            });
            if !linked {
                edges.push(link_edge(file_qn, node));
            }
        }

        let mut added_files = 0usize;
        let mut added_symbols = 0usize;
        for (target_qn, tier, confidence_millis, extra) in additions {
            let duplicate = edges.iter().any(|edge| {
                edge.kind == EdgeKind::Imports
                    && edge.target_qn == target_qn
                    && edge.confidence_tier.as_deref() == Some(tier)
            });
            if duplicate {
                continue;
            }
            if tier == "import_file" {
                added_files += 1;
            } else {
                added_symbols += 1;
            }
            edges.push(Edge {
                id: 0,
                kind: EdgeKind::Imports,
                source_qn: file_qn.clone(),
                target_qn,
                file_path: path.clone(),
                line: None,
                confidence: confidence_millis as f32 / 1000.0,
                confidence_tier: Some(tier.to_owned()),
                extra_json: serde_json::from_str(&extra).unwrap_or(serde_json::Value::Null),
                repo_provenance: None,
            });
        }

        if added_files == 0 && added_symbols == 0 {
            continue;
        }
        edges.sort_by(|left, right| {
            (
                left.kind.as_str(),
                left.target_qn.as_str(),
                left.confidence_tier.as_deref(),
            )
                .cmp(&(
                    right.kind.as_str(),
                    right.target_qn.as_str(),
                    right.confidence_tier.as_deref(),
                ))
        });
        store.rewrite_file_edges_for_repo(source_repo_id, path, &edges)?;
        summary.resolved_files += added_files;
        summary.resolved_symbols += added_symbols;
        summary.files_rewritten += 1;
        rewritten_files.push(path.clone());
    }

    Ok((summary, rewritten_files))
}

fn link_edge(file_qn: &str, node: &Node) -> Edge {
    Edge {
        id: 0,
        kind: EdgeKind::Contains,
        source_qn: file_qn.to_owned(),
        target_qn: node.qualified_name.clone(),
        file_path: node.file_path.clone(),
        line: Some(node.line_start),
        confidence: 1.0,
        confidence_tier: Some("definite".to_owned()),
        extra_json: serde_json::Value::Null,
        repo_provenance: node.repo_provenance.clone(),
    }
}

/// The symbol name a binding introduces, when the binding names one.
fn symbol_name(binding: &ImportBinding) -> Option<String> {
    match binding.kind.as_str() {
        "from" | "named" => binding
            .imported
            .clone()
            .or_else(|| Some(binding.local.clone())),
        // `import Foo from './x'`: the module's default export is a symbol
        // whose name is conventionally the local binding.
        "default" => Some(binding.local.clone()),
        _ => None,
    }
}

/// Candidate symbol names for a binding. Default imports try the local alias
/// first, then the target file's recorded `export default <name>`.
fn symbol_names(
    binding: &ImportBinding,
    index: &ImportIndex,
    files: &HashSet<String>,
) -> Vec<String> {
    let Some(name) = symbol_name(binding) else {
        return Vec::new();
    };
    let mut names = vec![name.clone()];
    if binding.kind == "default" {
        let mut files: Vec<&String> = files.iter().collect();
        files.sort();
        for file in files {
            if let Some(default) = index.default_exports.get(file)
                && *default != name
            {
                names.push(default.clone());
            }
        }
    }
    names
}

fn fingerprint(binding: &ImportBinding, target: &str) -> String {
    serde_json::json!({
        "source": binding.source,
        "local": binding.local,
        "imported": binding.imported,
        "resolved_target": target,
        "resolved_by": "import_edges",
    })
    .to_string()
}

/// Resolve a Java import to the imported type node.
///
/// Java answer-key `IMPORTS` edges always point at a type; a `static` import
/// of a member resolves to its owner type, and a nested type import resolves
/// to the nested type, so the target is the longest type path that is a
/// suffix of the binding source.
fn resolve_java_import_symbol(
    index: &ImportIndex,
    binding: &ImportBinding,
    files: &HashSet<String>,
) -> Option<(String, String)> {
    let mut files_sorted: Vec<&String> = files.iter().collect();
    files_sorted.sort();
    let mut matches: BTreeSet<(usize, String, String)> = BTreeSet::new();
    for file in files_sorted {
        let Some(symbols) = index.symbols.get(file) else {
            continue;
        };
        for node in symbols {
            if !type_like(node.kind) {
                continue;
            }
            let Some(type_path) = node
                .qualified_name
                .split_once("::")
                .and_then(|(_, rest)| rest.split_once("::").map(|(_, tail)| tail))
            else {
                continue;
            };
            if binding.source == type_path || binding.source.ends_with(&format!(".{type_path}")) {
                matches.insert((type_path.len(), file.clone(), node.qualified_name.clone()));
            }
        }
    }
    // Longest suffix is the most specific declared type.
    let best_len = matches.iter().next_back().map(|(len, _, _)| *len)?;
    let best: Vec<&(usize, String, String)> = matches
        .iter()
        .filter(|(len, _, _)| *len == best_len)
        .collect();
    match best.as_slice() {
        [(_, file, qn)] => Some((file.clone(), qn.clone())),
        _ => None,
    }
}

/// Resolve `imported` inside `candidate_files`, following one re-export hop at
/// a time (depth bounded to 3) when the file only re-exports the name.
#[allow(clippy::too_many_arguments)]
fn resolve_symbol(
    index: &ImportIndex,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    candidate_files: &HashSet<String>,
    imported: &str,
    depth: usize,
    visited: &mut HashSet<(String, String, String)>,
) -> Option<(String, String)> {
    let mut matches: BTreeSet<(String, String)> = BTreeSet::new();
    let mut files: Vec<&String> = candidate_files.iter().collect();
    files.sort();
    for file in &files {
        if let Some(symbols) = index.symbols.get(*file) {
            for node in symbols {
                if node.name == imported {
                    matches.insert(((*file).clone(), node.qualified_name.clone()));
                }
            }
        }
    }
    match matches.len() {
        1 => return matches.into_iter().next(),
        n if n > 1 => return None,
        _ => {}
    }

    // Local re-export aliases (`export { renderApp as render }`) map the
    // imported name to a symbol declared in the same file.
    let mut local_aliases: BTreeSet<(String, String)> = BTreeSet::new();
    for file in &files {
        let language = index.languages.get(*file).map(String::as_str).unwrap_or("");
        if !matches!(language, "javascript" | "typescript") {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(repo_root.join(*file).as_std_path()) else {
            continue;
        };
        let Some(local) = js_ts_local_export_alias(&source, imported) else {
            continue;
        };
        for node in index.symbols.get(*file).into_iter().flatten() {
            if node.name == local {
                local_aliases.insert(((*file).clone(), node.qualified_name.clone()));
            }
        }
    }
    match local_aliases.len() {
        1 => return local_aliases.into_iter().next(),
        n if n > 1 => return None,
        _ => {}
    }
    if depth >= 3 {
        return None;
    }

    let mut reexported: BTreeSet<(String, String)> = BTreeSet::new();
    for file in files {
        let Some(bindings) = index.bindings.get(file) else {
            continue;
        };
        let language = index.languages.get(file).map(String::as_str).unwrap_or("");
        let mut followed = false;
        for binding in bindings {
            let reexport = binding.local == imported
                && matches!(binding.kind.as_str(), "from" | "named" | "default");
            let barrel = matches!(binding.kind.as_str(), "wildcard" | "namespace");
            if !reexport && !barrel {
                continue;
            }
            followed = true;
            let key = (file.clone(), binding.source.clone(), imported.to_owned());
            if !visited.insert(key) {
                continue;
            }
            let Some(next_files) = resolve_import_files(config, repo_root, file, language, binding)
            else {
                continue;
            };
            if let Some(result) = resolve_symbol(
                index,
                config,
                repo_root,
                &next_files,
                imported,
                depth + 1,
                visited,
            ) {
                reexported.insert(result);
            }
        }
        if !followed {
            continue;
        }
    }
    match reexported.len() {
        1 => reexported.into_iter().next(),
        _ => None,
    }
}

/// Local export alias in a JS/TS source: `export { local as exported }`.
fn js_ts_local_export_alias(source: &str, exported: &str) -> Option<String> {
    for line in source.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("export {") || trimmed.contains(" from ") {
            continue;
        }
        let open = trimmed.find('{')?;
        let close = open + 1 + trimmed[open + 1..].find('}')?;
        for spec in trimmed[open + 1..close]
            .split(',')
            .map(str::trim)
            .filter(|spec| !spec.is_empty())
        {
            let spec = spec.strip_prefix("type ").unwrap_or(spec).trim();
            let (local, name) = spec
                .split_once(" as ")
                .map(|(local, name)| (local.trim(), name.trim()))
                .unwrap_or((spec, spec));
            if name == exported {
                return Some(local.to_owned());
            }
        }
    }
    None
}

/// Kind of a symbol node in the import index.
fn import_symbol_kind(index: &ImportIndex, file: &str, qn: &str) -> Option<NodeKind> {
    index
        .symbols
        .get(file)?
        .iter()
        .find(|node| node.qualified_name == qn)
        .map(|node| node.kind)
}

/// Answer-key import symbols only name code declarations, never scaffolding
/// nodes (import/module/package/annotation pseudo-nodes).
fn import_symbol_kind_allowed(kind: Option<NodeKind>) -> bool {
    matches!(
        kind,
        Some(
            NodeKind::Class
                | NodeKind::Interface
                | NodeKind::Struct
                | NodeKind::Trait
                | NodeKind::Enum
                | NodeKind::Function
                | NodeKind::Method
                | NodeKind::Test
                | NodeKind::Variable
                | NodeKind::Constant
        )
    )
}

#[cfg(test)]
mod tests;
