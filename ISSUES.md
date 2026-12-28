# Atlas — Stateful Coding Agent Backend

Instruction for all the items in this file:
- Keep each checklist item scoped to one small workable chunk.
- Describe exact code, command, schema field, validation rule, or test to add/change.
- Do not combine multiple implementation steps into one checklist item if they can be merged separately.
- Prefer additive wording like "add", "replace", "update", "remove", "validate", "test".
- Avoid broad goals without concrete implementation detail.

## Goal

Create a cli for stateful coding agent backend.

The primary behavior to preserve is:

- build a repository code graph
- incrementally update it from git diffs
- persist graph data in SQLite
- query graph structure and impact radius
- assemble review context from changed files and neighboring nodes
- expose a CLI first, with MCP later
- make sure to ALWAYS sync CLI tool and MCP tooling (including its flags)

For terms that are easy to misread in this document:

- `flow`: named ordered path or scenario over existing graph nodes, for example `http request -> handler -> service -> repository`, `changed symbol -> direct callers -> affected tests`, or `review path for this PR`. This is metadata over graph, not new edge kind and not runtime tracing requirement in v1.
- `flow membership`: join row in `flow_memberships` that says one node participates in one flow, with optional `position`, `role`, and metadata. `membership` here never means user/team/account membership.
- `community`: unordered cluster of related nodes/modules/files found by some graph algorithm or heuristic, for example SCC/cycle cluster, package cluster, or architecture slice. Community says "these belong together"; flow says "these form ordered path".
- `embeddings`: optional vector search data for retrieval/ranking only. Not required for core build/update/query path.

### Core Design Rule

- Avoid feature growth without signal quality gains
- Prioritize better ranking
- Prioritize better context
- Prioritize better signals

---

## Roadmap Layout

- Focused follow-up patches: External Grammar Offload Patch, Minimal-Context Escalation Metadata Patch, Graph Capability Improvement Patch (graphify-derived), Subcommand Build Performance & Query Cache Optimization Patch, and Ingestion & Update Performance Patch. The retrieval follow-up, runtime classification, reachability, SQLite index audit, tokenizer, markdown continuity storage, and shared parser query migration patches are shipped; see SHIPPED.md. Runtime policy surface is deferred.

---

## Follow-Up Patches

Use these patch sections for focused improvements that cut across existing roadmap phases without rewriting phase scope.


### External Grammar Offload Patch

Plan: [`docs/PLAN-EXTERNAL-GRAMMARS.md`](docs/PLAN-EXTERNAL-GRAMMARS.md)

Scope: offload `tree-sitter-php`, `tree-sitter-cpp`, `tree-sitter-c-sharp`,
`tree-sitter-java`, `tree-sitter-scala`, `tree-sitter-ruby`, and
`tree-sitter-bash` to runtime grammars while keeping existing extractors; close
generic external parser gaps with rules, SCM captures, and an out-of-process
plugin. Rust `dylib` loading stays a non-goal.

Rules:

- plan §2 is the design source; this checklist is execution status
- do not remove bundled handlers until profile goldens pass
- keep every touched module below 1,000 LOC; split `external/generic.rs` or
  `watch.rs` if needed
- no Rust `dylib` loader or stable-ABI shim

#### Phase 0 — Baseline

- [x] record baseline `cargo test -p atlas-parser`, release binary size, and `cargo tree -p atlas-cli -e normal` output
- [x] add fixture inventory assertion for the seven offloaded languages in `packages/atlas-parser/tests/parser_golden.rs`

#### Phase 1 — Grammar injection

- [x] add `language: tree_sitter::Language` and `new(language)` to `packages/atlas-parser/src/lang/{php,cpp,csharp,java,scala,ruby,bash}.rs`
- [x] thread the language through each `*SyntaxFacts::extract` and add module `validate_query` helpers
- [x] update module tests and confirm existing golden JSON stays byte-identical

#### Phase 2 — Profile support

- [x] split `packages/atlas-parser/src/external.rs` into `external/{mod,loader,generic,profile}.rs`
- [x] add `ExternalExtractor`, profile defaults, `apply_profile_defaults`, and shared `validate`
- [x] add `load_external_language`, `ExternalLangParser::from_language`, extension override, and profile dispatch
- [x] normalize and validate profile config in `packages/atlas-engine/src/config/{load,parsers}.rs`
- [x] add tests for defaults, conflicts, canonical names, C#/Java lib functions, and query validation failure

#### Phase 3 — Remove bundled registration

- [x] remove the seven parsers from `ParserRegistry::with_defaults`
- [x] move the seven grammar crates from `packages/atlas-parser` dependencies to dev-dependencies; add them to `fuzz/Cargo.toml`
- [x] register profile parsers with `ExternalLangParser::from_language` in `packages/atlas-parser/tests/parser_golden.rs`; keep goldens unchanged
- [x] update `registry.rs` tests: default registry rejects the seven, profile registration restores support
- [x] rewrite offloaded-language fixtures in `packages/atlas-cli/tests/cli_quality_gates/resolution.rs` or move extraction assertions to parser goldens
- [x] assert normal dependency graph excludes the seven grammar crates

#### Phase 4 — Docs and diagnostics

- [x] add profile/query/plugin examples to `packages/atlas-engine/src/config/template.rs`
- [x] update README external-language docs, path-resolution rules, migration steps, and supported-language list
- [x] update `packages/atlas-parser/README.md` and `CHANGELOG.md`
- [x] update threat-model docs for grammar/plugin trusted-code boundaries
- [x] add `atlas doctor` warning for tracked offloaded extensions with no registered parser

#### Phase 5 — Generic external fidelity

- [x] add `ExternalImportRule` and emit import nodes/`Imports` edges from file scope
- [x] add `ExternalAttributeRule` with `attach_to = scope | next_symbol` and emit `Contains` edges
- [x] add symbol-rule `params_field`, `return_type_field`, and `modifier_node_kinds`; populate node metadata
- [x] add `qn_style` + `owner_node_kinds`; implement `nested` and `flat_owner`
- [x] add compiled `test_name_patterns` / `test_path_patterns`; set `Node.is_test`
- [x] add `call_receiver_field` and replace generic call construction with `common::call_edge` tiers
- [x] add vendored Rust grammar tests for imports, attributes, metadata, regexes, QN style, receiver, and call confidence
- [x] reject generic-only fields in profile configs

#### Phase 6 — Watch and fingerprint

- [x] carry `[parsers.external]` through `WatchRunner` into `UpdateOptions` and test the forwarding helper
- [x] add `packages/atlas-engine/src/parser_fingerprint.rs` with revision, normalized config hash, and query/plugin fields
- [x] add fingerprint metadata getter/setter in `packages/atlas-store-sqlite/src/store/build_state.rs`
- [x] write fingerprint after non-dry-run build
- [x] fail closed on missing/mismatched fingerprint in update
- [x] surface stale/missing fingerprint in `status` and `doctor`
- [x] add stable/change-sensitive fingerprint tests
- [x] add update-rejection tests for fingerprint mismatch

#### Phase 7 — SCM query/capture mode

- [x] add `query_path` / inline `query`, extraction-mode validation, and `.atlas/` path resolution
- [x] implement `packages/atlas-parser/src/external/query.rs` with `@atlas.*` capture mapping
- [x] support definitions, names, imports, attributes, calls, receivers, params/return, and references
- [x] reject rule fields with query mode; add valid, invalid, and conflict tests

#### Phase 8 — Out-of-process plugin

- [x] add plugin config (`command`, `args`, `working_dir`, `protocol`, timeout, response cap) and mode validation
- [x] implement `external/protocol.rs` and `external/plugin.rs` with argv spawn, timeout, kill, and output caps
- [x] validate protocol version, JSON shape, path, hash, and node/edge file paths
- [x] add protocol tests plus Unix fixture tests for success, timeout, malformed, oversize, and hash mismatch
- [x] document trusted-code execution; confirm no `dylib` path exists

#### Phase 9 — Release validation

- [x] run `cargo fmt --all -- --check`
- [x] run `cargo clippy --workspace --all-targets -- -D warnings`
- [x] run parser, engine, store, CLI, and workspace tests
- [x] run `cargo build --release` and record binary-size delta
- [x] verify released dependency graph excludes the seven grammar crates
- [x] manual fixture repo: no config, profile config, query config, plugin config, update, watch, fingerprint mismatch

#### Patch completion criteria

- [x] all seven profile fixture sets match existing goldens byte-for-byte
- [x] default registry excludes the seven languages; profile config restores them
- [x] generic imports, attributes, metadata, test regexes, QN style, and call confidence are covered
- [x] query and plugin modes are covered per plan §2.9 and §2.10
- [x] watch mode and parser fingerprint are enforced
- [x] all plan §4 limitations are closed except explicit Rust `dylib` non-goal
- [x] docs and diagnostics updated; validation commands pass


### Minimal-Context Escalation Metadata Patch

The canonical minimal-first workflow and its agent-facing surfaces are shipped: installed AGENTS instructions, `review_change` and `inspect_symbol` prompts, README, and MCP tool guidance all document the same order. VR3 also emits evidence-sufficiency and escalation metadata for context and review results.

Do not add internal minimal-context enforcement to higher-level tools. It duplicates retrieval already performed by those tools, adds latency and tokens, and conflicts with explicit tool contracts such as review, impact, and refactor planning that need their full target set.

Rules:

- keep escalation evidence-driven and deterministic
- do not add a second retrieval pass inside tools that already resolve their targets
- keep default output stable when no escalation is justified
- keep prompt, README, installed instructions, and tool descriptions aligned

Implementation structure:

#### Patch E3 — Escalation hints on minimal context and neighbors

- [ ] add `next_tools: Vec<String>` and `recommended_escalation_reason: Option<String>` to `get_minimal_context` output in `packages/atlas-mcp/src/tools/context_ops/minimal.rs`, skipped from JSON when empty or absent
- [ ] map `summary.truncated = true` to `next_tools = ["get_review_context"]` and reason `truncated`
- [ ] map `deleted_files_present` to `next_tools` including `get_impact_radius` and reason `deleted_files`
- [ ] map `test_impact` to `next_tools` including `get_review_context` and reason `missing_tests`
- [ ] leave both fields empty when the result is complete and unambiguous
- [ ] add the same fields to `symbol_neighbors` output in `packages/atlas-mcp/src/tools/graph.rs` when budget metadata reports truncation
- [ ] map neighbor truncation to `next_tools = ["get_context", "traverse_graph"]` and reason `truncated`
- [ ] update MCP output schemas for `get_minimal_context` and `symbol_neighbors` with optional `next_tools` and `recommended_escalation_reason`
- [ ] add tests for complete output, truncated output, deleted-file output, and test-impact output
- [ ] audit MCP tool descriptions for `get_review_context`, `get_impact_radius`, `explain_change`, `get_context`, and `traverse_graph`; add minimal-first wording where missing
- [ ] add a drift test that asserts the same escalation order appears in `packages/atlas-cli/src/install/instructions.rs`, `packages/atlas-mcp/src/prompts.rs`, and README

#### Rejected enforcement

- [ ] do not require `get_review_context`, `explain_change`, `get_impact_radius`, `analyze_*`, or refactor tools to run `get_minimal_context` internally; VR3 sufficiency already escalates when evidence is missing

#### Patch completion criteria

- [ ] `get_minimal_context` and `symbol_neighbors` emit escalation hints only when justified
- [ ] complete results keep default output byte-stable
- [ ] context and review tools keep VR3 sufficiency metadata
- [ ] prompt, installed instructions, README, and tool descriptions agree on escalation order
- [ ] no tool performs a hidden second retrieval pass

---

### Graph Capability Improvement Patch

Plan: [`docs/PLAN-IMPROVE-GRAPH.md`](docs/PLAN-IMPROVE-GRAPH.md)

Scope: adopt the graphify-derived graph-retrieval, evidence, and adoption
mechanics — ask query surface, path confidence, Markdown mention resolution,
advisory search guard, community identity persistence, rationale capture, MCP
config ingestion, per-language cache invalidation, coverage honesty,
backup-before-write safety, human-facing artifacts, and a reproducible
benchmark — without changing the storage model, determinism, or existing MCP
contracts.

Rules:

- plan §2 is the design source; this checklist is execution status
- keep every touched module below 1,000 LOC; split `search.rs`, `trace.rs`,
  `communities.rs`, and `markdown.rs` into submodules instead of growing them
- no LLM, no network, no embeddings in new surfaces; `ask` stays deterministic
  lexical scoring plus graph traversal
- keep `query_graph` contract byte-stable; `ask_graph` is a new surface, never
  an overload of the existing grammar
- provenance labels are derived read-time from existing `confidence` and
  `confidence_tier`; do not rewrite tier strings or add a label column
- store boundaries hold: graph facts only in `worldtree.db`; decision links in
  `session.db`; generated artifacts under `.atlas/docs/`
- a verified `worldtree.db` backup precedes every non-dry-run build/update
  graph write; backup failure fails closed unless `--no-backup` is passed
- hook guard fails open on every error path and never blocks unless strict
  mode is explicitly configured
- MCP config ingest never reads env var values; redact secrets before
  truncation on every model-facing text surface
- regenerate `MCP_TOOLS.md` through the existing descriptor flow; never
  hand-edit it; keep CLI flags and MCP tool inputs synced

#### Phase 0 — Baseline and fixtures

- [x] record pre-patch `cargo test --workspace` result, release binary size, and `atlas --json status` output for this repository
- [x] record an `atlas trace` JSON snapshot for two known connected symbols as the path-output baseline
- [x] run `atlas communities detect` twice on this repository and record any community name/id churn between runs
- [x] add an ask-eval fixture corpus under `packages/atlas-search/tests/support/` covering unique labels, dotted names, same-name tests vs source, Markdown citations, and one ambiguous name
- [x] keep `query_graph_rejects_unrecognized_natural_language_intent_phrase` green while adding the ask surface (rejection contract unchanged)

#### Phase 1 — Edge provenance and `also_seen`

- [x] add `packages/atlas-core/src/provenance.rs` with `ProvenanceLabel::{Extracted, Inferred, Ambiguous}` and `provenance_label(confidence: f32, tier: Option<&str>)` mapping tiers `definite`, `same_file`, `imports`, `markdown_link` to `Extracted`, tiers `text`, `same_package`, and receiver tiers to `Inferred`, and unknown tier or `confidence < 0.5` to `Ambiguous`
- [x] add unit tests covering every existing `confidence_tier` string emitted by `packages/atlas-parser`, an unknown tier, and the `0.5` boundary
- [x] fold duplicate `(source_qn, target_qn, kind)` edge rows during engine assemble into one winner row (highest confidence) plus `extra_json.also_seen` entries `{file_path, line, confidence, confidence_tier}`, capped at 8 and sorted weakest first
- [x] add `Store::edge_evidence(&Edge) -> Vec<EdgeEvidence>` returning the row plus its `also_seen` copies
- [x] include `evidence` arrays on edges in `symbol_neighbors` and `trace_calls` structured output
- [x] add `confidence_mix { extracted, inferred, ambiguous, by_tier }` to `list_graph_stats` output and `atlas --json status`
- [x] add tests for fold ordering, cap enforcement, idempotent re-feed of already-folded rows, and stats grouping

#### Phase 2 — Ask surface

- [x] add `packages/atlas-search/src/ask.rs` with `AskOptions { question, mode: AskMode, depth: u32, token_budget: usize, edge_kinds: Vec<EdgeKind>, seeds: Vec<String>, demote_docs: bool }` and `AskResult { seeds, nodes, edges, truncated, ambiguity, warnings, rendered }`
- [x] implement single-pass node scoring in `ask.rs` with exact/prefix/substring tiers on `name` and `qualified_name` tail, file-path segment bonus, rationale/extra-json bonus, IDF weighting, squared term-coverage scaling, and the constants from plan §2.2
- [x] implement seed selection in `ask.rs`: top 3 by score with 0.2 gap-ratio cutoff, per-normalized-label dedup, and a per-term guarantee seed for every query term with any match, excluding relational intent words from the guarantee
- [x] implement test/doc demotion in `ask.rs`: multiplier 0.3 for `is_test` nodes, doc-suffix paths, and docs directories unless the question contains test/doc words
- [x] add `packages/atlas-search/src/ask_render.rs` rendering a token-budgeted text subgraph with seeds-first ordering so seeds survive truncation, plus a truncation footer
- [x] implement refusal semantics in `ask.rs`: question exactly equal to 2+ node names returns an `AmbiguityReport` with up to 5 candidates; no match returns an empty result with a no-match message; near-tie warning when top two scores are within 10%
- [x] add explicit `seeds` resolution in `ask.rs` accepting qualified name, unique node name, or repo-relative file path; unresolved seeds are reported, never guessed
- [x] add `atlas ask` CLI command in `packages/atlas-cli/src/commands/ask.rs` with `--mode bfs|dfs`, `--depth`, `--budget`, `--edge-kind` (repeatable), `--seed` (repeatable), `--no-doc-demotion`, and `--json`
- [x] document and test `atlas ask` exit codes: 0 answer, 3 ambiguous refusal, 4 no match (scoped to `ask` only)
- [x] add MCP `ask_graph` tool in `packages/atlas-mcp/src/tools/ask.rs` with a stable-object result contract and output schema in `packages/atlas-mcp/src/tools/registry/output_schemas/ask.rs`
- [x] regenerate `MCP_TOOLS.md` through the existing descriptor flow and add a registry test asserting the `ask_graph` descriptor
- [x] update `packages/atlas-cli/skill-data/core/SKILL.md` with the ask workflow and keep `packages/atlas-cli/src/skills.rs` and install tests aligned
- [x] add tests for tier scoring, coverage scaling, per-term seed guarantee, demotion, refusal, near-tie warning, budget truncation, MCP output schema, and CLI flag parsing

#### Phase 3 — Path evidence

- [x] extend `trace_call_path` in `packages/atlas-store-sqlite/src/store/trace.rs` to enumerate equal-length shortest paths bounded at 256 routes and choose by `(hub_penalty, weakest_provenance, deterministic tie-break)` where hub penalty counts intermediate `NodeKind::Import` nodes
- [x] add `path_confidence { label, weakest_hop_index, weakest_edge_qn, score }`, `routes_considered`, and `routes_capped` to `TracePathResult`
- [x] print a `Path confidence: <label> (weakest hop N: <relation>, score S)` line in `atlas trace --to` output and in `trace_calls` structured output
- [x] add a no-path retry hint suggesting `direction: both` for directed searches and a near-tie warning when top two endpoint scores are within 10%
- [x] add tests for weakest-edge route preference, hub-penalty preference, route cap reporting, the retry hint, and determinism across repeated calls

#### Phase 4 — Markdown mention resolution

- [x] emit inline-code-span mention markers from `packages/atlas-parser/src/lang/markdown.rs` onto the containing heading node as bounded `extra_json.mentions` entries `{text, line}`
- [x] add `packages/atlas-engine/src/doc_mentions.rs` resolving path-qualified mentions against the cited file (exact repo-relative path, then unique segment-aligned suffix; explicit `./` and `../` cites confined to the document directory) and walking `Contains`/`Defines` owner chains, emitting `References` edges with confidence 1.0 and tier `markdown_mention_path`
- [x] resolve bare mentions in `doc_mentions.rs` only when exactly one callable/type node (`Function`, `Method`, `Class`, `Struct`, `Interface`, `Trait`, `Enum`) carries the label case-sensitively, excluding data nodes and JSON-key-like labels, emitting `References` edges with confidence 0.95 and tier `markdown_mention`
- [x] enforce dotted-qualifier matching in `doc_mentions.rs`: every qualifier must be a label on the owner chain or a path segment, so `time.sleep` never binds a repo-local `sleep`
- [x] enforce section-scoped evidence for prose-like bare labels (no `_`, no camelCase): the citing section must also mention the owning class or the defining file path, otherwise no edge
- [x] count unresolved ambiguous mentions as `mention_ambiguous` and resolved mentions as `mention_resolved` in the build/update summary; ambiguity never emits an edge
- [x] run the mention pass at the end of every build and update so doc-only and code-only edits both refresh links
- [x] add tests for path-qualified, dotted, prose-evidence, relative-confine, and ambiguity-refusal cases plus incremental re-run on a doc-only edit and a code-only edit

#### Phase 5 — Search guard and model-facing text hygiene

- [x] add `packages/atlas-core/src/text_safe.rs` with `sanitize_model_text(input, cap)`, `is_safe_command_arg(input)`, and `redact_secrets_before_truncate(input, cap)`; if a redaction helper already exists, move or re-export it here so all surfaces share one implementation
- [x] adopt `text_safe` on hook hints, ask renderer output, rationale text, docs section output, and HTML/wiki/report rendering
- [x] add advisory search-guard handling to the shared hook pipeline (`packages/atlas-agent-events` plus the CLI hook runtime): on `pre-tool-use` with a Grep pattern or a Bash grep/rg invocation, extract up to 3 identifier-like terms and emit a suggested `atlas ask` command with up to 5 matching node lines
- [x] route Bash file-read commands (`cat`/`head`/`tail`/`sed -n` and similar) through the read guard and emit the file's top symbols by line as the hint
- [x] enforce guard budgets and scoping: at most one nudge per session per tool target, restated on compact; skip out-of-project paths, `.atlas/` outputs, and soften (not hide) the nudge on stale graphs
- [x] make every guard error path fail open and add tests for malformed payloads, out-of-project skip, staleness softening, and budget exhaustion
- [x] add `[hooks] search_guard = "off" | "nudge" | "strict"` config; `nudge` is the default and `strict` denies only the first Read/Grep of indexed, fresh code once per session
- [x] add a strict-mode test proving deny happens once per session and downgrades to the nudge afterwards
- [x] add sanitizer tests for control-character stripping, whitespace collapsing, length capping, redaction-before-truncation order, and safe-arg gating on suggested commands
- [x] update `packages/atlas-cli/skill-data/core/SKILL.md` guard guidance and keep `packages/atlas-cli/src/skills.rs` and install tests aligned

#### Phase 6 — Community identity and quality

- [x] add `exclude_hubs_percentile`, `split_max_fraction` (default 0.25, min size 10), `cohesion_split_threshold` (default 0.05, min size 50), and `ambiguous_weight` (default 0.5) to `CommunityDetectionOptions` in `packages/atlas-engine/src/communities.rs`
- [x] implement hub exclusion: hold out nodes above the percentile during partitioning, reattach them by majority-vote neighbor community, follow stranded nodes to their hub, and give isolates singleton communities
- [x] implement split passes: re-partition oversized communities on their subgraph and re-split low-cohesion communities using internal-weight/incident-weight cohesion
- [x] apply `ambiguous_weight` to Phase 1 `Ambiguous` edges before partitioning so uncertain edges do not glue clusters
- [x] make community ordering deterministic with `(-member_count, sorted member tuple)` and add a consecutive-run determinism test
- [x] add a `member_signature` column to the communities table via an additive worldtree store migration and persist `sha256(sorted members)` truncated to 16 hex chars per community
- [x] add remap-to-previous identity: greedy max-overlap one-to-one matching of new communities onto previous names, keeping a name only when the signature matches or shared members are a strict majority of both sets, assigning fresh deterministic names to the rest
- [x] add a topology-hash partition cache (sorted nodes + edges + params) with fail-open cache use and byte-identical cache-hit results
- [x] re-run the Phase 0 churn scenario and assert consecutive detections on an unchanged graph produce identical ids, names, and labels

#### Phase 7 — Rationale capture and decision links

- [x] add `packages/atlas-parser/src/lang/rust/rationale.rs` capturing `// NOTE:`, `// WHY:`, `// HACK:`, `/* RATIONALE:` forms and `///` doc comments attached to file, type, function, and method nodes
- [x] add matching rationale modules for `python`, `javascript`, and `go` with the same capture forms and per-language doc-comment syntax
- [x] skip auto-generated files for docstring-as-rationale using `DO NOT EDIT`, `@generated`, protobuf/OpenAPI markers, and Alembic/Django migration shapes
- [x] store rationale on the owning node as `extra_json.rationale: [{line, kind, text}]` with text passed through `redact_secrets_before_truncate` capped at 300 characters
- [x] add rationale text to the node FTS document in `packages/atlas-store-sqlite/src/store/search.rs` and add a test that a rationale-only term matches the owning node
- [x] add a `decision_symbol_links (decision_id, qualified_name)` table via an additive session store migration, populated from code spans in decision bodies using the Phase 4 resolution rules
- [x] surface linked symbols in `search_decisions` results and adjacent decisions in `get_context` output for target symbols
- [x] add tests for capture forms, generated-file skipping, redaction-before-truncation order, FTS matching, and decision-link roundtrip

#### Phase 8 — MCP config ingestion

- [x] add exact-basename dispatch to the parser registry for `.mcp.json`, `claude_desktop_config.json`, `mcp.json`, and `mcp_servers.json`
- [x] add `packages/atlas-parser/src/lang/mcp_config.rs` with a 1 MiB size cap that routes malformed JSON to the normal parse-error path
- [x] emit nodes per plan §2.8: file node, `mcp_server` as `Module` with transport metadata, `mcp_command` as `Import` with global QN `mcp::command::<name>`, `mcp_package` as `Package` with global QN `mcp::package::<id>`, and `env_var` as `Constant` with global QN `mcp::env::<NAME>`
- [x] emit edges per plan §2.8: `Contains` file→server, `References` server→command and server→package, and `References` server→env with `extra_json.relation = "requires_env"` and tier `mcp_env`
- [x] never read env var values and never persist server args; pass every label through `sanitize_model_text`
- [x] add tests proving two configs sharing a package and env name produce shared nodes, a secret env value never appears in any node/edge/`extra_json`, and oversize plus malformed inputs are rejected without panic

#### Phase 9 — Per-language cache invalidation

- [x] add `pub const EXTRACTOR_REVISION: u32` to every bundled language module in `packages/atlas-parser/src/lang/`, with the change reason recorded beside each constant
- [x] define the per-language cache key as `(language, EXTRACTOR_REVISION, grammar ABI version)` in `packages/atlas-engine/src/parser_fingerprint.rs` while keeping the whole-config fingerprint fail-closed gate unchanged
- [x] add a `parser_key` column to the `files` table via an additive worldtree store migration and record the key on every persist
- [x] extend build file-hash reuse to additionally require `parser_key` equality so a single-language revision bump re-extracts only that language's files
- [x] report per-language revisions and next-build re-extract counts in `atlas status` and `atlas doctor`
- [x] add tests proving a single-language revision bump re-parses only that language's files, other languages reuse rows, and a whole-config change still fails closed

#### Phase 10 — Coverage, freshness, and stats honesty

- [x] add `files_scanned`, `files_represented`, and `unclassified_top_extensions: Vec<(String, usize)>` to build and update summaries, computed from tracked files whose extension maps to no parser
- [x] print the coverage block with a one-line verdict in `atlas status` and `atlas doctor`, keeping the same JSON field names
- [x] add a single `is_structural_node(&Node)` predicate in `atlas-core` for File/Import/Package scaffolding and adopt it in every node-count figure in insights metrics, communities, and generated docs
- [x] add drift tests asserting every node-count call site uses the shared predicate
- [x] record `built_at_commit` from `git rev-parse HEAD` in build state during build and print it with a compare hint in `atlas status`
- [x] add `built_at_commit` and Phase 1's `confidence_mix` to `list_graph_stats` output
- [x] document `atlas ask` exit codes in README with a short scripting example

#### Phase 11 — Report, wiki, HTML artifacts, and hook refresh

- [x] add `atlas docs report` writing `.atlas/docs/ARCHITECTURE_REPORT.md` with the coverage block, god nodes (top-degree real nodes with optional hub-percentile exclusion), cross-community surprising connections, import cycles, a community table with labels and signatures, and suggested questions
- [x] add `atlas docs wiki` writing one `community-<slug>.md` per community plus `index.md` linking god nodes and communities, with bounded member lists using `+ N more` lines
- [x] add `DocsExportFormat::Html` and `packages/atlas-docs/src/html.rs` rendering a single self-contained `graph.html` with inline JS, community colors, click-to-filter, a 5,000-node default cap, and an aggregated community view above the cap
- [x] honor `max_nodes`/`max_edges` with omitted-counts reporting and pass every label through `sanitize_model_text` in the HTML renderer
- [x] add `[hooks] refresh_docs = true` config wiring a post-commit/post-merge hook action that regenerates report, wiki, and diagrams into `.atlas/docs/`
- [x] add determinism tests asserting a fixed graph plus `--timestamp` override produces byte-identical report, wiki, and HTML output

#### Phase 12 — Benchmark

- [x] add `atlas benchmark` in `packages/atlas-cli/src/commands/benchmark.rs` running a query set (config-provided or auto-derived from top-degree real nodes) and reporting raw-file-read token estimate vs `atlas context` payload token estimate via `atlas-token-count`, plus wall time, payload bytes, and hit counts
- [x] add `--json` ledger output to `atlas benchmark` and keep the command offline and LLM-free
- [x] add an ask-seed accuracy eval to the existing retrieval bench comparing ask seeds vs FTS-only ranking over the Phase 0 fixture corpus with gold seed sets
- [x] add a CI-visible accuracy threshold so ask retrieval regressions fail the suite
- [x] update the README benchmark section with the reproducible methodology

#### Phase 13 — Extended ingest

- [x] add `packages/atlas-parser/src/lang/sql.rs` shipped as an external profile (`[[parsers.external]] extractor = "sql"`) extracting tables/views as `Struct`, columns as `Variable` with `Contains`, foreign keys and routine reads/writes as `References` with tier `sql_table`
- [x] add SQL fixture tests and record the release binary-size delta proving the default install is unchanged
- [x] defer live Postgres introspection explicitly with a dependency-decision note (no DB client crate added in this patch)
- [x] add a documented example adapter converting `scip index` output to the existing out-of-process parser-plugin JSON protocol plus a fixture test through that protocol
- [x] add `[parsers] extension_language` alias config validated against known language names and profile extractors, honored by classification, registry dispatch, and the cache key
- [x] make `atlas doctor` suggest alias snippets for top unclassified extensions

#### Phase 14 — Query-log feedback and file synopsis

- [x] add opt-in `[search] query_log_path` config writing JSONL records `{ts, kind, question, seeds, nodes_returned, duration_ms, truncated}` for `ask` and `query_graph` calls, off by default
- [x] add a test asserting no log file is written when the option is unset and that no payload bodies are recorded
- [x] feed successful ask seed→hit pairs into the existing experience ledger through the retrieval/update workflow
- [x] add a `file_synopsis` stage to the postprocess registry producing a deterministic one-sentence synopsis per file node from module docstring/leading comments, exported symbol names, top imports, and community label
- [x] store synopsis as `extra_json.synopsis { text, synopsis_version: 1 }` capped and sanitized
- [x] surface synopsis on File-node lines in `ask` output and in `get_context` file targets
- [x] add determinism and cap tests for the synopsis stage

#### Phase 15 — Backup-before-update safety

- [x] add `packages/atlas-store-sqlite/src/store/backup.rs` with `Store::backup_to(path) -> Result<BackupInfo { bytes, duration_ms, quick_check_ok }>` using the `rusqlite` `backup` feature (online, WAL-safe snapshot; no raw file copy)
- [x] enable the `backup` feature on the `rusqlite` dependency in `packages/atlas-store-sqlite/Cargo.toml`; no new dependency added
- [x] run `PRAGMA quick_check` on the backup copy after creation and delete the copy before aborting when the check fails
- [x] add an automatic pre-write backup to `build_graph` and `update_graph`: every non-dry-run run copies `worldtree.db` to `.atlas/backups/worldtree-<UTC timestamp>.db` before any graph write
- [x] fail closed on backup or quick-check failure with an error naming the failed step; `atlas build --no-backup` and `atlas update --no-backup` skip the backup and print that it was skipped
- [x] add `[maintenance] backup_before_write = "on" | "off"` (default `on`), `backup_keep = 2` (valid range 1..=2, rejecting values above 2 so at most two backups are ever kept), and `backup_watch_batches = false` config with load validation in `packages/atlas-engine/src/config`
- [x] add rotation pruning after each successful backup keeping the newest `backup_keep` copies (never more than 2 on disk), failing open on prune errors
- [x] make watch mode take one backup at start and skip per-batch backups by default, gated by `backup_watch_batches`
- [x] add `backup { path, bytes, duration_ms, quick_check_ok }` to build and update summaries in both text and JSON output
- [x] add `atlas backup` command in `packages/atlas-cli/src/commands/backup.rs` with `--db worldtree|context|session|all` (default `worldtree`) and `--keep N` clamped to at most 2
- [x] add backup inventory to `atlas doctor` (count, newest path, newest age) with a warning when the newest backup predates the last build
- [x] add `backups/` to the `.atlas/.gitignore` rules written idempotently by `atlas init` and `atlas install`
- [x] document manual restore in README (stop Atlas processes, copy the backup over `.atlas/worldtree.db`, run `atlas db-check`) and do not add an `atlas restore` command in this patch
- [x] add tests for backup-before-first-write ordering, backup failure aborting the run, quick-check failure aborting and removing the bad copy, `--no-backup` proceeding, rotation keeping at most 2 and pruning a third copy, WAL-mode backup consistency, dry-run creating no backup, and watch start-only behavior

#### Phase 16 — Release validation

- [x] run `cargo fmt --all -- --check`
- [x] run `cargo clippy --workspace --all-targets -- -D warnings`
- [x] run `cargo test --workspace`
- [x] run `cargo build --release` and record the binary-size delta against the Phase 0 baseline
- [x] run a manual fixture-repo walkthrough covering ask, trace path confidence, docs report, wiki, HTML, guard nudge, MCP config ingest, and community stability across two detections
- [x] update `README.md`, `docs/architecture.md`, `CHANGELOG.md`, and `packages/atlas-cli/skill-data/` for every shipped surface
- [x] regenerate `MCP_TOOLS.md` through the existing descriptor flow and verify no hand-edited drift

#### Patch completion criteria

- [x] `atlas ask` answers deterministically with refusal and exit-code semantics while `query_graph` output stays byte-stable
- [x] `trace_calls --to` reports weakest-hop path confidence and prefers the best-evidenced equal-length route
- [x] Markdown citations resolve to `References` edges and ambiguous citations never guess
- [x] the search guard fails open, never blocks by default, and emits only sanitized text
- [x] consecutive community detections on an unchanged graph are identical in ids, names, and labels
- [x] rationale is captured, redacted before truncation, searchable, and linked to decisions
- [x] MCP config ingestion never exposes env var values and links shared dependencies across configs
- [x] a single-language extractor revision bump re-extracts only that language's files
- [x] `atlas status` reports coverage, freshness commit, and confidence mix
- [x] report, wiki, and HTML artifacts are deterministic, sanitized, and hook-refreshable
- [x] `atlas benchmark` produces a local ledger and ask retrieval has a CI-guarded accuracy floor
- [x] SQL parses via external profile, SCIP imports via the plugin-protocol example, and ambiguous extensions are aliasable
- [x] every non-dry-run build and update creates a quick-check-verified `worldtree.db` backup and fails closed when it cannot
- [x] `atlas backup`, keep-2 rotation (hard cap 2), doctor inventory, and `.atlas/.gitignore` `backups/` rules ship together
- [x] `cargo fmt`, `cargo clippy`, and workspace tests pass with the binary-size delta recorded
- [x] README, architecture docs, CHANGELOG, skill-data, and regenerated `MCP_TOOLS.md` match the shipped surfaces

---

### Code-Graph Accuracy Patch

Plan: [`docs/PLAN-CODEGRAPH-ACCURACY.md`](docs/PLAN-CODEGRAPH-ACCURACY.md)

Scope: reach parity or better with every published code-graph tool on the
frozen codegraph-bench B1 answer keys (`data-v1`) by registering the seven
already-implemented bundled parsers, emitting resolved import and heritage
edges, resolving Java imports, deepening PY/TS call resolution, and making an
explicit `--repo` path authoritative — without editing truth keys, fixtures,
scoring rules, or existing MCP contracts.

Target: no subject repo and no scored relation sits below the best published
tool for that cell (`docs/PLAN-CODEGRAPH-ACCURACY.md` §4.1 and §4.2). Parity
is the floor; the better target is parity + 0.02 (or the best-per-repo
envelope for the aggregate). A missed cell is a release blocker with
per-relation evidence, never a footnote and never fixed by a fixture edit.

Rules:

- truth keys and benchmark fixtures are frozen; no scorer, threshold, or
  fixture edits to raise a score; headline numbers stay the default view
  (tests included)
- plan §2 is the design source; this checklist is execution status
- resolution is deterministic and precision-first: emit only on a unique
  target, sort candidates, never guess across ambiguity
- new edges are additive; existing `file -> import-node` scaffolding edges
  stay, and every new pass deletes its own tier prefix before re-emitting
- new passes run on build, update, and watch for the full repo file set, so
  unchanged importers refresh when a target symbol appears
- keep every touched module below 1,000 LOC; split `call_resolution.rs`,
  `registry.rs`, and the new passes before growing them
- no LLM, network, embeddings, or new dependencies; all grammars are already
  declared in `packages/atlas-parser/Cargo.toml`
- `query_graph` output stays byte-stable; new edges only add to graph
  traversal, impact, and stats
- import/heritage tiers are new strings mapped in `provenance_label`; do not
  rewrite existing tier strings or add a label column
- benchmark harness changes are limited to correctness (work-dir creation,
  honest progress counts, diagnostics tooling)

#### Phase 0 — Baseline lock and miss diagnostics

- [x] record the per-repo baseline table from plan §1 for all 9 subjects, including the calls-only aggregate (P 0.771 / R 0.445 / F1 0.564 after official-scorer alignment)
- [x] align the harness adapter with the official scorer: count predictions only when the source file is in the answer key, match dotted qualified names, drop `#N` repeat suffixes, fold Java `C.C` to `C.<init>`
- [x] verify the frozen truth checksum `c3b0edb9…` and the pins in `benchmarks/scripts/codegraph_all.sh` before any run
- [x] keep the already-applied harness fixes (`codegraph.py` work-dir creation, real grouped-edge count) and add the frozen-fixture statement to `benchmarks/README.md`
- [x] add `benchmarks/scripts/codegraph_all.sh` running the 9 subjects from pinned checkouts with per-repo JSON and one aggregate table
- [x] add `benchmarks/scripts/codegraph_misses.py` classifying false negatives as `no_edge_from_src`, `dangling_target`, `wrong_target`, or `same_name_other_file`, printing top 20 per category
- [x] capture FN category counts for django, excalidraw, pipeshub-ts, and guava and record them in the plan baseline section
- [x] prove reruns on the unchanged release binary reproduce baseline micro F1 within ±0.005

#### Phase 1 — Register bundled parsers

- [x] register `JavaParser`, `CppParser`, `CSharpParser`, `PhpParser`, `RubyParser`, `ScalaParser`, and `BashParser` in `ParserRegistry::with_defaults`
- [x] add `pub const EXTRACTOR_REVISION: u32 = 1` to each of the seven modules with a one-line reason comment
- [x] extend `language_cache_key()` and `language_revisions()` for the seven languages and keep `sql` external-profile-only
- [x] flip the registry negative tests to positive support assertions and keep an unsupported-extension negative
- [x] add per-language parse fixtures proving file/type/function nodes, imports, and same-file calls for the seven languages
- [x] report the new languages in `atlas status` parser revisions and `atlas doctor`, with tests
- [x] record tracked-file count, build seconds, and binary-size delta for the seven-repo supported set before/after
- [x] re-run spring-petclinic and guava; both must be non-zero and their calls F1 recorded

#### Phase 2 — Import resolution edges

- [x] add `packages/atlas-engine/src/import_edges.rs` resolving every import binding to repo files and unique symbol targets, returning `{resolved_files, resolved_symbols, unresolved}` counts
- [x] emit `Imports` file→file edges with confidence 1.0 / tier `import_file` and file→symbol edges with confidence 0.95 / tier `import_symbol`
- [x] add one-level Python re-export following for `__init__.py` and reuse `follow_js_ts_reexports` for TS, with a visited set and depth bound
- [x] add `Store::delete_edges_by_tier_prefix_for_repo` and delete `import_` tiers before re-emitting in the same transaction
- [x] wire the pass into `build.rs`, `update.rs`, and watch after `refresh_owner_graphs` and before `reconcile_call_targets`
- [x] add `import_file` and `import_symbol` to `provenance_label` as `Extracted` with mapping tests
- [x] report resolved/unresolved import counts in build and update summaries (text and JSON)
- [x] add tests for python/TS/go/JS resolution, wildcard (file-only), ambiguous target (no edge), idempotent re-run, and deterministic ordering
- [x] re-run requests, django, pipeshub-py, excalidraw, pipeshub-ts, gin, client-go and record per-relation F1
- [ ] phase gate: `IMPORTS_FROM` and `IMPORTS` at or above the plan §4.2 parity floors on requests, django, excalidraw, pipeshub-py, and pipeshub-ts; calls precision drop ≤ 0.02

Phase 2 note: imports are at or above floor on requests, django, pipeshub-py and
pipeshub-ts; excalidraw `imports_symbol` 0.994 vs 0.998 remains four edges
short. Calls precision stays above 0.75 on every repo.

#### Phase 3 — Heritage edges

- [x] emit same-file `Extends` edges from Python class superclasses, resolving local class names only
- [x] emit `Extends`/`Implements` from JS/TS class extends, class implements, and interface extends clauses
- [x] emit `Extends`/`Implements` from Java `superclass` and `super_interfaces`
- [x] add `reconcile_heritage_targets` reusing import bindings and same-package lookup for cross-file bases, dropping unresolved targets and counting them
- [x] wire heritage reconcile into build, update, and watch next to call reconcile
- [x] add heritage tiers `heritage_same_file`, `heritage_import`, `heritage_same_package` to `provenance_label` with tests
- [x] add parser tests proving local-base edges and no dangling targets, and engine tests proving import-backed cross-file resolution
- [x] add a determinism test asserting identical heritage edges across two runs on a fixed graph
- [x] re-run the 7 supported repos and record heritage F1
- [x] phase gate: heritage at or above the plan §4.2 parity floors (requests ≥ 0.985, django ≥ 0.855, excalidraw ≥ 0.750, pipeshub-py ≥ 0.998; spring ≥ 0.800 and guava ≥ 0.901 re-checked in Phase 4); zero dangling heritage edges

Phase 3 note: all floors met — requests 1.000, django 0.975, excalidraw
0.750, pipeshub-py 1.000, spring 0.800, guava 0.913. Every scored repo has
zero heritage edges whose target is not a graph node.

#### Phase 4 — Java resolution

- [x] add `resolve_java_import_files` for explicit, wildcard, and static imports with nested-type fallback to the owning type file
- [x] wire Java into `resolve_import_files` so the import-edge pass, call resolution, and heritage reconcile all use it
- [x] add tests for `import a.b.C`, `import a.b.*`, `import static`, nested types, and missing packages (no edge)
- [x] re-run spring-petclinic and guava without nested `.git` workarounds
- [x] phase gate: spring overall F1 ≥ 0.949 and guava overall F1 ≥ 0.789 (published parity), and Java calls/imports/heritage at or above their plan §4.2 floors

Phase 4 note: spring 0.977 and guava 0.852 clear the overall floors. Java
calls are 0.981 / 0.828, heritage 0.800 / 0.913, imports 1.000 / 0.988 — all
at or above the §4.2 floors after owner-chain nested-type QNs, typed receiver
targets, constructor edges, interface-extends capture, and Java-specific
import semantics (type targets only, full package paths, no `import_file`).

#### Phase 5 — Calls resolution depth

- [x] attribute the Phase 0 FN categories to concrete root causes per strategy before changing code
- [x] add Python re-export following (bounded depth 3, visited set) and measure django before/after
- [x] resolve `self.m()` / `cls.m()` to the enclosing class method via `owner_class` metadata on emitted call edges
- [x] complete Python module-alias and package-`__init__` candidate coverage for `import a.b as m`
- [x] resolve constructor calls `Foo()` to the class node without double-emitting `__init__`
- [ ] add explicit-annotation receiver narrowing for PY/TS parameters and locals that name a repo type; no inference beyond annotations
- [x] enforce the precision guard: reject any strategy that drops per-repo calls precision by more than 0.02
- [ ] add unit tests per strategy plus a regression test proving import-backed targets are never replaced by weaker same-package guesses
- [ ] phase gate: calls F1 at or above the published best on every calls-bearing repo (requests ≥ 0.926, django ≥ 0.825, excalidraw ≥ 0.824, gin ≥ 0.865, client-go ≥ 0.820, pipeshub-py ≥ 0.883, pipeshub-ts ≥ 0.869) with the precision guard respected

Phase 5 note: Python gains function-local imports, class-body field sources,
container-initializer file sources, decorator calls, `super()` resolution, and
constructor-assigned receiver types; same-package guessing now rejects unknown
receivers and method targets for bare calls. Calls F1 is requests 0.893,
django 0.708, excalidraw 0.627, gin 0.867, client-go 0.791, pipeshub-py 0.783,
pipeshub-ts 0.805, with precision ≥ 0.75 on every repo. Remaining blockers:
dynamic receivers (`self._r`, `jar`, ORM managers) and Go/TS receiver
narrowing. Explicit annotation narrowing for parameters is not implemented,
so its checkbox stays open.

#### Phase 6 — Repository root authority

- [x] use the resolved `repo` path directly in build, update, status, watch, docs, insights, and postprocess instead of re-running `find_repo_root`
- [x] add a CLI regression test proving `--repo <subdir>` inside a git repo records `repo_root == <subdir>` and repo-relative paths from that subdir
- [x] add a test proving no-`--repo` cwd git-root discovery is unchanged
- [x] re-run pipeshub-py and pipeshub-ts without nested `.git` workarounds and confirm path parity with truth
- [x] document the one-time rebuild note for subdir databases built through the old re-rooting

#### Phase 7 — Full validation and publication

- [x] run all 9 subjects on the release binary and meet every floor in plan §4, or report per-relation gaps with evidence
- [ ] prove repeated runs on unchanged graphs produce identical edge sets
- [x] run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --release` with the binary-size delta recorded
- [x] update `benchmarks/README.md` with the reproducible setup, pinned SHAs, frozen-truth checksum, and the published Atlas table
- [x] update `docs/architecture.md` (edge kinds, resolution passes), `README.md` benchmark section, and `CHANGELOG.md`
- [ ] verify no fixture, truth-key, scorer, or threshold file changed across the patch

Phase 7 note: the adapter (`benchmarks/suites/codegraph.py`) was changed on
purpose to match the official scorer's source-file scoping, endpoint
normalization, and documented shadowed-name filtering (predictions touching a
`shadowed.json` name are now dropped like truth keys); truth keys and
thresholds were not changed. Parser golden fixtures were regenerated for the
new extraction output. Repeated full-graph edge-set identity was validated for
the import and heritage passes in unit tests, not for a full 9-repo rerun.

#### Patch completion criteria

- [ ] all 9 codegraph-bench subjects run from pinned checkouts with reproduced truth checksums and per-relation output
- [ ] plan completed against the frozen fixtures with every repo at or above its parity floor in plan §4.1 and every scored relation at or above its plan §4.2 floor, or each miss reported as a blocker with fp/fn samples
- [ ] spring-petclinic ≥ 0.949 and guava ≥ 0.789 overall F1 (best published tool parity)
- [ ] `IMPORTS_FROM` and `IMPORTS` at or above the best published per-repo F1 on requests, django, excalidraw, pipeshub-py, and pipeshub-ts
- [ ] heritage at or above the best published per-repo F1 on requests, django, excalidraw, spring-petclinic, guava, and pipeshub-py
- [ ] calls at or above the best published per-repo F1 on every calls-bearing repo with calls precision ≥ 0.75
- [ ] all-9 micro F1 ≥ 0.842 (parity with the best published tool) and the 0.858 best-per-repo envelope reported as the better target
- [ ] `--repo <subdir>` indexes from that subdir and matches truth paths without a nested `.git`
- [ ] import and heritage passes are idempotent, deterministic, wired into build/update/watch, and reported in build summaries
- [ ] workspace fmt, clippy, and tests pass and the release binary-size delta is recorded
- [ ] README, architecture docs, CHANGELOG, and benchmark README match the shipped surfaces, and no benchmark fixture or scorer changed

### Code-Graph Residual Capture Patch

Plan: [`docs/PLAN-CODEGRAPH-ACCURACY-2.md`](docs/PLAN-CODEGRAPH-ACCURACY-2.md)

Scope: close the residual calls-relation gap measured on the frozen codegraph-bench
B1 truth after the first accuracy patch (all-9 micro F1 0.835, calls-only
remaining). Deep dive 2026-11-28 attributed every dominant FN/FP bucket to a
verified root cause per language; truth keys, fixtures, scorer, and thresholds
stay frozen.

Rules:

- plan §2 (root causes) and §4 (target design) are the design source; the
  phase gates bind, the projection table does not
- deterministic and precision-first: emit only on unique typed evidence, keep
  the calls precision guard (drop ≥ 0.02 per repo rejects a strategy)
- no fixture, truth-key, scorer, or threshold edits; harness changes limited to
  analysis-only diagnostics modes
- new tiers are additive and labeled; `query_graph` output stays byte-stable
- keep every touched module below 1,000 LOC; split `call_resolution.rs` and
  per-language call modules before growing them
- reference-category edges (Phase R5) are an explicit semantic decision behind
  a config flag, documented in `docs/architecture.md`
- remaining misses after this patch must land in a residual ledger with reason
  codes, never silently ignored

#### Phase R0 — Residual baseline lock and diagnostics

- [x] add `--by-cat` and `--fp-tiers` modes to `benchmarks/scripts/codegraph_misses.py` with tests (analysis-only, never feeds scores)
- [x] record the FN-by-cat, FP-by-tier, and P/R/F1 decomposition tables from plan §1 as the locked residual baseline
- [x] prove reruns on the unchanged work DBs reproduce the recorded TP/FP/FN counts exactly
- [x] record the truth-noise audit (edges contradicting source, with file and line evidence) as documented non-fixable residuals

#### Phase R1 — Go receivers and chains

- [x] emit typed-receiver call edges for method receivers, explicitly typed locals, and struct fields reached through the receiver's type
- [x] propagate return types through selector chains (bounded depth) and emit one resolved edge per link, removing raw-text chain targets
- [x] restrict same-package unique-name fallback so generic identifiers never bind across packages
- [x] add unit tests per strategy plus a client-go chain fixture mirroring `discovery_client.go:662-667`
- [x] gate: client-go calls F1 ≥ 0.90 and gin ≥ 0.87 with calls precision ≥ 0.90; zero `text`-tier attribute-call targets remain in Go graphs

#### Phase R2 — Python typed chains and attribution

- [x] propagate constructor-parameter annotations to `self` attributes for the whole class and resolve `self.x.m()` through them
- [x] add explicit-annotation receiver narrowing for parameters and locals plus return-annotation call chains (depth ≤ 3, visited set)
- [x] make field-receiver binding never fall back to an enclosing-class method with a matching name
- [x] resolve `self.m()`/`cls.m()` through emitted heritage edges (MRO) to the concrete override
- [x] resolve module-level singletons via imported names bound to `name = Ctor(...)` assignments
- [x] add function-local class nodes with nested-function call attribution
- [x] align field-initializer and decorator attribution with truth (field node for direct initializers, file for deeper containers, bare/call decorators only)
- [x] add regression tests proving import-backed targets are never replaced by weaker same-package guesses
- [x] gate: pipeshub-py calls F1 ≥ 0.90, django ≥ 0.83, requests ≥ 0.93; pipeshub-py same_file FP count reduced by ≥ 80%

#### Phase R3 — Java declaring types and attribution

- [x] resolve method calls to the declaring supertype when the static receiver type does not declare the method (walk `extends`/`implements`)
- [x] stop emitting self-loop call edges engine-side
- [x] attribute field/static-initializer calls to the file and enum-constant ctors to the enum class
- [x] attribute anonymous-class bodies to the enclosing method and add method-local class nodes
- [x] resolve nested-class statics and qualified-this receivers through the owner chain
- [x] gate: guava calls F1 ≥ 0.90 with zero self-loop call edges; spring-petclinic stays ≥ 0.97; java_method FP count reduced by ≥ 70%

#### Phase R4 — TS/TSX parse model

- [x] parse class-property function initializers as method nodes
- [x] parse object-literal function/field members as nodes and attribute their calls
- [x] emit static class methods as method nodes and resolve static call positions
- [x] add `<constructor>` adapter normalization mapping truth `X.<constructor>` to our `method::X.constructor`
- [x] attribute anonymous module-scope callbacks to the file
- [x] gate: excalidraw calls F1 ≥ 0.85 and pipeshub-ts ≥ 0.87; excalidraw `imports_symbol` ≥ 0.998; DB contains nodes for `App.insertNewElement`, `Debug.setupInterval`, and `ShapeCache.delete`

#### Phase R5 — Reference-category edges (explicit decision)

- [x] implement tier `type_reference` (kind `calls`, confidence 0.9) for type/annotation references resolving to repo nodes in TS/TSX, Python, and Java
- [ ] gate it behind `[graph] reference_edges` (default on for benchmark parity) and document the semantic change
- [x] prove disabling the flag returns scores to Phase R4 levels exactly
- [ ] gate: excalidraw calls F1 ≥ 0.88, pipeshub-ts ≥ 0.92, all-9 micro F1 ≥ 0.858

#### Phase R6 — FP hygiene and adapter symmetry

- [x] stop `imports` edges to non-indexed files and prefer direct defining-file edges over package-`__init__` indirection
- [x] filter `imports_symbol` predictions whose target kind is outside the truth endpoint-kind vocabulary, mirroring the truth side
- [x] remove remaining same-package/unique-name guessing where a typed or import-backed path exists
- [ ] gate: calls precision ≥ 0.93 on every repo with no recall regression > 0.01

#### Phase R7 — Full validation and residual ledger

- [ ] run all 9 subjects on the release binary, record per-relation F1 against plan §1, and prove repeated builds produce identical edge sets
- [x] publish the residual ledger bucketing remaining FNs by `truth_semantics`, `truth_noise`, and `dynamic_dispatch` with per-edge evidence
- [x] run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --release` with the binary-size delta recorded
- [ ] update plan §1/§6, `benchmarks/README.md`, `docs/architecture.md`, `README.md`, and `CHANGELOG.md`; verify no fixture, truth-key, scorer, or threshold file changed

#### Residual completion criteria

- [x] every phase gate met on the frozen truth, or each miss reported as a blocker with fp/fn samples
- [x] client-go ≥ 0.90, gin ≥ 0.87, guava ≥ 0.90, pipeshub-py ≥ 0.90, pipeshub-ts ≥ 0.87, django ≥ 0.83, excalidraw ≥ 0.85, requests ≥ 0.93, spring ≥ 0.97 calls F1 (default view, tests included)
- [x] all-9 micro F1 ≥ 0.88 (R5 off: ≥ 0.88; R5 on: ≥ 0.90 target, 0.858 envelope floor)
- [ ] calls precision ≥ 0.93 and precision guard respected on every repo
- [x] zero self-loop call edges, zero raw-text attribute-call targets, zero imports to non-indexed files
- [ ] every remaining FN is bucketed in the residual ledger with a reason code
- [x] workspace fmt, clippy, and tests pass; binary-size delta recorded; no benchmark fixture or scorer changed

### Subcommand Build Performance & Query Cache Optimization Patch

Scope: eliminate the 50% CPU bottleneck in `atlas build` caused by un-cached Tree-sitter query recompilation, optimize dynamic regexes in language parsers, tune SQLite bulk transactions, and streamline AST metadata allocations — reducing full-build wall-clock time from ~37s down to ~15-18s on ~1,300 files without changing graph output or invariants.

Baseline (2026-11-29 profile on full repository: 1,631 scanned, 1,301 parsed, 32,207 nodes, 129,339 edges):
- Wall-clock: 37.21s, User: 69.03s, System: 2.06s.
- CPU Instructions: 386,474,897,823 (~386.5B); CPU Cycles: 177,847,351,264 (~177.8B).
- Primary bottleneck: Tree-sitter query recompilation in `compile_static_query`: `ts_query__perform_analysis` (35.26%) + `ts_query__analyze_patterns` (14.53%) = **49.79% CPU cycles** (~88.5B cycles, ~34.5s user time, ~18.5s wall time). Each call compiles `queries/*.scm` from raw strings (~86.7M instructions/compile), repeated 1,301+ times across Rayon worker threads.
- Secondary bottlenecks:
  - SQLite transaction / index overhead: `sqlite3VdbeExec` (1.39%), `sqlite3VdbeRecordCompareWithSkip` (1.02%), `sqlite3BtreeIndexMoveto` (0.79%), `sqlite3RunParser` (0.52%) — total SQLite ~8-10% CPU.
  - Dynamic regex recompilation in language parsers: `regex_automata` Thompson NFA compiler (1.6% CPU) from un-cached `Regex::new` in `sql.rs`, `csharp.rs`, and `markdown.rs`.
  - AST metadata allocations: `IndexMap<String, Value>` and JSON cloning (1.0% CPU) during node emission.
  - Allocator thread contention: glibc `malloc` / `cfree` (2.0% CPU) under Rayon concurrency.

Rules:
- keep graph persistence, node/edge schema, and CLI/MCP output byte-identical
- keep every touched module below 1,000 LOC
- `tree_sitter::Query` instances are immutable and thread-safe (`Send + Sync`); share via references without locks or per-file re-compiles

#### Phase B1 — Tree-sitter static query caching
- [x] add thread-safe static query compilation cache using `std::sync::LazyLock` or `RwLock<HashMap<(Language, &'static str), Arc<Query>>>` in `packages/atlas-parser/src/query_helpers.rs`
- [x] update `compile_static_query` to borrow or clone `Arc<Query>` instead of compiling raw strings on every call
- [x] update `packages/atlas-parser/src/lang/rust/facts.rs` (`RustSyntaxFacts::extract` and `rust_query_matches`) to borrow the cached static Rust query
- [x] update all bundled language parsers (`bash.rs`, `c.rs`, `cpp.rs`, `csharp.rs`, `css.rs`, `go/facts.rs`, `html.rs`, `javascript/visit.rs`, `php.rs`, `ruby.rs`, `scala.rs`, `java/mod.rs`, `python.rs`) to borrow cached static queries
- [x] add concurrency regression test verifying multi-threaded parallel parses share cached queries without data races or memory leaks
- [x] gate: full `atlas build` CPU cycles in `ts_query__perform_analysis` and `ts_query__analyze_patterns` drop to < 0.1%, cutting build wall-clock time by ≥ 40%

#### Phase B2 — Parser regex compilation caching
- [x] replace per-call `Regex::new` in `packages/atlas-parser/src/lang/sql.rs` with `std::sync::LazyLock<Regex>`
- [x] replace per-call `Regex::new` in `packages/atlas-parser/src/lang/csharp.rs` and `packages/atlas-parser/src/lang/markdown.rs` with `std::sync::LazyLock<Regex>`
- [x] add regression tests ensuring regex match behavior and parse output remain identical

#### Phase B3 — SQLite bulk transaction and statement tuning
- [x] replace repeated dynamic `conn.execute` in `packages/atlas-store-sqlite/src/store/mutation.rs` (`do_replace_file_graph`) with prepared statements or `conn.prepare_cached`, eliminating 161k+ redundant `sqlite3_prepare_v2` parsing calls across nodes and edges
- [x] pre-serialize default `RepoProvenance` in `do_replace_file_graph` and eliminate per-node/per-edge `extra_json` map cloning in `upsert_repo_provenance_json`
- [x] tune build-time SQLite PRAGMAs (`synchronous = NORMAL`, `temp_store = MEMORY`, `cache_size = -64000`) for the full build pipeline transaction
- [x] verify index insertion throughput and ensure WAL checkpointing is fast and consistent

#### Phase B4 — AST allocations and allocator optimization
- [x] audit and eliminate redundant `IndexMap<String, Value>` clones in `atlas_core::Node` construction during AST visitor emission
- [x] evaluate and benchmark `mimalloc` / `jemalloc` global allocator against glibc malloc under Rayon concurrency on release builds
- [x] gate: full `atlas build` on the repository runs in ≤ 18 seconds with all tests, clippy, and fmt passing

---

### Portable Artifact Identity Patch

Artifact repo scope is now portable: `repo_fingerprints` (migration 013, registry remote-derived) is the read-side anchor, and absolute roots are no longer authoritative filter keys. The artifact `identity_value` is still not portable, though. Hook and handoff artifacts build it as `{repo_root}:{label}` (`packages/atlas-agent-events/src/service.rs`, `actions.rs`, `wake_pack.rs`), so the same recurring handoff after a move computes a different `source_id` and duplicates history on the next save.

`repo_roots` stays in frontmatter as display/debug provenance captured at write time. Do not remove it; the fingerprint is the portability mechanism.

Rules:

- new artifacts must derive identity from a portable anchor (repo fingerprint, or label plus explicit repo scope), never an absolute root
- do not rewrite legacy `identity_value` in place: `source_id = sha256(identity_kind \0 identity_value \0 content)` and is referenced by chunks, resume snapshots, URIs, and experience edges
- keep dedupe deterministic and idempotent across machines and checkout paths

#### Work items

- [x] replace `format!("{repo}:{label}")` identity construction with a portable seed in `packages/atlas-agent-events/src/service.rs`, `actions.rs`, and `wake_pack.rs`; prefer the repo fingerprint, falling back to the current root only when no remote is registered
- [x] keep `identity_kind = artifact_label` and carry repo scope separately (`repo_roots`, `repo_fingerprints`) so identity never encodes a path
- [x] add a dedupe regression test: save the same label from two registered roots that share a remote and assert a single artifact id
- [x] document the identity contract in `docs/PLAN-MARKDOWN-STORAGE.md`

#### Legacy migration (separate, explicit decision)

- [x] decide whether to renumber legacy artifacts (`id` / filename / chunk ids) with a reference rewrite; do not do it implicitly
- [x] if approved, add `atlas index migrate-identity` that computes the old-to-new id mapping, rewrites artifact truth files, updates resume snapshots and URI references, and reports unmapped references

#### Completion criteria

- [x] a moved checkout does not create duplicate artifacts for recurring hook labels
- [x] existing artifacts keep their ids and remain readable
- [x] new artifacts' `identity_value` never embeds an absolute repo root

---

### Durable Path Privacy Patch

Durable markdown must not expose the local workspace layout. Absolute repo roots
are non-portable across machines and usernames, and committed `.atlas` records
are shared with teammates. Portability and privacy are now handled by repo
fingerprints, while absolute roots remain local derived state only.

Rules:

- committed markdown never embeds an absolute root in frontmatter or identity
- the local content/session databases keep roots for scoping and exact-path fallback
- identity seeds are remote-derived fingerprints, or path-derived hashes when no remote is registered

#### Work items

- [x] artifact truth files omit `repo_roots` and `repo_ids`; only `repo_fingerprints` is persisted
- [x] artifact rebuilds resolve local `repo_roots` from fingerprints and drop legacy roots from truth
- [x] decision, feedback, memoir, overview, session, and experience markdown omit `repo_root`
- [x] session markdown imports derive the local root from the `.atlas` parent (or the database directory for custom `--db` layouts)
- [x] `portable_repo_seed` never embeds a plaintext root; the fallback is a path-derived fingerprint
- [x] `atlas index migrate-identity` rekeys legacy identities, scrubs payload `repo_root` values, rebuilds the content index, and rewrites session/markdown references
- [x] document the local-only root rule and identity contract in `docs/PLAN-MARKDOWN-STORAGE.md`

#### Completion criteria

- [x] no committed `.atlas` markdown contains an absolute repo root
- [x] moved checkouts keep artifact scoping through fingerprints
- [x] legacy artifacts can be migrated explicitly with reference updates

---

### Ingestion & Update Performance Patch

Scope: speed up `atlas build` and `atlas update` ingestion by eliminating SQLite write/delete bottlenecks, parallelizing and batching `reconcile_call_targets`, scoping post-processing passes on incremental updates, deduplicating `extra_json` repo provenance to shrink `worldtree.db`, and removing redundant CLI DB opens and coverage rescans — without altering graph semantics, determinism, or CLI/MCP output contracts.

Baseline (2026-12-28 profile on release binary `1.7.21`, this repository: 1,650 tracked, 1,319 parsed, 33,086 nodes, 118,124 edges, `worldtree.db` 280 MB):
- Fresh `atlas build --dry-run --no-backup` (scan + hash + parse only): **2.83 s**
- Fresh `atlas build --no-backup`: **18.34 s** (scan/parse/persist/chunks `6.41 s`, `refresh_import_edges` `0.33 s`, `refresh_heritage_edges` `0.31 s`, `reconcile_call_targets` `8.48 s`, `apply_reference_edges` `0.02 s`, `refresh_doc_mentions` `0.62 s`, `fold_duplicate_edges_for_repo` `1.40 s`, coverage + post-build CLI opens `0.47 s`)
- Rebuild on populated DB (`--no-backup` / with backup): **25.40 s** / **26.42 s** (+`5.0–6.7 s` upfront 1,474x per-file `delete_file_graph_for_repo`, +`1.0 s` backup + `PRAGMA quick_check`)
- 1-file `atlas update --files packages/atlas-engine/src/build.rs` (`--no-backup` / with backup): **2.86–3.09 s** / **3.66 s** (actual parse + write + reconcile `0.12 s`; full-repo post-passes `1.90 s`; CLI opens + health probe + coverage `0.92 s`; backup `0.80 s`)
- 0-file no-op `atlas update --no-backup`: **0.50 s**
- DB storage profile: `edges` 92 MB (avg `extra_json` 403 B), `nodes` 29 MB (avg `extra_json` 471 B), 18 secondary indexes across `nodes` (11) and `edges` (7) (~115 MB).

Rules:
- preserve deterministic node/edge/import/heritage/call/mention/fold graph output and multi-repo isolation
- keep every touched module below 1,000 LOC; split `mutation_replace.rs`, `call_resolution.rs`, `evidence.rs`, and `update.rs` into submodules before growing them
- keep pre-write backup fail-closed semantics intact (`--no-backup` remains explicit opt-out)
- preserve CLI and MCP JSON schemas and golden snapshots
- measure each phase gate on the release binary against the 2026-12-28 baseline

#### Phase I1 — Repo-wide clear and single-pass file read/hash

- [x] add `Store::clear_repo_graph(&mut self, source_repo_id: &str)` in `packages/atlas-store-sqlite/src/store/mutation.rs` deleting repo edges, `retrieval_chunks`, `vec_index` entries, FTS entries, nodes, and files in a single transaction
- [x] replace the per-file `delete_file_graph_for_repo` loop in `packages/atlas-engine/src/build.rs` with `clear_repo_graph` (or diff against `stored_hashes`/`stored_parser_keys` when incremental reuse applies, preserving stale-slice replacement and Phase 9 `parser_key` invalidation)
- [x] add `atlas_repo::hash_bytes(&[u8]) -> String` in `packages/atlas-repo/src/hash.rs`
- [x] eliminate double/triple disk reads in `packages/atlas-engine/src/build.rs` and `packages/atlas-engine/src/update.rs` by reading file bytes once in the Rayon parse worker and hashing the in-memory buffer
- [x] add multi-repo tests verifying `clear_repo_graph` clears only the target `source_repo_id` across `files`, `nodes`, `nodes_fts`, `edges`, and `retrieval_chunks`
- [x] gate: rebuild-on-populated-DB `--no-backup` drops by ≥ 5.0 s (≤ 20.0 s)

#### Phase I2 — Call-target reconciliation speedup (`reconcile_call_targets`)

- [x] switch `nodes_by_file_for_repo`, `edges_by_file_for_repo`, `callable_nodes_by_name`, and `type_nodes_by_name` in `packages/atlas-store-sqlite/src/store/graph.rs` from `conn.prepare` to `conn.prepare_cached`
- [x] add a bulk lightweight callable/type lookup query in `packages/atlas-store-sqlite/src/store/graph.rs` returning `(language, name, kind, file_path, qualified_name, parent_name, repo_id, is_interface_method)` without deserializing full `extra_json` blobs
- [x] refactor `packages/atlas-engine/src/call_resolution.rs` and `packages/atlas-engine/src/package_resolution.rs` to borrow candidates from the preloaded index instead of cloning `Vec<Node>` per call edge, and parallelize per-file resolution with Rayon
- [x] add `Store::apply_edge_mutations_transactional_for_repo` in `packages/atlas-store-sqlite/src/store/mutation_replace.rs` to `UPDATE` only modified edges by `id` and `DELETE` dropped self-loops in one transaction instead of calling `rewrite_file_edges_for_repo` per file
- [x] add parity and determinism tests asserting identical resolved call edges, tiers, confidences, and reachability summaries across repeated runs
- [x] gate: `reconcile_call_targets` drops from 8.48 s to ≤ 1.5 s on full build

#### Phase I3 — SQLite write-path batching, zero-copy canonicalization, and WAL tuning

- [x] update `canonicalize_parsed_file` and `canonicalize_graph_slice` in `packages/atlas-store-sqlite/src/store/helpers.rs` to validate paths in place without deep-cloning `Node`/`Edge` vectors when already canonical
- [x] add a fresh-repo insert path in `do_replace_file_graph` (`packages/atlas-store-sqlite/src/store/mutation_replace.rs`) and `replace_chunks_for_parsed_files` (`packages/atlas-store-sqlite/src/store/retrieval.rs`) skipping per-file `old_nodes`/`DELETE`/chunk `SELECT` queries when replacing an empty repo slice, and use `prepare_cached` in `retrieval.rs`
- [x] combine file graph writes, owner metadata upserts, `parser_key` writes, and chunk upserts into one transaction per batch in `packages/atlas-engine/src/build.rs` and `packages/atlas-engine/src/update.rs`, removing un-transacted autocommits and `chunk_owned` `ParsedFile` clones in `update.rs`
- [x] remove per-batch `PRAGMA` re-execution and `PRAGMA wal_checkpoint(PASSIVE)` inside `replace_files_transactional_for_repo`; set `PRAGMA wal_autocheckpoint = 0` during bulk build and execute one checkpoint at build completion
- [x] add tests covering mid-batch rollback atomicity and exact parity of persisted files, owners, parser keys, nodes, edges, and chunks
- [x] gate: scan + parse + persist phase drops from 6.41 s to ≤ 4.2 s on fresh build

Phase I3 note: after Phase I5 removed redundant `extra_json` provenance bloat
and staged deferred secondary indexes + FTS5 rebuild, fresh-build scan + parse +
persist dropped from 6.41 s to 3.23 s (2.54 s pre-index + 0.69 s stage-1 FTS/node
index rebuild; ~3.58 s including tail edge indexes; passes ≤ 4.2 s gate).

#### Phase I4 — Incremental post-processing passes and SQLite query fixes

- [x] replace `confidence_tier LIKE ?2` in `Store::delete_edges_by_tier_prefix_for_repo` (`packages/atlas-store-sqlite/src/store/mutation.rs`) with an indexed range predicate (`confidence_tier >= ?2 AND confidence_tier < ?3`) and assert `EXPLAIN QUERY PLAN` uses range bounds on `idx_edges_repo_confidence_tier`
- [x] optimize `Store::fold_duplicate_edges_for_repo` (`packages/atlas-store-sqlite/src/store/evidence.rs`) to filter duplicate `(source_qualified, target_qualified, kind)` groups in SQL before JSON parsing, add a `file_paths: Option<&[String]>` scope for incremental `update`, and use `prepare_cached` for row updates
- [x] share one preloaded repo node snapshot across `refresh_import_edges`, `refresh_heritage_edges`, `apply_reference_edges`, and `refresh_doc_mentions` during full `build`, and batch all `replace_doc_mention_edges_for_repo` writes in one transaction per pass
- [x] add file/export-change scoping to `refresh_import_edges`, `refresh_heritage_edges`, `apply_reference_edges`, and `refresh_doc_mentions` during `update_graph` so unchanged importers/docs are skipped when no relevant exports or markdown files changed
- [x] add incremental-vs-full parity tests covering added, modified, renamed, and deleted code and markdown files
- [x] gate: 1-file `atlas update --no-backup` post-processing drops from 1.90 s to ≤ 0.15 s; full-build `fold_duplicate_edges_for_repo` drops from 1.40 s to ≤ 0.35 s

Phase I4 note: 1-file `atlas update --no-backup` post-processing dropped from
1.90 s to 0.061 s (31x faster; passes ≤ 0.15 s gate). After Phase I5 pruned 5
redundant indexes and deferred tail edge indexes past duplicate folding,
full-build `fold_duplicate_edges_for_repo` dropped from 1.40 s to ~0.31 s
(0.676 s combined `doc_mentions` 0.124 s + `CREATE INDEX idx_edges_order`
0.245 s + fold ~0.307 s; passes ≤ 0.35 s gate).

#### Phase I5 — DB size reduction (`extra_json` provenance deduplication and index audit)

- [x] stop duplicating `repo_id`, `repo_root`, and `repo_provenance` JSON inside every `nodes.extra_json` and `edges.extra_json` row in `packages/atlas-engine/src/annotate.rs` and `packages/atlas-store-sqlite/src/store/mutation_replace.rs`; hydrate `repo_provenance` from a per-`Store` cached `repos` map in `row_to_node`/`row_to_edge` (`packages/atlas-store-sqlite/src/store/helpers.rs`)
- [x] audit all 18 indexes on `nodes` and `edges` with `EXPLAIN QUERY PLAN` across query/search/trace/update workloads and add an additive migration dropping redundant single-column indexes shadowed by `(source_repo_id, ...)` composite indexes
- [x] evaluate deferring non-unique secondary index creation on empty-DB fresh builds and re-creating indexes after bulk insert
- [x] add backward-compatibility tests proving legacy DBs with embedded `repo_provenance` deserialize identically and `doctor`/`db_check` provenance checks stay green
- [ ] gate: `worldtree.db` size drops from 280 MB to ≤ 120 MB; pre-write backup + `PRAGMA quick_check` drops from 0.80–1.02 s to ≤ 0.35 s

Phase I5 note: pre-write backup + `PRAGMA quick_check` passes (`PRAGMA quick_check`
0.248 s; 1-file update backup delta 0.341 s ≤ 0.35 s; rebuild backup delta
0.02–0.26 s; `doctor db_integrity` pass). `worldtree.db` shrank from 282.36 MB
to 172.81 MB (-109.55 MB / -38.8%; 159.55 MB post-`VACUUM`), above the ≤ 120 MB
target because `dbstat` shows a 147.1 MB irreducible non-provenance payload for
32.6k nodes + 120k edges (`edges` 44.9 MB, `nodes` 17.5 MB, 13 retained
indexes + autoindexes 70.9 MB, `retrieval_chunks` 10.6 MB, `nodes_fts` 3.2 MB).
Fresh `atlas build --no-backup` dropped from 18.34 s to 6.51–6.70 s.

#### Phase I6 — CLI lifecycle connection reuse and coverage fast-path

- [x] reuse one `Store` handle across `prepare_graph_store_rebuild`, `begin_build_for_repo`, `build_graph`/`update_graph`, `finish_build_for_repo`, and `persist_build_recovery_metadata` in `packages/atlas-cli/src/commands/graph/{build,update}.rs` instead of opening SQLite 5 times
- [x] compute `CoverageSummary` in `packages/atlas-engine/src/build.rs` directly from `collect_supported_files_with_stats` instead of re-running `git ls-files` and 8 KiB file reads in `packages/atlas-engine/src/coverage.rs`
- [x] pass the active `ParserRegistry` (instead of rebuilding `ParserRegistry::with_defaults()`) in `packages/atlas-engine/src/update.rs`, and skip full-worktree coverage rescans on no-op or modify-only updates
- [x] avoid running duplicate `PRAGMA quick_check` calls between `inspect_graph_store_health` and `pre_write_backup` when the DB was just verified within the same command
- [x] add CLI regression tests asserting byte-identical JSON/text build and update outputs (coverage fields, recovery metadata, no-op update)
- [x] gate: 0-file no-op `atlas update --no-backup` drops from 0.50 s to ≤ 0.10 s; 1-file `atlas update --no-backup` runs in ≤ 0.30 s

Phase I6 note: `Store::open` count per CLI `build`/`update` dropped from 5–6 to
1; 0-file no-op `atlas update --no-backup` dropped from 0.50 s to 0.093–0.095 s
(0.062 s with `--staged`; passes ≤ 0.10 s gate); 1-file `atlas update --no-backup`
dropped from 2.86–3.09 s to 0.177–0.183 s (passes ≤ 0.30 s gate; with backup
0.561 s fresh-TTL / 0.600 s stale-TTL with backup_ms 133 ms confirming no
duplicate `PRAGMA quick_check`); fresh `atlas build --no-backup` 6.13 s (engine
5.59 s), rebuild on populated DB 6.08 s (engine 5.61 s).

#### Phase I7 — Release validation

- [x] run `cargo fmt --all -- --check`
- [x] run `cargo clippy --workspace --all-targets -- -D warnings`
- [x] run `cargo test --workspace`
- [x] build release binary (`cargo build --release`) and record before/after timings for fresh build, rebuild, 1-file update (with and without backup), no-op update, and `worldtree.db` size
- [x] verify node counts, edge counts, confidence mix, and query outputs match the pre-patch baseline

Phase I7 note: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` (14.07 s), and `cargo test --workspace` (3,515 passed, 0 failed, 4 ignored) pass. `cargo build --release` produced git `29d6e41` dirty. Release timings on this repo (1,661 scanned / 1,328 parsed; CLI engine time / shell wall time): fresh `atlas build --no-backup` **6.10 s / 8.10 s** (vs 18.34 s baseline; ≤ 5.5 s target still missed); rebuild on populated DB `--no-backup` **6.22 s / 7.86 s** (vs 25.40 s baseline; ≤ 6.0 s target still missed); 1-file `atlas update --no-backup --files packages/atlas-engine/src/build.rs` **0.14 s / 0.55 s**; 1-file with backup **0.22 s / 0.88 s** stale-TTL (backup 26 ms) and **1.38 s / 1.77 s** fresh-TTL (backup 1.22 s reflink verification); 0-file no-op `atlas update --no-backup --staged` **0.02 s / 0.29 s**; fresh `worldtree.db` **181,592,064 B = 173.2 MiB** (vs 280 MB baseline; ≤ 120 MB target remains blocked by the payload floor documented in the Phase I5 note). Baseline parity against the pre-patch `1.7.21` binary on the same tree: node semantic sets are identical (32,497 nodes; build reports 32,595 inserted); the new edge set is an exact superset of the old 119,289 edges plus 882 Markdown mention edges (870 `markdown_mention` + 12 `markdown_mention_path`) from the documented Phase I4 multi-heading overwrite fix; confidence mix matches except `extracted` +882 for those edges (`extracted` 42,624 vs 41,742; `inferred` 9,823; `ambiguous` 67,700). `trace` output is byte-identical; `query` result sets and ordering match (minor score deltas from the added mention edges); `context` adds only the expected mention-derived neighbours and omits per-node `repo_provenance` now hoisted/deduplicated by Phase I5. Also adjusted `context::tests::budget::token_budget_refill_restores_units_that_still_fit` from 650 to 600 tokens so trimming drops the edge and non-target node and refill restores the edge that still fits.

#### Patch completion criteria

- [ ] fresh `atlas build --no-backup` on this repo runs in ≤ 5.5 s (down from 18.3 s)
- [ ] rebuild on populated DB `--no-backup` runs in ≤ 6.0 s (down from 25.4 s)
- [ ] 1-file `atlas update --no-backup` runs in ≤ 0.30 s (down from 2.9–3.1 s) and with backup ≤ 0.60 s (down from 3.7 s)
- [ ] 0-file no-op `atlas update --no-backup` runs in ≤ 0.10 s (down from 0.50 s)
- [ ] `worldtree.db` size ≤ 120 MB (down from 280 MB)
- [x] workspace fmt, clippy, unit, integration, and multi-repo isolation tests pass

---

## Additional Backlog

- [ ] add CI-visible parser cache hit-ratio metric and fail when cache reuse drops below configured threshold
- [ ] add thin LSP shim that maps Atlas query/context/impact/reference flows onto standard LSP requests