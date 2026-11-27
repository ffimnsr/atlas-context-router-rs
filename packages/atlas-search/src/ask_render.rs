//! Token-budgeted text renderer for `ask`.
//!
//! Seeds render first so they survive truncation. The renderer is deterministic
//! for the same result and never emits wall-clock or hash-seed dependent text.

use std::collections::BTreeSet;

use atlas_core::{Edge, Node, provenance_label};

use crate::ask::{AskOptions, AskResult, AskSeed};

/// Render a token-budgeted text subgraph.
///
/// The budget is applied as an approximate `budget * 4` character cap; seed
/// lines are always emitted even when they exceed the cap.
pub fn render_ask(
    options: &AskOptions,
    seeds: &[AskSeed],
    nodes: &[Node],
    edges: &[Edge],
    truncated: bool,
) -> String {
    let char_budget = options.token_budget.max(200).saturating_mul(4);
    let mut out = String::new();
    out.push_str(&format!("Question: {}\n", options.question.trim()));
    out.push_str(&format!(
        "Traversal: {} depth={} edge_kinds={}\n",
        options.mode.as_str(),
        options.depth,
        options
            .edge_kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(",")
    ));
    out.push_str(&format!(
        "Seeds: {}\n",
        seeds
            .iter()
            .map(|seed| format!("{} ({:.1})", seed.name, seed.score))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push_str(&format!(
        "Nodes: {}  Edges: {}\n\n",
        nodes.len(),
        edges.len()
    ));

    let mut emitted_nodes = BTreeSet::new();

    for seed in seeds {
        if let Some(node) = nodes
            .iter()
            .find(|node| node.qualified_name == seed.qualified_name)
        {
            emitted_nodes.insert(node.qualified_name.as_str());
            out.push_str(&node_line(node, Some(seed.score)));
        }
    }

    let mut text_truncated = false;
    for node in nodes {
        if emitted_nodes.contains(node.qualified_name.as_str()) {
            continue;
        }
        let line = node_line(node, None);
        if out.len() + line.len() > char_budget {
            text_truncated = true;
            break;
        }
        out.push_str(&line);
    }

    out.push('\n');
    for edge in edges {
        let line = format!(
            "{} -[{}:{}:{:.2}]-> {}\n",
            edge.source_qn,
            edge.kind.as_str(),
            provenance_label(edge.confidence, edge.confidence_tier.as_deref()).as_str(),
            edge.confidence,
            edge.target_qn
        );
        if out.len() + line.len() > char_budget {
            text_truncated = true;
            break;
        }
        out.push_str(&line);
    }

    if truncated || text_truncated {
        out.push_str("\n[truncated: raise --budget or narrow the question]\n");
    }
    out
}

fn node_line(node: &Node, score: Option<f64>) -> String {
    let seed_marker = if score.is_some() { "[seed] " } else { "" };
    let score = score
        .map(|score| format!(" score={score:.1}"))
        .unwrap_or_default();
    format!(
        "{seed_marker}{} {} [{}] {}:{}{score}\n",
        node.kind.as_str(),
        node.name,
        node.qualified_name,
        node.file_path,
        node.line_start
    )
}

/// Convenience wrapper used by surfaces that hold a finished result.
pub fn render_result(options: &AskOptions, result: &AskResult) -> String {
    render_ask(
        options,
        &result.seeds,
        &result.nodes,
        &result.edges,
        result.truncated,
    )
}
