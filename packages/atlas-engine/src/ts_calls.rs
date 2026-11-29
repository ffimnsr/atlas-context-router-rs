//! Repo-wide TypeScript/JavaScript type index and typed receiver resolution.
//!
//! The JS/TS parser records `receiver_type` on member calls whose receiver is
//! narrowed by a parameter annotation, a local `new X()` / annotated local, or
//! a class field. This pass resolves those calls precision-first: a target is
//! emitted only when the receiver type resolves to one repo type and exactly
//! one declaration exists in its inheritance chain.
//!
//! Resolution order for a type name: same file, explicit import, same package
//! directory, then a repo-unique simple name. Ambiguity emits nothing.

use std::collections::{HashMap, HashSet};

use atlas_core::{Node, NodeKind};
use atlas_store_sqlite::Store;
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, resolve_import_files};
use crate::package_resolution::{CallMeta, ImportBinding, collect_import_bindings};

#[derive(Clone)]
struct TsType {
    qn: String,
    file: String,
    path: String,
    bases: Vec<String>,
    methods: HashMap<String, String>,
}

#[derive(Default)]
struct TsIndex {
    types: HashMap<(String, String), TsType>,
    by_simple: HashMap<String, Vec<(String, String)>>,
    bindings: HashMap<String, Vec<ImportBinding>>,
}

pub(crate) struct TsTypedResolver {
    index: TsIndex,
}

impl TsTypedResolver {
    /// Build the index when the repo has JS/TS files; `None` otherwise.
    pub(crate) fn build(
        store: &Store,
        source_repo_id: &str,
    ) -> Result<Option<Self>, atlas_core::AtlasError> {
        let paths = store.file_paths_with_prefix_for_repo(source_repo_id, "")?;
        let script_files: Vec<String> = paths
            .into_iter()
            .filter(|path| {
                matches!(
                    Utf8Path::new(path).extension(),
                    Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs")
                )
            })
            .collect();
        if script_files.is_empty() {
            return Ok(None);
        }
        let mut index = TsIndex::default();
        for path in &script_files {
            let nodes = store.nodes_by_file_for_repo(source_repo_id, path)?;
            index.add_file(path, &nodes);
        }
        Ok(Some(Self { index }))
    }

    /// Resolve one text call edge that carries a narrowed receiver type.
    pub(crate) fn resolve(
        &self,
        file: &str,
        meta: &CallMeta,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<(String, &'static str, f32)> {
        let receiver_type = meta.receiver_type.as_deref()?;
        let start = self.resolve_type(file, receiver_type, config, repo_root)?;
        self.method_in_hierarchy(start, &meta.callee_name, config, repo_root)
            .map(|qn| (qn, "ts_method", 0.85))
    }
}

impl TsIndex {
    fn add_file(&mut self, path: &str, nodes: &[Node]) {
        let bindings = collect_import_bindings(nodes);
        if !bindings.is_empty() {
            self.bindings.insert(path.to_owned(), bindings);
        }
        let mut local: HashMap<String, TsType> = HashMap::new();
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
                    TsType {
                        qn: node.qualified_name.clone(),
                        file: path.to_owned(),
                        path: type_path.to_owned(),
                        bases,
                        methods: HashMap::new(),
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
            }
        }
        for (type_path, script_type) in local {
            self.by_simple
                .entry(simple_name(&type_path))
                .or_default()
                .push((path.to_owned(), type_path.clone()));
            self.types.insert((path.to_owned(), type_path), script_type);
        }
    }
}

impl TsTypedResolver {
    fn resolve_type<'a>(
        &'a self,
        caller_file: &str,
        name: &str,
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<&'a TsType> {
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
        if let Some(candidate) = self.matching_in_file(&name, caller_file) {
            return Some(candidate);
        }

        let language = if caller_file.ends_with(".ts") || caller_file.ends_with(".tsx") {
            "typescript"
        } else {
            "javascript"
        };
        let mut imported: Vec<&TsType> = Vec::new();
        if let Some(bindings) = self.index.bindings.get(caller_file) {
            for binding in bindings {
                if binding.reexport {
                    continue;
                }
                if binding.kind != "wildcard" && binding.local != name {
                    continue;
                }
                let Some(files) =
                    resolve_import_files(config, repo_root, caller_file, language, binding)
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

        let global: Vec<&TsType> = self
            .index
            .by_simple
            .get(&name)
            .into_iter()
            .flatten()
            .filter_map(|key| self.index.types.get(key))
            .collect();
        unique(global)
    }

    fn matching_in_file<'a>(&'a self, name: &str, file: &str) -> Option<&'a TsType> {
        if let Some(script_type) = self.index.types.get(&(file.to_owned(), name.to_owned())) {
            return Some(script_type);
        }
        let mut matches: Vec<&TsType> = self
            .index
            .by_simple
            .get(&simple_name(name))
            .into_iter()
            .flatten()
            .filter(|(candidate_file, _)| candidate_file == file)
            .filter_map(|key| self.index.types.get(key))
            .filter(|script_type| script_type.path.ends_with(&format!(".{name}")))
            .collect();
        (matches.len() == 1).then(|| matches.pop()).flatten()
    }

    fn method_in_hierarchy(
        &self,
        start: &TsType,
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
                if let Some(script_type) = self.index.types.get(key)
                    && let Some(qn) = script_type.methods.get(method)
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
                let Some(script_type) = self.index.types.get(key) else {
                    continue;
                };
                for base in &script_type.bases {
                    if let Some(resolved) =
                        self.resolve_type(&script_type.file, base, config, repo_root)
                    {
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
}

fn unique(items: Vec<&TsType>) -> Option<&TsType> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut dedup: Vec<&TsType> = Vec::new();
    for item in items {
        if seen.insert(item.qn.as_str()) {
            dedup.push(item);
        }
    }
    (dedup.len() == 1).then(|| dedup[0])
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
    let text = text.trim();
    let text = text.strip_prefix("readonly ").unwrap_or(text).trim();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_type_strips_generics_and_arrays() {
        assert_eq!(simple_type("readonly Vector[]"), "Vector");
        assert_eq!(simple_type("Map<string, Vector>"), "Map");
    }
}
