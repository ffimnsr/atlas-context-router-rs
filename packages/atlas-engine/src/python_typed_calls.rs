//! Typed Python receiver resolution across files.
//!
//! The Python parser resolves same-file methods for annotated receivers and
//! carries `receiver_type` on the remaining `text` edges. This pass resolves
//! those across files using the call's own import bindings:
//!
//! - a typed receiver (`x: IGraphDBProvider` -> `x.m()`) resolves to the
//!   method of the class imported under that name,
//! - a constructor assigned to a local (`x = build()`), resolved by the
//!   import/same-package passes, seeds the return-annotation type for later
//!   `x.m()` calls.
//!
//! Only unique, import-backed or same-file targets are emitted; ambiguity
//! never produces an edge.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node};
use atlas_parser::lang::python_types::return_type_name;
use atlas_store_sqlite::{NodeListFilter, Store};
use camino::Utf8Path;

use crate::import_files::{ResolverConfig, resolve_import_files};
use crate::package_resolution::{ImportBinding, call_meta, collect_import_bindings};

const INDEX_PAGE: usize = 500;
const MAX_CHAIN_ROUNDS: usize = 3;

/// Type produced by a resolved target: the type name tail plus the declaring
/// file when the target itself is a repo class node.
type FieldType = (String, Option<String>);

/// Caller qn -> [(callee text, produced type)].
type ChainTypes = HashMap<String, Vec<(String, FieldType)>>;

/// Repo-wide state carried across per-file Python passes: class-field types
/// seeded by resolved assignments and class-body construction aliases.
#[derive(Default)]
pub(crate) struct PythonChainState {
    /// (file, class tail, attribute) -> produced type.
    class_fields: HashMap<(String, String, String), FieldType>,
}

#[derive(Clone, Debug)]
struct PyCallable {
    qn: String,
    file_path: String,
    return_type: Option<String>,
}

/// Repo-wide Python callable index for typed receiver resolution.
pub(crate) struct PythonTypedResolver {
    /// (owner class tail, method name) -> methods.
    methods: HashMap<(String, String), Vec<PyCallable>>,
    /// function name -> functions.
    functions: HashMap<String, Vec<PyCallable>>,
    by_qn: HashMap<String, PyCallable>,
    /// class tail -> declared base tails.
    class_bases: HashMap<String, Vec<String>>,
    /// class qualified name -> (class tail, file) for constructor result
    /// typing (`Foo(...) -> Foo`).
    class_names: HashMap<String, (String, String)>,
    /// class tail -> [(class qualified name, file)] for base and alias lookup.
    class_tails: HashMap<String, Vec<(String, String)>>,
    /// (file, class tail, attribute) -> class tail from `attr = ClassName`
    /// class-body aliases.
    class_initializers: HashMap<(String, String, String), String>,
    /// module-level name -> [(file, class tail)] for `apps = Apps(...)`
    /// singletons.
    module_types: HashMap<String, Vec<(String, String)>>,
}

impl PythonTypedResolver {
    pub(crate) fn build(store: &Store, source_repo_id: &str) -> Result<Self> {
        let mut methods: HashMap<(String, String), Vec<PyCallable>> = HashMap::new();
        let mut functions: HashMap<String, Vec<PyCallable>> = HashMap::new();
        let mut by_qn: HashMap<String, PyCallable> = HashMap::new();
        let mut class_bases: HashMap<String, Vec<String>> = HashMap::new();
        let mut class_names: HashMap<String, (String, String)> = HashMap::new();
        let mut class_tails: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut class_initializers: HashMap<(String, String, String), String> = HashMap::new();
        let mut module_types: HashMap<String, Vec<(String, String)>> = HashMap::new();
        {
            let filter = NodeListFilter {
                kind: Some("class"),
                language: Some("python"),
                subpath: None,
                repo_id: Some(source_repo_id),
                exact_dir: None,
                exclude_subpaths: &[],
                include_synthetic: false,
            };
            let mut offset = 0usize;
            loop {
                let page = store.list_nodes(&filter, INDEX_PAGE, offset)?;
                for node in &page.nodes {
                    class_names.insert(
                        node.qualified_name.clone(),
                        (node.name.clone(), node.file_path.clone()),
                    );
                    class_tails
                        .entry(node.name.clone())
                        .or_default()
                        .push((node.qualified_name.clone(), node.file_path.clone()));
                    let bases: Vec<String> = node
                        .extra_json
                        .get("bases")
                        .and_then(|value| value.as_array())
                        .map(|bases| {
                            bases
                                .iter()
                                .filter_map(|base| base.get("name").and_then(|v| v.as_str()))
                                .filter_map(|name| name.rsplit('.').next())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !bases.is_empty() {
                        class_bases.insert(node.name.clone(), bases);
                    }
                }
                match page.next_offset() {
                    Some(next) => offset = next,
                    None => break,
                }
            }
        }
        for kind in ["method", "function", "test"] {
            let filter = NodeListFilter {
                kind: Some(kind),
                language: Some("python"),
                subpath: None,
                repo_id: Some(source_repo_id),
                exact_dir: None,
                exclude_subpaths: &[],
                include_synthetic: false,
            };
            let mut offset = 0usize;
            loop {
                let page = store.list_nodes(&filter, INDEX_PAGE, offset)?;
                for node in &page.nodes {
                    let callable = PyCallable {
                        qn: node.qualified_name.clone(),
                        file_path: node.file_path.clone(),
                        return_type: node.return_type.as_deref().and_then(return_type_name),
                    };
                    if let Some(owner) = method_owner(&node.qualified_name) {
                        methods
                            .entry((owner.to_owned(), node.name.clone()))
                            .or_default()
                            .push(callable.clone());
                    } else {
                        functions
                            .entry(node.name.clone())
                            .or_default()
                            .push(callable.clone());
                    }
                    by_qn.insert(callable.qn.clone(), callable);
                }
                match page.next_offset() {
                    Some(next) => offset = next,
                    None => break,
                }
            }
        }
        {
            let filter = NodeListFilter {
                kind: Some("variable"),
                language: Some("python"),
                subpath: None,
                repo_id: Some(source_repo_id),
                exact_dir: None,
                exclude_subpaths: &[],
                include_synthetic: false,
            };
            let mut offset = 0usize;
            loop {
                let page = store.list_nodes(&filter, INDEX_PAGE, offset)?;
                for node in &page.nodes {
                    let Some(initializer) = node
                        .extra_json
                        .get("initializer")
                        .and_then(|value| value.as_str())
                    else {
                        continue;
                    };
                    let Some(owner) = field_owner(&node.qualified_name) else {
                        if node.qualified_name.contains("::variable::") {
                            module_types
                                .entry(node.name.clone())
                                .or_default()
                                .push((node.file_path.clone(), initializer.to_owned()));
                        }
                        continue;
                    };
                    let tail = owner.rsplit('.').next().unwrap_or(owner);
                    class_initializers.insert(
                        (node.file_path.clone(), tail.to_owned(), node.name.clone()),
                        initializer.to_owned(),
                    );
                }
                match page.next_offset() {
                    Some(next) => offset = next,
                    None => break,
                }
            }
        }
        Ok(Self {
            methods,
            functions,
            by_qn,
            class_bases,
            class_names,
            class_tails,
            class_initializers,
            module_types,
        })
    }

    /// Type produced by a resolved call or constructor target: the class tail
    /// when the target is a repo class, else its declared return annotation.
    fn result_type(&self, qualified_name: &str) -> Option<FieldType> {
        if let Some((tail, file)) = self.class_names.get(qualified_name) {
            return Some((tail.clone(), Some(file.clone())));
        }
        self.by_qn
            .get(qualified_name)
            .and_then(|callable| callable.return_type.clone())
            .map(|return_type| (return_type, None))
    }

    /// Resolve a class tail to a unique repo class node, preferring the file
    /// that declares the requesting class.
    fn class_node(&self, tail: &str, preferred_file: &str) -> Option<(String, String)> {
        let candidates = self.class_tails.get(tail)?;
        if let Some(found) = candidates.iter().find(|(_, file)| file == preferred_file) {
            return Some(found.clone());
        }
        (candidates.len() == 1).then(|| candidates[0].clone())
    }

    /// Resolve a class tail through the requesting file's import bindings,
    /// falling back to a repo-unique class name when no binding is present.
    fn imported_class(
        &self,
        tail: &str,
        path: &str,
        bindings: &[ImportBinding],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<(String, String)> {
        let candidates = self.class_tails.get(tail)?;
        if let Some(allowed) = binding_files(bindings, tail, path, config, repo_root) {
            let mut matches: Vec<(String, String)> = candidates
                .iter()
                .filter(|(_, file)| allowed.contains(file))
                .cloned()
                .collect();
            if matches.len() == 1 {
                return matches.pop();
            }
            if !matches.is_empty() {
                // The import resolves to several same-named classes: no edge.
                return None;
            }
        }
        if let Some(found) = candidates.iter().find(|(_, file)| file == path) {
            return Some(found.clone());
        }
        (candidates.len() == 1).then(|| candidates[0].clone())
    }

    /// Class tail and file pairs reachable from a class: itself plus every
    /// declared base resolved to a repo class (bounded, cycle-safe).
    fn class_chain(&self, class_tail: &str, class_file: &str) -> Vec<(String, String)> {
        let mut visited: HashSet<(String, String)> = HashSet::new();
        let mut stack = vec![(class_file.to_owned(), class_tail.to_owned())];
        let mut chain = Vec::new();
        while let Some((file, class)) = stack.pop() {
            if !visited.insert((file.clone(), class.clone())) {
                continue;
            }
            let base_key = class
                .rsplit('.')
                .next()
                .unwrap_or(class.as_str())
                .to_owned();
            chain.push((file.clone(), class));
            if let Some(bases) = self.class_bases.get(&base_key) {
                for base in bases {
                    if let Some((_, base_file)) = self.class_node(base, &file) {
                        stack.push((base_file, base.clone()));
                    }
                }
            }
        }
        chain
    }

    /// Class-body alias `attr = Class` for a class or its bases.
    #[allow(clippy::too_many_arguments)]
    fn class_alias(
        &self,
        class_tail: &str,
        class_file: &str,
        attribute: &str,
        path: &str,
        bindings: &[ImportBinding],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> Option<(String, String, String)> {
        for (file, class) in self.class_chain(class_tail, class_file) {
            let Some(initializer) =
                self.class_initializers
                    .get(&(file, class, attribute.to_owned()))
            else {
                continue;
            };
            if let Some((qn, class_file)) =
                self.imported_class(initializer, path, bindings, config, repo_root)
            {
                return Some((initializer.clone(), qn, class_file));
            }
        }
        None
    }

    /// Type a plain receiver that names a module-level singleton
    /// (`apps = Apps(...)`). Only same-file or repo-unique assignments are
    /// evidence; an ambiguous name never types the receiver.
    fn module_receiver_type(&self, name: &str, path: &str) -> Option<FieldType> {
        let candidates = self.module_types.get(name)?;
        let same_file: Vec<&(String, String)> =
            candidates.iter().filter(|(file, _)| file == path).collect();
        let (file, tail) = match same_file.len() {
            1 => same_file[0],
            0 if candidates.len() == 1 => &candidates[0],
            _ => return None,
        };
        let (_, class_file) = self.class_node(tail, file)?;
        Some((tail.clone(), Some(class_file)))
    }

    /// Resolve `self.<attr>` / `cls.<attr>` through seeded assignments,
    /// class-body constructor aliases, and the declared base chain (cross-file
    /// inheritance). Returns the produced type and, when known, its file.
    #[allow(clippy::too_many_arguments)]
    fn class_field_type(
        &self,
        class_tail: &str,
        class_file: &str,
        receiver: &str,
        path: &str,
        bindings: &[ImportBinding],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
        class_fields: &HashMap<(String, String, String), FieldType>,
    ) -> Option<FieldType> {
        let attribute = receiver
            .strip_prefix("self.")
            .or_else(|| receiver.strip_prefix("cls."))
            .unwrap_or(receiver)
            .trim_end_matches("()");
        for (file, class) in self.class_chain(class_tail, class_file) {
            if let Some(found) =
                class_fields.get(&(file.clone(), class.clone(), receiver.to_owned()))
            {
                return Some(found.clone());
            }
            if let Some(initializer) =
                self.class_initializers
                    .get(&(file, class, attribute.to_owned()))
                && let Some((_, class_file)) =
                    self.imported_class(initializer, path, bindings, config, repo_root)
            {
                return Some((initializer.clone(), Some(class_file)));
            }
        }
        None
    }

    /// Method called through `super()`: the unique declaration in the
    /// resolved base chain (cross-file inheritance included).
    fn super_method(
        &self,
        class_tail: &str,
        class_file: &str,
        name: &str,
        path: &str,
    ) -> Option<&PyCallable> {
        let mut matches: Vec<&PyCallable> = Vec::new();
        for (file, class) in self.class_chain(class_tail, class_file).into_iter().skip(1) {
            let base = class.rsplit('.').next().unwrap_or(&class).to_owned();
            let Some(candidates) = self.methods.get(&(base, name.to_owned())) else {
                continue;
            };
            let allowed: HashSet<String> = HashSet::from([file]);
            if let Some(target) = pick_candidate(candidates, Some(&allowed), path) {
                matches.push(target);
            }
        }
        matches.dedup_by(|left, right| left.qn == right.qn);
        (matches.len() == 1).then(|| matches[0])
    }

    /// Resolve a typed receiver method, walking the declared base chain when
    /// the receiver type does not declare it (cross-file inheritance).
    fn resolve_method_chain(
        &self,
        receiver_type: &str,
        name: &str,
        allowed: Option<&HashSet<String>>,
        path: &str,
    ) -> Option<&PyCallable> {
        if let Some(candidates) = self
            .methods
            .get(&(receiver_type.to_owned(), name.to_owned()))
            && let Some(target) = pick_candidate(candidates, allowed, path)
        {
            return Some(target);
        }
        let mut visited: HashSet<String> = HashSet::new();
        let mut stack = vec![receiver_type.to_owned()];
        while let Some(current) = stack.pop() {
            let Some(bases) = self.class_bases.get(&current) else {
                continue;
            };
            for base in bases {
                if !visited.insert(base.clone()) {
                    continue;
                }
                if let Some(candidates) = self.methods.get(&(base.clone(), name.to_owned()))
                    && let Some(target) = pick_candidate(candidates, None, path)
                {
                    return Some(target);
                }
                stack.push(base.clone());
            }
        }
        None
    }

    /// Resolve `text` edges carrying an annotated receiver type. Runs before
    /// the weak same-package fallback so typed evidence wins.
    pub(crate) fn resolve_typed_receivers(
        &self,
        path: &str,
        edges: &mut [Edge],
        nodes: &[Node],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
    ) -> bool {
        let bindings = collect_import_bindings(nodes);
        let mut changed = false;
        for edge in edges.iter_mut() {
            if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() != Some("text") {
                continue;
            }
            let Some(meta) = call_meta(edge) else {
                continue;
            };
            let Some(receiver_type) = meta.receiver_type.as_deref() else {
                continue;
            };
            let allowed = type_files(&bindings, receiver_type, path, config, repo_root);
            let Some(target) =
                self.resolve_method_chain(receiver_type, &meta.callee_name, allowed.as_ref(), path)
            else {
                continue;
            };
            if target.qn == edge.source_qn {
                continue;
            }
            edge.target_qn = target.qn.clone();
            edge.confidence_tier = Some("python_method".to_owned());
            edge.confidence = 0.9;
            changed = true;
        }
        changed
    }

    /// Seed class-field types before receiver resolution so a field assigned in
    /// a base class (`cls.client = cls.client_class()`) types uses in files that
    /// are processed earlier in the same run.
    pub(crate) fn seed_class_fields(
        &self,
        path: &str,
        edges: &[Edge],
        nodes: &[Node],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
        state: &mut PythonChainState,
    ) {
        let bindings = collect_import_bindings(nodes);
        for edge in edges {
            if edge.kind != EdgeKind::Calls {
                continue;
            }
            let Some(meta) = call_meta(edge) else {
                continue;
            };
            let Some(attribute) = assigned_self_attr(edge) else {
                continue;
            };
            let Some(class) = caller_class(&edge.source_qn) else {
                continue;
            };
            let Some(file) = source_file(&edge.source_qn) else {
                continue;
            };
            let key = (file.to_owned(), class.to_owned(), attribute);
            let Some(receiver_text) = meta.receiver_text.as_deref() else {
                // Bare constructor/factory call resolved by import evidence.
                if edge.confidence_tier.as_deref() != Some("text") {
                    if let Some(field_type) = self.result_type(&edge.target_qn) {
                        state.class_fields.insert(key, field_type);
                    }
                    continue;
                }
                let allowed = binding_files(&bindings, &meta.callee_name, path, config, repo_root);
                if let Some(target) = self
                    .functions
                    .get(&meta.callee_name)
                    .and_then(|candidates| pick_candidate(candidates, allowed.as_ref(), path))
                    && let Some(field_type) = self.result_type(&target.qn)
                {
                    state.class_fields.insert(key, field_type);
                }
                continue;
            };
            if matches!(receiver_text, "self" | "cls") {
                if let Some((alias, _, class_file)) = self.class_alias(
                    class,
                    file,
                    &meta.callee_name,
                    path,
                    &bindings,
                    config,
                    repo_root,
                ) {
                    state.class_fields.insert(key, (alias, Some(class_file)));
                }
                continue;
            }
            if edge.confidence_tier.as_deref() != Some("text")
                && let Some(field_type) = self.result_type(&edge.target_qn)
            {
                state.class_fields.insert(key, field_type);
            }
        }
    }

    /// Propagate resolved call results to later typed receivers in the same
    /// file: `x = call()` seeds locals, `self.f = call()` seeds class fields,
    /// annotated receivers always participate. Runs after the main reconcile
    /// loop so import-backed constructor edges already have final targets.
    pub(crate) fn resolve_assigned_chains(
        &self,
        path: &str,
        edges: &mut [Edge],
        nodes: &[Node],
        config: &ResolverConfig,
        repo_root: &Utf8Path,
        state: &mut PythonChainState,
    ) -> bool {
        let bindings = collect_import_bindings(nodes);
        let mut local_types: HashMap<(String, String), FieldType> = HashMap::new();
        let class_fields = &mut state.class_fields;
        // callee text -> produced type for inline call receivers
        // (`F("x").asc()`).
        let mut chain_types: ChainTypes = HashMap::new();
        for edge in edges.iter() {
            if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() == Some("text") {
                continue;
            }
            let Some(field_type) = self.result_type(&edge.target_qn) else {
                continue;
            };
            if let Some(callee_text) = edge
                .extra_json
                .as_object()
                .and_then(|extra| extra.get("callee_text"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
            {
                chain_types
                    .entry(edge.source_qn.clone())
                    .or_default()
                    .push((callee_text.to_owned(), field_type.clone()));
            }
            if let Some(name) = assigned_to(edge) {
                local_types.insert((edge.source_qn.clone(), name), field_type.clone());
            }
            if let Some(attribute) = assigned_self_attr(edge)
                && let Some(class) = caller_class(&edge.source_qn)
                && let Some(file) = source_file(&edge.source_qn)
            {
                class_fields.insert((file.to_owned(), class.to_owned(), attribute), field_type);
            }
        }

        let mut changed = false;
        for _ in 0..MAX_CHAIN_ROUNDS {
            let mut round_changed = false;
            for edge in edges.iter_mut() {
                if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() != Some("text") {
                    continue;
                }
                let Some(meta) = call_meta(edge) else {
                    continue;
                };
                let assigned = assigned_to(edge);
                let self_attribute = assigned_self_attr(edge);
                let caller = caller_class(&edge.source_qn).map(str::to_owned);
                let caller_file = source_file(&edge.source_qn).map(str::to_owned);

                // Constructor/factory call used as a value, optionally assigned
                // to a local or class field.
                if meta.receiver_text.is_none() {
                    let allowed =
                        binding_files(&bindings, &meta.callee_name, path, config, repo_root);
                    let Some(target) = self
                        .functions
                        .get(&meta.callee_name)
                        .and_then(|candidates| pick_candidate(candidates, allowed.as_ref(), path))
                    else {
                        continue;
                    };
                    if target.qn == edge.source_qn {
                        continue;
                    }
                    edge.target_qn = target.qn.clone();
                    edge.confidence_tier = Some(
                        if target.file_path == path {
                            "same_file"
                        } else {
                            "imports"
                        }
                        .to_owned(),
                    );
                    edge.confidence = if target.file_path == path { 0.8 } else { 0.75 };
                    if let Some(field_type) = self.result_type(&target.qn) {
                        if let Some(name) = assigned.clone() {
                            local_types.insert((edge.source_qn.clone(), name), field_type.clone());
                        }
                        if let (Some(attribute), Some(class), Some(file)) =
                            (self_attribute.clone(), caller.clone(), caller_file.clone())
                        {
                            class_fields.insert((file, class, attribute), field_type);
                        }
                    }
                    round_changed = true;
                    changed = true;
                    continue;
                }

                let receiver_text = meta.receiver_text.as_deref().unwrap_or_default();

                // Class-body constructor alias invoked through the receiver:
                // `self.client_class()` where the class declares
                // `client_class = Client` (own class or inherited).
                if matches!(receiver_text, "self" | "cls")
                    && let (Some(class), Some(file)) = (caller.as_deref(), caller_file.as_deref())
                    && let Some((alias, target_qn, class_file)) = self.class_alias(
                        class,
                        file,
                        &meta.callee_name,
                        path,
                        &bindings,
                        config,
                        repo_root,
                    )
                {
                    if target_qn == edge.source_qn {
                        continue;
                    }
                    edge.target_qn = target_qn;
                    edge.confidence_tier = Some("python_method".to_owned());
                    edge.confidence = 0.9;
                    if let Some(attribute) = self_attribute.clone() {
                        class_fields.insert(
                            (file.to_owned(), class.to_owned(), attribute),
                            (alias, Some(class_file)),
                        );
                    }
                    round_changed = true;
                    changed = true;
                    continue;
                }

                // `super().m()`: resolve on the nearest resolved base.
                if receiver_text == "super()"
                    && let (Some(class), Some(file)) = (caller.as_deref(), caller_file.as_deref())
                    && let Some(target) = self.super_method(class, file, &meta.callee_name, path)
                {
                    if target.qn == edge.source_qn {
                        continue;
                    }
                    edge.target_qn = target.qn.clone();
                    edge.confidence_tier = Some("python_method".to_owned());
                    edge.confidence = 0.9;
                    round_changed = true;
                    changed = true;
                    continue;
                }

                // Typed receiver: annotation, typed local, class field, or
                // inline chain result.
                let receiver_type = meta.receiver_type.clone().map(|name| (name, None));
                let receiver_type = receiver_type.or_else(|| {
                    if receiver_text.contains('.') {
                        return None;
                    }
                    local_types
                        .get(&(edge.source_qn.clone(), receiver_text.to_owned()))
                        .cloned()
                });
                let receiver_type = receiver_type.or_else(|| {
                    if receiver_text.starts_with("self.") || receiver_text.starts_with("cls.") {
                        let class = caller.clone()?;
                        let file = caller_file.clone()?;
                        return self.class_field_type(
                            &class,
                            &file,
                            receiver_text,
                            path,
                            &bindings,
                            config,
                            repo_root,
                            class_fields,
                        );
                    }
                    chain_type(&chain_types, &edge.source_qn, receiver_text)
                        .or_else(|| self.module_receiver_type(receiver_text, path))
                });
                let Some((receiver_type, receiver_file)) = receiver_type else {
                    continue;
                };
                let allowed = match receiver_file {
                    Some(file) => Some(HashSet::from([file])),
                    None => type_files(&bindings, &receiver_type, path, config, repo_root),
                };
                let Some(target) = self.resolve_method_chain(
                    &receiver_type,
                    &meta.callee_name,
                    allowed.as_ref(),
                    path,
                ) else {
                    continue;
                };
                if target.qn == edge.source_qn {
                    continue;
                }
                edge.target_qn = target.qn.clone();
                edge.confidence_tier = Some("python_method".to_owned());
                edge.confidence = 0.9;
                if let Some(field_type) = self.result_type(&target.qn) {
                    if let Some(name) = assigned.clone() {
                        local_types.insert((edge.source_qn.clone(), name), field_type.clone());
                    }
                    if let (Some(attribute), Some(class), Some(file)) =
                        (self_attribute.clone(), caller.clone(), caller_file.clone())
                    {
                        class_fields.insert((file, class, attribute), field_type);
                    }
                }
                round_changed = true;
                changed = true;
            }
            if !round_changed {
                break;
            }
        }
        changed
    }
}

fn pick_candidate<'a>(
    candidates: &'a [PyCallable],
    allowed: Option<&HashSet<String>>,
    path: &str,
) -> Option<&'a PyCallable> {
    let mut matches: Vec<&PyCallable> = candidates
        .iter()
        .filter(|candidate| allowed.is_none_or(|files| files.contains(&candidate.file_path)))
        .collect();
    let same_file: Vec<&PyCallable> = matches
        .iter()
        .copied()
        .filter(|candidate| candidate.file_path == path)
        .collect();
    if same_file.len() == 1 {
        return Some(same_file[0]);
    }
    matches.retain(|candidate| candidate.file_path != path);
    (matches.len() == 1).then(|| matches[0])
}

/// Files that may declare a class/function imported under `name`.
fn type_files(
    bindings: &[ImportBinding],
    name: &str,
    path: &str,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
) -> Option<HashSet<String>> {
    binding_files(bindings, name, path, config, repo_root)
}

fn binding_files(
    bindings: &[ImportBinding],
    name: &str,
    path: &str,
    config: &ResolverConfig,
    repo_root: &Utf8Path,
) -> Option<HashSet<String>> {
    let mut files = HashSet::new();
    let mut found = false;
    for binding in bindings {
        let matches = binding.imported.as_deref() == Some(name) || binding.local == name;
        if !matches {
            continue;
        }
        if let Some(resolved) = resolve_import_files(config, repo_root, path, "python", binding) {
            found = true;
            files.extend(resolved);
        }
    }
    found.then_some(files)
}

fn assigned_to(edge: &Edge) -> Option<String> {
    edge.extra_json
        .as_object()
        .and_then(|extra| extra.get("assigned_to"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn assigned_self_attr(edge: &Edge) -> Option<String> {
    edge.extra_json
        .as_object()
        .and_then(|extra| extra.get("assigned_self_attr"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Owning class of a method qualified name (`file::method::Class.m`).
fn caller_class(source_qn: &str) -> Option<&str> {
    let (_, tail) = source_qn
        .split_once("::method::")
        .or_else(|| source_qn.split_once("::test::"))?;
    tail.rsplit_once('.').map(|(owner, _)| owner)
}

/// File part of a qualified name (`file.py::method::C.m` -> `file.py`).
fn source_file(qualified_name: &str) -> Option<&str> {
    qualified_name.split_once("::").map(|(file, _)| file)
}

/// Owning class path of a field qualified name (`file::field::Class.attr`).
fn field_owner(qualified_name: &str) -> Option<&str> {
    let (_, tail) = qualified_name.split_once("::field::")?;
    tail.rsplit_once('.').map(|(owner, _)| owner)
}

fn method_owner(qualified_name: &str) -> Option<&str> {
    let (_, tail) = qualified_name.split_once("::method::")?;
    let (owner, _) = tail.rsplit_once('.')?;
    owner.rsplit('.').next()
}

/// Resolve the receiver of an inline call chain: a hop's receiver text is the
/// previous callee text plus its argument list (`F("x")` for callee `F`).
fn chain_type(chain_types: &ChainTypes, source_qn: &str, receiver_text: &str) -> Option<FieldType> {
    let mut best: Option<(&str, &FieldType)> = None;
    for (callee, value) in chain_types.get(source_qn)? {
        if !receiver_text.starts_with(callee.as_str()) {
            continue;
        }
        let rest = receiver_text[callee.len()..].trim_start();
        if !rest.starts_with('(') {
            continue;
        }
        if best.is_none_or(|(previous, _)| callee.len() > previous.len()) {
            best = Some((callee.as_str(), value));
        }
    }
    best.map(|(_, value)| value.clone())
}
