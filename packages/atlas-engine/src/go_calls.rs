//! Typed Go receiver-chain call resolution.
//!
//! The Go parser resolves calls per file only. Selector chains that cross
//! files (`recv.Get().AbsPath().Do()`) therefore stay as `text` edges whose
//! target is the raw expression text. This pass resolves them
//! deterministically from explicit Go type evidence:
//!
//! - method receivers, typed locals, and struct fields (recorded by the
//!   parser as `receiver_type` on the call edge),
//! - method/function/interface-method return types persisted on graph nodes,
//! - constructor results assigned to a local (`x := NewThing()`), which seed
//!   later `x.m()` receivers even when the constructor lives in another file.
//!
//! Each hop of a chain becomes its own resolved edge with tier `go_method`
//! (or `imports` / `same_package` for constructor calls). Calls that resolve
//! to an interface method declaration never become edges — truth keys do not
//! model interface method endpoints — but their return types still drive the
//! next hop.
//!
//! Attribute targets that cannot be resolved are dropped instead of
//! persisting raw expression text as a call target; unresolved bare names and
//! import-alias-prefixed external calls stay as they are.
//!
//! Determinism: every lookup requires a unique target inside one package
//! directory (or a unique repo-wide match for a chain seeded by an exact
//! return type). Ambiguity never emits an edge.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node};
use atlas_store_sqlite::{NodeListFilter, Store};

use crate::package_resolution::{ImportBinding, call_meta, collect_import_bindings};

/// Caller qn -> [(callee text, (return type, package dir))].
type ChainTypes = HashMap<String, Vec<(String, (String, String))>>;
/// (caller qn, variable) -> (type, package dir).
type LocalTypes = HashMap<(String, String), (String, String)>;

/// Maximum chain length resolved in one pass; Go call chains longer than this
/// fall back to unresolved (dropped) attribute targets.
const MAX_CHAIN_HOPS: usize = 8;
/// Store page size for the repo-wide callable index.
const METHOD_PAGE: usize = 500;

#[derive(Clone, Debug)]
struct GoCallable {
    qn: String,
    dir: String,
    return_type: Option<String>,
    /// Interface method specs are declarations, not implementations; truth
    /// keys never target them, but their return types still drive chains.
    interface_method: bool,
}

/// Repo-wide Go callable index keyed by `(package dir, owner type, name)` for
/// methods and `(package dir, name)` for functions.
pub(crate) struct GoCallIndex {
    methods: HashMap<(String, String, String), Vec<GoCallable>>,
    functions: HashMap<(String, String), Vec<GoCallable>>,
    by_qn: HashMap<String, GoCallable>,
    dirs: HashSet<String>,
}

impl GoCallIndex {
    pub(crate) fn build(store: &Store, source_repo_id: &str) -> Result<Self> {
        let mut methods: HashMap<(String, String, String), Vec<GoCallable>> = HashMap::new();
        let mut functions: HashMap<(String, String), Vec<GoCallable>> = HashMap::new();
        let mut by_qn: HashMap<String, GoCallable> = HashMap::new();
        let mut dirs: HashSet<String> = HashSet::new();
        for kind in ["method", "function"] {
            let filter = NodeListFilter {
                kind: Some(kind),
                language: Some("go"),
                subpath: None,
                repo_id: Some(source_repo_id),
                exact_dir: None,
                exclude_subpaths: &[],
                include_synthetic: false,
            };
            let mut offset = 0usize;
            loop {
                let page = store.list_nodes(&filter, METHOD_PAGE, offset)?;
                for node in &page.nodes {
                    let dir = parent_dir(&node.file_path);
                    let callable = GoCallable {
                        qn: node.qualified_name.clone(),
                        dir: dir.clone(),
                        return_type: node.return_type.as_deref().and_then(normalize_return_type),
                        interface_method: is_interface_method(node),
                    };
                    dirs.insert(dir.clone());
                    if kind == "method" {
                        if let Some(owner) = method_owner(&node.qualified_name) {
                            methods
                                .entry((dir, owner.to_owned(), node.name.clone()))
                                .or_default()
                                .push(callable.clone());
                        }
                    } else {
                        functions
                            .entry((dir, node.name.clone()))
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
        Ok(Self {
            methods,
            functions,
            by_qn,
            dirs,
        })
    }

    fn lookup_method(
        &self,
        dir_hint: Option<&str>,
        owner: &str,
        name: &str,
    ) -> Option<&GoCallable> {
        if let Some(dir) = dir_hint {
            let candidates =
                self.methods
                    .get(&(dir.to_owned(), owner.to_owned(), name.to_owned()))?;
            return (candidates.len() == 1).then(|| &candidates[0]);
        }
        let mut matches = self
            .methods
            .iter()
            .filter(|((_, candidate_owner, candidate_name), _)| {
                candidate_owner == owner && candidate_name == name
            })
            .flat_map(|(_, candidates)| candidates.iter());
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    fn lookup_function(&self, dir: &str, name: &str) -> Option<&GoCallable> {
        let candidates = self.functions.get(&(dir.to_owned(), name.to_owned()))?;
        (candidates.len() == 1).then(|| &candidates[0])
    }

    /// `(return type, package dir)` of a resolved callable target.
    fn return_type_of(&self, qn: &str) -> Option<(String, String)> {
        let callable = self.by_qn.get(qn)?;
        callable
            .return_type
            .clone()
            .map(|return_type| (return_type, callable.dir.clone()))
    }

    /// Map a Go import qualifier (`restclient`) to the in-repo directory of
    /// its import path using the longest unique path-suffix match.
    fn import_dir(&self, source: &str) -> Option<String> {
        let segments: Vec<&str> = source.split('/').collect();
        for take in (1..=segments.len()).rev() {
            let suffix = segments[segments.len() - take..].join("/");
            let mut matches = self
                .dirs
                .iter()
                .filter(|dir| **dir == suffix || dir.ends_with(&format!("/{suffix}")));
            let first = matches.next()?;
            if matches.next().is_none() {
                return Some(first.clone());
            }
        }
        None
    }

    fn unique_dir(&self, qualifier: &str) -> Option<String> {
        let mut matches = self
            .dirs
            .iter()
            .filter(|dir| **dir == qualifier || dir.ends_with(&format!("/{qualifier}")));
        let first = matches.next()?;
        matches.next().is_none().then(|| first.clone())
    }
}

/// Resolves typed Go selector chains for one reconcile run.
pub(crate) struct GoChainResolver {
    index: GoCallIndex,
}

impl GoChainResolver {
    pub(crate) fn build(store: &Store, source_repo_id: &str) -> Result<Self> {
        Ok(Self {
            index: GoCallIndex::build(store, source_repo_id)?,
        })
    }

    /// Resolve `text`-tier call edges in one file through typed receivers,
    /// resolved constructors, and chain return types. Returns true when any
    /// edge was rewritten.
    pub(crate) fn resolve_file(&self, path: &str, edges: &mut [Edge], nodes: &[Node]) -> bool {
        let packages = self.package_dirs(nodes);
        let file_dir = parent_dir(path);
        let mut changed = false;

        // Chain types: callee text -> (return type, target dir) per caller.
        let mut chain_types: ChainTypes = HashMap::new();
        // Constructor-assigned locals: (caller, variable) -> (type, dir).
        let mut local_types: LocalTypes = HashMap::new();
        for edge in edges.iter() {
            if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() == Some("text") {
                continue;
            }
            let Some(callee_text) = callee_text(edge) else {
                continue;
            };
            if let Some((return_type, dir)) = self.index.return_type_of(&edge.target_qn) {
                chain_types
                    .entry(edge.source_qn.clone())
                    .or_default()
                    .push((callee_text, (return_type.clone(), dir.clone())));
                if let Some(name) = assigned_to(edge) {
                    local_types.insert((edge.source_qn.clone(), name), (return_type, dir));
                }
            }
        }

        for _ in 0..MAX_CHAIN_HOPS {
            let mut round_changed = false;
            for edge in edges.iter_mut() {
                if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() != Some("text") {
                    continue;
                }
                let Some(meta) = call_meta(edge) else {
                    continue;
                };
                let Some(callee_text) = callee_text(edge) else {
                    continue;
                };
                let assigned = assigned_to(edge);

                // Constructor calls assigned to a local: resolve the call even
                // across files so later `x.m()` receivers become typed.
                if let Some(name) = assigned.as_deref() {
                    let resolved = match meta.receiver_text.as_deref() {
                        None => self
                            .index
                            .lookup_function(&file_dir, &meta.callee_name)
                            .map(|callable| (callable, "same_package", 0.65)),
                        Some(receiver) => packages.get(receiver).and_then(|dir| {
                            self.index
                                .lookup_function(dir, &meta.callee_name)
                                .map(|callable| (callable, "imports", 0.75))
                        }),
                    };
                    if let Some((callable, tier, confidence)) = resolved {
                        edge.target_qn = callable.qn.clone();
                        edge.confidence_tier = Some(tier.to_owned());
                        edge.confidence = confidence;
                        if let Some(return_type) = callable.return_type.clone() {
                            local_types.insert(
                                (edge.source_qn.clone(), name.to_owned()),
                                (return_type, callable.dir.clone()),
                            );
                        }
                        round_changed = true;
                        changed = true;
                        continue;
                    }
                }

                let receiver = match meta.receiver_type.as_deref() {
                    Some(receiver_type) => {
                        let Some((qualifier, owner)) = split_qualified(receiver_type) else {
                            continue;
                        };
                        let dir = qualifier
                            .as_deref()
                            .and_then(|qualifier| {
                                packages
                                    .get(qualifier)
                                    .cloned()
                                    .or_else(|| self.index.unique_dir(qualifier))
                            })
                            .or_else(|| self.index.unique_dir(&owner));
                        (owner, dir)
                    }
                    None => {
                        let Some(receiver_text) = meta.receiver_text.as_deref() else {
                            continue;
                        };
                        if let Some((owner, dir)) =
                            local_types.get(&(edge.source_qn.clone(), receiver_text.to_owned()))
                        {
                            (owner.clone(), Some(dir.clone()))
                        } else if let Some((owner, dir)) =
                            chain_type(&chain_types, &edge.source_qn, receiver_text)
                        {
                            (owner, Some(dir))
                        } else {
                            continue;
                        }
                    }
                };
                let Some(method) =
                    self.index
                        .lookup_method(receiver.1.as_deref(), &receiver.0, &meta.callee_name)
                else {
                    continue;
                };
                if method.interface_method {
                    // The call resolves to an interface declaration. Truth keys
                    // never score interface method endpoints, so only the
                    // return type is useful: it seeds the next chain hop.
                    if let Some(return_type) = method.return_type.clone() {
                        chain_types
                            .entry(edge.source_qn.clone())
                            .or_default()
                            .push((callee_text, (return_type, method.dir.clone())));
                        round_changed = true;
                    }
                    continue;
                }
                edge.target_qn = method.qn.clone();
                edge.confidence_tier = Some("go_method".to_owned());
                edge.confidence = 0.9;
                if let (Some(extra), Some(dir)) = (edge.extra_json.as_object_mut(), receiver.1) {
                    extra.insert(
                        "receiver_type".to_owned(),
                        serde_json::Value::String(format!("{}::{}", dir, receiver.0)),
                    );
                }
                if let Some(return_type) = method.return_type.clone() {
                    chain_types
                        .entry(edge.source_qn.clone())
                        .or_default()
                        .push((callee_text, (return_type, method.dir.clone())));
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

    /// Drop attribute targets that still carry raw expression text after the
    /// same-package fallback ran. Bare names and import-alias-prefixed
    /// external calls (`errors.IsNotFound`) are legitimate unresolved targets
    /// and stay.
    pub(crate) fn drop_unresolved_raw(&self, edges: &mut Vec<Edge>, nodes: &[Node]) -> bool {
        let packages = self.package_dirs(nodes);
        let before = edges.len();
        edges.retain(|edge| {
            if edge.kind != EdgeKind::Calls || edge.confidence_tier.as_deref() != Some("text") {
                return true;
            }
            let Some(meta) = call_meta(edge) else {
                return true;
            };
            let raw_expression = edge.target_qn.contains('(')
                || edge.target_qn.contains('\n')
                || edge.target_qn.contains('\t')
                || edge.target_qn.contains(' ');
            if raw_expression {
                return false;
            }
            let attribute = meta.receiver_text.is_some()
                && edge.target_qn.contains('.')
                && edge
                    .target_qn
                    .split('.')
                    .next()
                    .is_none_or(|first| !packages.contains_key(first));
            !attribute
        });
        edges.len() != before
    }

    fn package_dirs(&self, nodes: &[Node]) -> HashMap<String, String> {
        let mut packages = HashMap::new();
        for binding in collect_import_bindings(nodes) {
            if binding.kind != "package" {
                continue;
            }
            let ImportBinding { local, source, .. } = binding;
            let Some(dir) = self.index.import_dir(&source) else {
                continue;
            };
            packages.insert(local, dir);
        }
        packages
    }
}

fn callee_text(edge: &Edge) -> Option<String> {
    edge.extra_json
        .as_object()
        .and_then(|extra| extra.get("callee_text"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn assigned_to(edge: &Edge) -> Option<String> {
    edge.extra_json
        .as_object()
        .and_then(|extra| extra.get("assigned_to"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Resolve the receiver type of a chain hop.
///
/// A hop's `receiver_text` is the previous link's callee text followed by its
/// argument list, e.g. `d.rest.Get()` for callee text `d.rest.Get`. Match the
/// longest callee text that prefixes the receiver text and is followed by an
/// opening parenthesis.
fn chain_type(
    chain_types: &ChainTypes,
    source_qn: &str,
    receiver_text: &str,
) -> Option<(String, String)> {
    let mut best: Option<(&str, &(String, String))> = None;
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

fn is_interface_method(node: &Node) -> bool {
    node.extra_json
        .as_object()
        .and_then(|extra| extra.get("interface_method"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Split `pkg.Type` / `*pkg.Type` into `(Some("pkg"), "Type")`.
fn split_qualified(raw: &str) -> Option<(Option<String>, String)> {
    let trimmed = raw.trim().trim_start_matches('*').trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rsplit_once('.') {
        Some((qualifier, owner)) if !qualifier.trim().is_empty() && !owner.trim().is_empty() => {
            Some((Some(qualifier.trim().to_owned()), owner.trim().to_owned()))
        }
        Some(_) => None,
        None => Some((None, trimmed.to_owned())),
    }
}

fn method_owner(qualified_name: &str) -> Option<&str> {
    let (_, tail) = qualified_name.split_once("::method::")?;
    tail.rsplit_once('.').map(|(owner, _)| owner)
}

fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_default()
}

fn normalize_return_type(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let inner = if trimmed.starts_with('(') && trimmed.ends_with(')') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let first = inner.split(',').next()?.trim();
    let candidate = first.split_whitespace().last()?.trim();
    let candidate = candidate.trim_start_matches('*');
    let candidate = candidate.split(['[', '{']).next()?.trim();
    let tail = candidate.rsplit('.').next()?.trim();
    let valid = !tail.is_empty()
        && tail
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
    valid.then(|| tail.to_owned())
}
