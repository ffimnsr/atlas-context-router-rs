# Atlas Graph Capability Improvement Plan (Graphify-Derived)

Status: proposed

Implementation tracking: [`ISSUES.md` § Graph Capability Improvement Patch](../ISSUES.md#graph-capability-improvement-patch).
This document is the design/reference; tick the issue checklist as work lands.

Scope: adopt the graph-retrieval, evidence, and adoption mechanics that make
`repo-refs/graphify` effective — deterministic natural-language subgraph query,
confidence-visible edge and path evidence, Markdown mention → symbol
resolution, advisory search-guard hooks, community identity persistence,
rationale capture, MCP-config ingestion, per-language cache invalidation,
coverage honesty, human-facing artifacts, and a reproducible benchmark — without
changing Atlas's SQLite storage model, its determinism, or existing MCP
contracts. It also adds an Atlas-native backup-before-write safety net,
because the patch's migrations and duplicate-edge folding increase
`worldtree.db` write activity.

Source audit basis: `repo-refs/graphify/README.md`, `ARCHITECTURE.md`,
`BENCHMARKS.md`, `docs/how-it-works.md`, `docs/node-summaries-rfc.md`, and
`graphify/{serve,extract,cli,cache,cluster,analyze,report,sections,export,affected,querylog,markdown_resolution,mcp_ingest,pg_introspect,scip_ingest,file_slice,diagnostics,global_graph}.py`
plus `graphify/always_on/agents-md.md`; verified against Atlas `README.md`,
`docs/architecture.md`, `MCP_TOOLS.md`,
`packages/atlas-core/src/{kinds.rs,model/graph.rs}`,
`packages/atlas-store-sqlite/src/store/trace.rs`,
`packages/atlas-engine/src/{communities.rs,update.rs,parser_fingerprint.rs}`,
`packages/atlas-parser/src/lang/markdown.rs`,
`packages/atlas-docs/src/{generate.rs,export.rs}`, and `packages/atlas-history`.

Goal: close the verified gaps where graphify is stronger — question answering
instead of identifier lookup, visible evidence instead of hidden confidence,
docs↔code linking, enforced graph-first behavior, stable communities, and
human-legible artifacts — while keeping every new surface deterministic,
local, and fail-closed.

Non-goals:

- no LLM semantic extraction, no PDF/image/video/audio ingest, no embeddings in
  the new surfaces; `ask` is lexical scoring plus graph traversal only
- no whole-file `graph.json` store, no NetworkX-style portable artifact
  replacing `.atlas/worldtree.db`; SQLite stays the code-graph truth
- no per-tool editor config files; the AGENTS.md policy that Atlas never
  writes `.mcp.json`, `.claude/settings.json`, etc. is unchanged
- no global `~/.atlas` merged multi-repo graph replacing the repo registry and
  multi-repo store model
- no duplication of already-shipped surfaces: `atlas-history` graph diff,
  `doctor` offloaded-parser warnings, hook-driven graph refresh,
  `atlas docs generate` + Mermaid/DOT export, `resolve_symbol` ambiguity
  handling, `find_duplicates`, `db_check`/`debug_graph`
- no adoption of graphify's self-reported benchmark numbers as ground truth;
  Atlas builds its own reproducible benchmark
- no blocking hook behavior by default; the search guard is advisory and
  fails open

## 0. Core Design Rules (mandatory)

- `query_graph` keeps its exact-symbol contract byte-stable. Natural-language
  questions go to a new `ask` surface; never overload the existing grammar.
- Provenance labels are derived read-time from existing `Edge.confidence` and
  `Edge.confidence_tier`. Do not rewrite tier strings, do not add a label
  column.
- Store boundaries hold: graph facts enter `worldtree.db` through
  build/update only; decision links live in `session.db`; generated artifacts
  live under `.atlas/docs/`; hook guard emits advisory text and never writes
  graph tables.
- A verified `worldtree.db` backup exists before any non-dry-run build or
  update writes graph rows; backup or quick-check failure fails closed unless
  explicitly skipped with `--no-backup`.
- Every new surface is deterministic: fixed tie-breaks, fixed budgets,
  stable output for the same graph, no wall-clock or hash-seed dependence.
- Every model-facing string that originates from repository content passes
  one shared sanitizer: control characters stripped, whitespace collapsed,
  length capped, secrets redacted before truncation.
- Hook guard fails open on every error path and never blocks unless strict
  mode is explicitly configured.
- MCP config ingestion never reads env var values; only names become nodes.
- Keep every touched module under 1,000 LOC: new functionality goes into new
  files (`ask.rs`, `ask_render.rs`, `doc_mentions.rs`, `text_safe.rs`,
  `mcp_config.rs`, `html.rs`) and existing large modules split instead of
  growing.
- CLI flags and MCP tool inputs stay synced; `MCP_TOOLS.md` is regenerated
  from descriptors, never hand-edited; agent guidance changes land in
  `packages/atlas-cli/skill-data/` with `skills.rs` and install tests kept
  aligned.

---

## 1. Current State and Source Audit

### 1.1 Verified gaps (graphify has it, Atlas does not)

| # | Capability | Graphify source | Atlas today | Phase |
|---|---|---|---|---|
| 1 | Edge provenance labels + multi-site evidence | `build.py` `_CONFIDENCE_RANK`, `_fold_also_seen`, `edge_evidence` | `Edge` has `confidence: f32` + ad hoc `confidence_tier` strings, single `file_path`/`line` per edge; labels not exposed or used for ranking | 1 |
| 2 | Natural-language question → scoped subgraph | `serve.py` `_score_query`, `_pick_seeds`, `_query_graph_text` | `query_graph` rejects natural language by design; `get_context` requires symbol/file target | 2 |
| 3 | Confidence-ranked shortest path | `serve.py` `_weakest_shortest_path`, `_path_hub_penalty`, `_path_confidence_line` | `trace_call_path` returns the first BFS route, no route comparison, no path confidence | 3 |
| 4 | Markdown code-span → symbol edges | `markdown_resolution.py` | `markdown.rs` emits headings, fenced-code `Variable` nodes, link `Import` nodes only — no doc→symbol edges | 4 |
| 5 | Pre-tool-use search guard + graph hints | `cli.py` `_run_hook_guard`, `_graph_hint`, `_hint_text` | `pre-tool-use` events are recorded; no advisory output, no graph hint | 5 |
| 6 | Community quality + identity persistence | `cluster.py` hub exclusion, splits, `remap_communities_to_previous`, `label_still_applies`, partition cache | `communities.rs` plain Louvain; `persist_communities` deletes and recreates all rows every run → name/id churn | 6 |
| 7 | Rationale as first-class graph text | `extract.py` `_extract_python_rationale`, `# NOTE:`/`# WHY:` prefixes | code comments/docstrings not captured anywhere in the graph | 7 |
| 8 | MCP config layer as graph | `mcp_ingest.py` (servers, commands, packages, env names; values never read) | `.mcp.json` etc. not indexed | 8 |
| 9 | Per-language cache invalidation | `cache.py` `v{version}-s{schema}-g{grammars}` namespaces, grammar fingerprint, stale sweep | `parser_fingerprint.rs` whole-config fail-closed; any extractor change forces full rebuild | 9 |
| 10 | Corpus coverage honesty | `report.py` unclassified count + top extensions + warning | `doctor` warns on offloaded extensions only; status/build summary show no scanned-vs-represented picture | 10 |
| 11 | Human-facing report / wiki / interactive HTML | `report.py`, `wiki.py`, `exporters/html.py`, `callflow_html.py` (commit-refreshed) | `atlas docs generate` writes 5 reference Markdown files; Mermaid/DOT export exists; no architecture report, no wiki, no interactive HTML, no hook refresh | 11 |
| 12 | Reproducible benchmark | `BENCHMARKS.md`, `benchmark.py` `run_benchmark` | README microbench only; no accuracy/token benchmark, no user-runnable benchmark command | 12 |
| 13 | SQL schema graph + SCIP import path | `pg_introspect.py`, `scip_ingest.py` (simplified, unwired) | no SQL parser at all; no SCIP import | 13 |
| 14 | Query-log feedback + deterministic file synopsis | `querylog.py`, `reflect.py`, `docs/node-summaries-rfc.md` | experience ledger exists but stays empty; no file synopsis | 14 |

### 1.2 Verified already covered — do not duplicate

| Capability | Atlas coverage |
|---|---|
| Graph diff between snapshots | `packages/atlas-history/src/diff.rs` (`diff_snapshots`, `architecture_diff`, node/edge diffs) |
| Dangling-edge/orphan diagnostics | `db_check`, `debug_graph`, `doctor` |
| Hook-triggered graph refresh | `atlas-agent-events` hook actions already refresh the graph |
| Markdown section reads | `get_docs_section` resolves heading sections at read time |
| Symbol ambiguity reporting | `resolve_symbol` returns candidate lists |
| Duplicate-callable detection | `find_duplicates` |
| Offloaded-language warning | `doctor` warns for tracked offloaded extensions with no parser |
| Oversized-doc chunking | content-store chunking covers bounded reads |

### 1.3 Baseline (Phase 0 records)

Record before any patch work: `cargo test --workspace` result, release binary
size, `atlas --json status` output, a `trace_calls` JSON snapshot for two
connected symbols, and two consecutive `atlas communities detect` runs on this
repository to measure current community name/id churn.

### 1.4 Patch-induced write risk

Not a graphify gap — graphify's `graph.json` is atomically replaced whole —
but this patch makes `worldtree.db` writes heavier (duplicate-edge folding,
`files.parser_key` and `communities.member_signature` migrations) while
`atlas build` is already destructive (it clears file graphs before
rebuilding). SQLite databases corrupt on power loss, process kill, or
disk-full mid-write, so a verified pre-write backup is a prerequisite for the
rest of the patch.

---

## 2. Target Design

### 2.1 Edge provenance model

Read-time labels over existing fields — no schema churn:

```rust
pub enum ProvenanceLabel { Extracted, Inferred, Ambiguous }

pub fn provenance_label(confidence: f32, tier: Option<&str>) -> ProvenanceLabel;
```

Mapping:

- `Extracted`: tiers `definite`, `same_file`, `imports`, `markdown_link`
  (parser-verified structural edges)
- `Inferred`: tiers `text`, `same_package`, receiver/import-resolution tiers;
  label carries `score = confidence`
- `Ambiguous`: unknown tier, or `confidence < 0.5` unresolved-text targets;
  surfaces flag these for review instead of hiding them

`also_seen` evidence: engine assemble folds duplicate
`(source_qn, target_qn, kind)` rows into one winner row (highest confidence)
plus `extra_json.also_seen: [{file_path, line, confidence, confidence_tier}]`,
capped at 8 entries, weakest first. `Store::edge_evidence` returns the row plus
its copies; `symbol_neighbors` and `trace_calls` expose it.

`list_graph_stats` and `atlas --json status` gain
`confidence_mix: { extracted, inferred, ambiguous, by_tier }`.

### 2.2 `ask` — deterministic question → subgraph

New surface; `query_graph` untouched.

Types in new `packages/atlas-search/src/ask.rs`:

```rust
pub struct AskOptions {
    pub question: String,
    pub mode: AskMode,          // Bfs (default) | Dfs
    pub depth: u32,             // 1..=6, default 3
    pub token_budget: usize,    // default 2000
    pub edge_kinds: Vec<EdgeKind>, // default: Calls, References, Imports,
                                   // Contains, Implements, Extends, Tests
    pub seeds: Vec<String>,      // optional explicit QN / name / file path
    pub demote_docs: bool,      // default true
}

pub struct AskSeed { pub qn: String, pub score: f64, pub matched_terms: Vec<String> }

pub struct AskResult {
    pub seeds: Vec<AskSeed>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
    pub ambiguity: Option<AmbiguityReport>, // refusal with candidates
    pub warnings: Vec<String>,               // near-tie, stale graph
    pub rendered: String,                    // token-budgeted text
}
```

Scoring (single pass over candidate nodes, reusing `tokenize.rs` terms):

- tiers: exact `name` / `qualified_name` tail = 100.0; prefix = 40.0;
  substring = 10.0; `file_path` segment hit = 5.0; rationale/extra_json text
  hit = 5.0
- IDF weighting per term over the candidate set; full-question exact match
  gets `100.0 * max_idf`
- coverage scaling: per-term tier sum multiplied by
  `(matched_terms / total_terms)^2` so one common-word collision cannot bury
  multi-term matches
- per-term singleton winners collected in the same pass; every query term with
  any match is guaranteed one seed
- relational intent words (`calls`, `uses`, `imports`, `references`,
  `implements`, `extends`, `tests`) excluded from the seed guarantee but stay
  in ranking
- demotion multiplier 0.3 for `is_test` nodes, doc-suffix paths and docs
  directories unless the question itself contains test/doc words
- seed selection: top 3 by score with 0.2 gap-ratio cutoff, per-normalized-
  label dedup, plus per-term guarantee seeds
- explicit `seeds` skip scoring; unresolved seed is reported, never guessed

Refusals and warnings:

- question that exactly equals 2+ node names → refusal listing up to 5
  candidates (exit code 3)
- no match at all → exit code 4
- top two scores within 10% → near-tie warning naming the runner-up

Renderer in new `ask_render.rs` (token-budgeted text, seeds first so seeds
survive truncation): header line with graph node count, traversal mode and
depth, seeds, resolved edge-kind filters, nodes found; node lines
(`kind name [qn] file:line`); edge lines with relation + provenance label +
score; truncation footer.

Surfaces:

- CLI: `atlas ask "<question>"` with `--mode bfs|dfs`, `--depth`, `--budget`,
  `--edge-kind` (repeatable), `--seed` (repeatable), `--no-doc-demotion`,
  `--json`; exit codes 0 / 3 (ambiguous) / 4 (no match)
- MCP: new `ask_graph` tool, stable-object result contract, output schema in
  `packages/atlas-mcp/src/tools/registry/output_schemas/ask.rs`
- MCP_TOOLS.md regenerated through the existing descriptor flow
- skill-data core reference updated with the ask workflow; `skills.rs` and
  install tests kept aligned

### 2.3 Path evidence

`trace.rs` upgrades:

- among equal-length shortest paths, choose by
  `(hub_penalty, weakest_provenance, deterministic tie-break)`:
  hub penalty counts intermediate `NodeKind::Import` nodes (stdlib/package
  stubs); weakest provenance ranks by Phase 1 label then lowest confidence
- enumerate at most 256 equal-length routes (bounded, reported when capped)
- `TracePathResult` gains `path_confidence:
  Option<{ label, weakest_hop_index, weakest_edge_qn, score }>`,
  `routes_considered`, `routes_capped`
- directed search by default; no-path result suggests retrying with
  `direction: both`
- near-tie endpoint warning when top two endpoint scores are within 10%
- `trace_calls` and `atlas trace --to` print
  `Path confidence: INFERRED (weakest hop 2: calls, score 0.65)`

### 2.4 Markdown mention → symbol resolution

Parser (`markdown.rs`) records inline code spans that read as identifiers
(`Widget`, `render()`, `pkg.Widget`, `src/mod.rs::Widget::render`) as mention
markers on the containing heading node (`extra_json.mentions`, bounded per
section). Resolution runs as a new engine pass
`packages/atlas-engine/src/doc_mentions.rs` after all files are parsed, over
the full label→QN index, fail-closed:

- path-qualified mention: resolve cited file by exact repo-relative path, then
  unique segment-aligned suffix; explicit `./`/`../` cites confined to the
  document's directory; walk `Contains`/`Defines` owner chain for
  `mod.rs::Widget::render`; edge confidence 1.0, tier `markdown_mention_path`
- bare mention: binds only when exactly one callable/type node
  (`Function`, `Method`, `Class`, `Struct`, `Interface`, `Trait`, `Enum`)
  carries that label case-sensitively; data nodes (`Variable`, `Constant`) and
  JSON-key-like labels excluded; confidence 0.95, tier `markdown_mention`
- dotted qualifiers must match the owner chain labels or path segments;
  `time.sleep` never lands on a repo-local `sleep`
- prose-like bare labels (no `_`, no camelCase) require section-scoped
  evidence: the citing section must also mention the owning class or the
  defining file path
- ambiguity → no edge, counted as `mention_ambiguous` in the pass summary
- emitted edge kind: `References`, source = heading node QN

The pass re-runs at the end of every build/update (cheap: mention markers +
label index), so doc edits and code edits both refresh the links.

### 2.5 Advisory search guard and model-facing text hygiene

New shared sanitizer `packages/atlas-core/src/text_safe.rs`:

```rust
pub fn sanitize_model_text(input: &str, cap: usize) -> String; // strip control
    // chars (keep tab/newline per surface), collapse whitespace, cap with …
pub fn is_safe_command_arg(input: &str) -> bool; // ^[A-Za-z0-9_.\-/]+$
pub fn redact_secrets_before_truncate(input: &str, cap: usize) -> String;
```

Applied to: hook hints, ask renderer output, rationale text, docs section
output, HTML/wiki/report rendering, and every suggested shell command (quote
only when `is_safe_command_arg`).

Guard in the shared hook pipeline (`packages/atlas-agent-events` + CLI hook
runtime), advisory by default, fail open on every error:

- trigger on `pre-tool-use` with search-like tool input (`Grep` pattern, or
  Bash invoking grep/rg; Bash file-read via cat/head/tail/sed -n treated as a
  read of that file)
- extract up to 3 identifier-like pattern terms (regex escapes and
  declaration keywords dropped) or the read target's repo-relative path
- query the store: top label matches for the terms, or the file's top symbols
  by line; emit advisory context naming a suggested command
  (`atlas ask "<terms>"`, `atlas context <symbol>`) plus up to 5 matching node
  lines, all through `sanitize_model_text`
- budgets: at most one nudge per session per tool target, restated on compact;
  skip out-of-project paths, `.atlas/` outputs, and stale graphs (soften the
  nudge instead of hiding it)
- config: `[hooks] search_guard = "off" | "nudge" (default) | "strict"`;
  strict denies the first Read/Grep of indexed, fresh code once per session
  and redirects to `atlas ask`, everything else stays advisory

### 2.6 Community detection quality and identity persistence

`communities.rs` extensions (options, not behavior change for defaults that
stay off):

- `exclude_hubs_percentile: Option<f64>`: nodes above the percentile are held
  out of partitioning and reattached by majority-vote neighbor community;
  stranded nodes follow their hub; isolates become singleton communities
- split passes: communities over `split_max_fraction` (default 0.25, min size
  10) are re-partitioned on their subgraph; communities with cohesion
  (internal weight / incident weight) below `cohesion_split_threshold`
  (default 0.05, min size 50) are re-split
- `ambiguous_weight` (default 0.5): Phase 1 `Ambiguous` edges contribute
  downweighted modularity so uncertain edges do not glue clusters
- deterministic community order: `(-member_count, sorted member tuple)`
- identity persistence: persist the previous `node_qn → community_name` map
  and a per-community membership signature (`sha256` of sorted members, 16
  hex chars, stored in a `member_signature` column); on re-detection, remap
  new communities to previous names by greedy max-overlap one-to-one matching,
  keep a name only when the signature matches or shared members are a strict
  majority of both sets, assign fresh deterministic names to the rest
- partition cache: topology hash (sorted nodes + edges + params) → cached
  assignment in a store table; cache hit is byte-identical to recompute;
  fail-open on any cache problem

### 2.7 Rationale capture and decision links

Per-language rationale post-passes in new small modules
(`packages/atlas-parser/src/lang/{rust,python,javascript,go}/rationale.rs`),
following the per-LOC rule:

- capture `// NOTE:`, `// WHY:`, `// HACK:`, `/* RATIONALE:` comment forms and
  doc comments (`///`, `"""`, `/** */`) attached to file, type, function, and
  method nodes
- skip auto-generated files for docstring-as-rationale (`DO NOT EDIT`,
  `@generated`, protobuf/OpenAPI markers, Alembic/Django migration shapes)
- storage v1 (no new `NodeKind`/`EdgeKind` migration): owning node gains
  `extra_json.rationale: [{ line, kind: note|why|hack|doc, text }]` with text
  passed through `redact_secrets_before_truncate` (cap 300 chars, redaction
  strictly before truncation)
- rationale text is added to the node FTS document so `query_graph` and `ask`
  match it
- decision links: session.db gains
  `decision_symbol_links (decision_id, qualified_name)` populated when
  decisions are stored (code spans in the body resolved through the same
  rules as §2.4 over `.atlas/decisions/*.md`); `search_decisions` results
  list linked symbols and `get_context` surfaces adjacent decisions for
  target symbols

### 2.8 MCP config ingestion

New extractor `packages/atlas-parser/src/lang/mcp_config.rs`, dispatched by
exact basename: `.mcp.json`, `claude_desktop_config.json`, `mcp.json`,
`mcp_servers.json` (basename dispatch added to the registry).

- 1 MiB size cap; malformed JSON takes the normal parse-error path
- nodes: file node; `mcp_server` → `Module` with transport metadata;
  `mcp_command` → `Import` with global QN `mcp::command::<name>`;
  `mcp_package` → `Package` with global QN `mcp::package::<id>`;
  `env_var` → `Constant` with global QN `mcp::env::<NAME>` — **env var values
  are never read, only key names**
- edges: `Contains` file→server; `References` server→command and
  server→package; `References` server→env node with
  `extra_json: { "relation": "requires_env" }` and tier `mcp_env`
- server nodes are file-scoped QNs so two configs declaring different servers
  under one key do not collide; command/package/env nodes are global so shared
  dependencies link across configs
- args are not persisted; all labels pass `sanitize_model_text`

### 2.9 Per-language cache invalidation

Keep the whole-config `parser_fingerprint` fail-closed gate (it protects
against external-grammar config drift). Add per-language reuse granularity so
extractor rule changes do not force full rebuilds:

- every bundled language module gains `pub const EXTRACTOR_REVISION: u32`,
  bumped when that language's extraction rules change, with the change reason
  recorded beside the constant
- language cache key = `(language, EXTRACTOR_REVISION, grammar ABI version
  from tree_sitter_<lang>::LANGUAGE_VERSION)`
- `files` table gains a `parser_key` column (worldtree store migration);
  build's file-hash reuse additionally requires `parser_key` equality, so a
  revision bump re-extracts only that language's files
- `status` and `doctor` report the current per-language revisions and how many
  files would re-extract on the next build

### 2.10 Coverage, freshness, and stats honesty

- build/update summaries gain `files_scanned`, `files_represented`, and
  `unclassified_top_extensions: Vec<(String, usize)>` (tracked files whose
  extension maps to no parser), plus a one-line verdict
- `atlas status` and `doctor` print the coverage block; JSON fields keep the
  same names
- one `is_structural_node(&Node)` predicate (File, Import, Package
  scaffolding) is used by every node-count figure in insights metrics,
  communities, and generated docs so scaffolding never inflates counts
- engine records `built_at_commit` (from `git rev-parse HEAD`) in build
  state; `atlas status` prints it with a compare hint;
  `list_graph_stats` gains `built_at_commit` and Phase 1's `confidence_mix`
- `atlas ask` exit codes documented: 0 answer, 3 ambiguous refusal, 4 no
  match (scoped to `ask` only; other commands unchanged)

### 2.11 Human-facing artifacts and hook refresh

Extend `atlas-docs` (new files per LOC rule):

- `atlas docs report` → `.atlas/docs/ARCHITECTURE_REPORT.md`: corpus coverage
  block (§2.10), god nodes (top-degree real nodes with hub-percentile
  exclusion option), cross-community/cross-module surprising connections,
  import cycles, community table with labels and signatures, suggested
  questions; deterministic, `--timestamp` override like `generate_docs`
- `atlas docs wiki` → one `community-<slug>.md` per community plus `index.md`
  linking god nodes and communities; member lists bounded with `+ N more`
- `DocsExportFormat::Html` + new `packages/atlas-docs/src/html.rs`: single
  self-contained `graph.html` (inline JS, no external assets), community
  colors, click-to-filter, node cap default 5,000 with aggregated
  community view above it, `max_nodes`/`max_edges` honored with
  omitted-counts reporting, every label through `sanitize_model_text`
- opt-in `[hooks] refresh_docs = true`: post-commit/post-merge hook action
  regenerates report/wiki/diagrams into `.atlas/docs/` (hooks already refresh
  the graph; this extends the same action)

### 2.12 Benchmark surface

- `atlas benchmark`: runs a query set (config-provided or auto-derived from
  top-degree real nodes) N times on the current repo; for each query reports
  raw-file-read token estimate vs `atlas context` payload token estimate
  (via `atlas-token-count`), wall time, payload bytes, and hit counts;
  `--json` emits a spend-style ledger; no LLM, no network
- ask accuracy eval: extend the existing retrieval eval bench
  (`packages/atlas-search/benches/retrieval_eval_bench.rs` pattern) with a
  labeled fixture corpus (gold seed sets per question) comparing `ask` seeds
  vs FTS-only ranking; CI-visible threshold so retrieval regressions fail
- README benchmark section updated with the reproducible methodology instead
  of one-off numbers

### 2.13 Extended ingest

- SQL: new `sql.rs` extractor shipped as an external profile
  (`[[parsers.external]] extractor = "sql"`, grammar required at runtime,
  following the shipped offload pattern — keeps the release binary lean):
  tables/views as `Struct` nodes, columns as `Variable` with `Contains`,
  foreign keys and routine `reads_from`/`writes_to` as `References` edges
  (tier `sql_table`); live Postgres introspection is explicitly deferred
  pending a dependency decision (no DB client crate added in this patch)
- SCIP: no bundled protobuf parser; ship a documented example adapter that
  converts `scip index` output into the existing out-of-process parser-plugin
  JSON protocol, plus a fixture test through that protocol
- extension aliases: `[parsers] extension_language = { inc = "php" }` map,
  validated against known language names/profile extractors, honored by
  classification, registry dispatch, and the AST cache key; `doctor` suggests
  alias snippets for top unclassified extensions

### 2.14 Query-log feedback and file synopsis

- opt-in `[search] query_log_path`: JSONL records
  `{ts, kind, question, seeds, nodes_returned, duration_ms, truncated}` for
  `ask` and `query_graph`; off by default; successful ask seed→hit pairs feed
  the existing experience ledger so retrieval tuning is evidence-driven
- file synopsis: new `file_synopsis` postprocess stage; deterministic
  one-sentence synopsis per file node (module docstring/leading comments +
  exported symbol names + top imports + community label), stored as
  `extra_json.synopsis { text, synopsis_version: 1 }`, capped and sanitized;
  surfaced on File-node lines in `ask` and in `get_context` file targets

### 2.15 Backup-before-update safety (Atlas-native)

`atlas build` clears file graphs before rebuilding and `atlas update` writes
graph rows in place; a power loss, process kill, or disk-full mid-write
leaves `worldtree.db` corrupt. Graphify avoids this failure class only
because its store is a JSON file replaced atomically — not adoptable here —
so Atlas adds an online backup safety net instead.

- new `packages/atlas-store-sqlite/src/store/backup.rs`:
  `Store::backup_to(path) -> Result<BackupInfo>` using the `rusqlite`
  `backup` feature (online, WAL-safe snapshot; no raw file copy), followed by
  `PRAGMA quick_check` on the copy; `BackupInfo { bytes, duration_ms,
  quick_check_ok }`
- automatic pre-write backup for every non-dry-run `atlas build` and
  `atlas update`: copy `worldtree.db` — the only database those paths write —
  to `.atlas/backups/worldtree-<UTC timestamp>.db`, then prune older copies
  keeping the newest `backup_keep` (default 2, hard maximum 2)
- fail closed: backup or quick-check failure aborts the run with a clear
  error naming the failed step and deletes a copy that failed quick-check;
  `--no-backup` skips it and says so; config
  `[maintenance] backup_before_write = "on" (default) | "off"` and
  `backup_keep = 2` (valid range 1..=2; values above 2 are rejected at config
  load so at most two backups are ever kept on disk)
- watch mode takes one backup at start and skips per-batch backups by
  default (`backup_watch_batches = false`); dry runs never back up
- `atlas backup` manual command with `--db worldtree|context|session|all`
  (default `worldtree`) and `--keep N` (clamped to at most 2)
- build/update summaries gain
  `backup { path, bytes, duration_ms, quick_check_ok }`; `doctor` reports the
  backup inventory (count, newest path, newest age) and warns when the
  newest backup predates the last build
- `atlas init`/`atlas install` add `backups/` to `.atlas/.gitignore`
  idempotently
- restore stays manual and documented (stop Atlas processes, copy the backup
  over `.atlas/worldtree.db`, run `atlas db-check`); no destructive
  `atlas restore` command in this patch

---

## 3. Implementation Phases

Execution status lives in [`ISSUES.md` § Graph Capability Improvement Patch](../ISSUES.md#graph-capability-improvement-patch).
Keep the checklist aligned when scope changes.

### Phase 0 — Baseline and fixtures

- Record `cargo test --workspace`, release binary size, `atlas --json status`
- Record a `trace_calls` JSON snapshot for two connected symbols
- Run `atlas communities detect` twice and record name/id churn
- Add the ask-eval fixture corpus under
  `packages/atlas-search/tests/support/` (unique labels, dotted names, tests
  vs source, Markdown citations, one ambiguous name)
- Confirm `query_graph` natural-language rejection test stays green

Exit criteria: baselines recorded; fixtures committed; no behavior change.

### Phase 1 — Edge provenance and `also_seen`

- Add `provenance.rs` label mapping + unit tests over every existing tier
- Fold duplicate edges into winner + `also_seen` during assemble (cap 8,
  weakest first) with tests
- Add `Store::edge_evidence` and expose evidence on `symbol_neighbors` and
  `trace_calls`
- Add `confidence_mix` to `list_graph_stats` and `atlas --json status`

Exit criteria: every shipped `confidence_tier` string has a mapping test;
evidence visible in MCP output; stats show the mix.

### Phase 2 — Ask surface

- Add `ask.rs` (options, scoring, seeds, refusal) and `ask_render.rs`
- Wire traversal over store edges with budgets and seeds-first rendering
- Add CLI `atlas ask` with flags, `--json`, exit codes 0/3/4
- Add MCP `ask_graph` with stable-object contract + output schema
- Regenerate `MCP_TOOLS.md`; update skill-data core reference; keep
  `skills.rs` and install tests aligned
- Tests: tier scoring, coverage scaling, per-term seed guarantee, demotion,
  refusal, near-tie warning, budget truncation, MCP schema, CLI parsing

Exit criteria: `atlas ask "..."` answers deterministically on this repo;
`query_graph` output unchanged.

### Phase 3 — Path evidence

- Extend `trace_call_path` with bounded equal-route enumeration, hub penalty,
  weakest-provenance ranking, deterministic tie-break
- Add `path_confidence`, `routes_considered`, `routes_capped` to
  `TracePathResult`; print the confidence line in CLI and MCP
- Add no-path retry hint for direction and near-tie endpoint warning
- Tests: route preference, hub penalty, cap, retry hint

Exit criteria: path output ranks by evidence, not insertion order.

### Phase 4 — Markdown mention resolution

- Emit mention markers from `markdown.rs` (bounded per section)
- Add engine `doc_mentions.rs` pass with the §2.4 rules; run after assemble
  in build and update
- Surface mention edges through existing `cross_file_links` and context paths
- Add `mention_resolved` / `mention_ambiguous` counts to build summary
- Tests: path-qualified, dotted, prose-evidence, relative-confine,
  ambiguity-refusal, incremental re-run on doc-only and code-only edits

Exit criteria: docs citing symbols produce `References` edges; ambiguity never
guesses.

### Phase 5 — Search guard and text hygiene

- Add `text_safe.rs` (`sanitize_model_text`, `is_safe_command_arg`,
  `redact_secrets_before_truncate`) and adopt it on every model-facing
  surface listed in §2.5
- Add advisory guard to the shared hook pipeline with term extraction, graph
  hint lookup, session budgets, staleness softening, and fail-open behavior
- Add `[hooks] search_guard` config with `strict` opt-in deny (first
  Read/Grep per session only)
- Update skill-data guidance and install-test alignment
- Tests: fail-open on malformed payloads, out-of-project skip, stale soften,
  budget, strict deny once, sanitizer invariants, safe-arg gating

Exit criteria: guard nudges without blocking by default; no unsanitized repo
text reaches model output on the touched surfaces.

### Phase 6 — Communities

- Add hub exclusion, split passes, cohesion split, `ambiguous_weight`
  options with tests
- Add deterministic ordering, membership signatures, remap-to-previous
  identity, signature-gated labels (store migration for `member_signature`)
- Add topology-hash partition cache with fail-open
- Re-run the Phase 0 churn scenario; names/ids must be stable across
  consecutive identical detections

Exit criteria: consecutive detections on an unchanged graph produce identical
community names, ids, and labels.

### Phase 7 — Rationale and decision links

- Add per-language rationale modules (rust, python, javascript, go first)
  with fixture tests and generated-file skipping
- Store rationale in `extra_json`, redact-before-truncate, add to node FTS
- Add `decision_symbol_links` in session.db, populate on decision store,
  surface in `search_decisions` and `get_context`
- Tests: capture forms, skip markers, redaction order, FTS hit, link
  roundtrip

Exit criteria: `atlas ask "why ..."` can match rationale text; decisions link
back to symbols.

### Phase 8 — MCP config ingestion

- Add basename dispatch + `mcp_config.rs` extractor with the §2.8 node/edge
  mapping and security rules
- Tests: shared package/env across two configs produce shared nodes; a secret
  env value never appears in any node, edge, or `extra_json`; oversize and
  malformed input rejected without panic

Exit criteria: `.mcp.json` in a fixture repo yields server/command/package/env
nodes with `requires_env` edges.

### Phase 9 — Per-language cache invalidation

- Add `EXTRACTOR_REVISION` per bundled language module
- Add `parser_key` column (migration) and extend build file-hash reuse with
  key equality
- Report per-language re-extract counts in `status`/`doctor`
- Tests: single-language revision bump re-extracts only that language's
  files; whole-config fingerprint mismatch still fails closed

Exit criteria: an extractor rule change no longer forces a full rebuild for
unaffected languages.

### Phase 10 — Coverage, freshness, and stats honesty

- Add scanned/represented/unclassified-extension fields to build/update
  summaries; print coverage block in `status`/`doctor`
- Add single `is_structural_node` predicate and adopt it in every node-count
  figure with drift tests
- Record and print `built_at_commit`; add it and `confidence_mix` to
  `list_graph_stats`
- Document `atlas ask` exit codes in README

Exit criteria: status answers "what is the graph missing?" and "how fresh is
it?" in one place.

### Phase 11 — Artifacts and hook refresh

- Add `atlas docs report` and `atlas docs wiki` with determinism tests
- Add `DocsExportFormat::Html` + `html.rs` with caps and sanitization
- Add `[hooks] refresh_docs` opt-in regeneration action
- Tests: fixed timestamp → byte-identical output; caps report omissions; HTML
  labels sanitized

Exit criteria: a fresh clone can run `atlas build && atlas docs report` and
get a readable architecture report, wiki, and clickable HTML graph.

### Phase 12 — Benchmark

- Add `atlas benchmark` command with token/time/bytes ledger and `--json`
- Add ask-seed accuracy eval to the retrieval bench with a CI threshold
- Update README benchmark section with methodology

Exit criteria: benchmark runs locally with zero network and produces a ledger
file; ask retrieval has a CI-guarded accuracy floor.

### Phase 13 — Extended ingest

- Add SQL extractor behind the external `sql` profile with table/column/FK/
  routine edges and fixtures; record binary-size delta (must be zero for the
  default install)
- Add the documented SCIP→plugin-protocol example adapter plus fixture test
- Add `extension_language` aliases with validation and `doctor` suggestions

Exit criteria: SQL files parse via profile config; the SCIP path is proven
through the plugin protocol; ambiguous extensions are user-declarable.

### Phase 14 — Query-log feedback and file synopsis

- Add opt-in query log JSONL with tests for off-by-default and redaction
- Feed successful ask seed→hit pairs into the experience ledger
- Add `file_synopsis` postprocess stage with deterministic synopsis tests
- Surface synopsis on File nodes in `ask` and `get_context`

Exit criteria: synopsis appears without a rebuild of unrelated stages; query
log stays opt-in.

### Phase 15 — Backup-before-update safety

- Add `backup.rs` with online `Store::backup_to`, `BackupInfo`, and a
  `PRAGMA quick_check` on the copy; enable the `rusqlite` `backup` feature
  (no new dependency)
- Wire a pre-write backup into every non-dry-run build and update; fail
  closed on backup or quick-check failure; add `--no-backup`; rotation
  keep-2 (hard cap); watch backs up once at start; dry runs excluded
- Add `[maintenance] backup_before_write`, `backup_keep`, and
  `backup_watch_batches` config with load validation
- Add the `atlas backup` manual command with `--db` and `--keep`
- Report the `backup` block in build/update summaries; add `doctor`
  inventory and a stale-backup warning
- Add `backups/` to the `.atlas/.gitignore` rules written by init/install
- Document manual restore; no `atlas restore` command in this patch
- Tests: backup-before-first-write ordering, fail-closed on backup and
  quick-check failure, `--no-backup` path, rotation, WAL-mode consistency,
  dry-run no-op, watch start-only behavior

Exit criteria: killing a build mid-write always leaves a restorable prior
backup; every explicit build/update reports the backup it took.

### Phase 16 — Release validation

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --release` with binary-size delta recorded
- Manual fixture repo walkthrough: ask, trace path confidence, docs report,
  wiki, HTML, guard nudge, MCP config ingest, community stability across two
  detections
- README, `docs/architecture.md`, CHANGELOG, skill-data, and regenerated
  `MCP_TOOLS.md` updated

Exit criteria: all green; docs consistent with shipped flags.

---

## 4. Test Matrix

| Layer | Test | Purpose |
|---|---|---|
| core unit | provenance label mapping | every tier string and boundary |
| core unit | text_safe sanitizers | control chars, caps, redaction order |
| engine unit | edge fold / `also_seen` | ordering, cap, idempotent re-feed |
| search unit | ask scoring tiers, coverage, seeds | deterministic ranking |
| search unit | ask demotion and refusal | tests/docs weights, ambiguity |
| search integration | ask eval corpus | accuracy floor vs FTS-only |
| store unit | trace route ranking | weakest hop, hub penalty, cap |
| store unit | community remap + signature | identity stability |
| engine unit | doc mention resolution rules | all §2.4 cases incl. refusal |
| engine unit | community options | hub exclusion, splits, ambiguous weight |
| engine unit | cache `parser_key` reuse | single-language invalidation |
| parser unit | rationale capture per language | forms + generated-file skip |
| parser unit | mcp_config extractor | mapping, shared nodes, no secret values |
| parser integration | SQL profile fixtures | tables/columns/FK/routines |
| plugin integration | SCIP example adapter | protocol roundtrip |
| hook unit | guard fail-open and budgets | never blocks by default |
| CLI test | `atlas ask` exit codes and flags | 0/3/4 contract |
| CLI test | status/doctor coverage block | honesty fields present |
| store unit | backup creation, rotation, fail-closed | pre-write safety |
| CLI test | `atlas backup` and `--no-backup` flags | manual and automatic paths |
| docs test | report/wiki/html determinism | byte-identical with fixed timestamp |
| MCP test | `ask_graph` schema and hints | stable-object contract |
| fuzz | new extractors (mcp_config, sql) | panic safety |

---

## 5. File Touch Map

Core:

- `packages/atlas-core/src/provenance.rs` (new)
- `packages/atlas-core/src/text_safe.rs` (new)
- `packages/atlas-core/src/model/graph.rs` (evidence helper types only)

Search:

- `packages/atlas-search/src/ask.rs` (new)
- `packages/atlas-search/src/ask_render.rs` (new)
- `packages/atlas-search/tests/support/` (ask fixture corpus)
- `packages/atlas-search/benches/` (ask accuracy eval)

Store:

- `packages/atlas-store-sqlite/src/store/trace.rs`
- `packages/atlas-store-sqlite/src/store/communities` support (signature
  column migration, partition cache table)
- `packages/atlas-store-sqlite/src/store/search.rs` (FTS rationale text,
  stats mix)
- `packages/atlas-store-sqlite/src/store/build_state.rs`
  (`built_at_commit`, `parser_key`)
- `packages/atlas-store-sqlite/src/store/backup.rs` (new; `rusqlite`
  `backup` feature)

Engine:

- `packages/atlas-engine/src/doc_mentions.rs` (new)
- `packages/atlas-engine/src/communities.rs`
- `packages/atlas-engine/src/{build,update,assemble}.rs` (edge fold, coverage
  fields, mention pass wiring)
- `packages/atlas-engine/src/parser_fingerprint.rs` (per-language keys)
- `packages/atlas-engine/src/postprocess` (file_synopsis stage)

Parser:

- `packages/atlas-parser/src/lang/markdown.rs` (mention markers)
- `packages/atlas-parser/src/lang/mcp_config.rs` (new)
- `packages/atlas-parser/src/lang/sql.rs` (new, profile-gated)
- `packages/atlas-parser/src/lang/{rust,python,javascript,go}/rationale.rs`
  (new)
- `packages/atlas-parser/src/registry.rs` (basename dispatch)

Session:

- `packages/atlas-session` (decision_symbol_links migration + store methods)

MCP / CLI:

- `packages/atlas-mcp/src/tools/ask.rs` (new) and registry output schema
- `packages/atlas-mcp/src/tools/{graph,trace}.rs` (evidence, path confidence)
- `packages/atlas-agent-events` (guard, refresh_docs action)
- `packages/atlas-cli/src/commands/ask.rs` (new)
- `packages/atlas-cli/src/commands/docs` (report, wiki, html subcommands)
- `packages/atlas-cli/src/commands/benchmark.rs` (new)
- `packages/atlas-cli/src/commands/backup.rs` (new)
- `packages/atlas-cli/skill-data/core/**` and aligned `skills.rs` /
  install tests

Docs:

- `README.md`, `docs/architecture.md`, `CHANGELOG.md`
- `MCP_TOOLS.md` (regenerated, never hand-edited)

---

## 6. Risks and Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| `ask` misranks on adversarial questions | wrong subgraph | tiered scoring + coverage scaling + refusal on exact-name ambiguity + eval corpus with CI floor |
| Ask traversal cost on huge graphs | slow responses | candidate prefilter, depth ≤ 6, node/token budgets, truncated flag |
| Edge fold changes persisted rows | downstream diff churn | fold only exact `(source,target,kind)` duplicates; keep winner deterministic; golden tests before/after |
| Guard annoys agents or blocks work | adoption failure | advisory default, session budgets, fail-open everywhere, strict opt-in only |
| Mention resolver creates false doc→symbol edges | polluted graph | unique-label-only, callable-only, prose-evidence gate, ambiguity → no edge, counts surfaced |
| Community churn despite remap | unstable reports | signature-gated labels, fresh-name fallback, consecutive-run test |
| Rationale stores secrets | leakage | shared redact-before-truncate, order pinned by test |
| MCP config ingest leaks env values | leakage | names only, enforced by fixture asserting no value appears |
| Per-language cache misses stale rows | mixed parser output | whole-config fingerprint stays fail-closed for config; revision bump re-extracts that language's files |
| HTML artifact size/JS trust | bloat or unsafe rendering | node cap + aggregated view, inline-only assets, sanitized labels |
| SQL profile adds binary weight | release bloat | profile-gated grammar (not bundled), binary-size delta asserted |
| Query log privacy | telemetry by accident | off by default, path opt-in, no payload bodies logged |
| Backup disk usage and update latency | slow updates, disk fill | keep-2 rotation (default 2, hard cap 2), size and duration reported, `--no-backup` and config off-switch, fail-closed only on backup failure |

---

## 7. Rollout and Migration

- All surfaces are additive: no existing command, tool contract, or persisted
  row format changes except (a) duplicate-edge fold, (b) `files.parser_key` and
  `communities.member_signature` migrations, (c) `decision_symbol_links` in
  session.db. Each migration is additive and rebuild-safe.
- `query_graph`, `get_context`, `trace_calls`, `symbol_neighbors` keep their
  current shapes; new fields are optional and skipped when empty, following
  the stable-object contract.
- Duplicate-edge fold requires one full `atlas build` to take effect; update
  output notes folded-edge counts.
- The search guard and `refresh_docs` default to `nudge`/`off`; no install
  changes behavior without config.
- Backup-before-write defaults on for explicit build/update; `--no-backup`,
  `[maintenance] backup_before_write = "off"`, and watch-batch skipping are
  the escape hatches. No schema change; `.atlas/backups/` is new runtime
  state excluded by `.atlas/.gitignore`.
- SQL extraction requires a user-provided grammar through the existing
  external-parser config; no automatic download, matching the shipped
  offload policy.
- Rollback: each phase is independently revertable; migrations are additive
  columns that old binaries ignore.

---

## 8. Acceptance Criteria

- `atlas ask "<question>"` returns a deterministic, token-budgeted subgraph
  with seeds, edges, provenance labels, and refusal/exit-code semantics;
  `query_graph` output is unchanged
- `trace_calls --to` reports path confidence of its weakest hop and prefers
  the best-evidenced equal-length route
- Markdown files citing code symbols carry `References` edges; ambiguous
  citations produce no edge and are counted
- `pre-tool-use` search/read calls receive advisory graph hints; the guard
  fails open and never blocks unless strict mode is configured
- Consecutive `atlas communities detect` runs on an unchanged graph produce
  identical ids, names, and labels
- Rationale text is captured, redacted before truncation, searchable, and
  decisions link to symbols
- `.mcp.json` fixtures produce server/command/package/env-name nodes with
  `requires_env` edges and never expose env values
- A single-language extractor revision bump re-extracts only that language
  on rebuild; whole-config changes still fail closed
- `atlas status` shows coverage (scanned/represented/unclassified top
  extensions), freshness commit, and the confidence mix
- `atlas docs report`, `atlas docs wiki`, and HTML export produce
  deterministic, sanitized artifacts; `refresh_docs` regenerates them via
  hooks when opted in
- `atlas benchmark` produces a local ledger; ask retrieval accuracy has a
  CI-guarded floor
- SQL parses via external profile; SCIP imports via the existing plugin
  protocol example; ambiguous extensions are aliasable
- every non-dry-run build and update creates a quick-check-verified
  `worldtree.db` backup and fails closed when it cannot
- `atlas backup`, keep-2 rotation (hard cap 2), doctor inventory, and
  `.atlas/.gitignore` `backups/` rules ship together
- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and
  `cargo test --workspace` pass; release binary-size delta recorded
- README, `docs/architecture.md`, CHANGELOG, skill-data, and regenerated
  `MCP_TOOLS.md` describe every shipped surface
