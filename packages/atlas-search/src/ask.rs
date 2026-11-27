//! Deterministic natural-language question → scoped subgraph.
//!
//! `ask` is lexical scoring plus graph traversal. It deliberately does not use
//! embeddings or an LLM: the same question and graph always produce the same
//! seeds, nodes, edges, and rendered text. `query_graph` keeps its exact-symbol
//! contract; natural-language questions belong here.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use anyhow::Result;
use atlas_core::{Edge, EdgeKind, Node, NodeKind};
use atlas_store_sqlite::Store;
use serde::{Deserialize, Serialize};

use crate::ask_render::render_ask;

const DEFAULT_DEPTH: u32 = 3;
const DEFAULT_TOKEN_BUDGET: usize = 2_000;
const MAX_SEEDS: usize = 12;
const TOP_SEED_LIMIT: usize = 3;
const SEED_GAP_RATIO: f64 = 0.2;
const CANDIDATE_LIMIT: usize = 5_000;

/// Traversal order over the selected seed subgraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskMode {
    Bfs,
    Dfs,
}

impl AskMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bfs => "bfs",
            Self::Dfs => "dfs",
        }
    }
}

/// Options for one `ask` request.
#[derive(Debug, Clone)]
pub struct AskOptions {
    pub question: String,
    pub mode: AskMode,
    pub depth: u32,
    pub token_budget: usize,
    pub edge_kinds: Vec<EdgeKind>,
    pub seeds: Vec<String>,
    pub demote_docs: bool,
}

impl Default for AskOptions {
    fn default() -> Self {
        Self {
            question: String::new(),
            mode: AskMode::Bfs,
            depth: DEFAULT_DEPTH,
            token_budget: DEFAULT_TOKEN_BUDGET,
            edge_kinds: default_edge_kinds(),
            seeds: Vec::new(),
            demote_docs: true,
        }
    }
}

/// One selected seed with its score and matched terms.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskSeed {
    pub qualified_name: String,
    pub name: String,
    pub file_path: String,
    pub score: f64,
    pub matched_terms: Vec<String>,
}

/// Refusal report for a question that names several nodes equally well.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbiguityReport {
    pub question: String,
    pub candidates: Vec<AskSeed>,
}

/// Result of one `ask` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResult {
    pub question: String,
    pub mode: AskMode,
    pub depth: u32,
    pub seeds: Vec<AskSeed>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
    pub no_match: bool,
    pub ambiguity: Option<AmbiguityReport>,
    pub warnings: Vec<String>,
    pub rendered: String,
}

/// Answer a question with a deterministic, token-budgeted subgraph.
pub fn ask(store: &Store, options: &AskOptions) -> Result<AskResult> {
    let question = options.question.trim().to_owned();
    let terms = question_terms(&question);
    let mut warnings = Vec::new();

    if question.is_empty() {
        return Ok(empty_result(options, true, warnings, "empty question"));
    }

    // Explicit seeds bypass scoring; unresolved ones are reported, never
    // guessed.
    if !options.seeds.is_empty() {
        let (seeds, unresolved) = resolve_explicit_seeds(store, &options.seeds)?;
        if !unresolved.is_empty() {
            warnings.push(format!(
                "unresolved explicit seed(s): {}",
                unresolved.join(", ")
            ));
        }
        if seeds.is_empty() {
            return Ok(empty_result(
                options,
                true,
                warnings,
                "no explicit seed resolved",
            ));
        }
        return traverse_and_render(store, options, seeds, warnings);
    }

    let candidates = atlas_store_sqlite::ask_candidates(store, &terms, None, CANDIDATE_LIMIT)?;

    // Refusal: the question is exactly a node label carried by 2+ nodes.
    let exact_name_matches: Vec<&Node> = candidates
        .iter()
        .filter(|node| node.name.eq_ignore_ascii_case(&question))
        .collect();
    if exact_name_matches.len() >= 2 {
        let candidates: Vec<AskSeed> = exact_name_matches
            .iter()
            .take(5)
            .map(|node| AskSeed {
                qualified_name: node.qualified_name.clone(),
                name: node.name.clone(),
                file_path: node.file_path.clone(),
                score: 100.0,
                matched_terms: vec![question.clone()],
            })
            .collect();
        return Ok(AskResult {
            question: question.clone(),
            mode: options.mode,
            depth: options.depth,
            seeds: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            truncated: false,
            no_match: false,
            ambiguity: Some(AmbiguityReport {
                question,
                candidates,
            }),
            warnings,
            rendered: String::new(),
        });
    }

    let scored = score_candidates(&candidates, &terms, &question, options.demote_docs);
    if scored.is_empty() {
        return Ok(empty_result(options, true, warnings, "no lexical match"));
    }

    let near_tie = nearest_runner_up(&scored);
    if let Some((top, runner_up)) = near_tie {
        warnings.push(format!(
            "near-tie: `{}` ({:.2}) and `{}` ({:.2}) are within 10%",
            top.node.name, top.score, runner_up.node.name, runner_up.score
        ));
    }

    let seeds = select_seeds(&scored, &terms);
    if seeds.is_empty() {
        return Ok(empty_result(options, true, warnings, "no seed selected"));
    }

    traverse_and_render(store, options, seeds, warnings)
}

fn empty_result(
    options: &AskOptions,
    no_match: bool,
    warnings: Vec<String>,
    reason: &str,
) -> AskResult {
    let mut warnings = warnings;
    warnings.push(format!("no match: {reason}"));
    AskResult {
        question: options.question.trim().to_owned(),
        mode: options.mode,
        depth: options.depth,
        seeds: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        truncated: false,
        no_match,
        ambiguity: None,
        warnings,
        rendered: format!("No graph match for: {}\n", options.question.trim()),
    }
}

fn default_edge_kinds() -> Vec<EdgeKind> {
    vec![
        EdgeKind::Calls,
        EdgeKind::References,
        EdgeKind::Imports,
        EdgeKind::Contains,
        EdgeKind::Implements,
        EdgeKind::Extends,
        EdgeKind::Tests,
    ]
}

const RELATIONAL_WORDS: &[&str] = &[
    "calls",
    "call",
    "uses",
    "use",
    "imports",
    "import",
    "references",
    "reference",
    "implements",
    "extends",
    "tests",
    "test",
];

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "how", "does", "do", "is", "are", "was", "were", "where", "what", "when",
    "why", "which", "who", "whom", "to", "of", "in", "on", "for", "and", "or", "with", "from",
    "by", "at", "it", "this", "that", "these", "those", "can", "i", "we", "you", "me", "my", "our",
    "your", "his", "her", "its", "their", "there", "here", "be", "been", "being", "will", "would",
    "should", "could", "into", "about", "across", "over", "under", "between",
];

fn question_terms(question: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in question.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    let mut normalized: Vec<String> = terms
        .into_iter()
        .map(|term| term.to_ascii_lowercase())
        .filter(|term| term.len() >= 2 && !STOPWORDS.contains(&term.as_str()))
        .collect();
    normalized.sort();
    normalized.dedup();
    normalized
}

#[derive(Debug, Clone)]
struct ScoredCandidate {
    node: Node,
    score: f64,
    matched_terms: Vec<String>,
}

fn score_candidates(
    candidates: &[Node],
    terms: &[String],
    question: &str,
    demote_docs: bool,
) -> Vec<ScoredCandidate> {
    if terms.is_empty() || candidates.is_empty() {
        return Vec::new();
    }
    let document_frequency: BTreeMap<&str, usize> = terms
        .iter()
        .map(|term| {
            let count = candidates
                .iter()
                .filter(|node| node_matches(node, term) > 0.0)
                .count();
            (term.as_str(), count)
        })
        .collect();
    let candidate_count = candidates.len() as f64;
    let idf: BTreeMap<&str, f64> = document_frequency
        .iter()
        .map(|(term, count)| {
            (
                *term,
                ((candidate_count + 1.0) / (*count as f64 + 1.0)).ln() + 1.0,
            )
        })
        .collect();
    let max_idf = idf.values().copied().fold(1.0_f64, f64::max);
    let question_lower = question.to_ascii_lowercase();
    let question_mentions_docs = question_terms(question).iter().any(|term| {
        matches!(
            term.as_str(),
            "test" | "tests" | "doc" | "docs" | "documentation" | "readme" | "markdown"
        )
    });

    let mut scored = Vec::new();
    for node in candidates {
        let mut sum = 0.0;
        let mut matched_terms = Vec::new();
        for term in terms {
            let tier = node_matches(node, term);
            if tier <= 0.0 {
                continue;
            }
            sum += tier * idf.get(term.as_str()).copied().unwrap_or(1.0);
            matched_terms.push(term.clone());
        }
        if matched_terms.is_empty() {
            continue;
        }
        let coverage = matched_terms.len() as f64 / terms.len() as f64;
        let mut score = sum * coverage * coverage;
        let name_lower = node.name.to_ascii_lowercase();
        let tail = qualified_tail(&node.qualified_name).to_ascii_lowercase();
        if name_lower == question_lower || tail == question_lower {
            score += 100.0 * max_idf;
        }
        if demote_docs && !question_mentions_docs && is_doc_or_test_node(node) {
            score *= 0.3;
        }
        scored.push(ScoredCandidate {
            node: node.clone(),
            score,
            matched_terms,
        });
    }
    scored.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.node.qualified_name.cmp(&right.node.qualified_name))
    });
    scored
}

/// Tier weight for one term against one node. 0.0 means no match.
fn node_matches(node: &Node, term: &str) -> f64 {
    let name = node.name.to_ascii_lowercase();
    let tail = qualified_tail(&node.qualified_name).to_ascii_lowercase();
    if name == term || tail == term {
        return 100.0;
    }
    if name.starts_with(term) || tail.starts_with(term) {
        return 40.0;
    }
    if name.contains(term) || tail.contains(term) {
        return 10.0;
    }
    let path = node.file_path.to_ascii_lowercase();
    if path.split('/').any(|segment| segment == term) {
        return 5.0;
    }
    if path.contains(term) {
        return 5.0;
    }
    if node
        .extra_json
        .to_string()
        .to_ascii_lowercase()
        .contains(term)
    {
        return 5.0;
    }
    0.0
}

fn qualified_tail(qualified_name: &str) -> &str {
    qualified_name
        .rsplit_once("::")
        .map(|(_, tail)| tail)
        .unwrap_or(qualified_name)
}

fn is_doc_or_test_node(node: &Node) -> bool {
    if node.is_test || node.kind == NodeKind::Test {
        return true;
    }
    let path = node.file_path.to_ascii_lowercase();
    let doc_suffix = [".md", ".mdx", ".rst", ".adoc", ".txt"]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    doc_suffix
        || path.starts_with("docs/")
        || path.contains("/docs/")
        || path.starts_with("wiki/")
        || path.contains("/wiki/")
}

fn nearest_runner_up(scored: &[ScoredCandidate]) -> Option<(&ScoredCandidate, &ScoredCandidate)> {
    if scored.len() < 2 {
        return None;
    }
    let top = &scored[0];
    let runner_up = &scored[1];
    if top.score <= 0.0 {
        return None;
    }
    if (top.score - runner_up.score) / top.score < 0.10 {
        Some((top, runner_up))
    } else {
        None
    }
}

fn select_seeds(scored: &[ScoredCandidate], terms: &[String]) -> Vec<AskSeed> {
    let mut seeds: Vec<AskSeed> = Vec::new();
    let mut labels: BTreeSet<String> = BTreeSet::new();
    let best = scored[0].score;
    for candidate in scored {
        if seeds.len() >= TOP_SEED_LIMIT {
            break;
        }
        if !seeds.is_empty() && candidate.score < best * SEED_GAP_RATIO {
            break;
        }
        let label = candidate.node.name.to_ascii_lowercase();
        if !labels.insert(label) {
            continue;
        }
        seeds.push(seed_from(candidate));
    }

    // Every query term with any match contributes one guarantee seed.
    for term in terms {
        if RELATIONAL_WORDS.contains(&term.as_str()) {
            continue;
        }
        if let Some(candidate) = scored.iter().find(|candidate| {
            candidate
                .matched_terms
                .iter()
                .any(|match_term| match_term == term)
        }) {
            let label = candidate.node.name.to_ascii_lowercase();
            if labels.insert(label) && seeds.len() < MAX_SEEDS {
                seeds.push(seed_from(candidate));
            }
        }
    }
    seeds
}

fn seed_from(candidate: &ScoredCandidate) -> AskSeed {
    AskSeed {
        qualified_name: candidate.node.qualified_name.clone(),
        name: candidate.node.name.clone(),
        file_path: candidate.node.file_path.clone(),
        score: candidate.score,
        matched_terms: candidate.matched_terms.clone(),
    }
}

fn resolve_explicit_seeds(store: &Store, inputs: &[String]) -> Result<(Vec<AskSeed>, Vec<String>)> {
    let mut seeds = Vec::new();
    let mut unresolved = Vec::new();
    let mut seen = BTreeSet::new();
    for input in inputs {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut matched: Vec<Node> = Vec::new();
        if let Some(node) = store.node_by_qname(trimmed)? {
            matched.push(node);
        }
        if matched.is_empty() {
            matched = store.nodes_by_name(trimmed, 10)?;
        }
        if matched.is_empty() {
            matched = store.nodes_by_file(trimmed)?;
        }
        if matched.is_empty() {
            unresolved.push(trimmed.to_owned());
            continue;
        }
        for node in matched {
            if !seen.insert(node.qualified_name.clone()) {
                continue;
            }
            seeds.push(AskSeed {
                qualified_name: node.qualified_name.clone(),
                name: node.name.clone(),
                file_path: node.file_path.clone(),
                score: 0.0,
                matched_terms: Vec::new(),
            });
        }
    }
    Ok((seeds, unresolved))
}

fn traverse_and_render(
    store: &Store,
    options: &AskOptions,
    seeds: Vec<AskSeed>,
    warnings: Vec<String>,
) -> Result<AskResult> {
    let max_nodes = (options.token_budget / 40).clamp(20, 200);
    let max_edges = max_nodes.saturating_mul(4).max(40);
    let seed_qns: Vec<String> = seeds
        .iter()
        .map(|seed| seed.qualified_name.clone())
        .collect();
    let seed_nodes =
        store.nodes_by_qualified_names(&seed_qns.iter().map(String::as_str).collect::<Vec<_>>())?;
    let mut nodes: BTreeMap<String, Node> = seed_nodes
        .into_iter()
        .map(|node| (node.qualified_name.clone(), node))
        .collect();
    let mut edges: BTreeMap<i64, Edge> = BTreeMap::new();
    let mut truncated = false;

    match options.mode {
        AskMode::Bfs => {
            let mut visited: HashSet<String> = seed_qns.iter().cloned().collect();
            let mut frontier: VecDeque<(String, u32)> =
                seed_qns.iter().cloned().map(|qn| (qn, 0)).collect();
            while let Some((qn, depth)) = frontier.pop_front() {
                if depth >= options.depth || nodes.len() >= max_nodes {
                    truncated |= nodes.len() >= max_nodes;
                    continue;
                }
                let touching = atlas_store_sqlite::edges_touching(
                    store,
                    std::slice::from_ref(&qn),
                    &options.edge_kinds,
                    max_edges,
                )?;
                for edge in touching {
                    let other = other_endpoint(&edge, &qn).to_owned();
                    if !visited.insert(other.clone()) {
                        if edges.len() < max_edges {
                            edges.insert(edge.id, edge);
                        }
                        continue;
                    }
                    let Some(node) = load_node(store, &other)? else {
                        continue;
                    };
                    if nodes.len() >= max_nodes {
                        truncated = true;
                        break;
                    }
                    nodes.insert(node.qualified_name.clone(), node);
                    if edges.len() < max_edges {
                        edges.insert(edge.id, edge);
                    } else {
                        truncated = true;
                    }
                    frontier.push_back((other, depth + 1));
                }
            }
        }
        AskMode::Dfs => {
            let mut visited: HashSet<String> = HashSet::new();
            let mut stack: Vec<(String, u32)> =
                seed_qns.iter().rev().map(|qn| (qn.clone(), 0)).collect();
            while let Some((qn, depth)) = stack.pop() {
                if !visited.insert(qn.clone()) {
                    continue;
                }
                if depth >= options.depth || nodes.len() >= max_nodes {
                    truncated |= nodes.len() >= max_nodes;
                    continue;
                }
                let touching = atlas_store_sqlite::edges_touching(
                    store,
                    std::slice::from_ref(&qn),
                    &options.edge_kinds,
                    max_edges,
                )?;
                let mut next = Vec::new();
                for edge in touching.into_iter().rev() {
                    let other = other_endpoint(&edge, &qn).to_owned();
                    if visited.contains(&other) {
                        continue;
                    }
                    if edges.len() < max_edges {
                        edges.insert(edge.id, edge);
                    } else {
                        truncated = true;
                    }
                    next.push((other, depth + 1));
                }
                for (other, next_depth) in next {
                    if nodes.len() >= max_nodes {
                        truncated = true;
                        break;
                    }
                    if !nodes.contains_key(&other)
                        && let Some(node) = load_node(store, &other)?
                    {
                        nodes.insert(node.qualified_name.clone(), node);
                    }
                    stack.push((other, next_depth));
                }
            }
        }
    }

    let node_list: Vec<Node> = nodes.into_values().collect();
    let edge_list: Vec<Edge> = edges.into_values().collect();
    let rendered = render_ask(options, &seeds, &node_list, &edge_list, truncated);

    Ok(AskResult {
        question: options.question.trim().to_owned(),
        mode: options.mode,
        depth: options.depth,
        seeds,
        nodes: node_list,
        edges: edge_list,
        truncated,
        no_match: false,
        ambiguity: None,
        warnings,
        rendered,
    })
}

fn other_endpoint<'a>(edge: &'a Edge, qn: &str) -> &'a str {
    if edge.source_qn == qn {
        &edge.target_qn
    } else {
        &edge.source_qn
    }
}

fn load_node(store: &Store, qn: &str) -> Result<Option<Node>> {
    Ok(store.node_by_qname(qn)?)
}

#[cfg(test)]
mod tests;
