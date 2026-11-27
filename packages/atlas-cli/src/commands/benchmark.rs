//! Offline retrieval benchmark: raw file reads vs bounded `atlas context`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use anyhow::{Context, Result};
use atlas_core::is_structural_node;
use atlas_core::model::{ContextIntent, ContextRequest, ContextTarget};
use atlas_review::ContextEngine;
use atlas_store_sqlite::Store;
use atlas_token_count::TokenCounter;

use crate::cli::{Cli, Command};

use super::{db_path, print_json, resolve_repo};

const MAX_DEFAULT_QUERIES: usize = 10;

struct QueryRow {
    query: String,
    nodes_returned: usize,
    raw_files: usize,
    raw_bytes: usize,
    raw_tokens: usize,
    context_bytes: usize,
    context_tokens: usize,
    duration_ms: u128,
}

/// Run `atlas benchmark`: compare raw source reads against context payloads.
pub fn run_benchmark(cli: &Cli) -> Result<()> {
    let repo = resolve_repo(cli)?;
    let db_path = db_path(cli, &repo);
    let (limit, explicit_queries) = match &cli.command {
        Command::Benchmark { limit, queries } => (*limit, queries.clone()),
        _ => (MAX_DEFAULT_QUERIES, Vec::new()),
    };
    let store =
        Store::open(&db_path).with_context(|| format!("cannot open atlas store at {db_path}"))?;
    let counter = TokenCounter::heuristic(4).context("cannot build token counter")?;

    let queries = if explicit_queries.is_empty() {
        default_queries(&store, limit.max(1))?
    } else {
        explicit_queries.into_iter().take(limit.max(1)).collect()
    };

    let mut rows = Vec::new();
    for query in queries {
        let started = Instant::now();
        let request = ContextRequest {
            intent: ContextIntent::Symbol,
            target: ContextTarget::QualifiedName {
                qname: query.clone(),
            },
            ..ContextRequest::default()
        };
        let result = ContextEngine::new(&store)
            .build(&request)
            .with_context(|| format!("context build failed for '{query}'"))?;
        let duration_ms = started.elapsed().as_millis();
        let payload = serde_json::to_vec(&result).context("cannot serialize context payload")?;
        let context_tokens = counter
            .count_json_bytes(&payload)
            .map(|count| count.tokens)
            .unwrap_or_default();

        let mut files: BTreeSet<String> = result
            .nodes
            .iter()
            .map(|node| node.node.file_path.clone())
            .collect();
        files.extend(result.files.iter().map(|file| file.path.clone()));
        let mut raw_bytes = 0usize;
        let mut raw_tokens = 0usize;
        for file in &files {
            let Ok(content) = std::fs::read_to_string(std::path::Path::new(&repo).join(file))
            else {
                continue;
            };
            raw_bytes += content.len();
            raw_tokens += counter
                .count_text(&content)
                .map(|count| count.tokens)
                .unwrap_or_default();
        }

        rows.push(QueryRow {
            query,
            nodes_returned: result.nodes.len(),
            raw_files: files.len(),
            raw_bytes,
            raw_tokens,
            context_bytes: payload.len(),
            context_tokens,
            duration_ms,
        });
    }

    let raw_tokens: usize = rows.iter().map(|row| row.raw_tokens).sum();
    let context_tokens: usize = rows.iter().map(|row| row.context_tokens).sum();
    let reduction = if raw_tokens == 0 {
        0.0
    } else {
        (1.0 - context_tokens as f64 / raw_tokens as f64) * 100.0
    };

    if cli.json {
        print_json(
            "benchmark",
            serde_json::json!({
                "repo": repo,
                "method": "heuristic bytes/4 token estimate; no network",
                "queries": rows.iter().map(|row| serde_json::json!({
                    "query": row.query,
                    "nodes_returned": row.nodes_returned,
                    "raw_files": row.raw_files,
                    "raw_bytes": row.raw_bytes,
                    "raw_tokens": row.raw_tokens,
                    "context_bytes": row.context_bytes,
                    "context_tokens": row.context_tokens,
                    "duration_ms": row.duration_ms,
                })).collect::<Vec<_>>(),
                "summary": {
                    "query_count": rows.len(),
                    "raw_tokens": raw_tokens,
                    "context_tokens": context_tokens,
                    "token_reduction_percent": (reduction * 100.0).round() / 100.0,
                    "total_duration_ms": rows.iter().map(|row| row.duration_ms).sum::<u128>(),
                },
            }),
        )?;
        return Ok(());
    }

    println!(
        "{:<44} {:>6} {:>6} {:>10} {:>10} {:>8}",
        "query", "nodes", "files", "raw_tok", "ctx_tok", "ms"
    );
    for row in &rows {
        println!(
            "{:<44} {:>6} {:>6} {:>10} {:>10} {:>8}",
            truncate(&row.query, 44),
            row.nodes_returned,
            row.raw_files,
            row.raw_tokens,
            row.context_tokens,
            row.duration_ms
        );
    }
    println!();
    println!(
        "{} query(s): raw {raw_tokens} tok, atlas {context_tokens} tok, reduction {reduction:.1}%",
        rows.len()
    );
    Ok(())
}

fn default_queries(store: &Store, limit: usize) -> Result<Vec<String>> {
    let nodes = store.list_all_nodes().context("cannot list graph nodes")?;
    let edges = store.list_all_edges().context("cannot list graph edges")?;
    let mut degrees: BTreeMap<String, usize> = nodes
        .iter()
        .filter(|node| !is_structural_node(node))
        .map(|node| (node.qualified_name.clone(), 0))
        .collect();
    for edge in &edges {
        if let Some(degree) = degrees.get_mut(&edge.source_qn) {
            *degree += 1;
        }
        if let Some(degree) = degrees.get_mut(&edge.target_qn) {
            *degree += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = degrees.into_iter().collect();
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    Ok(ranked
        .into_iter()
        .take(limit)
        .map(|(qname, _)| qname)
        .collect())
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}
