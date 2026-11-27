//! `atlas ask`: deterministic question → scoped subgraph.
//!
//! Exit codes are scoped to this command: 0 answer, 3 ambiguous refusal,
//! 4 no match. Every other command keeps its existing exit behavior.

use std::str::FromStr;

use anyhow::{Context, Result};
use atlas_core::{EdgeKind, GraphToolRequirement};
use atlas_search::{AskMode, AskOptions, ask};
use atlas_store_sqlite::Store;

use crate::cli::{Cli, Command};

use super::{
    check_graph_readiness, db_path, derive_graph_readiness, derive_graph_readiness_open_failed,
    print_json, readiness_overrides, resolve_repo,
};

/// Exit code returned when the question is exactly 2+ node names.
pub const ASK_EXIT_AMBIGUOUS: u8 = 3;
/// Exit code returned when the question matches nothing.
pub const ASK_EXIT_NO_MATCH: u8 = 4;

pub fn run_ask(cli: &Cli) -> Result<u8> {
    let repo = resolve_repo(cli)?;
    let db_path = db_path(cli, &repo);

    let (question, mode, depth, budget, edge_kinds, seeds, no_doc_demotion) = match &cli.command {
        Command::Ask {
            question,
            mode,
            depth,
            budget,
            edge_kinds,
            seeds,
            no_doc_demotion,
        } => (
            question.clone(),
            mode.clone(),
            *depth,
            *budget,
            edge_kinds.clone(),
            seeds.clone(),
            *no_doc_demotion,
        ),
        _ => unreachable!(),
    };

    let mode = match mode.as_str() {
        "bfs" => AskMode::Bfs,
        "dfs" => AskMode::Dfs,
        other => anyhow::bail!("unknown ask mode: {other} (expected bfs or dfs)"),
    };
    let mut kinds = Vec::new();
    for raw in edge_kinds {
        kinds.push(EdgeKind::from_str(&raw).map_err(anyhow::Error::msg)?);
    }
    let options = AskOptions {
        question,
        mode,
        depth,
        token_budget: budget,
        edge_kinds: if kinds.is_empty() {
            AskOptions::default().edge_kinds
        } else {
            kinds
        },
        seeds,
        demote_docs: !no_doc_demotion,
    };

    let store = match Store::open(&db_path) {
        Ok(store) => store,
        Err(error) => {
            let readiness = derive_graph_readiness_open_failed(&repo, &db_path, &error.to_string());
            check_graph_readiness(
                &readiness,
                GraphToolRequirement::Traversal,
                readiness_overrides(false, false),
                "ask",
                cli,
            )?;
            return Err(error).with_context(|| format!("cannot open database at {db_path}"));
        }
    };
    let readiness = derive_graph_readiness(&store, &repo, &db_path);
    if let Some(warning) = check_graph_readiness(
        &readiness,
        GraphToolRequirement::Traversal,
        readiness_overrides(false, false),
        "ask",
        cli,
    )? {
        eprintln!("Warning: {warning}");
    }

    let query_started = std::time::Instant::now();
    let result = ask(&store, &options).context("ask failed")?;
    let query_config =
        atlas_engine::Config::load(&atlas_engine::paths::atlas_dir(&repo)).unwrap_or_default();
    let seed_names: Vec<String> = result
        .seeds
        .iter()
        .map(|seed| seed.qualified_name.clone())
        .collect();
    atlas_engine::query_log::record(
        &query_config,
        &atlas_engine::query_log::QueryLogEntry {
            ts: atlas_core::format_rfc3339(atlas_core::now_utc()),
            kind: "ask",
            question: &options.question,
            seeds: &seed_names,
            nodes_returned: result.nodes.len(),
            duration_ms: query_started.elapsed().as_millis(),
            truncated: result.truncated,
        },
    );
    if cli.json {
        print_json("ask", serde_json::to_value(&result)?)?;
    } else {
        print!("{}", result.rendered);
        if let Some(ambiguity) = &result.ambiguity {
            eprintln!(
                "Ambiguous question `{}`; candidates:\n{}",
                ambiguity.question,
                ambiguity
                    .candidates
                    .iter()
                    .map(|candidate| format!("  {}", candidate.qualified_name))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }

    if result.ambiguity.is_some() {
        return Ok(ASK_EXIT_AMBIGUOUS);
    }
    if result.no_match {
        return Ok(ASK_EXIT_NO_MATCH);
    }
    Ok(0)
}
