# Atlas Architecture

Atlas keeps code graph facts in `worldtree.db`. Durable continuity records (memories, decisions, feedback, memoir graphs, overview records, tasks, experience edges, session ledgers) live as **markdown truth files under `.atlas/`**, with SQLite files kept as derived, rebuildable indexes. CLI commands, MCP tools, and installed hooks all flow through same core services so repo identity, canonical paths, and storage boundaries stay consistent.

## High-level diagram

```mermaid
flowchart LR
    subgraph Frontends
        CLI[atlas CLI]
        MCP[atlas serve / MCP]
        Hooks[installed hooks]
        Adapters[editor + agent adapters]
    end

    subgraph Core
        Repo[atlas-repo\ncanonical repo root + path identity]
        Engine[atlas-engine\nscan -> parse -> assemble -> persist]
        Query[graph/query/context services]
        HookRuntime[hook runtime + adapter extraction]
    end

    subgraph Stores
        Worldtree[(.atlas/worldtree.db)]
        Context[(.atlas/context.db)]
        Session[(.atlas/session.db)]
    end

    CLI --> Repo
    MCP --> Repo
    Hooks --> Repo
    Adapters --> Repo

    CLI --> Engine
    CLI --> Query
    MCP --> Query
    MCP --> Engine
    Hooks --> HookRuntime
    Adapters --> HookRuntime

    Repo --> Engine
    Repo --> Query
    Repo --> HookRuntime

    Engine --> Worldtree
    Query <--> Worldtree
    Query <--> Context
    Query <--> Session
    HookRuntime --> Context
    HookRuntime --> Session
```

## Database roles

### `.atlas/worldtree.db`

Purpose: static repository graph facts.

- file inventory and canonical repo-relative paths
- symbols, edges, ownership, and graph-derived diagnostics
- build/update lifecycle state for graph-backed features

Do not store:

- raw hook payload dumps
- large command output
- session timelines
- prompt/runtime artifact bodies

Writers:

- `atlas-engine::build_graph()`
- `atlas-engine::update_graph()`
- graph maintenance flows such as migrations and postprocess steps

Readers:

- CLI graph commands
- MCP graph/context/review tools
- impact, review, and query services

### `.atlas/context.db`

Purpose: large artifacts and searchable saved context.

- command output previews and pointer-backed payloads
- hook payload artifacts
- saved context chunks and retrieval text
- runtime artifacts too large for session rows

Why separate:

- large text should not bloat graph tables
- retention and chunking policy differ from graph facts
- searchable artifact text can evolve without changing graph schema

### `.atlas/session.db`

Purpose: bounded event ledger and resume continuity, plus shared memory records.

- session identities
- event metadata and compact payloads
- resume snapshots
- shared `memories` records (project/session/frontend/global scope)
- decision memory, global access patterns, and durable tasks
- references into `context.db` for large artifacts

Why separate:

- session continuity should survive even when graph is stale
- event retention differs from graph rebuild lifecycle
- session writes are best-effort and must not reshape graph schema
- memory bodies stay out of `worldtree.db` graph storage

## Atlas-engine pipeline

`atlas-engine` owns graph construction and incremental update. Current flow:

1. Resolve canonical repo root and tracked file set.
2. Read files and parse source in parallel.
3. Assemble nodes, edges, and ownership relationships in memory.
4. Persist graph facts into `worldtree.db` in sequential SQLite write phases.
5. Return build/update summaries for CLI and MCP surfaces.

Important boundary:

- parallel parse phases stay outside SQLite write phases
- path identity comes from `atlas-repo`, not per-command helpers
- graph build/update writes only `worldtree.db`

## Query and context pipeline

Graph-aware queries and review/context commands read from multiple stores, but with distinct roles:

1. resolve canonical repo path or symbol identity
2. read graph facts from `worldtree.db`
3. optionally merge saved artifacts from `context.db`
4. optionally merge session hints from `session.db`
5. emit bounded response to CLI or MCP caller

This keeps retrieval/ranking flexible without turning runtime text into graph truth.

## Adapter and hook boundaries

Adapters and hooks are input surfaces, not alternate storage engines.

- installed hooks read payloads from stdin, sanitize and redact them, then persist through CLI hook runtime
- hook runtime may store large payload bodies in `context.db`
- hook runtime records bounded event metadata in `session.db`
- hooks do not write `worldtree.db` directly
- adapters and MCP surfaces reuse same canonical repo and path rules as CLI

Operational rule:

- graph facts enter through build/update services
- runtime artifacts enter through content/session services
- frontends may enrich context, but must not bypass store boundaries

## Failure isolation

Store split exists so one subsystem can degrade without corrupting others.

- corrupt or stale graph state should block graph-backed answers, not destroy session history
- large artifact routing failures should reduce enrichment quality, not rewrite graph facts
- session persistence failure should not change repository graph identity

## Mental model

Use `worldtree.db` for code truth. Continuity state lives in markdown: `.atlas/memories/`, `.atlas/decisions/`, `.atlas/feedback/`, `.atlas/memoir/`, `.atlas/overview/`, and `.atlas/artifacts/` (committed), plus local-only `.atlas/sessions/`, `.atlas/session_artifacts/`, `.atlas/tasks/`, and `.atlas/experience/`. `context.db` and `session.db` are derived indexes that can be deleted and rebuilt from markdown; opening a store imports existing markdown back into its derived tables, and memory recall reconciles its index by file `(mtime, size)` identity. Tracking rules live in `.atlas/.gitignore`, written idempotently by `atlas init` and `atlas install`. Frontends differ. Storage contract does not.

## MCP stdio repo resolution in editors

`atlas serve --direct-stdio` has two modes:

- **fixed mode**: `--repo` or `--db` passed. Repo binding happens at startup and remains fixed for that server process.
- **dynamic mode**: both `--repo` and `--db` absent. Repo binding is deferred until explicit request evidence or launch-cwd fallback resolves repository context.

Repository-selection rules:

- prefer explicit fixed CLI `--repo` / `--db`
- otherwise accept explicit request `repo_root` / registry-backed `repo_id` scope
- use repo-scoped resource URIs where that resource contract provides identity
- use deterministic file-evidence inference only when request paths identify one repository
- fall back to Git root discovered from launch cwd only when request evidence is absent
- fail closed when multi-repo evidence is ambiguous
- never use deprecated MCP Roots or `roots/list`

Fixed editor configurations may use `--repo "$HOME/Projects/repo"`. Atlas expands leading `~`, `$HOME`, and `${HOME}` before resolving relative paths against startup cwd and canonicalizing final repository identity.

Limitation:

- a global editor server launched from unrelated cwd cannot infer an arbitrary active project without explicit request or server-configuration evidence

---

## Graph/Content Companion Contract

Atlas has two coordinated retrieval surfaces: the graph (symbol and relationship data) and the content store (non-code artifacts). These are companion systems operating under one bounded context policy — not a fallback chain and not separate universes.

### Canonical responsibility split

| Surface | Answers |
| ------- | ------- |
| **Graph search** (`query_graph`, `symbol_neighbors`, `traverse_graph`, `trace_calls`, `get_context`) | Symbols, ownership, callers, callees, call chains, tests, imports, and structural relationships |
| **Content lookup** (`search_content`, `search_files`, `search_templates`, `search_text_assets`) | Prompts, docs, config, SQL, templates, logs, and embedded text assets |
| **Saved-context lookup** (`search_saved_context`, `read_saved_context`) | Prior Atlas outputs and session artifacts from `context.db` |
| **Context engine** (`get_context`, `get_review_context`) | Merges both surfaces under one bounded selection, ranking, evidence, and truncation policy |

### When to query both surfaces for one request

- Review of changes that touch config files or templates — both graph (what symbols changed) and content (what config/template text changed)
- Symbols whose behavior depends on prompts or SQL — graph gives structural callers/callees, content gives the embedded text
- Docs/spec questions tied to implementation files — graph gives structural context, content gives the specification
- Agent/task questions that need saved context plus graph facts

### Unified bounded selection policy

Context results mix graph items and content assets under a single priority ordering:

1. **Direct graph targets** — seed nodes resolved from the request, distance=0
2. **Changed files and changed symbols** — nodes and files flagged `changed_symbol=true` from review/impact seeds
3. **Adjacent content assets** — non-code assets (docs, config, templates, SQL) adjacent to changed files or tied to changed symbols
4. **Caller/callee/test evidence** — graph neighbors one or more hops from the seed
5. **Saved-session artifacts** — prior Atlas outputs from `context.db`, only when relevant to the current task

Shared budgets apply across all surfaces in one result:

- `max_nodes` — graph node cap
- `max_edges` — graph edge cap
- `max_content_assets` — non-code file asset cap
- `max_sources` — saved artifact cap
- `max_total_bytes` / `max_tokens` — combined payload cap

Truncation metadata reports omissions per surface:

- `nodes_dropped`, `edges_dropped`, `files_dropped` — graph omissions
- `content_assets_dropped` — non-code asset omissions
- `source_mix` with `items_dropped` per source kind — full budget breakdown

**Deterministic tie-breakers when graph and content scores compete:**

- Graph nodes take priority over content assets at equal relevance score (code structure is primary)
- Among content assets: `adjacent_to_changed_file` > `related_to_changed_symbol` > `content_match`
- Equal-scored graph nodes: alphabetical by `qualified_name`
- Equal-scored content assets: alphabetical by `path`

### Anti-patterns

- Broad file search before graph resolution for symbol questions — use `query_graph` first
- Graph-only review when changed files include config/templates/prompts — also query content
- Content-only answers for structural dependency questions — always check graph first for code relationships
- Separate unbounded result lists from graph and content tools — the context engine applies one shared budget

### Design rule summary

Non-code artifacts are first-class context when they affect behavior. Graph-first does not mean content-blind. The context engine is the merge point; graph and content tools are coordinated inputs to it.

## Graph capability surfaces

The Graph Capability Improvement Patch keeps graph facts in `worldtree.db` and
derives every new label at read time. No new store is introduced.

### Ask and retrieval

- `atlas ask` / `ask_graph` score node names, qualified-name tails, file-path
  segments, and rationale text with deterministic lexical weights plus IDF and
  squared term coverage, then traverse the graph. No model, embedding, or
  network call is involved.
- Seeds are selected by score, gap ratio, normalized-label dedup, and a
  per-term guarantee. Test and doc nodes are demoted unless the question asks
  for them. Explicit seeds accept a qualified name, unique node name, or
  repo-relative file path and fail visibly when unresolved.
- Refusal is explicit: a question that is exactly two or more node names
  returns bounded candidates, and no match returns an empty answer. Exit codes
  3 and 4 are scoped to `ask`; `query_graph` keeps its exact-symbol grammar.
- `[search] query_log_path` optionally writes metadata-only JSONL records for
  retrieval calls. It never records payload bodies.

### Edge evidence, path confidence, and mentions

- Provenance is derived from existing `confidence` and `confidence_tier`:
  extracted, inferred, or ambiguous. Duplicate edge rows fold into one winner
  with bounded `also_seen` evidence. `symbol_neighbors`, `trace_calls`,
  `ask_graph`, `list_graph_stats`, and `atlas status` expose the evidence.
- Equal-length shortest paths are enumerated up to a fixed route cap and ranked
  by import-hub penalty, weakest-hop provenance, then deterministic tie-break.
  `trace_calls` reports `path_confidence`, the weakest hop, routes considered,
  and whether the cap was hit.
- Markdown inline-code citations resolve to `References` edges only with
  unambiguous file-path or unique-symbol evidence. Dotted qualifiers must match
  owner-chain labels or path segments; prose-like bare names additionally need
  section evidence; ambiguity is counted and never guessed. The mention pass
  runs at the end of both build and update.

### Resolved imports and heritage

Two derived-edge passes run at the end of every build, update, and watch batch,
after owner graphs are refreshed and before call-target reconciliation:

- **Imports.** Each import binding resolves to repo files (`import_file`, 1.0)
  and to a unique symbol (`import_symbol`, 0.95), following named and wildcard
  re-exports up to depth 3. Unresolved files keep the original import-node
  scaffolding edge; resolved files replace it with a `contains` link so import
  declarations stay queryable without polluting dependency edges. Counts are
  reported in build/update summaries.
- **Heritage.** Class/interface nodes carry `extra_json.bases`; the pass emits
  `extends`/`implements` with `heritage_same_file` (1.0), `heritage_import`
  (0.9), or `heritage_same_package` (0.8, static-language only) tiers. Python
  has no implicit cross-module scope, so an unimported base never guesses and
  stays unresolved. Java resolves same-package bases (including nested
  owner-chain names) and never emits a self-loop; wildcard re-exports are
  followed deterministically. Unresolved bases emit nothing and are counted.
- **Java calls.** After import and heritage, a Java type index resolves typed
  receivers (fields, parameters, locals, `this`/`super`, `new`, static type
  references) through the inheritance chain; constructor calls target the
  class node and interface `extends` clauses are captured.
- **Python calls.** Function-local imports, class-body field sources,
  container initializers, decorator calls, `super()`, and constructor-assigned
  locals feed import-aware resolution; an unknown receiver never guesses a
  repo-unique method.
- **TS/JS calls.** A repo-wide type index resolves typed receivers from
  parameter annotations, annotated locals, `new` locals, and class fields;
  class-property functions and object-literal members are nodes, and
  constructor endpoints use the `<constructor>` spelling. Name-only
  same-package guessing is disabled for JS/TS: measured precision was below
  0.4, so unresolved member calls stay unresolved.
- **Reference edges.** With `[graph] reference_edges = true`, a deterministic
  pass emits `calls` edges with tier `type_reference` (0.9) for type/annotation
  references that resolve to exactly one repo type (parameter and return
  annotations, field types, TS type-alias bodies). The source is the declaring
  callable, field, or the file for type aliases. These edges carry a distinct
  tier so call-graph consumers can filter them; the flag is off by default.
  Residual: source-level annotation scanning cannot reproduce the SCIP
  reference selection used by the frozen answer keys (measured precision
  9-13% on excalidraw with several narrowing rules), so enabling it degrades
  the invocation-only call graph; exact reference parity is recorded as a
  truth-semantics residual rather than shipped on by default.

Both passes delete their own tier prefix before re-emission, sort inputs, and
emit only on unique targets, so repeated runs are idempotent and deterministic.
Python, JavaScript/TypeScript, and Java parsers record the metadata these
passes need; the default registry bundles java, cpp, csharp, php, ruby, scala,
and bash alongside the original twelve languages.

### Rationale, decisions, and config ingest

- `// NOTE:`, `// WHY:`, `// HACK:`, and `/* RATIONALE:` forms plus attached doc
  comments are stored as bounded, redacted `extra_json.rationale` on the owning
  node and included in node search text. Generated-file markers suppress
  docstring capture.
- Decision bodies resolve code spans with the same rules and persist
  `decision_symbol_links` in `session.db`; `search_decisions` and `get_context`
  surface the links without moving decision state into the graph.
- MCP config files produce file, `mcp_server`, `mcp_command`, `mcp_package`, and
  `env_var` nodes plus `contains`/`references` edges. Env var values and server
  args are never read or persisted.

### Parser identity and extended ingest

- Whole-config parser fingerprints remain the fail-closed gate for external
  grammars. Inside a build, each file's `parser_key` adds
  `(language, EXTRACTOR_REVISION, grammar ABI)` granularity so one language's
  extractor change does not re-extract unrelated languages.
- `[parsers] extension_language` aliases are validated before dispatch and
  applied to classification, registry selection, coverage, and the cache key.
- SQL ships as an external extractor profile with no grammar or DB client.
  SCIP JSON ingest ships as the documented `atlas-scip-plugin` example speaking
  `atlas-parser.v1`. Live Postgres introspection is explicitly deferred with a
  dependency-decision note in [EXTENDED-INGEST.md](EXTENDED-INGEST.md).

### Community identity

Community detection excludes high-degree hubs during partitioning, reattaches
stranded nodes, splits oversized or low-cohesion clusters, and downweights
ambiguous edges. Persisted communities are upserted by name with a
`sha256(sorted members)` signature, remapped by signature or strict-majority
overlap, and ordered deterministically. Consecutive detections on an unchanged
graph therefore keep identical ids, names, and labels; a topology-hash cache
short-circuits identical re-runs.

### Coverage, artifacts, and safety

- Build/update summaries and `status`/`doctor` report scanned vs represented
  files, top unclassified extensions, `built_at_commit`, parser revisions, and
  next-build re-extract counts. One `is_structural_node` predicate backs every
  node-count figure.
- `atlas docs report`, `atlas docs wiki`, and HTML export are deterministic for
  a fixed graph plus timestamp override, sanitize model-facing labels, bound
  node/edge counts with omission reporting, and can refresh through the
  `[hooks] refresh_docs` hook action.
- `atlas benchmark` produces a local offline ledger comparing raw file reads
  with bounded context payloads; the ask retrieval eval has a CI-visible
  accuracy floor.
- Every non-dry-run build/update runs an online, WAL-safe `worldtree.db`
  snapshot through `PRAGMA quick_check` before any graph write. Backup failure
  fails closed unless `--no-backup` is explicit. Rotation keeps at most two
  backups; `atlas backup`, doctor inventory, and the `.atlas/.gitignore`
  `backups/` rule ship together.
