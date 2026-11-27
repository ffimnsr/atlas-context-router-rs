//! Markdown mention → symbol resolution.
//!
//! Runs after every build and update over the persisted graph. Markdown
//! headings carry bounded inline-code mention markers; this pass resolves each
//! marker against the full label index and writes `References` edges back to
//! the heading. Ambiguity never guesses: unresolved or multi-match mentions are
//! counted and left without an edge.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use atlas_core::{Edge, EdgeKind, Node, NodeKind, RepoProvenance};
use atlas_store_sqlite::{NodeListFilter, Store};
use camino::Utf8Path;

const MENTION_TIER: &str = "markdown_mention";
const MENTION_PATH_TIER: &str = "markdown_mention_path";
const PAGE_LIMIT: usize = 10_000;

/// Summary of one mention-resolution pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MentionPassSummary {
    pub docs_scanned: usize,
    pub resolved: usize,
    pub ambiguous: usize,
}

/// Refresh Markdown mention edges for one repository.
pub fn refresh_doc_mentions(
    store: &mut Store,
    repo_root: &Utf8Path,
    source_repo_id: &str,
) -> Result<MentionPassSummary> {
    let index = MentionIndex::load(store, source_repo_id)?;
    let provenance = RepoProvenance::new(source_repo_id.to_owned())
        .with_repo_fingerprint(format!("repo_fp_{source_repo_id}"));
    let provenance_json = serde_json::to_value(&provenance).unwrap_or(serde_json::Value::Null);
    let mut summary = MentionPassSummary::default();
    let mut line_cache: HashMap<String, Option<Vec<String>>> = HashMap::new();

    for &doc_index in &index.documents {
        let doc = &index.nodes[doc_index];
        let Some(mentions) = doc
            .extra_json
            .get("mentions")
            .and_then(|value| value.as_array())
        else {
            continue;
        };
        if mentions.is_empty() {
            continue;
        }
        summary.docs_scanned += 1;
        let lines = line_cache
            .entry(doc.file_path.clone())
            .or_insert_with(|| read_doc_lines(repo_root, &doc.file_path));
        let section_text = section_text(lines.as_deref(), doc);
        let mut edges = Vec::new();
        let mut targets: BTreeSet<String> = BTreeSet::new();

        for mention in mentions {
            let Some(text) = mention.get("text").and_then(|value| value.as_str()) else {
                continue;
            };
            let line = mention
                .get("line")
                .and_then(|value| value.as_u64())
                .map(|value| value.min(u32::MAX as u64) as u32);
            match index.resolve(text, &section_text, &doc.file_path) {
                Resolution::Resolved { node_index, tier } => {
                    let node = &index.nodes[node_index];
                    if !targets.insert(node.qualified_name.clone()) {
                        continue;
                    }
                    summary.resolved += 1;
                    edges.push(Edge {
                        id: 0,
                        kind: EdgeKind::References,
                        source_qn: doc.qualified_name.clone(),
                        target_qn: node.qualified_name.clone(),
                        file_path: doc.file_path.clone(),
                        line,
                        confidence: if tier == MENTION_PATH_TIER { 1.0 } else { 0.95 },
                        confidence_tier: Some(tier.to_owned()),
                        extra_json: serde_json::json!({
                            "mention": text,
                            "repo_provenance": provenance_json.clone(),
                        }),
                        repo_provenance: Some(provenance.clone()),
                    });
                }
                Resolution::Ambiguous => summary.ambiguous += 1,
                Resolution::Unresolved => {}
            }
        }

        store
            .replace_doc_mention_edges_for_repo(source_repo_id, &doc.file_path, &edges)
            .with_context(|| format!("cannot refresh doc mentions for {}", doc.file_path))?;
    }

    Ok(summary)
}

/// Resolve free-standing code spans against the mention index.
///
/// Uses the same path-qualified, dotted-qualifier, and unique-bare-label rules
/// as the Markdown pass. Ambiguous or unresolved spans are dropped, never
/// guessed. Section-scoped prose evidence is unavailable here, so prose-like
/// bare labels stay unresolved.
pub fn resolve_mention_texts(
    store: &Store,
    source_repo_id: &str,
    texts: &[String],
) -> Result<Vec<String>> {
    let index = MentionIndex::load(store, source_repo_id)?;
    let mut resolved = BTreeSet::new();
    for text in texts {
        if let Resolution::Resolved { node_index, .. } = index.resolve(text, "", "") {
            resolved.insert(index.nodes[node_index].qualified_name.clone());
        }
    }
    Ok(resolved.into_iter().collect())
}

fn read_doc_lines(repo_root: &Utf8Path, rel_path: &str) -> Option<Vec<String>> {
    let content = std::fs::read_to_string(repo_root.join(rel_path)).ok()?;
    Some(content.lines().map(str::to_owned).collect())
}

fn section_text(lines: Option<&[String]>, doc: &Node) -> String {
    let Some(lines) = lines else {
        return String::new();
    };
    let start = doc.line_start.saturating_sub(1) as usize;
    let end = (doc.line_end as usize).min(lines.len());
    if start >= end {
        return String::new();
    }
    lines[start..end].join("\n")
}

enum Resolution {
    Resolved {
        node_index: usize,
        tier: &'static str,
    },
    Ambiguous,
    Unresolved,
}

struct MentionIndex {
    nodes: Box<[Node]>,
    files: BTreeSet<String>,
    by_file: HashMap<String, Vec<usize>>,
    by_name: HashMap<String, Vec<usize>>,
    documents: Vec<usize>,
}

impl MentionIndex {
    fn load(store: &Store, source_repo_id: &str) -> Result<Self> {
        let mut nodes = Vec::new();
        let mut offset = 0usize;
        loop {
            let page = store
                .list_nodes(
                    &NodeListFilter {
                        repo_id: Some(source_repo_id),
                        ..Default::default()
                    },
                    PAGE_LIMIT,
                    offset,
                )
                .context("cannot list nodes for doc mention index")?;
            offset += page.nodes.len();
            let done = page.nodes.len() < PAGE_LIMIT;
            nodes.extend(page.nodes);
            if done {
                break;
            }
        }

        let mut files = BTreeSet::new();
        let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut documents = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            if node.kind == NodeKind::File {
                files.insert(node.file_path.clone());
            }
            by_file
                .entry(node.file_path.clone())
                .or_default()
                .push(index);
            if is_mention_target(node) {
                by_name.entry(node.name.clone()).or_default().push(index);
            }
            if node.language == "markdown"
                && node.kind == NodeKind::Module
                && node.qualified_name.contains("::heading::")
            {
                documents.push(index);
            }
        }
        Ok(Self {
            nodes: nodes.into_boxed_slice(),
            files,
            by_file,
            by_name,
            documents,
        })
    }

    fn resolve(&self, text: &str, section_text: &str, doc_file_path: &str) -> Resolution {
        let text = text.trim();
        let text = text.strip_suffix("()").unwrap_or(text).trim();
        if text.is_empty() {
            return Resolution::Unresolved;
        }

        if let Some((file_path, qualifiers)) = split_path_qualifier(text) {
            let Some(file) = resolve_cited_file(&file_path, &self.files, doc_file_path) else {
                return Resolution::Unresolved;
            };
            let Some(nodes) = self.by_file.get(&file) else {
                return Resolution::Unresolved;
            };
            let matches: Vec<usize> = nodes
                .iter()
                .copied()
                .filter(|index| {
                    let node = &self.nodes[*index];
                    is_mention_target(node) && matches_chain(node, &qualifiers)
                })
                .collect();
            return match matches.len() {
                1 => Resolution::Resolved {
                    node_index: matches[0],
                    tier: MENTION_PATH_TIER,
                },
                0 => Resolution::Unresolved,
                _ => Resolution::Ambiguous,
            };
        }

        if let Some(qualifiers) = dotted_chain(text) {
            let matches: Vec<usize> = self
                .by_name
                .get(qualifiers[qualifiers.len() - 1])
                .into_iter()
                .flatten()
                .copied()
                .filter(|index| matches_chain_strict(&self.nodes[*index], &qualifiers))
                .collect();
            return match matches.len() {
                1 => Resolution::Resolved {
                    node_index: matches[0],
                    tier: MENTION_TIER,
                },
                0 => Resolution::Unresolved,
                _ => Resolution::Ambiguous,
            };
        }

        if let Some(qualifiers) = split_qualifier_chain(text) {
            let matches: Vec<usize> = self
                .by_name
                .get(qualifiers[qualifiers.len() - 1])
                .into_iter()
                .flatten()
                .copied()
                .filter(|index| matches_chain(&self.nodes[*index], &qualifiers))
                .collect();
            return match matches.len() {
                1 => Resolution::Resolved {
                    node_index: matches[0],
                    tier: MENTION_TIER,
                },
                0 => Resolution::Unresolved,
                _ => Resolution::Ambiguous,
            };
        }

        let Some(candidates) = self.by_name.get(text) else {
            return Resolution::Unresolved;
        };
        match candidates.len() {
            0 => Resolution::Unresolved,
            1 => {
                let node = &self.nodes[candidates[0]];
                if is_prose_like(text) && !section_has_evidence(section_text, node) {
                    return Resolution::Ambiguous;
                }
                Resolution::Resolved {
                    node_index: candidates[0],
                    tier: MENTION_TIER,
                }
            }
            _ => Resolution::Ambiguous,
        }
    }
}

fn is_mention_target(node: &Node) -> bool {
    matches!(
        node.kind,
        NodeKind::Function
            | NodeKind::Method
            | NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Enum
    )
}

fn is_prose_like(label: &str) -> bool {
    !label.contains('_') && !label.chars().skip(1).any(char::is_uppercase)
}

/// True when the owner chain (or file path) carries every non-final qualifier.
fn matches_chain(node: &Node, qualifiers: &[&str]) -> bool {
    if qualifiers.is_empty() || node.name != qualifiers[qualifiers.len() - 1] {
        return false;
    }
    for qualifier in &qualifiers[..qualifiers.len() - 1] {
        let qn_hit = node
            .qualified_name
            .split("::")
            .any(|segment| segment == *qualifier);
        let parent_hit = node
            .parent_name
            .as_deref()
            .is_some_and(|parent| parent.split("::").any(|segment| segment == *qualifier));
        let path_hit = node
            .file_path
            .split('/')
            .any(|segment| segment.trim_end_matches(".rs") == *qualifier);
        if !(qn_hit || parent_hit || path_hit) {
            return false;
        }
    }
    true
}

/// Dotted qualifiers bind only through the owner chain, never a bare path
/// segment, so `time.sleep` cannot land on a repo-local `sleep`.
fn matches_chain_strict(node: &Node, qualifiers: &[&str]) -> bool {
    if qualifiers.is_empty() || node.name != qualifiers[qualifiers.len() - 1] {
        return false;
    }
    qualifiers[..qualifiers.len() - 1].iter().all(|qualifier| {
        node.qualified_name
            .split("::")
            .any(|segment| segment == *qualifier)
            || node
                .parent_name
                .as_deref()
                .is_some_and(|parent| parent.split("::").any(|segment| segment == *qualifier))
    })
}

fn section_has_evidence(section_text: &str, node: &Node) -> bool {
    if section_text.contains(&node.file_path) {
        return true;
    }
    node.parent_name
        .as_deref()
        .map(|parent| {
            parent
                .rsplit("::")
                .find(|segment| !segment.is_empty())
                .is_some_and(|owner| section_text.contains(owner))
        })
        .unwrap_or(false)
}

/// Split `path::Qualifier::name` when the first segment looks like a file path.
fn split_path_qualifier(text: &str) -> Option<(String, Vec<&str>)> {
    let mut parts = text.split("::").filter(|part| !part.is_empty());
    let first = parts.next()?;
    if !looks_like_path(first) {
        return None;
    }
    let qualifiers: Vec<&str> = parts.collect();
    if qualifiers.is_empty() {
        return None;
    }
    Some((first.to_owned(), qualifiers))
}

fn split_qualifier_chain(text: &str) -> Option<Vec<&str>> {
    if !text.contains("::") {
        return None;
    }
    let qualifiers: Vec<&str> = text.split("::").filter(|part| !part.is_empty()).collect();
    (qualifiers.len() >= 2).then_some(qualifiers)
}

fn dotted_chain(text: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = text.split('.').filter(|part| !part.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    // File extensions are handled by the path branch; a trailing known
    // extension means this is a path, not an owner chain.
    if matches!(
        parts[parts.len() - 1],
        "rs" | "py" | "ts" | "tsx" | "js" | "go" | "java" | "md"
    ) {
        return None;
    }
    Some(parts)
}

fn looks_like_path(segment: &str) -> bool {
    segment.starts_with("./")
        || segment.starts_with("../")
        || segment.contains('/')
        || [".rs", ".py", ".ts", ".tsx", ".js", ".go", ".java", ".md"]
            .iter()
            .any(|suffix| segment.ends_with(suffix))
}

fn resolve_cited_file(
    candidate: &str,
    files: &BTreeSet<String>,
    doc_file_path: &str,
) -> Option<String> {
    let candidate = candidate.replace('\\', "/");
    if candidate.starts_with("./") || candidate.starts_with("../") {
        return resolve_relative_cite(&candidate, files, doc_file_path);
    }
    if files.contains(&candidate) {
        return Some(candidate);
    }
    let suffix = format!("/{candidate}");
    let mut matches = files.iter().filter(|file| file.ends_with(&suffix));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.clone())
}

/// Resolve `./` and `../` citations against the citing document's directory.
/// A cite that climbs above the repository root never binds.
fn resolve_relative_cite(
    candidate: &str,
    files: &BTreeSet<String>,
    doc_file_path: &str,
) -> Option<String> {
    let mut stack: Vec<&str> = doc_file_path.split('/').collect();
    stack.pop();
    for segment in candidate.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    let joined = stack.join("/");
    files.contains(&joined).then_some(joined)
}

#[cfg(test)]
mod tests;
