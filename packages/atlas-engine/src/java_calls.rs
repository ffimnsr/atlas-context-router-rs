//! Repo-wide Java type index and typed call resolution.
//!
//! The Java parser records `receiver_type`, `receiver_kind`, and
//! `enclosing_type` on unresolved call edges plus `bases`/`type` metadata on
//! type and field nodes. This pass resolves those calls precision-first:
//! a target is emitted only when the receiver type resolves to one repo type
//! and the method exists on exactly one type in its inheritance chain.
//!
//! Resolution order for a type name: same file, explicit or wildcard import,
//! same package, then a repo-unique simple name. Duplicate source trees
//! (`android/`, `guava/`, …) are disambiguated by comparing source roots, and
//! ambiguity always emits nothing.

use std::collections::{HashMap, HashSet};

use atlas_core::{Node, NodeKind};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, resolve_import_files};
use crate::package_resolution::{CallMeta, ImportBinding, collect_import_bindings};

#[derive(Clone)]
struct JavaType {
    qn: String,
    file: String,
    path: String,
    bases: Vec<String>,
    methods: HashMap<String, String>,
    /// Method names declared `static` on this type.
    static_methods: HashSet<String>,
    /// The type itself has no enclosing instance (top-level, interface, enum,
    /// or `static` nested class).
    static_type: bool,
    fields: HashMap<String, String>,
}

#[derive(Default)]
pub(crate) struct JavaIndex {
    types: HashMap<(String, String), JavaType>,
    by_simple: HashMap<String, Vec<(String, String)>>,
    packages: HashMap<String, String>,
    bindings: HashMap<String, Vec<ImportBinding>>,
}

pub(crate) struct JavaResolver {
    index: JavaIndex,
}

impl JavaResolver {
    /// Build the index when the repo has Java files; `None` otherwise.
    pub(crate) fn build(
        store: &Store,
        source_repo_id: &str,
    ) -> Result<Option<Self>, atlas_core::AtlasError> {
        let paths = store.file_paths_with_prefix_for_repo(source_repo_id, "")?;
        let java_files: Vec<String> = paths
            .into_iter()
            .filter(|path| path.ends_with(".java"))
            .collect();
        if java_files.is_empty() {
            return Ok(None);
        }
        let mut index = JavaIndex::default();
        for path in &java_files {
            let nodes = store.nodes_by_file_for_repo(source_repo_id, path)?;
            index.add_file(path, &nodes);
        }
        Ok(Some(Self { index }))
    }

    /// Resolve one Java call edge to a concrete repo symbol.
    pub(crate) fn resolve(
        &self,
        file: &str,
        meta: &CallMeta,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<(String, &'static str, f32)> {
        if meta.receiver_kind.as_deref() == Some("new") || meta.callee_name == "<init>" {
            let type_name = meta.receiver_type.as_deref()?;
            let target = self.resolve_type(file, type_name, config, repo_root)?;
            return Some((target.qn.clone(), "java_ctor", 0.9));
        }

        let receiver_type = meta
            .receiver_type
            .as_deref()
            .or(meta.enclosing_type.as_deref())?;
        let start = self.resolve_type(file, receiver_type, config, repo_root)?;
        let target = self
            .method_in_hierarchy(start, &meta.callee_name, config, repo_root)
            .or_else(|| self.method_in_owner_chain(start, &meta.callee_name, config, repo_root))
            .or_else(|| {
                // Only anonymous bodies fall back to the named enclosing type:
                // a normal receiver that lacks the method is evidence of an
                // external/dynamic dispatch, not an enclosing-scope call.
                if !meta
                    .receiver_kind
                    .as_deref()
                    .is_some_and(|kind| kind.starts_with("anonymous"))
                {
                    return None;
                }
                let enclosing = meta.enclosing_type.as_deref()?;
                if enclosing == receiver_type {
                    return None;
                }
                let owner = self.resolve_type(file, enclosing, config, repo_root)?;
                if meta.enclosing_static.unwrap_or(false) {
                    // A static callable has no enclosing instance, so only
                    // static members of the enclosing type are reachable.
                    return owner.static_methods.get(&meta.callee_name).cloned();
                }
                self.method_in_hierarchy(owner, &meta.callee_name, config, repo_root)
                    .or_else(|| {
                        self.method_in_owner_chain(owner, &meta.callee_name, config, repo_root)
                    })
            });
        target.map(|qn| (qn, "java_method", 0.9))
    }
}

impl JavaIndex {
    fn add_file(&mut self, path: &str, nodes: &[Node]) {
        let bindings = collect_import_bindings(nodes);
        if !bindings.is_empty() {
            self.bindings.insert(path.to_owned(), bindings);
        }
        for node in nodes {
            if node.kind == NodeKind::Package {
                self.packages.insert(path.to_owned(), node.name.clone());
            }
        }
        let mut local: HashMap<String, JavaType> = HashMap::new();
        for node in nodes {
            if type_like(node.kind) {
                let Some(type_path) = qn_tail(&node.qualified_name) else {
                    continue;
                };
                let bases = node
                    .extra_json
                    .get("bases")
                    .and_then(|value| value.as_array())
                    .map(|bases| {
                        bases
                            .iter()
                            .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                            .map(simple_type)
                            .filter(|name| !name.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                local.insert(
                    type_path.to_owned(),
                    JavaType {
                        qn: node.qualified_name.clone(),
                        file: path.to_owned(),
                        path: type_path.to_owned(),
                        bases,
                        methods: HashMap::new(),
                        static_methods: HashSet::new(),
                        static_type: node.kind != NodeKind::Class || is_static_declaration(node),
                        fields: HashMap::new(),
                    },
                );
            }
        }
        for node in nodes {
            if node.kind == NodeKind::Method
                && let Some(tail) = qn_tail(&node.qualified_name)
                && let Some((owner, name)) = tail.rsplit_once('.')
                && let Some(local_type) = local.get_mut(owner)
            {
                local_type
                    .methods
                    .insert(name.to_owned(), node.qualified_name.clone());
                if is_static_declaration(node) {
                    local_type.static_methods.insert(name.to_owned());
                }
            }
            if node.kind == NodeKind::Variable
                && node.extra_json.get("kind").and_then(|v| v.as_str()) == Some("field")
                && let Some(tail) = qn_tail(&node.qualified_name)
                && let Some((owner, name)) = tail.rsplit_once('.')
                && let Some(local_type) = local.get_mut(owner)
            {
                let declared = node
                    .extra_json
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                local_type
                    .fields
                    .insert(name.to_owned(), declared.to_owned());
            }
        }
        for (type_path, java_type) in local {
            self.by_simple
                .entry(simple_name(&type_path))
                .or_default()
                .push((path.to_owned(), type_path.clone()));
            self.types.insert((path.to_owned(), type_path), java_type);
        }
    }
}

impl JavaResolver {
    fn resolve_type<'a>(
        &'a self,
        caller_file: &str,
        name: &str,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<&'a JavaType> {
        let name = simple_type(name);
        if name.is_empty() {
            return None;
        }

        if let Some(candidate) = self
            .index
            .types
            .get(&(caller_file.to_owned(), name.clone()))
        {
            return Some(candidate);
        }
        // Same-file nested type addressed by its simple name.
        if let Some(candidate) = self.matching_in_file(&name, caller_file) {
            return Some(candidate);
        }

        let mut imported: Vec<&JavaType> = Vec::new();
        if let Some(bindings) = self.index.bindings.get(caller_file) {
            let first = name.split('.').next().unwrap_or(&name);
            for binding in bindings {
                if binding.reexport {
                    continue;
                }
                if binding.kind == "wildcard" {
                    imported.extend(self.matching_in_package(&name, &binding.source));
                    continue;
                }
                if binding.local != first && binding.local != name {
                    continue;
                }
                let Some(files) =
                    resolve_import_files(config, repo_root, caller_file, "java", binding)
                else {
                    continue;
                };
                for file in files {
                    if let Some(candidate) = self.matching_in_file(&name, &file) {
                        imported.push(candidate);
                    }
                }
            }
        }
        if let Some(candidate) = unique(imported) {
            return Some(candidate);
        }

        if let Some(package) = self.index.packages.get(caller_file) {
            let same_package = self.matching_in_package(&name, package);
            if let Some(candidate) = preferred_by_root(same_package, caller_file) {
                return Some(candidate);
            }
        }

        let global = self
            .index
            .by_simple
            .get(&simple_name(&name))
            .into_iter()
            .flatten()
            .filter_map(|key| self.index.types.get(key))
            .collect();
        preferred_by_root(global, caller_file)
    }

    fn matching_in_file<'a>(&'a self, name: &str, file: &str) -> Option<&'a JavaType> {
        if let Some(java_type) = self.index.types.get(&(file.to_owned(), name.to_owned())) {
            return Some(java_type);
        }
        let mut matches: Vec<&JavaType> = self
            .index
            .by_simple
            .get(&simple_name(name))
            .into_iter()
            .flatten()
            .filter(|(candidate_file, _)| candidate_file == file)
            .filter_map(|key| self.index.types.get(key))
            .filter(|java_type| java_type.path.ends_with(&format!(".{name}")))
            .collect();
        (matches.len() == 1).then(|| matches.pop()).flatten()
    }

    fn matching_in_package<'a>(&'a self, name: &str, package: &str) -> Vec<&'a JavaType> {
        let mut out = Vec::new();
        if let Some(entries) = self.index.by_simple.get(&simple_name(name)) {
            for (file, path) in entries {
                if self.index.packages.get(file).map(String::as_str) != Some(package) {
                    continue;
                }
                if (path == name || path.ends_with(&format!(".{name}")))
                    && let Some(java_type) = self.index.types.get(&(file.clone(), path.clone()))
                {
                    out.push(java_type);
                }
            }
        }
        out
    }

    fn method_in_hierarchy(
        &self,
        start: &JavaType,
        method: &str,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<String> {
        let mut level: Vec<(String, String)> = vec![(start.file.clone(), start.path.clone())];
        let mut visited: HashSet<(String, String)> = HashSet::new();
        for _ in 0..12 {
            let mut found: Vec<String> = Vec::new();
            for key in &level {
                if !visited.insert(key.clone()) {
                    continue;
                }
                if let Some(java_type) = self.index.types.get(key)
                    && let Some(qn) = java_type.methods.get(method)
                {
                    found.push(qn.clone());
                }
            }
            found.sort();
            found.dedup();
            if found.len() == 1 {
                return found.pop();
            }
            if found.len() > 1 {
                return None;
            }
            let mut next: Vec<(String, String)> = Vec::new();
            for key in &level {
                let Some(java_type) = self.index.types.get(key) else {
                    continue;
                };
                for base in &java_type.bases {
                    if let Some(resolved) = self.resolve_base(java_type, base, config, repo_root) {
                        next.push((resolved.file.clone(), resolved.path.clone()));
                    }
                }
            }
            next.sort();
            next.dedup();
            level = next;
            if level.is_empty() {
                return None;
            }
        }
        None
    }

    fn resolve_base<'a>(
        &'a self,
        owner: &JavaType,
        base: &str,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<&'a JavaType> {
        self.resolve_type(&owner.file, base, config, repo_root)
    }

    /// Declaring-enclosing-type lookup: a nested class may call members of its
    /// outer classes unqualified (`Maps.FilteredEntryNavigableMap` -> `Maps`).
    /// Walks the owner chain from the innermost enclosing type outward. A type
    /// without an enclosing instance (static nested, interface, enum) can only
    /// reach `static` outer members.
    fn method_in_owner_chain(
        &self,
        start: &JavaType,
        method: &str,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<String> {
        let mut owner = start.path.rsplit_once('.').map(|(outer, _)| outer);
        while let Some(path) = owner {
            if let Some(java_type) = self.index.types.get(&(start.file.clone(), path.to_owned())) {
                let eligible = !start.static_type || java_type.static_methods.contains(method);
                if eligible
                    && let Some(qn) = self.method_in_hierarchy(java_type, method, config, repo_root)
                {
                    return Some(qn);
                }
            }
            owner = path.rsplit_once('.').map(|(outer, _)| outer);
        }
        None
    }
}

fn preferred_by_root<'a>(candidates: Vec<&'a JavaType>, caller_file: &str) -> Option<&'a JavaType> {
    if candidates.len() == 1 {
        return candidates.into_iter().next();
    }
    if candidates.is_empty() {
        return None;
    }
    let caller_root = source_root(caller_file);
    let mut scoped: Vec<&JavaType> = candidates
        .iter()
        .copied()
        .filter(|candidate| source_root(&candidate.file) == caller_root)
        .collect();
    if scoped.len() == 1 {
        scoped.pop()
    } else {
        None
    }
}

fn unique(items: Vec<&JavaType>) -> Option<&JavaType> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut dedup: Vec<&JavaType> = Vec::new();
    for item in items {
        if seen.insert(item.qn.as_str()) {
            dedup.push(item);
        }
    }
    (dedup.len() == 1).then(|| dedup[0])
}

/// Source-tree root used to disambiguate duplicate Java trees (`guava/`,
/// `android/guava/`, `guava-tests/`, …).
fn source_root(path: &str) -> &str {
    if let Some(index) = path.find("/src/") {
        return &path[..index];
    }
    path.split('/').next().unwrap_or(path)
}

fn qn_tail(qualified_name: &str) -> Option<&str> {
    let (_, rest) = qualified_name.split_once("::")?;
    let (_, tail) = rest.split_once("::")?;
    Some(tail)
}

fn simple_name(type_path: &str) -> String {
    type_path.rsplit('.').next().unwrap_or(type_path).to_owned()
}

fn simple_type(text: &str) -> String {
    let without_generics = text.split('<').next().unwrap_or(text);
    without_generics
        .split('[')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '.' && ch != '_')
        .to_owned()
}

fn type_like(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
}

/// Node modifiers contain `static`.
fn is_static_declaration(node: &Node) -> bool {
    node.modifiers
        .as_deref()
        .is_some_and(|modifiers| modifiers.split_whitespace().any(|word| word == "static"))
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

    fn build(dir: &TempDir) -> Store {
        let db = dir.path().join("worldtree.db");
        build_graph(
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
        Store::open(db.to_str().unwrap()).unwrap()
    }

    fn repo_id(dir: &TempDir) -> String {
        atlas_repo::stable_repo_id(Utf8Path::from_path(dir.path()).unwrap())
    }

    fn resolved_calls(store: &Store, id: &str, path: &str) -> Vec<(String, String, String)> {
        store
            .edges_by_file_for_repo(id, path)
            .unwrap()
            .into_iter()
            .filter(|edge| edge.kind == atlas_core::EdgeKind::Calls)
            .filter_map(|edge| {
                let tier = edge.confidence_tier?;
                tier.starts_with("java_")
                    .then_some((edge.source_qn, edge.target_qn, tier))
            })
            .collect()
    }

    #[test]
    fn typed_receivers_resolve_across_files() {
        let dir = repo(&[
            (
                "p/A.java",
                "package p;\npublic class A {\n  B b = new B();\n  void run() { b.g(); }\n}\n",
            ),
            (
                "p/B.java",
                "package p;\npublic class B extends C {\n  public void g() {}\n}\n",
            ),
            (
                "p/C.java",
                "package p;\npublic class C {\n  public void h() {}\n}\n",
            ),
        ]);
        let store = build(&dir);
        let id = repo_id(&dir);
        let calls = resolved_calls(&store, &id, "p/A.java");
        assert!(
            calls.iter().any(|(_, target, tier)| {
                target == "p/B.java::method::B.g" && tier == "java_method"
            }),
            "missing typed receiver call: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|(_, target, tier)| { target == "p/B.java::class::B" && tier == "java_ctor" }),
            "missing constructor call: {calls:?}"
        );
    }

    #[test]
    fn inherited_method_resolves_through_superclass() {
        let dir = repo(&[
            (
                "p/A.java",
                "package p;\npublic class A {\n  B b = new B();\n  void run() { b.h(); }\n}\n",
            ),
            ("p/B.java", "package p;\npublic class B extends C {\n}\n"),
            (
                "p/C.java",
                "package p;\npublic class C {\n  public void h() {}\n}\n",
            ),
        ]);
        let store = build(&dir);
        let id = repo_id(&dir);
        let calls = resolved_calls(&store, &id, "p/A.java");
        assert!(
            calls.iter().any(|(_, target, tier)| {
                target == "p/C.java::method::C.h" && tier == "java_method"
            }),
            "missing inherited method call: {calls:?}"
        );
    }

    #[test]
    fn ambiguous_receiver_type_emits_nothing() {
        let dir = repo(&[
            (
                "p/A.java",
                "package p;\npublic class A {\n  void run() { B.g(); }\n}\n",
            ),
            (
                "q/B.java",
                "package q;\npublic class B {\n  static void g() {}\n}\n",
            ),
            (
                "r/B.java",
                "package r;\npublic class B {\n  static void g() {}\n}\n",
            ),
        ]);
        let store = build(&dir);
        let id = repo_id(&dir);
        let calls = resolved_calls(&store, &id, "p/A.java");
        assert!(
            !calls
                .iter()
                .any(|(_, target, _)| target.ends_with("::method::B.g")),
            "ambiguous type must not guess: {calls:?}"
        );
    }
}
