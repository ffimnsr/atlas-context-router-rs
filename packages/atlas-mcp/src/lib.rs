#![recursion_limit = "512"]
//! Atlas MCP (Model Context Protocol) server.
//!
//! Exposes a JSON-RPC 2.0 / MCP server over stdio and Unix socket transports.
//! The server implements the following MCP tools:
//!
//! | Tool                      | Description                                              |
//! |---------------------------|----------------------------------------------------------|
//! | `list_communities`        | Persisted Louvain communities with member counts         |
//! | `list_flows`              | User-curated named flows with ordered members            |
//! | `list_graph_stats`        | Node/edge counts and language breakdown                  |
//! | `repo_registry`           | Registered repo inventory and federation scope summary   |
//! | `tool_list`               | Compact runtime inventory of visible exported MCP tools  |
//! | `tool_search`             | Search visible exported MCP tools by name/description    |
//! | `tool_help`               | Runtime manual for one visible exported MCP tool         |
//! | `man`                     | Namespace-aware manual alias for exported MCP tools      |
//! | `query_graph`             | FTS5 keyword search, returns compact symbol list only    |
//! | `ask_graph`               | Natural-language question → deterministic subgraph       |
//! | `batch_query_graph`       | Run up to 20 query_graph searches in one round-trip     |
//! | `get_impact_radius`       | Graph traversal from changed files                       |
//! | `get_review_context`      | Review bundle: symbols, neighbors, risk summary          |
//! | `get_context`             | General context engine: symbol, file, review, impact     |
//! | `detect_changes`          | Git diff → changed-file list with per-file node counts   |
//! | `build_graph`             | Full graph build                                         |
//! | `update_graph`            | Incremental graph update                                 |
//! | `embed_chunks`            | Generate/persist vectors for un-embedded chunks          |
//! | `postprocess_graph`       | Explicit derived-analytics refresh after build/update    |
//! | `traverse_graph`          | Reachability walk from qualified name                    |
//! | `trace_calls`             | Directional call-chain trace with path search            |
//! | `get_minimal_context`     | Compact auto-detected review context                     |
//! | `explain_change`          | Advanced impact: risk, change kinds, boundary/test gaps  |
//! | `get_session_status`      | CM7: current session identity and event count            |
//! | `record_session_event`    | Hook-equivalent MCP fallback event capture              |
//! | `wake_up`                 | Bounded session-start recall for hookless agents        |
//! | `analyze_architecture`    | Deterministic architecture report: cycles, layers, coupling |
//! | `analyze_metrics`         | Deterministic metrics report: outliers and hotspots      |
//! | `assess_risk`             | Deterministic risk assessment for one symbol             |
//! | `analyze_patterns`        | Deterministic pattern detection for graph structures     |
//! | `find_large_functions`    | Ranked large/complex function discovery                  |
//! | `find_complex_functions`  | Ranked complex-function discovery                        |
//! | `find_similar_functions`  | Similar callable discovery with score breakdown          |
//! | `find_duplicates`         | Near-duplicate callable detection                        |
//! | `infer_modules`           | Explainable module inference from paths and graph        |
//! | `label_components`        | Rule-based Atlas component labeling                      |
//! | `compact_session`         | CM10: compact event ledger; merge, decay, dedup, promote |
//! | `resume_session`          | CM7: retrieve and consume the resume snapshot            |
//! | `search_saved_context`    | CM7: FTS + trigram search over saved artifacts           |
//! | `search_decisions`        | CM14: search persisted decision memory                   |
//! | `read_saved_context`      | MCP13: full artifact retrieval by source_id with paging  |
//! | `save_context_artifact`   | CM7: index and store a large output                      |
//! | `get_context_stats`       | CM7: storage stats for the current session               |
//! | `purge_saved_context`     | CM7: delete saved artifacts by session or age            |
//! | `cross_session_search`    | CM11: search saved context across all sessions for repo  |
//! | `get_global_memory`       | CM11: frequent symbols/files/workflows; related sessions |
//! | `memory_store`            | ICM-A/VM2: store a memory or apply an EUA patch          |
//! | `memory_ops`              | VM1: typed operator history for one memory row           |
//! | `memory_link`             | Add one directed memory-map link between two memories    |
//! | `memory_recall`           | ICM-A/VM3: two-path recall with score breakdown and hints |
//! | `experience_inspect`      | VR4: query-conditioned experience edge inspection         |
//! | `feedback_record`         | ICM-C: record a correction when a prediction was wrong    |
//! | `memoir_create`           | ICM-F: create a memoir concept graph                     |
//! | `memoir_add_concept`      | ICM-F: add a concept to an existing memoir graph         |
//! | `memoir_link`             | ICM-F: link concepts with a controlled relation type     |
//! | `memoir_inspect`          | ICM-F: bounded inspection with direction and evidence    |
//! | `memoir_delete`           | ICM-F: delete a memoir graph, concepts, and relations    |
//! | `overview_export`         | ICM-G: export bounded overview analysis packets          |
//! | `overview_ingest`         | ICM-G: ingest external overview analysis with validation |
//! | `overview_search`         | ICM-G: search overview memory with FTS and ranking       |
//! | `overview_show`           | ICM-G: show one overview record with ambiguity handling  |
//! | `overview_refresh_plan`   | ICM-G: read-only overview freshness refresh planning     |
//! | `symbol_neighbors`        | Immediate callers, callees, tests, and nearby nodes      |
//! | `cross_file_links`        | Files coupled through shared symbol references           |
//! | `concept_clusters`        | Related file groups around seed files                    |
//! | `search_files`            | File-path discovery by glob pattern outside graph lookup |
//! | `search_content`          | Content search by literal string or regex outside graph  |
//! | `read_file_excerpt`       | Repo-scoped file excerpt reads by line range             |
//! | `get_docs_section`        | Markdown section lookup by heading path/slug or line     |
//! | `read_file_around_match`  | Grouped snippets around one-file literal/regex matches   |
//! | `search_templates`        | Template file discovery by engine kind (HTML, Jinja, …)  |
//! | `search_text_assets`      | SQL, config, env, and prompt file discovery              |
//! | `status`                  | Compact graph health summary with machine-readable state |
//! | `doctor`                  | Full repo health checks: git, config, DB, build, index   |
//! | `db_check`                | SQLite integrity + orphan/dangling edge scan             |
//! | `debug_graph`             | Graph internals: node/edge kinds, top files, anomalies   |
//! | `explain_query`           | Explain how query_graph resolves a given search input    |
//! | `resolve_symbol`          | Resolve symbol name to exact qualified_name with aliases |
//! | `list_symbols`            | Deterministic paginated symbol listing with filters      |
//! | `analyze_safety`          | Refactor-safety score: fan-in, fan-out, test adjacency   |
//! | `analyze_remove`          | Removal-impact analysis with confidence-tiered results   |
//! | `analyze_dead_code`       | Dead-code candidates with certainty tiers and blockers   |
//! | `analyze_dependency`      | Dependency-removal validation: removable verdict and refs |
//! | `broker_status`           | Lightweight broker liveness probe: PID, uptime, version  |
//! | `get_metrics`             | In-process build/parser/query/MCP counters and histograms |
//!
//! MCP prompt templates:
//! - `review_change`: review-flow guidance for changed files
//! - `inspect_symbol`: symbol lookup and usage-exploration guidance
//! - `plan_refactor`: refactor-safety and blast-radius guidance
//! - `resume_prior_session`: continuity and saved-context retrieval guidance

#[cfg(feature = "http-transport")]
pub mod auth;
pub mod cli_tools;
mod completion;
mod context;
mod descriptors;
mod discovery;
mod elicitation;

mod logging;
mod mrtr;
mod output;
pub mod progress;
mod prompts;
mod resources;
pub(crate) mod rmcp_error;
pub(crate) mod rmcp_server;
pub(crate) mod rmcp_types;
mod runtime_context;
mod session_events;
mod session_tools;
pub mod spec;
mod tasks;
#[cfg(test)]
pub(crate) mod test_support;
mod tool_result;
mod tools;
mod transport;
mod wake_up;

pub use session_events::{is_supported_event_name, supported_event_names};

#[cfg(feature = "http-transport")]
pub mod transport_http;

pub use resources::{atlas_uri_grep, atlas_uri_list, atlas_uri_read, atlas_uri_search};
pub use spec::MCP_PROTOCOL_VERSION;
/// Execute one MCP tool through the shared dispatch layer.
///
/// CLI surfaces use this to emit the same `structuredContent` shape as MCP.
#[doc(hidden)]
pub use tools::call as call_tool;
pub use tools::health::mark_server_started;
pub use tools::{
    ToolManualDocument, render_tool_manual_text, tool_list, tool_list_markdown, tool_manual,
};
pub use transport::{
    ServerOptions, run_server, run_server_with_options, run_socket_server_with_options,
};

#[doc(hidden)]
pub mod testing {
    pub use crate::transport::{InteractiveStdioTestSession, run_stdio_jsonrpc_session_for_tests};

    #[cfg(feature = "http-transport")]
    pub use crate::transport_http::{HttpTestHarness, TestHttpResponse};
}

#[cfg(feature = "http-transport")]
pub use auth::ProtectedResourceAuthConfig;
#[cfg(feature = "http-transport")]
pub use transport_http::{run_http_server, run_http_server_with_options};

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    #[test]
    fn crate_docs_list_current_mcp_tools() {
        let documented = include_str!("lib.rs")
            .lines()
            .filter(|line| line.starts_with("//! | `"))
            .filter_map(|line| line.split('`').nth(1))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();

        let exported = crate::tool_list()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();

        assert_eq!(documented, exported);
    }

    #[test]
    fn crate_docs_list_current_mcp_prompts() {
        let documented = include_str!("lib.rs")
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("//! - `"))
            .filter_map(|line| line.split('`').next())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();

        let exported = crate::prompts::prompt_descriptors()
            .into_iter()
            .map(|prompt| prompt.name)
            .collect::<BTreeSet<_>>();

        assert_eq!(documented, exported);
    }
}
