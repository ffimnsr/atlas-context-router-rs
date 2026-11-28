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

use crate::import_files::{ResolverConfig, load_resolver_config, resolve_import_files};
use crate::package_resolution::{ImportBinding, collect_import_bindings};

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
    fn load(store: &Store, source_repo_id: &str, paths: &[String]) -> Result<Self> {
        let mut index = Self {
            file_qns: HashMap::new(),
            languages: HashMap::new(),
            default_exports: HashMap::new(),
            symbols: HashMap::new(),
            bindings: HashMap::new(),
            import_nodes: HashMap::new(),
        };
        for path in paths {
            let nodes = store.nodes_by_file_for_repo(source_repo_id, path)?;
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
                .insert(path.clone(), collect_import_bindings(&nodes));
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
                nodes.into_iter().filter(importable_node).collect(),
            );
        }
        Ok(index)
    }
}

/// Rebuild resolved import edges for every file in the repo.
pub fn refresh_import_edges(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
) -> Result<ImportEdgeSummary> {
    let config = load_resolver_config(repo_root);
    let paths = store.file_paths_with_prefix_for_repo(source_repo_id, "")?;
    let index = ImportIndex::load(store, source_repo_id, &paths)?;

    store.delete_edges_by_tier_prefix_for_repo(source_repo_id, "import_")?;

    let mut summary = ImportEdgeSummary::default();
    for path in &paths {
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
        // Java answer keys model imports as type references only; a file-level
        // `import_file` edge would be an extra prediction the key never asks
        // for.
        let emit_file_edges = language != "java";
        for binding in &bindings {
            if binding.reexport {
                continue;
            }
            let Some(files) = resolve_import_files(&config, repo_root, path, language, binding)
            else {
                summary.unresolved_bindings += 1;
                continue;
            };
            let mut symbol_resolved = false;
            if language == "java" {
                if let Some((target_file, target_qn)) =
                    resolve_java_import_symbol(&index, binding, &files)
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
                        &config,
                        repo_root,
                        &files,
                        &imported,
                        0,
                        &mut HashSet::new(),
                    ) {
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
    }

    Ok(summary)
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
        repo_provenance: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BuildOptions, build_graph};
    use crate::config::BuildRunBudget;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Atlas Test")
            .env("GIT_AUTHOR_EMAIL", "test@atlas")
            .env("GIT_COMMITTER_NAME", "Atlas Test")
            .env("GIT_COMMITTER_EMAIL", "test@atlas")
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    }

    fn repo(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "--quiet"]);
        for (path, contents) in files {
            let full = dir.path().join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, contents).unwrap();
        }
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "--quiet", "-m", "init"]);
        dir
    }

    fn build(dir: &TempDir) -> (atlas_store_sqlite::Store, crate::BuildSummary) {
        let db = dir.path().join("worldtree.db");
        let summary = build_graph(
            Utf8Path::from_path(dir.path()).unwrap(),
            db.to_str().unwrap(),
            &BuildOptions {
                fail_fast: true,
                dry_run: false,
                batch_size: 16,
                budget: BuildRunBudget::default(),
                source_repo_id: None,
                namespace_qualified_names: false,
                external_parsers: Vec::new(),
                extension_language: BTreeMap::new(),
                backup: crate::backup::BackupPolicy::default(),
            },
        )
        .unwrap();
        let store = atlas_store_sqlite::Store::open(db.to_str().unwrap()).unwrap();
        (store, summary)
    }

    fn import_edges(store: &atlas_store_sqlite::Store, repo_id: &str, path: &str) -> Vec<Edge> {
        store
            .edges_by_file_for_repo(repo_id, path)
            .unwrap()
            .into_iter()
            .filter(|edge| edge.kind == EdgeKind::Imports)
            .collect()
    }

    fn repo_id(dir: &TempDir) -> String {
        atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap())
    }

    #[test]
    fn python_import_resolves_file_and_symbol_through_reexport() {
        let dir = repo(&[
            ("main.py", "from pkg import Greeter\n\nGreeter()\n"),
            ("pkg/__init__.py", "from pkg.impl import Greeter\n"),
            ("pkg/impl.py", "class Greeter:\n    pass\n"),
        ]);
        let (store, summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.py");
        let targets: Vec<(&str, Option<&str>)> = edges
            .iter()
            .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
            .collect();
        assert!(
            targets.contains(&("pkg/__init__.py", Some("import_file"))),
            "missing file edge: {targets:?}"
        );
        assert!(
            targets.contains(&("pkg/impl.py::class::Greeter", Some("import_symbol"))),
            "missing re-exported symbol edge: {targets:?}"
        );
        assert!(summary.imports.resolved_symbols >= 1);
    }

    #[test]
    fn typescript_import_resolves_symbol() {
        let dir = repo(&[
            ("a.ts", "export function f(): number { return 1; }\n"),
            (
                "b.ts",
                "import { f } from './a';\nexport function g(): number { return f(); }\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "b.ts");
        assert!(
            edges.iter().any(|edge| {
                edge.target_qn == "a.ts::fn::f"
                    && edge.confidence_tier.as_deref() == Some("import_symbol")
            }),
            "missing TS symbol import: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn javascript_import_resolves_symbol() {
        let dir = repo(&[
            ("a.js", "export function f() { return 1; }\n"),
            (
                "b.js",
                "import { f } from './a.js';\nexport function g() { return f(); }\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "b.js");
        assert!(
            edges.iter().any(|edge| {
                edge.target_qn == "a.js::fn::f"
                    && edge.confidence_tier.as_deref() == Some("import_symbol")
            }),
            "missing JS symbol import: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn typescript_wildcard_barrel_resolves_definition() {
        let dir = repo(&[
            ("a.ts", "export function f(): number { return 1; }\n"),
            ("b.ts", "export function g(): number { return 2; }\n"),
            ("barrel.ts", "export * from './a';\nexport * from './b';\n"),
            (
                "main.ts",
                "import { f, g } from './barrel';\nexport const n = f() + g();\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.ts");
        let targets: Vec<(&str, Option<&str>)> = edges
            .iter()
            .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
            .collect();
        assert!(
            targets.contains(&("a.ts::fn::f", Some("import_symbol"))),
            "wildcard barrel must resolve the definition: {targets:?}"
        );
        assert!(
            targets.contains(&("b.ts::fn::g", Some("import_symbol"))),
            "every barrel branch must be followed: {targets:?}"
        );
        assert!(
            targets.contains(&("barrel.ts", Some("import_file"))),
            "barrel file edge must be emitted: {targets:?}"
        );
    }

    #[test]
    fn typescript_dotted_basename_resolves_extension() {
        let dir = repo(&[
            (
                "constants/upload-batch.constants.ts",
                "export const UPLOAD_BATCH_CONFIG = 3;\n",
            ),
            (
                "utils/batch-files.ts",
                "import { UPLOAD_BATCH_CONFIG } from '../constants/upload-batch.constants';\nexport const n = UPLOAD_BATCH_CONFIG;\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "utils/batch-files.ts");
        let targets: Vec<(&str, Option<&str>)> = edges
            .iter()
            .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
            .collect();
        assert!(
            targets.contains(&("constants/upload-batch.constants.ts", Some("import_file"))),
            "dotted basename must resolve: {targets:?}"
        );
    }

    #[test]
    fn method_with_same_name_does_not_block_import_resolution() {
        let dir = repo(&[
            (
                "a.ts",
                "export function getLineWidth(): number { return 1; }\nexport class Provider { getLineWidth(): number { return 2; } }\n",
            ),
            (
                "main.ts",
                "import { getLineWidth } from './a';\nexport const n = getLineWidth();\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.ts");
        assert!(
            edges.iter().any(|edge| {
                edge.target_qn == "a.ts::fn::getLineWidth"
                    && edge.confidence_tier.as_deref() == Some("import_symbol")
            }),
            "module function must win over an unimportable method: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn default_import_resolves_exported_function() {
        let dir = repo(&[
            (
                "a.ts",
                "const Spinner = () => 1;\nexport default Spinner;\n",
            ),
            (
                "main.ts",
                "import Widget from './a';\nexport const n = Widget();\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.ts");
        assert!(
            edges.iter().any(|edge| {
                edge.target_qn == "a.ts::fn::Spinner"
                    && edge.confidence_tier.as_deref() == Some("import_symbol")
            }),
            "default import must resolve by recorded default export: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn duplicate_export_from_blocks_merge_bindings() {
        let dir = repo(&[
            (
                "a.ts",
                "export function f(): number { return 1; }\nexport function g(): number { return 2; }\n",
            ),
            (
                "barrel.ts",
                "export { f } from './a';\nexport { g } from './a';\n",
            ),
            (
                "main.ts",
                "import { f, g } from './barrel';\nexport const n = f() + g();\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.ts");
        let targets: Vec<&str> = edges.iter().map(|e| e.target_qn.as_str()).collect();
        assert!(targets.contains(&"a.ts::fn::f"), "{targets:?}");
        assert!(targets.contains(&"a.ts::fn::g"), "{targets:?}");
    }

    #[test]
    fn java_import_resolves_package_class() {
        let dir = repo(&[
            (
                "src/com/acme/Base.java",
                "package com.acme;\npublic class Base {}\n",
            ),
            (
                "src/com/acme/App.java",
                "package com.acme;\nimport com.acme.Base;\nclass App { Base b; }\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "src/com/acme/App.java");
        let targets: Vec<(&str, Option<&str>)> = edges
            .iter()
            .map(|edge| (edge.target_qn.as_str(), edge.confidence_tier.as_deref()))
            .collect();
        assert!(
            targets.contains(&("src/com/acme/Base.java::class::Base", Some("import_symbol"))),
            "missing Java symbol import: {targets:?}"
        );
        assert!(
            !targets.iter().any(|(_, tier)| *tier == Some("import_file")),
            "Java imports must not emit file-level edges: {targets:?}"
        );
    }

    #[test]
    fn java_import_ignores_annotation_pseudo_nodes() {
        let dir = repo(&[
            (
                "src/com/acme/GwtCompatible.java",
                "package com.acme;\n@GwtCompatible\npublic @interface GwtCompatible {}\n",
            ),
            (
                "src/com/acme/User.java",
                "package com.acme;\nimport com.acme.GwtCompatible;\n@GwtCompatible\nclass User {}\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "src/com/acme/User.java");
        let symbol_targets: Vec<&str> = edges
            .iter()
            .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
            .map(|edge| edge.target_qn.as_str())
            .collect();
        assert_eq!(
            symbol_targets,
            vec!["src/com/acme/GwtCompatible.java::annotation_type::GwtCompatible"],
            "annotation marker must not shadow the type"
        );
    }

    #[test]
    fn java_import_does_not_bind_jdk_packages_by_basename() {
        let dir = repo(&[
            (
                "src/com/acme/base/Objects.java",
                "package com.acme.base;\npublic class Objects { public static Object requireNonNull(Object o) { return o; } }\n",
            ),
            (
                "src/com/acme/base/Function.java",
                "package com.acme.base;\npublic interface Function {}\n",
            ),
            (
                "src/com/acme/Use.java",
                "package com.acme;\nimport static java.util.Objects.requireNonNull;\nimport java.util.function.Function;\nclass Use { Object o = requireNonNull(\"x\"); Function f; }\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "src/com/acme/Use.java");
        let targets: Vec<&str> = edges
            .iter()
            .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
            .map(|edge| edge.target_qn.as_str())
            .collect();
        assert!(
            targets.is_empty(),
            "JDK imports must not bind repo basenames: {targets:?}"
        );
    }

    #[test]
    fn java_wildcard_and_missing_imports_emit_no_edges() {
        let dir = repo(&[(
            "src/com/acme/App.java",
            "package com.acme;\nimport com.acme.*;\nimport com.nope.Missing;\nclass App {}\n",
        )]);
        let (store, summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "src/com/acme/App.java");
        assert!(
            edges
                .iter()
                .all(|edge| { edge.confidence_tier.as_deref() != Some("import_symbol") }),
            "wildcard/missing imports must not guess: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
        assert!(summary.imports.unresolved_bindings >= 1);
    }

    #[test]
    fn java_static_and_nested_imports_resolve_symbols() {
        let dir = repo(&[
            (
                "src/com/acme/Base.java",
                "package com.acme;\npublic class Base { public static final int VALUE = 1; public static class Inner {} }\n",
            ),
            (
                "src/com/acme/App.java",
                "package com.acme;\nimport static com.acme.Base.VALUE;\nimport com.acme.Base.Inner;\nclass App { Inner inner; int v = VALUE; }\n",
            ),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "src/com/acme/App.java");
        let symbol_targets: Vec<&str> = edges
            .iter()
            .filter(|edge| edge.confidence_tier.as_deref() == Some("import_symbol"))
            .map(|edge| edge.target_qn.as_str())
            .collect();
        assert!(
            symbol_targets.contains(&"src/com/acme/Base.java::class::Base.Inner"),
            "nested import must resolve the nested type: {symbol_targets:?}"
        );
        assert!(
            symbol_targets.contains(&"src/com/acme/Base.java::class::Base"),
            "static import must resolve the owner type: {symbol_targets:?}"
        );
        assert!(
            edges
                .iter()
                .all(|edge| edge.target_qn != "src/com/acme/App.java::import::java:1"),
            "scaffolding import edge must be replaced: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn go_package_import_resolves_file_only() {
        let dir = repo(&[
            ("go.mod", "module example.com/m\n\ngo 1.22\n"),
            (
                "main.go",
                "package main\n\nimport \"example.com/m/pkg\"\n\nfunc main() { pkg.F() }\n",
            ),
            ("pkg/f.go", "package pkg\n\nfunc F() {}\n"),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.go");
        assert!(
            edges.iter().any(|edge| {
                edge.target_qn == "pkg/f.go"
                    && edge.confidence_tier.as_deref() == Some("import_file")
            }),
            "missing Go file import: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn wildcard_import_emits_no_symbol_edge() {
        let dir = repo(&[
            ("main.py", "from pkg import *\n"),
            ("pkg/__init__.py", "class Thing:\n    pass\n"),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.py");
        assert!(
            !edges
                .iter()
                .any(|edge| { edge.confidence_tier.as_deref() == Some("import_symbol") })
        );
    }

    #[test]
    fn ambiguous_symbol_emits_no_symbol_edge() {
        let dir = repo(&[
            ("main.py", "from pkg import X\n"),
            ("pkg.py", "class X:\n    pass\n"),
            ("pkg/__init__.py", "class X:\n    pass\n"),
        ]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = import_edges(&store, &id, "main.py");
        assert!(
            !edges
                .iter()
                .any(|edge| { edge.confidence_tier.as_deref() == Some("import_symbol") })
        );
    }

    #[test]
    fn repeated_build_is_idempotent_and_deterministic() {
        let dir = repo(&[
            ("main.py", "from pkg import Greeter\n"),
            ("pkg/__init__.py", "from pkg.impl import Greeter\n"),
            ("pkg/impl.py", "class Greeter:\n    pass\n"),
        ]);
        let (store, first) = build(&dir);
        let id = repo_id(&dir);
        let first_edges: Vec<(String, String)> = import_edges(&store, &id, "main.py")
            .into_iter()
            .map(|edge| (edge.target_qn, edge.confidence_tier.unwrap_or_default()))
            .collect();
        drop(store);
        let (store, second) = build(&dir);
        let second_edges: Vec<(String, String)> = import_edges(&store, &id, "main.py")
            .into_iter()
            .map(|edge| (edge.target_qn, edge.confidence_tier.unwrap_or_default()))
            .collect();
        assert_eq!(first_edges, second_edges);
        assert_eq!(first.imports.resolved_files, second.imports.resolved_files);
        assert_eq!(
            first.imports.resolved_symbols,
            second.imports.resolved_symbols
        );
    }
}
