//! Per-tool parity fixture arguments for registry dispatch tests.
//!
//! Split out of `registry.rs` so the registry test file stays well under the
//! 1,000-line module limit; the dispatch test that consumes it lives in
//! `registry.rs`.

use serde_json::{Value, json};

pub(super) fn parity_args(
    tool_name: &str,
    source_id: &str,
    repo_root: &str,
    memory_ids: (&str, &str),
) -> Value {
    match tool_name {
        "list_graph_stats" => json!({}),
        "tool_list" => json!({}),
        "tool_search" => json!({ "query": "query" }),
        "tool_help" => json!({ "name": "query_graph" }),
        "man" => json!({ "namespace": "mcp", "tool_name": "query_graph" }),
        "query_graph" => json!({
            "text": "compute",
            "exact_dir": "src",
            "exclude_subpaths": ["src/generated"],
            "output_format": "json"
        }),
        "ask_graph" => json!({
            "question": "compute",
            "mode": "bfs",
            "output_format": "json"
        }),
        "batch_query_graph" => json!({
            "items": [{ "text": "compute" }, { "text": "handle_request" }],
            "output_format": "json"
        }),
        "get_impact_radius" => {
            json!({ "change_source": { "kind": "files", "files": ["src/service.rs"] }, "output_format": "json" })
        }
        "get_review_context" => {
            json!({ "change_source": { "kind": "files", "files": ["src/service.rs"] }, "exact_dir": "src", "exclude_subpaths": ["src/generated"], "output_format": "json" })
        }
        "detect_changes" => {
            json!({ "change_source": { "kind": "working_tree" }, "output_format": "json" })
        }
        "build_graph" => json!({ "output_format": "json" }),
        "embed_chunks" => json!({ "dry_run": true, "output_format": "json" }),
        "update_graph" => {
            json!({ "change_source": { "kind": "files", "files": ["src/service.rs"] }, "output_format": "json" })
        }
        "postprocess_graph" => {
            json!({ "changed_only": true, "stage": "flows", "dry_run": true, "output_format": "json" })
        }
        "traverse_graph" => {
            json!({ "from_qn": "src/service.rs::fn::compute", "output_format": "json" })
        }
        "trace_calls" => {
            json!({ "from": "src/service.rs::fn::compute", "direction": "down", "output_format": "json" })
        }
        "get_minimal_context" => {
            json!({ "change_source": { "kind": "working_tree" }, "output_format": "json" })
        }
        "explain_change" => {
            json!({ "change_source": { "kind": "files", "files": ["src/service.rs"] }, "output_format": "json" })
        }
        "get_context" => {
            json!({ "target": { "kind": "query", "query": "compute" }, "exact_dir": "src", "exclude_subpaths": ["src/generated"], "output_format": "json" })
        }
        "analyze_architecture" => json!({ "output_format": "json" }),
        "analyze_metrics" => json!({ "output_format": "json" }),
        "assess_risk" => {
            json!({ "symbol": "src/service.rs::fn::compute", "output_format": "json" })
        }
        "analyze_patterns" => json!({ "output_format": "json" }),
        "find_large_functions" => {
            json!({ "threshold": 2, "mode": "large", "output_format": "json" })
        }
        "find_complex_functions" => {
            json!({ "complexity_threshold": 1, "output_format": "json" })
        }
        "find_similar_functions" => {
            json!({ "symbol": "compute", "output_format": "json" })
        }
        "find_duplicates" => json!({ "output_format": "json" }),
        "infer_modules" => json!({ "output_format": "json" }),
        "label_components" => json!({ "output_format": "json" }),
        "get_session_status" => json!({ "output_format": "json" }),
        "compact_session" => json!({ "output_format": "json" }),
        "resume_session" => json!({ "mark_consumed": false, "output_format": "json" }),
        "record_session_event" => {
            json!({ "event": "user-prompt", "payload": { "prompt": "parity" }, "output_format": "json" })
        }
        "wake_up" => json!({ "output_format": "json" }),
        "search_saved_context" => json!({ "query": "parity-seed", "output_format": "json" }),
        "search_decisions" => json!({ "query": "parity-seed", "output_format": "json" }),
        "read_saved_context" => json!({ "source_id": source_id, "output_format": "json" }),
        "repo_registry" => json!({ "output_format": "json" }),
        "save_context_artifact" => json!({
            "content": "parity preview payload".repeat(40),
            "label": "parity-save",
            "output_format": "json"
        }),
        "get_context_stats" => json!({ "output_format": "json" }),
        "purge_saved_context" => json!({ "keep_days": 365, "output_format": "json" }),
        "cross_session_search" => json!({ "query": "parity-seed", "output_format": "json" }),
        "get_global_memory" => json!({ "limit": 5, "output_format": "json" }),
        "memory_store" => json!({ "text": "parity memory body", "output_format": "json" }),
        "memory_ops" => json!({ "memory_id": "missing-memory", "output_format": "json" }),
        "memory_link" => json!({
            "memory_id": memory_ids.0,
            "target_id": memory_ids.1,
            "relation": "refines",
            "output_format": "json"
        }),
        "memory_recall" => json!({ "query": "parity", "output_format": "json" }),
        "memoir_create" => json!({
            "name": "parity-created-graph",
            "description": "parity graph",
            "output_format": "json"
        }),
        "memoir_add_concept" => json!({
            "graph": "parity-graph",
            "name": "parity-concept",
            "description": "parity concept",
            "output_format": "json"
        }),
        "memoir_link" => json!({
            "graph": "parity-graph",
            "source": "parity-concept",
            "target": "parity-concept-2",
            "relation": "depends_on",
            "create_missing": true,
            "output_format": "json"
        }),
        "memoir_inspect" => json!({
            "graph": "parity-graph",
            "concept": "parity-concept",
            "output_format": "json"
        }),
        "memoir_delete" => json!({
            "graph": "parity-graph",
            "dry_run": true,
            "output_format": "json"
        }),
        "experience_inspect" => json!({
            "uri": "atlas://repo/parity/file/src%2Flib.rs",
            "output_format": "json"
        }),
        "overview_export" => json!({
            "scope": "files",
            "limit": 1,
            "output_format": "json"
        }),
        "overview_ingest" => json!({
            "analysis": {
                "schema_version": 1,
                "subject": {
                    "kind": "project",
                    "repo_root": repo_root,
                    "commit_sha": "no-head"
                },
                "title": "Parity project overview",
                "summary": "parity overview summary",
                "description": "parity overview body",
                "confidence": 0.5
            },
            "output_format": "json"
        }),
        "overview_search" => json!({
            "query": "parity overview",
            "output_format": "json"
        }),
        "overview_show" => json!({
            "subject": "src/service.rs",
            "output_format": "json"
        }),
        "overview_refresh_plan" => json!({
            "apply": false,
            "output_format": "json"
        }),
        "feedback_record" => json!({
            "predicted": "parity dead",
            "actual": "parity alive",
            "analysis_kind": "dead_code",
            "output_format": "json"
        }),
        "symbol_neighbors" => {
            json!({ "qname": "src/service.rs::fn::compute", "output_format": "json" })
        }
        "cross_file_links" => json!({ "file": "src/service.rs", "output_format": "json" }),
        "concept_clusters" => json!({ "files": ["src/service.rs"], "output_format": "json" }),
        "search_files" => json!({ "pattern": "*.rs", "output_format": "json" }),
        "search_content" => json!({
            "query": "compute",
            "exact_dir": "src",
            "exclude_subpaths": ["src/generated"],
            "output_format": "json"
        }),
        "read_file_excerpt" => {
            json!({ "file": "src/service.rs", "selector": { "kind": "range", "start_line": 1, "end_line": 3 }, "output_format": "json" })
        }
        "get_docs_section" => {
            json!({ "file": "README.md", "selector": { "kind": "heading", "heading": "document.overview" }, "output_format": "json" })
        }
        "read_file_around_match" => {
            json!({ "file": "src/service.rs", "query": "compute", "output_format": "json" })
        }
        "search_templates" => json!({ "kind": "html", "output_format": "json" }),
        "search_text_assets" => json!({ "kind": "config", "output_format": "json" }),
        "broker_status" => json!({ "output_format": "json" }),
        "get_metrics" => json!({ "output_format": "json" }),
        "status" => json!({ "output_format": "json" }),
        "doctor" => json!({ "output_format": "json" }),
        "db_check" => json!({ "output_format": "json" }),
        "debug_graph" => json!({ "output_format": "json" }),
        "explain_query" => json!({ "text": "compute", "output_format": "json" }),
        "resolve_symbol" => json!({ "name": "compute", "output_format": "json" }),
        "list_symbols" => json!({
            "kind": "function",
            "limit": 5,
            "exact_dir": "src",
            "exclude_subpaths": ["src/generated"],
            "output_format": "json"
        }),
        "list_communities" => json!({ "output_format": "json" }),
        "list_flows" => json!({ "output_format": "json" }),
        "analyze_safety" => {
            json!({ "symbol": "src/service.rs::fn::compute", "output_format": "json" })
        }
        "analyze_remove" => {
            json!({ "symbols": ["src/service.rs::fn::compute"], "output_format": "json" })
        }
        "analyze_dead_code" => json!({ "summary": true, "output_format": "json" }),
        "analyze_dependency" => {
            json!({ "symbol": "src/service.rs::fn::compute", "output_format": "json" })
        }
        other => panic!("missing parity args for tool {other}"),
    }
}
