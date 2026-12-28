//! Heritage (extends/implements) edge reconciliation.
//!
//! Parsers record base-type names on the type node as
//! `extra_json.bases = [{name, kind}]`. This pass resolves each name to a real
//! graph symbol and persists `extends`/`implements` edges:
//!
//! 1. same-file type name -> `heritage_same_file` (confidence 1.0)
//! 2. import-bound name -> `heritage_import` (confidence 0.9)
//! 3. repo-wide unique type name -> `heritage_same_package` (confidence 0.8)
//!
//! Unresolved names emit nothing and are counted. Re-export hops are followed
//! through the import bindings, bounded to depth 3. The pass is idempotent:
//! `heritage_` tiers are deleted before re-emission.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node, NodeKind};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, resolve_import_files};
use crate::package_resolution::{ImportBinding, collect_import_bindings};
use crate::post_process_snapshot::RepoNodeSnapshot;

#[derive(Debug, Default, Clone)]
pub struct HeritageSummary {
    pub same_file: usize,
    pub imported: usize,
    pub same_package: usize,
    pub unresolved: usize,
    pub files_rewritten: usize,
}

impl HeritageSummary {
    pub fn emitted(&self) -> usize {
        self.same_file + self.imported + self.same_package
    }
}

struct HeritageIndex {
    file_qns: HashMap<String, String>,
    languages: HashMap<String, String>,
    bindings: HashMap<String, Vec<ImportBinding>>,
    /// Type name -> [(file path, qualified name, kind)].
    types_by_name: HashMap<String, Vec<(String, String, NodeKind)>>,
    /// Type nodes that carry base metadata, in stable order.
    declarations: Vec<(String, Node, Vec<BaseSpec>)>,
}

#[derive(Clone)]
struct BaseSpec {
    name: String,
    kind: String,
}

/// Resolve a type name inside candidate files, following `from x import *` and
/// named re-export hops (bounded to depth 3). The name may be a dotted owner
/// path (`Outer.Inner`); nested types match by path suffix.
#[allow(clippy::too_many_arguments)]
fn resolve_type_in_files(
    index: &HeritageIndex,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    files: &HashSet<String>,
    name: &str,
    depth: usize,
    visited: &mut HashSet<(String, String, String)>,
) -> Option<(String, String)> {
    let mut matches: Vec<(String, String)> = Vec::new();
    if let Some(entries) = index.types_by_name.get(last_segment(name)) {
        for (path, qn, _) in entries {
            if files.contains(path)
                && type_path_matches(qn, name)
                && !matches.iter().any(|(_, existing)| existing == qn)
            {
                matches.push((path.clone(), qn.clone()));
            }
        }
    }
    match matches.len() {
        1 => return matches.pop(),
        n if n > 1 => return None,
        _ => {}
    }
    if depth >= 3 {
        return None;
    }

    let mut files_sorted: Vec<&String> = files.iter().collect();
    files_sorted.sort();
    let mut resolved: Vec<(String, String)> = Vec::new();
    for file in files_sorted {
        let Some(bindings) = index.bindings.get(file) else {
            continue;
        };
        let language = index.languages.get(file).map(String::as_str).unwrap_or("");
        for binding in bindings {
            let named = matches!(binding.kind.as_str(), "from" | "named" | "default")
                && binding.local == name;
            let wildcard = matches!(binding.kind.as_str(), "wildcard" | "namespace");
            if !named && !wildcard {
                continue;
            }
            let key = (file.clone(), binding.source.clone(), name.to_owned());
            if !visited.insert(key) {
                continue;
            }
            let Some(next_files) = resolve_import_files(config, repo_root, file, language, binding)
            else {
                continue;
            };
            if let Some(result) = resolve_type_in_files(
                index,
                config,
                repo_root,
                &next_files,
                name,
                depth + 1,
                visited,
            ) && !resolved.iter().any(|(_, existing)| existing == &result.1)
            {
                resolved.push(result);
            }
        }
    }
    match resolved.len() {
        1 => resolved.pop(),
        _ => None,
    }
}

fn heritage_kind(kind: &str) -> EdgeKind {
    if kind.eq_ignore_ascii_case("implements") {
        EdgeKind::Implements
    } else {
        EdgeKind::Extends
    }
}

fn type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
}

fn base_specs(node: &Node) -> Vec<BaseSpec> {
    let Some(bases) = node.extra_json.get("bases").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    bases
        .iter()
        .filter_map(|base| {
            let name = base.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let kind = base
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("extends");
            Some(BaseSpec {
                name: name.to_owned(),
                kind: kind.to_owned(),
            })
        })
        .collect()
}

fn last_segment(name: &str) -> &str {
    name.rsplit(['.', ':', '/']).next().unwrap_or(name)
}

/// Dotted type path of a type node's qualified name.
fn qn_type_path(qualified_name: &str) -> Option<&str> {
    let (_, rest) = qualified_name.split_once("::")?;
    let (_, tail) = rest.split_once("::")?;
    Some(tail)
}

/// A declared base matches a type path exactly or as a dotted suffix, so
/// `Builder` can name `ImmutableSortedMap.Builder` while `Map.Entry` stays
/// qualified.
fn type_path_matches(qn: &str, base: &str) -> bool {
    qn_type_path(qn).is_some_and(|tail| tail == base || tail.ends_with(&format!(".{base}")))
}

/// Source root used to disambiguate duplicate Java trees (`guava/`,
/// `android/guava/`, `guava-tests/`, …).
fn source_root(path: &str) -> &str {
    if let Some(index) = path.find("/src/") {
        return &path[..index];
    }
    path.split('/').next().unwrap_or(path)
}

fn unique_type<'a>(
    candidates: Vec<&'a (String, String, NodeKind)>,
    file: &str,
) -> Option<&'a (String, String, NodeKind)> {
    if candidates.len() == 1 {
        return candidates.into_iter().next();
    }
    if candidates.is_empty() {
        return None;
    }
    let root = source_root(file);
    let mut scoped: Vec<&(String, String, NodeKind)> = candidates
        .into_iter()
        .filter(|(path, _, _)| source_root(path) == root)
        .collect();
    if scoped.len() == 1 {
        scoped.pop()
    } else {
        None
    }
}

fn resolve_base(
    index: &HeritageIndex,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
    file: &str,
    owner: &Node,
    base: &BaseSpec,
) -> Option<(String, String, &'static str, f32)> {
    let last = last_segment(&base.name);
    let owner_path = qn_type_path(&owner.qualified_name).unwrap_or_default();
    let owner_parent = owner_path.rsplit_once('.').map(|(parent, _)| parent);

    // 1. Same file, excluding the declaring type itself and preferring the
    // enclosing type chain for simple names.
    if let Some(candidates) = index.types_by_name.get(last) {
        let local: Vec<&(String, String, NodeKind)> = candidates
            .iter()
            .filter(|(path, _, _)| path == file)
            .filter(|(_, qn, _)| qn != &owner.qualified_name && type_path_matches(qn, &base.name))
            .collect();
        if let Some(parent) = owner_parent {
            let scoped: Vec<&(String, String, NodeKind)> = local
                .iter()
                .copied()
                .filter(|(_, qn, _)| {
                    qn_type_path(qn).is_some_and(|tail| tail.starts_with(&format!("{parent}.")))
                })
                .collect();
            if scoped.len() == 1 {
                return Some((
                    scoped[0].0.clone(),
                    scoped[0].1.clone(),
                    "heritage_same_file",
                    1.0,
                ));
            }
            if !scoped.is_empty() {
                return None;
            }
        }
        if local.len() == 1 {
            return Some((
                local[0].0.clone(),
                local[0].1.clone(),
                "heritage_same_file",
                1.0,
            ));
        }
    }

    // 2. Import-bound (with bounded re-export following).
    let language = index.languages.get(file).map(String::as_str).unwrap_or("");
    if let Some(bindings) = index.bindings.get(file) {
        let first = base.name.split('.').next().unwrap_or(&base.name);
        let mut visited: HashSet<(String, String, String)> = HashSet::new();
        for binding in bindings {
            if binding.reexport {
                continue;
            }
            if binding.local != last && binding.local != first {
                continue;
            }
            let Some(files) = resolve_import_files(config, repo_root, file, language, binding)
            else {
                continue;
            };
            if let Some((target_file, target_qn)) = resolve_type_in_files(
                index,
                config,
                repo_root,
                &files,
                &base.name,
                0,
                &mut visited,
            ) {
                return Some((target_file, target_qn, "heritage_import", 0.9));
            }
            // `module.Class` bases name the type through an imported module
            // alias, so retry with the trailing type name inside the same
            // resolved files before giving up.
            if base.name.contains('.')
                && let Some((target_file, target_qn)) =
                    resolve_type_in_files(index, config, repo_root, &files, last, 0, &mut visited)
            {
                return Some((target_file, target_qn, "heritage_import", 0.9));
            }
        }
    }

    // 3. Repo type with the same name, preferring the caller's source tree.
    // Python has no implicit cross-module scope: a base class must be in the
    // same file or imported, so a repo-unique name match is always a guess.
    if index.languages.get(file).map(String::as_str) != Some("python")
        && let Some(candidates) = index.types_by_name.get(last)
    {
        let matches: Vec<&(String, String, NodeKind)> = candidates
            .iter()
            .filter(|(_, qn, _)| qn != &owner.qualified_name && type_path_matches(qn, &base.name))
            .collect();
        if let Some(candidate) = unique_type(matches, file) {
            return Some((
                candidate.0.clone(),
                candidate.1.clone(),
                "heritage_same_package",
                0.8,
            ));
        }
    }

    None
}

pub fn refresh_heritage_edges(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
) -> Result<HeritageSummary> {
    let snapshot = RepoNodeSnapshot::load(store, repo_root, source_repo_id)?;
    let (summary, _) =
        refresh_heritage_edges_with_snapshot(store, repo_root, source_repo_id, &snapshot, None)?;
    Ok(summary)
}

/// Rebuild heritage (`extends`/`implements`) edges using a preloaded
/// [`RepoNodeSnapshot`].
///
/// When `scope_files` is `Some`, only declarations in those files are
/// recomputed and rewritten while resolving base types against the full repo
/// snapshot. Returns `(summary, rewritten_files)`.
pub(crate) fn refresh_heritage_edges_with_snapshot(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
    snapshot: &RepoNodeSnapshot,
    scope_files: Option<&[String]>,
) -> Result<(HeritageSummary, Vec<String>)> {
    let config = &snapshot.resolver_config;
    let scope_set: Option<HashSet<&str>> =
        scope_files.map(|files| files.iter().map(String::as_str).collect());

    let mut index = HeritageIndex {
        file_qns: HashMap::new(),
        languages: HashMap::new(),
        bindings: HashMap::new(),
        types_by_name: HashMap::new(),
        declarations: Vec::new(),
    };
    for path in &snapshot.paths {
        let nodes = snapshot.nodes_for_file(path);
        let Some(file_node) = nodes.iter().find(|node| node.kind == NodeKind::File) else {
            continue;
        };
        index
            .file_qns
            .insert(path.clone(), file_node.qualified_name.clone());
        index
            .languages
            .insert(path.clone(), file_node.language.clone());
        let bindings = collect_import_bindings(nodes);
        if !bindings.is_empty() {
            index.bindings.insert(path.clone(), bindings);
        }
        let in_scope = scope_set
            .as_ref()
            .is_none_or(|set| set.contains(path.as_str()));
        for node in nodes {
            if type_kind(node.kind) {
                index
                    .types_by_name
                    .entry(node.name.clone())
                    .or_default()
                    .push((
                        node.file_path.clone(),
                        node.qualified_name.clone(),
                        node.kind,
                    ));
                if in_scope {
                    let bases = base_specs(node);
                    if !bases.is_empty() {
                        index.declarations.push((path.clone(), node.clone(), bases));
                    }
                }
            }
        }
    }

    match scope_files {
        Some(files) => {
            store.delete_edges_by_tier_prefix_for_files(source_repo_id, "heritage_", files)?;
        }
        None => {
            store.delete_edges_by_tier_prefix_for_repo(source_repo_id, "heritage_")?;
        }
    }

    let mut summary = HeritageSummary::default();
    let mut declaration_files: Vec<String> = index
        .declarations
        .iter()
        .map(|(file, _, _)| file.clone())
        .collect();
    declaration_files.sort();
    declaration_files.dedup();
    let mut edges_by_file: HashMap<String, Vec<Edge>> = HashMap::new();
    for file in &declaration_files {
        let edges = store.edges_by_file_for_repo(source_repo_id, file)?;
        edges_by_file.insert(file.clone(), edges);
    }

    let mut declarations = index.declarations.clone();
    declarations.sort_by(|left, right| {
        (
            left.0.as_str(),
            left.1.line_start,
            left.1.qualified_name.as_str(),
        )
            .cmp(&(
                right.0.as_str(),
                right.1.line_start,
                right.1.qualified_name.as_str(),
            ))
    });
    for (file, node, bases) in declarations {
        let mut additions: Vec<Edge> = Vec::new();
        for base in &bases {
            match resolve_base(&index, config, repo_root, &file, &node, base) {
                Some((_target_file, target_qn, tier, confidence)) => {
                    match tier {
                        "heritage_same_file" => summary.same_file += 1,
                        "heritage_import" => summary.imported += 1,
                        _ => summary.same_package += 1,
                    }
                    additions.push(Edge {
                        id: 0,
                        kind: heritage_kind(&base.kind),
                        source_qn: node.qualified_name.clone(),
                        target_qn,
                        file_path: file.clone(),
                        line: Some(node.line_start),
                        confidence,
                        confidence_tier: Some(tier.to_owned()),
                        extra_json: serde_json::json!({ "base": base.name }),
                        repo_provenance: None,
                    });
                }
                None => summary.unresolved += 1,
            }
        }
        if additions.is_empty() {
            continue;
        }
        let entry = edges_by_file
            .get_mut(&file)
            .expect("declaration file edges preloaded");
        for addition in additions {
            let duplicate = entry.iter().any(|edge| {
                edge.kind == addition.kind
                    && edge.source_qn == addition.source_qn
                    && edge.target_qn == addition.target_qn
                    && edge.confidence_tier == addition.confidence_tier
            });
            if !duplicate {
                entry.push(addition);
            }
        }
    }

    let mut rewritten_files = Vec::new();
    for file in declaration_files {
        let Some(edges) = edges_by_file.remove(&file) else {
            continue;
        };
        if !edges.iter().any(|edge| {
            edge.confidence_tier
                .as_deref()
                .is_some_and(|tier| tier.starts_with("heritage_"))
        }) {
            continue;
        }
        store.rewrite_file_edges_for_repo(source_repo_id, &file, &edges)?;
        summary.files_rewritten += 1;
        rewritten_files.push(file);
    }

    Ok((summary, rewritten_files))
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
                progress: None,
            },
        )
        .unwrap();
        let store = atlas_store_sqlite::Store::open(db.to_str().unwrap()).unwrap();
        (store, summary)
    }

    fn repo_id(dir: &TempDir) -> String {
        atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap())
    }

    fn heritage_edges(store: &atlas_store_sqlite::Store, id: &str, path: &str) -> Vec<Edge> {
        store
            .edges_by_file_for_repo(id, path)
            .unwrap()
            .into_iter()
            .filter(|edge| {
                edge.confidence_tier
                    .as_deref()
                    .is_some_and(|tier| tier.starts_with("heritage_"))
            })
            .collect()
    }

    #[test]
    fn python_same_file_extends_is_emitted() {
        let dir = repo(&[(
            "m.py",
            "class Base:\n    pass\n\nclass Child(Base):\n    pass\n",
        )]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = heritage_edges(&store, &id, "m.py");
        assert!(
            edges.iter().any(|edge| {
                edge.kind == EdgeKind::Extends
                    && edge.target_qn == "m.py::class::Base"
                    && edge.confidence_tier.as_deref() == Some("heritage_same_file")
            }),
            "missing same-file extends: {:?}",
            edges
                .iter()
                .map(|e| (&e.kind, &e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn python_imported_base_resolves_across_files() {
        let dir = repo(&[
            ("a.py", "class Base:\n    pass\n"),
            (
                "b.py",
                "from a import Base\n\nclass Child(Base):\n    pass\n",
            ),
        ]);
        let (store, summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = heritage_edges(&store, &id, "b.py");
        assert!(
            edges
                .iter()
                .any(|edge| edge.target_qn == "a.py::class::Base"),
            "missing imported base: {:?}",
            edges
                .iter()
                .map(|e| (&e.target_qn, &e.confidence_tier))
                .collect::<Vec<_>>()
        );
        assert!(summary.heritage.imported >= 1);
    }

    #[test]
    fn typescript_implements_is_emitted() {
        let dir = repo(&[(
            "t.ts",
            "interface Runnable { run(): void; }\nclass Task implements Runnable { run() {} }\n",
        )]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = heritage_edges(&store, &id, "t.ts");
        assert!(
            edges.iter().any(|edge| {
                edge.kind == EdgeKind::Implements && edge.target_qn == "t.ts::interface::Runnable"
            }),
            "missing implements: {:?}",
            edges
                .iter()
                .map(|e| (&e.kind, &e.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn java_extends_and_implements_are_emitted() {
        let dir = repo(&[(
            "src/Main.java",
            "interface Runnable { void run(); }\nclass Base {}\nclass Task extends Base implements Runnable { public void run() {} }\n",
        )]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = heritage_edges(&store, &id, "src/Main.java");
        assert!(
            edges.iter().any(|edge| {
                edge.kind == EdgeKind::Extends && edge.target_qn == "src/Main.java::class::Base"
            }),
            "missing Java extends: {:?}",
            edges
                .iter()
                .map(|e| (&e.kind, &e.target_qn))
                .collect::<Vec<_>>()
        );
        assert!(
            edges.iter().any(|edge| {
                edge.kind == EdgeKind::Implements
                    && edge.target_qn == "src/Main.java::interface::Runnable"
            }),
            "missing Java implements: {:?}",
            edges
                .iter()
                .map(|e| (&e.kind, &e.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn java_nested_heritage_uses_owner_chain_and_never_self_loops() {
        let dir = repo(&[(
            "src/Main.java",
            "package demo;\nclass Outer {\n  static class Base {}\n  static class Child extends Base {}\n  static class Selfish extends Outer.Selfish {}\n}\n",
        )]);
        let (store, _summary) = build(&dir);
        let id = repo_id(&dir);
        let edges = heritage_edges(&store, &id, "src/Main.java");
        assert!(
            edges.iter().any(|edge| {
                edge.source_qn == "src/Main.java::class::Outer.Child"
                    && edge.target_qn == "src/Main.java::class::Outer.Base"
            }),
            "nested base must resolve inside the owner chain: {:?}",
            edges
                .iter()
                .map(|e| (&e.source_qn, &e.target_qn))
                .collect::<Vec<_>>()
        );
        assert!(
            edges.iter().all(|edge| edge.source_qn != edge.target_qn),
            "self-loop heritage edge must not be emitted: {:?}",
            edges
                .iter()
                .map(|e| (&e.source_qn, &e.target_qn))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn python_unimported_cross_package_base_emits_no_edge() {
        let dir = repo(&[
            ("other/base.py", "class Base:\n    pass\n"),
            ("pkg/c.py", "class Child(Base):\n    pass\n"),
        ]);
        let (store, summary) = build(&dir);
        let id = repo_id(&dir);
        assert!(
            heritage_edges(&store, &id, "pkg/c.py").is_empty(),
            "Python requires an import for a cross-module base"
        );
        assert!(summary.heritage.unresolved >= 1);
    }

    #[test]
    fn unresolved_base_emits_no_edge() {
        let dir = repo(&[("m.py", "class Child(Missing):\n    pass\n")]);
        let (store, summary) = build(&dir);
        let id = repo_id(&dir);
        assert!(heritage_edges(&store, &id, "m.py").is_empty());
        assert!(summary.heritage.unresolved >= 1);
    }

    #[test]
    fn repeated_build_is_deterministic() {
        let dir = repo(&[(
            "m.py",
            "class Base:\n    pass\n\nclass Child(Base):\n    pass\n",
        )]);
        let (store, first) = build(&dir);
        let id = repo_id(&dir);
        let first_edges: Vec<(EdgeKind, String, Option<String>)> =
            heritage_edges(&store, &id, "m.py")
                .into_iter()
                .map(|edge| (edge.kind, edge.target_qn, edge.confidence_tier))
                .collect();
        drop(store);
        let (store, second) = build(&dir);
        let second_edges: Vec<(EdgeKind, String, Option<String>)> =
            heritage_edges(&store, &id, "m.py")
                .into_iter()
                .map(|edge| (edge.kind, edge.target_qn, edge.confidence_tier))
                .collect();
        assert_eq!(first_edges, second_edges);
        assert_eq!(first.heritage.emitted(), second.heritage.emitted());
    }
}
