//! Base `tools/list` registry entries for the `graph` tool family.
//!
//! Assembled by `super::base_tool_list_json()`; entry order is
//! irrelevant because descriptors are sorted by name afterwards.

use crate::tools::shared::DEFAULT_OUTPUT_DESCRIPTION;
use serde_json::{Value, json};

/// Base registry entry JSON for the graph tools.
pub(super) fn tools() -> Vec<Value> {
    vec![
        json!({
                "name": "ask_graph",
                "description": "Ask a natural-language question about the repository and get a deterministic, token-budgeted subgraph (seeds, nodes, edges, and rendered text). Lexical scoring plus graph traversal only: no LLM, no embeddings, no network. Use query_graph for exact symbol lookup; use ask_graph when the user gives a phrase or intent instead of an identifier. Refuses with candidates when the question is exactly two or more node names and reports no_match when nothing matches.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string", "description": "Natural-language question about the repository." },
                        "mode": { "type": "string", "description": "Traversal order: bfs (default) or dfs." },
                        "depth": { "type": "integer", "description": "Maximum traversal depth, 1-6 (default 3)." },
                        "budget": { "type": "integer", "description": "Approximate token budget for the rendered answer (default 2000)." },
                        "edge_kinds": { "type": "array", "items": { "type": "string" }, "description": "Edge kinds to traverse (default: calls, references, imports, contains, implements, extends, tests)." },
                        "seeds": { "type": "array", "items": { "type": "string" }, "description": "Explicit seed symbols: qualified name, unique name, or repo-relative file path." },
                        "no_doc_demotion": { "type": "boolean", "description": "Keep docs and test nodes at full score (default false)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["question"]
                }
        }),
        json!({
                "name": "embed_chunks",
                "description": "Generate and persist embeddings for retrieval chunks that do not have a vector yet. Requires `[search.embedding] url` in `.atlas/config.toml`; the default model is the CPU-friendly `all-minilm`. Ollama-style backends auto-download a missing model before embedding; OpenAI-compatible backends require the model to be provisioned already. Set dry_run=true to count pending chunks without calling the provider. After vectors exist, query_graph with hybrid=true (or `[search] hybrid_enabled = true`) fuses lexical and vector results with Reciprocal Rank Fusion.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "Maximum number of chunks to embed in this run (default 1000)." },
                        "dry_run": { "type": "boolean", "description": "Count pending chunks without calling the embedding provider or writing vectors (default false)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
        json!({
                "name": "query_graph",
                "description": "Full-text search the code graph by symbol name, qualified name, or supported intent phrase. Supported `text` grammar: plain identifier (`compute`), exact qualified name (`src/service.rs::fn::compute`), `who calls <symbol>`, `what breaks <symbol>`, and `tests for <symbol>`. Returns stable object `structuredContent` with `query`, `matches`, `summary`, `truncated`, and `warnings`; set include_files=true when file-level hits are also useful. It does not return caller/callee usage edges. Empty `regex` is treated like omitted; truly empty `text`+`regex` requests return a self-correcting retry example instead of a bare validation failure. Natural-language-only descriptions without a concrete identifier are rejected with retry guidance. Follow up with symbol_neighbors, traverse_graph, or get_context when you need relationships.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text":     { "type": "string",  "description": "Query text. Supported grammar: plain identifier ('compute'), exact qualified name ('src/service.rs::fn::compute'), 'who calls <symbol>', 'what breaks <symbol>', or 'tests for <symbol>'. Natural-language-only descriptions without a concrete identifier are rejected." },
                        "kind":     { "type": "string",  "description": "Filter by node kind (e.g. 'function', 'struct')" },
                        "language": { "type": "string",  "description": "Filter by language (e.g. 'rust', 'python')" },
                        "limit":    { "type": "integer", "description": "Maximum results to return (default 20)" },
                        "semantic": { "type": "boolean", "description": "Graph-neighbour expansion on top of FTS: re-ranks initial FTS hits using graph edges (default false). NOT vector/embedding search — still requires FTS to find at least one initial symbol-name hit. If FTS returns nothing (e.g. text was a phrase not a symbol name), semantic expansion also returns nothing. Use regex instead for pattern-based fallback." },
                        "expand":   { "type": "boolean", "description": "Expand results through graph edges after ranking (default false). Subsumed by semantic=true; setting both is redundant." },
                        "expand_hops": { "type": "integer", "description": "Max edge hops when expand=true (default 1)" },
                        "regex":    { "type": "string",  "description": "Regex pattern matched against name and qualified_name via SQL UDF. Empty string is treated like omitted. Three modes: (1) regex-only structural scan when text is empty — filters every node in the DB; (2) text+regex: FTS5 runs first then the UDF post-filters its candidates inside SQLite; (3) invalid pattern returns an error with details. Supports regex crate alternation syntax (e.g. 'handle|HANDLE|Handle_'). Must be valid regex crate syntax." },
                        "subpath":  { "type": "string",  "description": "Restrict results to nodes whose file_path starts with this prefix (e.g. 'src/auth', 'packages/atlas-core'). Filtering happens in SQL before ranking." },
                        "fuzzy":    { "type": "boolean", "description": "Enable fuzzy (edit-distance) typo recovery for near-miss symbol names (default false). Uses relaxed candidate expansion plus stronger code-symbol ranking so close symbol typos outrank weaker docs/config matches." },
                        "hybrid":   { "type": "boolean", "description": "Enable hybrid FTS + vector retrieval with Reciprocal Rank Fusion (default false). Requires search.embedding.url in .atlas/config.toml; falls back to FTS-only when no embedding backend is configured." },
                        "include_files": { "type": "boolean", "description": "Include file nodes in the result set (default false). Leave disabled for symbol-centric search; enable when a file-level hit is useful." },
                        "repo_scope": {
                            "type": "object",
                            "description": "Repo scope object. Use { kind: 'current' }, { kind: 'repo_id', repo_id: '<id>' }, or { kind: 'all' }.",
                            "properties": {
                                "kind": { "type": "string", "description": "Repo scope kind: current, repo_id, or all." },
                                "repo_id": { "type": "string", "description": "Required when kind='repo_id'. Must be registered and enabled." }
                            },
                            "required": ["kind"]
                        },

                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
        json!({
                "name": "batch_query_graph",
                "description": "Run multiple query_graph searches in a single round-trip. Canonical input is top-level `items`: an explicit array of query_graph-shaped objects. Returns stable object `structuredContent` with normalized `items`, per-item `results`, `summary`, and `warnings`. Each item uses same symbol-name FTS as query_graph — pass short exact identifiers, not natural-language phrases. File nodes remain opt-in per item via include_files=true. Max 20 items per call.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "items": {
                            "type": "array",
                            "description": "Array of query objects (1-20). Each object accepts same fields as query_graph: text, kind, language, limit, semantic, expand, expand_hops, regex, subpath, fuzzy, hybrid, include_files.",
                            "maxItems": 20,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "text":        { "type": "string",  "description": "Symbol name or identifier to search (e.g. 'BalancesTab'). Required unless 'regex' is set." },
                                    "kind":        { "type": "string",  "description": "Filter by node kind (e.g. 'function', 'struct')" },
                                    "language":    { "type": "string",  "description": "Filter by language (e.g. 'rust', 'typescript')" },
                                    "limit":       { "type": "integer", "description": "Maximum results for this query (default 20)" },
                                    "semantic":    { "type": "boolean", "description": "Graph-neighbour expansion on top of FTS (default false). Requires FTS to find at least one hit first." },
                                    "expand":      { "type": "boolean", "description": "Expand results through graph edges after ranking (default false)" },
                                    "expand_hops": { "type": "integer", "description": "Max edge hops when expand=true (default 1)" },
                                    "regex":       { "type": "string",  "description": "Regex pattern matched against name and qualified_name via SQL UDF. Must be valid regex crate syntax." },
                                    "subpath":     { "type": "string",  "description": "Restrict results to nodes whose file_path starts with this prefix." },
                                    "fuzzy":       { "type": "boolean", "description": "Enable fuzzy typo recovery (default false)." },
                                    "hybrid":      { "type": "boolean", "description": "Enable hybrid FTS + vector retrieval (default false). Requires search.embedding.url in .atlas/config.toml." },
                                    "include_files": { "type": "boolean", "description": "Include file nodes in the result set (default false)." }
                                },
                                "required": []
                            }
                        },

                        "repo_scope": {
                            "type": "object",
                            "description": "Repo scope object. Use { kind: 'current' }, { kind: 'repo_id', repo_id: '<id>' }, or { kind: 'all' }.",
                            "properties": {
                                "kind": { "type": "string", "description": "Repo scope kind: current, repo_id, or all." },
                                "repo_id": { "type": "string", "description": "Required when kind='repo_id'. Must be registered and enabled." }
                            },
                            "required": ["kind"]
                        },

                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
        json!({
                "name": "traverse_graph",
                "description": "Bi-directional graph traversal from a specific symbol (qualified name). Returns all nodes reachable within depth hops.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "from_qn":   { "type": "string",  "description": "Qualified name of the starting node (e.g. 'src/lib.rs::fn::my_func')" },
                        "max_depth": { "type": "integer", "description": "Traversal depth limit (default 3)" },
                        "max_nodes": { "type": "integer", "description": "Maximum nodes to return (default 100)" },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["from_qn"]
                }
        }),
        json!({
                "name": "trace_calls",
                "description": "Directional call-chain trace from a symbol. Follows callers (up), callees (down), or both, bounded by depth and node caps, and optionally finds the shortest call path to a target symbol. Resolves call edges only to real graph nodes so expression-level targets do not pollute the chain.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "from":       { "type": "string",  "description": "Starting symbol name or qualified name (e.g. 'build_graph' or 'src/lib.rs::fn::build_graph')." },
                        "to":         { "type": "string",  "description": "Optional target symbol for shortest-path tracing instead of a full trace." },
                        "direction":  { "type": "string",  "description": "Trace direction: down (callees, default), up (callers), or both." },
                        "edge_kinds": { "type": "array", "items": { "type": "string" }, "description": "Edge kinds to follow (default ['calls']). Accepts calls, imports, contains, defines, implements, extends, tests, references, tested_by." },
                        "max_depth":  { "type": "integer", "description": "Maximum hops from the root (default 3)." },
                        "max_nodes":  { "type": "integer", "description": "Maximum symbols in the trace (default 200)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["from"]
                }
        }),
        json!({
                "name": "symbol_neighbors",
                "description": "Return the immediate graph neighbourhood of a symbol: callers, callees, call edge sites with source lines, test nodes, containment siblings, and import-linked nodes. Useful for understanding a symbol's role and exact direct usage sites without a full traversal.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "qname":     { "type": "string",  "description": "Fully-qualified name of the symbol (e.g. 'src/lib.rs::fn::my_func')." },
                        "limit":     { "type": "integer", "description": "Maximum nodes to return per relationship kind (default 10)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["qname"]
                }
        }),
        json!({
                "name": "cross_file_links",
                "description": "Find files that reference symbols defined in the given file. Returns semantic links ordered by coupling strength (number of shared symbol references). Weak same_package fallback edges are excluded by default; set include_weak to true to restore them.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "file":  { "type": "string",  "description": "Repo-relative file path to analyse (e.g. 'src/auth.rs')." },
                        "limit": { "type": "integer", "description": "Maximum links to return (default 20)." },
                        "include_weak": { "type": "boolean", "description": "Include weak same_package fallback edges (default false)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["file"]
                }
        }),
        json!({
                "name": "concept_clusters",
                "description": "Cluster files related to the given seed files by shared symbol references. Returns groups of co-dependent files ordered by coupling density.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "files": { "type": "array", "items": { "type": "string" }, "description": "Seed file paths (repo-relative) to cluster around." },
                        "limit": { "type": "integer", "description": "Maximum clusters to return (default 10)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["files"]
                }
        }),
        json!({
                "name": "resolve_symbol",
                "description": "Resolve a symbol name or exact qualified_name to its canonical graph symbol. Resolution order is exact qualified name, exact node name, then name prefix; the fuzzy fallback only runs when fuzzy=true. Useful before relationship tools when you want one exact target from either a plain identifier (`compute`) or a fully qualified name (`src/service.rs::fn::compute`). Returns the best match, an ambiguity list when multiple symbols match, the resolution stage, and follow-up suggestions. Accepts public kind aliases (e.g. 'function'/'fn', 'struct'/'record') that are mapped to the compact tokens used in qualified names.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name":          { "type": "string",  "description": "Symbol identifier or exact qualified name to resolve (e.g. 'LoadIdentityMessages', 'compute', 'src/service.rs::fn::compute')." },
                        "kind":          { "type": "string",  "description": "Optional kind filter. Accepts public aliases: 'function'/'fn'/'func', 'method', 'class', 'struct'/'record', 'interface'/'iface', 'trait', 'enum', 'module'/'mod', 'variable'/'var', 'constant'/'const', 'test', 'import', 'package'/'pkg', 'file'." },
                        "file":          { "type": "string",  "description": "Optional file path filter. Only returns matches whose file_path contains this string (e.g. 'internal/requestctx/context.go' or 'src/')." },
                        "language":      { "type": "string",  "description": "Optional language filter (e.g. 'rust', 'go', 'typescript')." },
                        "limit":         { "type": "integer", "description": "Maximum matches to return (default 10)." },
                        "fuzzy":         { "type": "boolean", "description": "Enable fuzzy (edit-distance) fallback after exact qualified name, exact name, and prefix lookup fail (default false)." },
                        "repo_scope": {
                            "type": "object",
                            "description": "Repo scope object. Use { kind: 'current' }, { kind: 'repo_id', repo_id: '<id>' }, or { kind: 'all' }.",
                            "properties": {
                                "kind": { "type": "string", "description": "Repo scope kind: current, repo_id, or all." },
                                "repo_id": { "type": "string", "description": "Required when kind='repo_id'. Must be registered and enabled." }
                            },
                            "required": ["kind"]
                        },
                        "output_format": { "type": "string",  "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": ["name"]
                }
        }),
        json!({
                "name": "list_symbols",
                "description": "Deterministic paginated symbol inventory for this repo. Filter by kind, language, file-path prefix, or repo id and page with limit/offset; returns total match count plus next_offset so agents can enumerate the graph without FTS ranking. Ordering is stable file path, line, qualified name. Multi-repo databases list every indexed repo; symbols carry repo_id when recorded.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "kind":     { "type": "string",  "description": "Filter by node kind (e.g. 'function', 'struct'). Accepts aliases like 'fn'." },
                        "language": { "type": "string",  "description": "Filter by language (e.g. 'rust', 'python')." },
                        "subpath":  { "type": "string",  "description": "Restrict results to nodes whose file_path starts with this prefix (e.g. 'src/auth', 'packages/atlas-core')." },
                        "repo_id":  { "type": "string",  "description": "Restrict results to one repo by stable repo id in multi-repo graphs." },
                        "exact_dir": { "type": "string", "description": "Non-recursive scope: only symbols whose parent directory is exactly this canonical repo-relative path." },
                        "exclude_subpaths": { "type": "array", "items": { "type": "string" }, "description": "Canonical subpath prefixes to exclude (repeatable)." },
                        "include_synthetic": { "type": "boolean", "description": "Include synthetic owner/workspace metadata nodes under `.atlas/synthetic/` (Cargo package owners). Default false." },
                        "limit":    { "type": "integer", "description": "Maximum symbols per page (default 100, max 500)." },
                        "offset":   { "type": "integer", "description": "Number of matching symbols to skip before this page (default 0)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
        json!({
                "name": "list_communities",
                "description": "List persisted Louvain communities detected by postprocess_graph (stage communities) or atlas communities detect, with member counts. Communities are derived data consumed as a fallback module bucket by infer_modules and label_components; they go stale after builds or large refactors until postprocess_graph reruns. status reports communities_refreshed_after_last_build for the same check. Set include_nodes=true to also emit member qualified names, capped at 100 per community with a nodes_truncated flag.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "include_nodes": { "type": "boolean", "description": "Include member qualified names per community, capped at 100 with nodes_truncated (default false)." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
        json!({
                "name": "list_flows",
                "description": "List user-curated named flows: ordered symbol sequences managed via the atlas flows CLI. Each flow carries ordered members (node_qn, position, role), capped at 100 per flow with a members_truncated flag. Filter with name to return one flow, or node_qn to return every flow containing that symbol; name and node_qn are mutually exclusive. Flows are curated by humans, not derived from the graph, so they survive rebuilds but need member updates after refactors.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name":    { "type": "string",  "description": "Return the single flow with this name, including ordered members. Mutually exclusive with node_qn." },
                        "node_qn": { "type": "string",  "description": "Return only flows containing this fully-qualified symbol. Mutually exclusive with name." },
                        "output_format": { "type": "string", "description": DEFAULT_OUTPUT_DESCRIPTION }
                    },
                    "required": []
                }
        }),
    ]
}
