//! `ask_graph` MCP tool: deterministic natural-language subgraph.

use std::str::FromStr;

use anyhow::{Context, Result};
use atlas_core::{EdgeKind, provenance_label};
use atlas_search::{AskMode, AskOptions, AskResult, ask};
use serde_json::{Map, Value, json};

use crate::tool_result::{
    ToolErrorCode, ToolErrorPayload, ToolSuccessEnvelope, normalized_tool_result_value,
    tool_execution_error_value,
};

use super::shared::{open_store, str_arg, string_array_arg, u64_arg};

/// Feed successful ask seed→hit pairs into the session experience ledger.
/// Best-effort: a missing session store must never fail the query.
fn record_ask_experience(repo_root: &str, db_path: &str, question: &str, result: &AskResult) {
    use std::collections::HashSet;

    let Some(source_seed) = result.seeds.first() else {
        return;
    };
    let session_db = atlas_adapters::derive_session_db_path(db_path);
    let Ok(mut session) = atlas_session::SessionStore::open(&session_db) else {
        return;
    };
    let repo_id = atlas_repo::stable_repo_id(camino::Utf8Path::new(repo_root));
    let commit = atlas_repo::head_ref(camino::Utf8Path::new(repo_root)).unwrap_or_default();
    let seed_set: HashSet<&str> = result
        .seeds
        .iter()
        .map(|seed| seed.qualified_name.as_str())
        .collect();
    let source_uri = format!(
        "atlas://repo/{repo_id}/symbol/{}",
        source_seed.qualified_name
    );
    let mut recorded = 0usize;
    for node in result
        .nodes
        .iter()
        .filter(|node| !seed_set.contains(node.qualified_name.as_str()))
        .take(3)
    {
        let target_uri = format!("atlas://repo/{repo_id}/symbol/{}", node.qualified_name);
        let edge = atlas_session::NewExperienceEdge {
            repo_root: repo_root.to_owned(),
            source_uri: source_uri.clone(),
            target_uri,
            query_text: question.to_owned(),
            trace_summary: "ask seed -> hit".to_owned(),
            commit_sha: commit.clone(),
            source_file_hash: None,
            target_file_hash: None,
            confidence: source_seed.score.clamp(0.0, 1.0),
            query_embedding: None,
        };
        if session.record_experience_edge(&edge).is_ok() {
            recorded += 1;
            if recorded >= 3 {
                break;
            }
        }
    }
}

pub(crate) fn tool_ask_graph(
    args: Option<&serde_json::Value>,
    repo_root: &str,
    db_path: &str,
    output_format: crate::output::OutputFormat,
) -> Result<Value> {
    let question = str_arg(args, "question")?.unwrap_or_default();
    if question.trim().is_empty() {
        let payload = ToolErrorPayload::new(
            ToolErrorCode::InvalidInput,
            "missing required argument: question",
        )
        .with_tool("ask_graph")
        .with_retry_guidance(
            "Pass a short natural-language question, e.g. 'how does build persist edges'.",
        );
        return tool_execution_error_value(output_format, &payload);
    }
    let mode = match str_arg(args, "mode")? {
        None | Some("bfs") => AskMode::Bfs,
        Some("dfs") => AskMode::Dfs,
        Some(other) => {
            let payload = ToolErrorPayload::new(
                ToolErrorCode::InvalidInput,
                format!("unknown ask mode: {other}"),
            )
            .with_tool("ask_graph")
            .with_retry_guidance("Use mode=bfs (default) or mode=dfs.");
            return tool_execution_error_value(output_format, &payload);
        }
    };
    let mut edge_kinds = Vec::new();
    for raw in string_array_arg(args, "edge_kinds")? {
        match EdgeKind::from_str(&raw) {
            Ok(kind) => edge_kinds.push(kind),
            Err(error) => {
                let payload = ToolErrorPayload::new(ToolErrorCode::InvalidInput, error)
                    .with_tool("ask_graph")
                    .with_retry_guidance(
                        "Use edge kinds: calls, imports, contains, defines, implements, extends, tests, references, tested_by.",
                    );
                return tool_execution_error_value(output_format, &payload);
            }
        }
    }
    let options = AskOptions {
        question: question.trim().to_owned(),
        mode,
        depth: u64_arg(args, "depth").unwrap_or(3).clamp(1, 6) as u32,
        token_budget: u64_arg(args, "budget").unwrap_or(2000).clamp(200, 20_000) as usize,
        edge_kinds: if edge_kinds.is_empty() {
            AskOptions::default().edge_kinds
        } else {
            edge_kinds
        },
        seeds: string_array_arg(args, "seeds")?,
        demote_docs: !args
            .and_then(|value| value.get("no_doc_demotion"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };

    let store = open_store(db_path)?;
    let result = ask(&store, &options).context("ask failed")?;
    let config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(repo_root)).unwrap_or_default();
    let seed_names: Vec<String> = result
        .seeds
        .iter()
        .map(|seed| seed.qualified_name.clone())
        .collect();
    atlas_engine::query_log::record(
        &config,
        &atlas_engine::query_log::QueryLogEntry {
            ts: atlas_core::format_rfc3339(atlas_core::now_utc()),
            kind: "ask",
            question: &options.question,
            seeds: &seed_names,
            nodes_returned: result.nodes.len(),
            duration_ms: 0,
            truncated: result.truncated,
        },
    );
    record_ask_experience(repo_root, db_path, &options.question, &result);

    let seeds: Vec<Value> = result
        .seeds
        .iter()
        .map(|seed| {
            json!({
                "qualified_name": seed.qualified_name,
                "name": seed.name,
                "file": seed.file_path,
                "score": seed.score,
                "matched_terms": seed.matched_terms,
            })
        })
        .collect();
    let nodes: Vec<Value> = result
        .nodes
        .iter()
        .map(|node| {
            json!({
                "qualified_name": node.qualified_name,
                "name": node.name,
                "kind": node.kind.as_str(),
                "language": node.language,
                "file": node.file_path,
                "line_start": node.line_start,
                "line_end": node.line_end,
                "is_test": node.is_test,
            })
        })
        .collect();
    let edges: Vec<Value> = result
        .edges
        .iter()
        .map(|edge| {
            json!({
                "from": edge.source_qn,
                "to": edge.target_qn,
                "kind": edge.kind.as_str(),
                "file": edge.file_path,
                "line": edge.line,
                "confidence": edge.confidence,
                "confidence_tier": edge.confidence_tier,
                "provenance": provenance_label(edge.confidence, edge.confidence_tier.as_deref()).as_str(),
                "evidence": atlas_core::edge_evidence(edge),
            })
        })
        .collect();
    let ambiguity = result.ambiguity.as_ref().map(|ambiguity| {
        json!({
            "question": ambiguity.question,
            "candidates": ambiguity
                .candidates
                .iter()
                .map(|candidate| json!({
                    "qualified_name": candidate.qualified_name,
                    "name": candidate.name,
                    "file": candidate.file_path,
                }))
                .collect::<Vec<_>>(),
        })
    });

    let mut payload = Map::new();
    payload.insert("tool".to_owned(), json!("ask_graph"));
    payload.insert("question".to_owned(), json!(result.question));
    payload.insert("mode".to_owned(), json!(result.mode.as_str()));
    payload.insert("depth".to_owned(), json!(result.depth));
    payload.insert("seeds".to_owned(), Value::Array(seeds));
    payload.insert("nodes".to_owned(), Value::Array(nodes));
    payload.insert("edges".to_owned(), Value::Array(edges));
    payload.insert("rendered".to_owned(), json!(result.rendered));
    payload.insert("truncated".to_owned(), json!(result.truncated));
    payload.insert("no_match".to_owned(), json!(result.no_match));
    payload.insert("ambiguity".to_owned(), ambiguity.unwrap_or(Value::Null));
    payload.insert(
        "summary".to_owned(),
        json!({
            "seed_count": result.seeds.len(),
            "node_count": result.nodes.len(),
            "edge_count": result.edges.len(),
            "truncated": result.truncated,
            "no_match": result.no_match,
            "ambiguous": result.ambiguity.is_some(),
        }),
    );
    payload.insert("warnings".to_owned(), json!(result.warnings));

    let envelope = ToolSuccessEnvelope::new("ask_graph", Value::Object(payload)).with_truncation(
        result.truncated,
        result.truncated.then_some(
            "ask subgraph capped by depth or token budget; narrow the question or raise budget",
        ),
    );
    normalized_tool_result_value(&envelope, output_format)
}
