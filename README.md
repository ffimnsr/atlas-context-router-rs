# Atlas Context Router

[![CI](https://github.com/ffimnsr/atlas-context-router-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ffimnsr/atlas-context-router-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ffimnsr/atlas-context-router-rs)](https://github.com/ffimnsr/atlas-context-router-rs/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

```text
     _  _____ _      _   ___
    / \|_   _| |    / \ / __|
   / _ \ | | | |__ / _ \\__ \
  /_/ \_\|_| |____/_/ \_\___/

  graph-aware code context for CLI and MCP workflows
```

Atlas scans repository code, builds graph structure, stores it in SQLite, and serves graph-aware context to both CLI workflows and MCP-based coding agents.

| Area | What Atlas gives you |
|------|----------------------|
| Graph build | tracked-file scan, parse, persist into `.atlas/worldtree.db` |
| Incremental update | rebuild only from git or working-tree changes |
| Search and impact | symbol lookup, call/risk traversal, review context |
| Agent tooling | MCP broker/daemon server, install helpers, repo hooks, editor integration |

## Storage model

Code graph facts stay in `.atlas/worldtree.db`. Durable continuity records are
Markdown truth files under `.atlas/`:

- committed: `memories/`, `decisions/`, `feedback/`, `memoir/`, `overview/`, `artifacts/`;
- local-only: `sessions/`, `tasks/`, `experience/`.

Tracking is governed by `.atlas/.gitignore`, written idempotently by
`atlas init` and `atlas install`; the root `.gitignore` needs no `.atlas` rules.

`session.db` and `context.db` are derived, rebuildable indexes. Recall and
decay keep access bookkeeping in a derived index and never rewrite memory
files. `atlas migrate markdown` exports legacy rows with round-trip
verification, and `atlas index rebuild` regenerates artifact chunk indexes from
`.atlas/artifacts/**`.

Supported languages in current build:

- Rust
- Go
- Python
- JavaScript
- TypeScript
- JSON
- TOML
- HTML
- CSS
- C
- Markdown

PHP, C++, C#, Java, Scala, Ruby, and Bash are offloaded: register an
extractor profile at runtime via `[parsers.external]` in `.atlas/config.toml`
(see [External languages](#external-languages)).

## Install

### Latest release

Download installer from latest GitHub release assets:

```bash
curl -fsSLO https://github.com/ffimnsr/atlas-context-router-rs/releases/latest/download/install.sh
curl -fsSLO https://github.com/ffimnsr/atlas-context-router-rs/releases/latest/download/install.sh.sha256

sha256sum -c install.sh.sha256 2>/dev/null || shasum -a 256 -c install.sh.sha256
sh install.sh
```

Release notes:

- `install.sh.sha256` is not stored in repo root; release workflow generates it and publishes it as a release asset
- `install.sh.sha256` ships with each release
- `install.sh` verifies downloaded Atlas archive checksums before install
- release archives are published for Linux musl, macOS x86_64, and macOS arm64

If latest-release URLs are not available yet, use one of these fallback paths:

```bash
cargo install --path packages/atlas-cli
```

Maintainer-only raw installer fallback:

```bash
curl -fsSLO https://raw.githubusercontent.com/ffimnsr/atlas-context-router-rs/main/install.sh
sh install.sh
```

Raw `main` installer is not release-pinned. Prefer release assets once first tagged release exists.

### Build from source

```bash
cargo install --path packages/atlas-cli
```

### Run from workspace

```bash
cargo run -p atlas-cli -- --help
```

### Build container image

Build the multi-stage container image from the repository root:

```bash
podman build -f Containerfile -t atlas .
```

Docker works as well:

```bash
docker build -f Containerfile -t atlas .
```

The default builder and runtime images in [Containerfile](Containerfile) are pinned to immutable Chainguard digests.
Override them explicitly if you need newer base images during maintenance:

```bash
podman build \
  --build-arg RUST_IMAGE=cgr.dev/chainguard/rust:latest-dev \
  --build-arg GIT_RUNTIME_IMAGE=cgr.dev/chainguard/git:latest-glibc \
  -f Containerfile \
  -t atlas .
```

Refresh the pinned digests in [Containerfile](Containerfile) to the latest upstream tags:

```bash
scripts/update-containerfile-images.sh
```

Preview the resolved references without editing files:

```bash
scripts/update-containerfile-images.sh --dry-run
```

Run Atlas against the current repository by mounting the workspace into the container:

```bash
podman run --rm -it \
  -v "$PWD":/work \
  -w /work \
  atlas status
```

Atlas shells out to `git`, so the runtime stage uses a minimal Git-capable base image instead of a shell-free static runtime.

## Quick Start

Inside any git repository:

```bash
atlas init            # default --profile auto: tunes config to your hardware and repo
atlas build
atlas status
atlas debug-config
atlas query "symbol_name"
```

`atlas init --profile auto` (the default) writes an active `config.toml` tuned
from detected cores/RAM and the repo's tracked file count — build wall-time and
byte budgets, MCP worker threads, context/search limits, and an insights
ignore-list for docs/data files (`*.md`, `*.json`). All tuned values stay within
policy safe maxima. `minimal`, `standard`, and `full` templates remain available
via `--profile`.

Repair local Atlas state without rebuilding graph data:

```bash
atlas migrate
atlas config show
atlas selfupdate
```

Review recent work against mainline:

```bash
atlas update --base origin/main
atlas detect-changes --base origin/main
atlas impact --base origin/main
atlas review-context --base origin/main
atlas review-context --base origin/main --format markdown
```

## Benchmarks

Local smoke benchmark on this repository, using `target/release/atlas` with a
prebuilt `.atlas/worldtree.db` graph. Host: Linux 6.19, AMD Ryzen 5 5600X,
12 logical CPUs. Numbers are best read as order-of-magnitude guidance, not a
portable guarantee.

Symbol lookup for `WatchRunner`, 30 warm runs:

| Tool | Command shape | Avg wall time | Output size |
|------|---------------|---------------|-------------|
| `grep` | `grep -RIn --include='*.rs' WatchRunner .` with build dirs excluded | 6.8 ms | 1.3 KiB |
| `rg` | `rg -n WatchRunner --glob '*.rs'` | 6.8 ms | 1.3 KiB |
| `atlas query` | `atlas --json query WatchRunner --limit 20` | 9.1 ms | 20.4 KiB |

Context gathering for `WatchRunner`, comparing raw nearby text against bounded
graph context:

| Tool | Command shape | Avg wall time | Context payload | Compression vs raw text |
|------|---------------|---------------|-----------------|-------------------------|
| `grep` | related-symbol regex with `-C 8` over known watch files | 3.3 ms | 47.8 KiB | baseline |
| `rg` | related-symbol regex with `-C 8` over known watch files | 5.6 ms | 47.8 KiB | baseline |
| `atlas context` | `atlas --json context WatchRunner --max-nodes 20 --max-edges 20 --max-files 10` | 35.5 ms | 3.1 KiB | 93.5% smaller |

Use `grep` or `rg` for raw text search. Use Atlas when caller/callee links,
impact, review context, or MCP token budget matter more than the fastest line
scan.

### Reproducing the comparison

`atlas benchmark` is the offline, reproducible version of the context row. It
derives queries from the highest-degree real symbols (or takes repeated
`--query` flags), builds bounded context for each, and reports raw-file token
estimates against context payload token estimates using the shared
`atlas-token-count` byte heuristic. No network, model, or embedding call is
made.

```bash
atlas benchmark
atlas --json benchmark --limit 20
atlas benchmark --query build_graph --query tool_get_context
```

The JSON ledger records `raw_tokens`, `context_tokens`, payload bytes, hit
counts, wall time, and the aggregate reduction percentage, so regressions can
be compared across commits.

### External benchmark harness

`benchmarks/` carries reproducible suites for LOCOMO, LongMemEval,
cross-tool retrieval, codegraph edge accuracy, RAG, and build/query
performance. Every run uses a scratch repo and scratch DB; deterministic
suites need no model or key. See
[`benchmarks/README.md`](benchmarks/README.md) for datasets, fairness rules,
and the verified output contract.

codegraph-bench B1 edge accuracy (frozen `data-v1` truth, official scorer
scope, 9 pinned subject repos, 2026-11-27) — full methodology in
[`docs/PLAN-CODEGRAPH-ACCURACY.md`](docs/PLAN-CODEGRAPH-ACCURACY.md):

| repo | overall F1 | calls | heritage | imports | imports_from |
| --- | ---: | ---: | ---: | ---: | ---: |
| requests | 0.847 | 0.755 | 0.553 | 0.945 | 0.994 |
| django | 0.608 | 0.430 | 0.445 | 0.984 | 0.958 |
| excalidraw | 0.870 | 0.630 | 0.667 | 0.994 | 0.998 |
| gin | 0.867 | 0.867 | — | — | — |
| client-go | 0.791 | 0.791 | — | — | — |
| spring-petclinic | 0.289 | 0.178 | 0.800 | 1.000 | — |
| guava | 0.303 | 0.300 | 0.019 | 0.637 | — |
| pipeshub-py | 0.699 | 0.594 | 0.692 | 0.964 | 0.940 |
| pipeshub-ts | 0.945 | 0.811 | — | 0.999 | 0.998 |
| **all 9 micro** | **0.674** | | | | |

Reproduce with `benchmarks/scripts/codegraph_all.sh --atlas
target/release/atlas`. The script verifies the truth checksum, checks pinned
commits, and writes the explicit build budget the default 30 s limit needs.

Latest LOCOMO reference run (2026-11-27, `target/release/atlas`, n=300, seed
42, top-10, turn-granularity lexical recall):

| System / config | recall@10 |
|---|---|
| Atlas `memory recall` | **0.597** |
| graphify (published, graph-expand) | 0.497 |
| BM25 baseline (graphify harness) | 0.362 |

LongMemEval-S reference run (n=50, seed 42, session-granularity lexical
recall): session recall@10 **0.919**, session hit rate@10 **0.980**. Graphify's
published 76% LongMemEval-S row is QA accuracy, not retrieval recall.

PersonaMem 32k reference run (589 four-option questions, session-document
lexical recall): recall@10 **0.641**, retrieval hit rate@10 **1.000**. MCQ
accuracy was skipped without an answer model; ICM's published 81.7% is MCQ
accuracy with full history in context, not recall@k.

QA accuracy needs `--with-qa` plus a reader/judge model. The harness loads
`benchmarks/.env` automatically, so copy the template once and fill in the key:

```bash
cp benchmarks/.env.example benchmarks/.env
# edit benchmarks/.env, then run the suite
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-qa \
    run --suite locomo --n 300 --topk 10 --seed 42 --with-qa
```

OpenCode Go works directly: set `ATLAS_BENCH_LLM_BASE_URL` to
`https://opencode.ai/inference/go/openai/v1` and use raw Go model ids such as
`glm-5.3`, not the `opencode-go/` prefix from OpenCode config. Existing shell
variables override `.env` values. See
[`benchmarks/README.md#qa-accuracy-with-opencode-go`](benchmarks/README.md#qa-accuracy-with-opencode-go)
for LongMemEval and PersonaMem commands, endpoint rules, and Go usage limits.

## Project Policy and Maintenance

Repository workflow and support docs live at the root:

- [CONTRIBUTING.md](CONTRIBUTING.md)
- [SECURITY.md](SECURITY.md)
- [SUPPORT.md](SUPPORT.md)
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
- [CHANGELOG.md](CHANGELOG.md)
- [docs/error_codes.md](docs/error_codes.md)

GitHub triage defaults also live in `.github/`:

- `.github/CODEOWNERS`
- `.github/PULL_REQUEST_TEMPLATE.md`
- `.github/ISSUE_TEMPLATE/`

## LLM Agent Setup

Atlas installs only tool-agnostic integration and leaves MCP registration to your editor. `atlas install` writes:

- a managed `AGENTS.md` instruction block
- an `.agents/skills/atlas/SKILL.md` discovery skill
- git hooks for `pre-commit`, `post-commit`, `post-checkout`, `post-merge`, and `post-rewrite`
- the generic `.atlas/hooks/atlas-hook` runner

Atlas does not write `.mcp.json`, `.vscode/mcp.json`, `.codex/config.toml`, `.claude/settings.json`, `CLAUDE.md`, or any other per-tool file.

### Install generic integration

```bash
atlas install
atlas build
```

Preview without writing files:

```bash
atlas install --dry-run
```

Install only the managed `AGENTS.md` block:

```bash
atlas install --instructions-only
```

Default instruction mode is `refresh`: Atlas replaces only its managed block when markers exist, or appends the block when `AGENTS.md` already contains user-managed text. Use `--instructions-mode replace-file` to overwrite the whole file with Atlas-managed content.

### Agent skills

The managed `AGENTS.md` block is a stable pointer, not the guide itself. Detailed agent guidance ships inside the installed binary, so it always matches your version and never rewrites `AGENTS.md`:

```bash
atlas skills get core   # Atlas-first workflow, tool map, escalation order, trust checks
atlas skills list       # every guide this Atlas version serves
```

Each guide ends with a reference table. Load one reference, or the whole set:

```bash
atlas skills get core --ref cli        # every subcommand and flag, generated from the binary
atlas skills get core --ref mcp-tools  # full MCP tool inventory, generated from the server
atlas skills get core --full            # guide plus every reference
```

Guide content lives in `packages/atlas-cli/skill-data/`. The `cli` and `mcp-tools` references are rendered at request time, so they never drift from the binary. `atlas install` writes `.agents/skills/atlas/SKILL.md`, a thin discovery stub for skill-based harnesses that redirects agents to `atlas skills get core`. Existing stubs are left untouched unless you pass `--force`, so local edits survive reinstalls.

### Register the MCP server with your coding tool

Atlas runs as a stdio MCP server. Add this command to whatever MCP-capable coding tool you use:

```text
command: atlas
args:    ["serve"]                                  # global
args:    ["--repo", "/abs/path/to/repo", "serve"]   # pin one repository
```

Most MCP clients accept a JSON entry shaped like:

```json
{
  "mcpServers": {
    "atlas": { "type": "stdio", "command": "atlas", "args": ["serve"] }
  }
}
```

The config file location and top-level key vary by client; consult that tool's MCP documentation. Atlas does not generate those files.

`atlas serve` remains a stdio MCP entrypoint for editors and agents. Repo-scoped configurations pin `--repo`, while portable configurations use `type = "stdio"`, `command = "atlas"`, `args = ["serve"]`. Atlas supports MCP `2026-07-28` and `2025-11-25`: use `server/discover` for negotiation, then send per-request `params._meta` with protocol version and client capabilities. When no repo is pinned, Atlas resolves repo context from explicit `arguments.repo_root` or launch `cwd`; it no longer depends on deprecated MCP Roots or protocol-level HTTP sessions.

If a global editor configuration does not launch Atlas from the active workspace, pin a fixed repository with `--repo "$HOME/Projects/repo"`. Atlas expands leading `~`, `$HOME`, and `${HOME}` itself, so JSON argument arrays do not depend on editor or shell expansion. Relative `--repo` paths resolve from Atlas' startup working directory. An explicit `--repo` path is authoritative: pointing it at a subdirectory of a larger git repository indexes that subdirectory as its own root (its own repo id and repo-relative paths). Databases built through the old git-root re-rooting for a subdirectory need one rebuild; normal root builds are unaffected.

If an editor MCP client is incompatible with broker/daemon indirection, use `atlas serve --direct-stdio` to run MCP directly in launched process with no relay layer.

### Install modes

`--mode` selects which generic surfaces `atlas install` sets up:

| Mode | Installs | Skips |
| ---- | -------- | ----- |
| `hook` | git hooks + generic agent hook runner | `AGENTS.md` instructions |
| `cli` | managed `AGENTS.md` instructions | git hooks + agent hook runner |
| `all` (default) | both surfaces | — |

Examples:

```bash
atlas install --mode hook    # hooks only
atlas install --mode cli     # instructions only
```

`atlas install --dry-run` prints every file it would create or refresh without touching anything.

### Hooks vs MCP fallback

| surface | works_with | automatic | token_cost | best_for |
| ------- | ---------- | --------- | ---------- | -------- |
| generic `atlas hook` runner (`.atlas/hooks/atlas-hook`) | any host that can run a command hook | yes when the host is wired to the runner | low (one background call per event) | hosts with command-hook support; hands-off continuity |
| MCP fallback (`wake_up` + `record_session_event` + instruction block) | any MCP-capable host | no — agent follows the installed instruction block | low–medium (one tool call per trigger) | hookless hosts; universal compatibility |
| instruction block (`AGENTS.md`) | any host that reads repository instructions | no | none | hosts without MCP or hooks |
| CLI (`atlas hook`, `atlas session resume`, `atlas session compact`) | shell scripts and manual workflows | no | none | debugging, CI, and scripted flows |

Both capture paths record the same events into the same `session.db` / `context.db` storage through one shared event service, so event semantics, redaction, lifecycle actions, graph refresh, and review refresh never drift. See [Session Memory Fallback for Hookless Hosts](wiki/session-memory-fallback.md) for the hookless protocol.

`atlas install` will:

- install git hooks for `pre-commit`, `post-commit`, `post-checkout`, `post-merge`, and `post-rewrite`
- install the generic `.atlas/hooks/atlas-hook` runner
- inject graph-first instructions into the managed `AGENTS.md` block
- print generic MCP registration guidance; it never writes per-tool config

Hook behavior:

- `pre-commit` prints full change summary
- `post-checkout`, `post-merge`, and `post-rewrite` use brief output

After install, run:

```bash
atlas build
```

Repo-local MCP coordination state lives under `.atlas/mcp/<instance-id>/`:

- `mcp.instance.lock`
- `mcp.instance.json`
- `mcp.sock` on Unix

`instance-id` is derived from canonical repo root plus canonical DB path, so same repo with different DBs can run separate daemons while same repo plus same DB reuses one backend.

## Canonical Path Migration

Atlas treats repo-relative paths as canonical identity for persisted graph rows, content source IDs, chunk seeds, and session file references.

Shared path normalization now happens in `atlas-repo`: separators become `/`, Unicode folds to NFC, Windows identities fold case, and CLI/watch boundary absolute paths prefer filesystem-canonical spelling so case-insensitive filesystems do not drift. Repo scan skips symlinks and dedupes canonical submodule roots to guard loop topologies.

Audit coverage:

- graph store persistence and lookup keys go through canonical `files.path` / `nodes.file_path` identity before reuse or persistence
- file-hash reuse in full and incremental build paths uses the same canonical graph file keys
- content `source_id` and `chunk_id` seeds require canonical repo-path identity for file-backed artifacts
- session payload normalization and resume snapshot file references canonicalize repo-file paths before persistence
- MCP explicit `files` inputs canonicalize repo-relative paths before change-source resolution
- future sidecar/cache/index keys, including parser tree-cache entries, must reuse the same canonical repo-path spelling

If `atlas doctor` or `atlas db-check` reports `noncanonical_path_rows`, rebuild from clean canonical inputs instead of trying to rewrite stale rows in place:

```bash
atlas purge-noncanonical
atlas build
```

`atlas purge-noncanonical` removes repo-local `context.db` and `session.db` state, keeps `worldtree.db`, and leaves rebuild plus session bootstrap explicit.

## Shell Completion

Generate completion script to stdout:

```bash
atlas completions bash
atlas completions zsh
atlas completions fish
atlas completions powershell
```

Example for Bash:

```bash
atlas completions bash > ~/.local/share/bash-completion/completions/atlas
```

Example for Zsh:

```bash
mkdir -p ~/.zfunc
atlas completions zsh > ~/.zfunc/_atlas
```

## Typical Workflows

### Bootstrap graph for a repo

```bash
atlas init
atlas build
atlas status
```

### Review branch against main

```bash
atlas update --base origin/main
atlas detect-changes --base origin/main
atlas impact --base origin/main
atlas review-context --base origin/main
```

### Install editor and hook integration

```bash
atlas install
atlas build
```

## Common Commands

Initialize repository state:

```bash
atlas init
```

Full rebuild:

```bash
atlas build
```

Incremental update (everything changed since the last sync — committed, staged, or
unstaged; falls back to index-only diffing when no prior sync is recorded) or from a git base:

```bash
atlas update
atlas update --base origin/main
atlas update --staged
```

Show graph status:

```bash
atlas status
atlas status --base origin/main
```

## External languages

Offloaded and extra languages can be scanned without rebuilding Atlas by
registering a tree-sitter grammar in `.atlas/config.toml`. The grammar is
compiled with a C compiler on first use (cached in `grammar_lib_dir` or the
tree-sitter user cache) — or loaded from a prebuilt shared library via
`lib_path`.

### Extractor profiles

Offloaded languages use built-in extraction profiles. `language_name`,
`extensions`, and `lib_function` may be omitted; profile defaults apply.

```toml
[[parsers.external]]
extractor = "php"
grammar_dir = "grammars/tree-sitter-php"  # relative to .atlas/

[[parsers.external]]
extractor = "csharp"
lib_path = "grammars/libtree-sitter-c-sharp.so"
# lib_function = "tree_sitter_c_sharp"   # C# uses c_sharp, not csharp
```

| Extractor | Language name | Default extensions | Default lib function |
|---|---|---|---|
| `php` | `php` | `php` | `tree_sitter_php` |
| `cpp` | `cpp` | `cpp`, `cc`, `cxx` | `tree_sitter_cpp` |
| `csharp` | `csharp` | `cs` | `tree_sitter_c_sharp` |
| `java` | `java` | `java` | `tree_sitter_java` |
| `scala` | `scala` | `scala`, `sc` | `tree_sitter_scala` |
| `ruby` | `ruby` | `rb` | `tree_sitter_ruby` |
| `bash` | `bash` | `sh`, `bash` | `tree_sitter_bash` |

### Generic rule-based parser

For a language without an extractor profile, describe which tree-sitter node
kinds map to graph symbols:

```toml
[[parsers.external]]
language_name = "zig"
extensions = ["zig"]
grammar_dir = "/opt/grammars/tree-sitter-zig"  # checkout with src/parser.c

[[parsers.external.symbols]]
tree_kind = "function_declaration"   # tree-sitter node kind
node_kind = "function"               # graph node kind (function, struct, ...)
# name_field = "name"                # field holding the symbol name

# optional call-edge extraction:
# call_node_kinds = ["call_expression"]
# call_target_field = "function"
```

Prebuilt-library form (no C compiler needed):

```toml
[[parsers.external]]
language_name = "swift"
extensions = ["swift"]
lib_path = "/opt/grammars/libtree-sitter-swift.so"
# lib_function = "tree_sitter_swift"   # default: tree_sitter_<language_name>

[[parsers.external.symbols]]
tree_kind = "function_declaration"
node_kind = "function"
```

### Query/capture parser

For grammars that do not map cleanly to node-kind rules, use a tree-sitter SCM
query with Atlas captures. Relative `query_path` values resolve from `.atlas/`:

```toml
[[parsers.external]]
language_name = "zig"
extensions = ["zig"]
grammar_dir = "/opt/grammars/tree-sitter-zig"
query_path = "queries/zig.scm"   # relative to .atlas/
# or inline:
# query = "(function_declaration name: (identifier) @atlas.name) @atlas.definition.function"
# qn_style = "nested"
# test_name_patterns = ["^test_"]
```

Supported captures: `@atlas.definition.{function,method,class,interface,struct,enum,trait,module,package,variable,constant,test}`,
`@atlas.name`, `@atlas.import`, `@atlas.attribute`, `@atlas.call`,
`@atlas.receiver`, `@atlas.parameters`, `@atlas.return_type`, and
`@atlas.reference`. `symbols`, `imports`, `attributes`, and `call_*` rules are
rejected in query mode. Invalid query text or an unsupported `@atlas.*` capture
fails parser construction with the query diagnostics.

### Out-of-process plugin parser

A plugin owns extraction completely and speaks a versioned JSON/stdio protocol.
Atlas spawns `command` with the literal `args` argv vector (no shell), writes one
request to stdin, and validates the response before persisting it:

```toml
[[parsers.external]]
language_name = "custom"
extensions = ["cust"]
command = "bin/custom-parser"   # relative to .atlas/
args = ["--stdio"]
# working_dir = ".."            # defaults to the repo root (parent of .atlas/)
# protocol = "atlas-parser.v1"  # default
# timeout_ms = 30000            # default
# max_response_bytes = 16777216 # default (16 MiB)
```

Request: `{protocol, language_name, path, file_hash, source_b64}`.
Response: `{protocol, parsed_file}` where `parsed_file` is an Atlas
`ParsedFile`. Nonzero exit, timeout, invalid JSON, protocol/path/hash mismatch,
node/edge file-path mismatch, and oversize responses are per-file parse errors.
Local paths use `grammar_dir`/`lib_path` instead of `command`; rule, query, and
plugin extraction fields are mutually exclusive.

Plugin execution is trusted local code — Atlas provides no OS sandbox. Do not
run build/update on untrusted revisions with plugins enabled.

### Migration from bundled handlers

The default registry no longer bundles PHP, C++, C#, Java, Scala, Ruby, or
Bash. Add one extractor profile per language to restore support. Existing graph
contracts are preserved: profile parsers emit the canonical language name,
qualified names, nodes, and edges produced by the previous built-in handlers.

```toml
[[parsers.external]]
extractor = "php"
grammar_dir = "grammars/tree-sitter-php"

[[parsers.external]]
extractor = "cpp"
grammar_dir = "grammars/tree-sitter-cpp"

[[parsers.external]]
extractor = "csharp"
grammar_dir = "grammars/tree-sitter-c-sharp"

[[parsers.external]]
extractor = "java"
grammar_dir = "grammars/tree-sitter-java"

[[parsers.external]]
extractor = "scala"
grammar_dir = "grammars/tree-sitter-scala"

[[parsers.external]]
extractor = "ruby"
grammar_dir = "grammars/tree-sitter-ruby"

[[parsers.external]]
extractor = "bash"
grammar_dir = "grammars/tree-sitter-bash"
```

Notes:

- Built-in handlers keep precedence for overlapping extensions.
- Relative `grammar_dir` / `lib_path` / `grammar_lib_dir` / `query_path` paths
  resolve from `.atlas/` (drop grammars under `.atlas/grammars/...` and queries
  under `.atlas/queries/...` for repo-local setup).
- `atlas build` / `atlas update` / `watch` / `status` / `doctor` / change
  detection and agent-hook refresh all honor `[parsers.external]`.
- `atlas doctor` reports tracked files with offloaded extensions when no
  matching parser is registered.
- Grammar ABI is validated at load; mismatched grammars fail with a clear error.
- Query/capture and out-of-process plugin (`command`) modes are enabled.
  Plugin execution is trusted local code; no OS sandbox is provided.
- Compiling or loading a grammar executes code from configured paths — treat
  grammar sources and plugin commands as trusted local configuration.

### SQL schema profile

SQL is an opt-in external profile and links no grammar or database client:

```toml
[[parsers.external]]
extractor = "sql"
```

Tables and views become `Struct` nodes, table columns become `Variable` nodes
with `Contains` edges, and foreign keys plus routine reads/writes become
`References` edges tiered `sql_table`. The default registry still rejects
`.sql`; run `atlas doctor` after enabling the profile to confirm coverage.

### Extension aliases

Map variant extensions onto an already registered language:

```toml
[parsers.extension_language]
tmpl = "rust"
mts = "typescript"
zsh = "bash"   # requires [[parsers.external]] extractor = "bash"

[[parsers.external]]
extractor = "bash"
```

Aliases are normalized, cannot shadow a different language's extension, and
flow through classification, registry dispatch, coverage, and `parser_key`
cache reuse. `atlas doctor` prints ready-to-paste snippets for the top
unclassified extensions with a known language owner.

### SCIP plugin adapter

`atlas-scip-plugin` is a documented example adapter that converts
`scip print --json` output to the `atlas-parser.v1` parser-plugin protocol:

```toml
[[parsers.external]]
language_name = "scip"
extensions = ["rs", "ts", "py"]
command = "atlas-scip-plugin"
args = ["--scip", "index.scip.json"]
```

See [docs/EXTENDED-INGEST.md](docs/EXTENDED-INGEST.md) for mapping rules,
limitations, and the deferred live-Postgres dependency decision.

### MCP config ingestion

`.mcp.json`, `claude_desktop_config.json`, `mcp.json`, and `mcp_servers.json`
are parsed automatically. Atlas indexes server modules, command/package
imports, and env-var names as shared global nodes. Env values and server args
are never read into graph rows; malformed or oversize configs follow the normal
parse-error path.

Search graph nodes:

```bash
atlas query "AuthService"
atlas query "login" --kind function --language rust
atlas query "router" --subpath packages/atlas-cli --expand --expand-hops 2

# regex filter: text is the pattern, matched against name/qualified_name via SQL UDF
atlas query "^handle_[a-z]+" --regex
atlas query "(body|node)" --regex --kind function
```

Inspect changed files:

```bash
atlas detect-changes
atlas detect-changes --base origin/main
atlas detect-changes --staged
```

Compute blast radius:

```bash
atlas impact --base origin/main
atlas impact --files packages/atlas-cli/src/commands.rs
```

Assemble review context:

```bash
atlas review-context --base origin/main
atlas review-context --base origin/main --format markdown
atlas review-context --files packages/atlas-cli/src/install.rs
```

Explain changed code with impact and risk summary:

```bash
atlas explain-change --base origin/main
atlas explain-change --files packages/atlas-cli/src/commands.rs
```

Dead-code scan and deterministic rename preview:

```bash
atlas analyze dead-code --subpath packages/atlas-cli
atlas refactor rename --symbol src/lib.rs::fn::helper --to helper_renamed --dry-run
```

Run MCP server over stdio:

```bash
atlas serve
```

Health and integrity checks:

```bash
atlas doctor
atlas db-check
```

## Natural-language questions (`atlas ask`)

`atlas ask` answers a phrase with a deterministic, token-budgeted subgraph. It uses lexical scoring plus graph traversal only: no LLM, no embeddings, no network.

```bash
atlas ask "how does build persist edges" --depth 2 --budget 1200
atlas ask "where is retry handled" --mode dfs
atlas ask "auth token refresh" --seed src/auth.rs --json
```

Exit codes are scoped to this command: `0` answer, `3` ambiguous refusal (question exactly matches two or more node names; candidates are listed), `4` no match. `query_graph` keeps its exact-symbol contract; use `ask_graph` over MCP for the same behavior.

Set `[search] query_log_path` to opt into metadata-only JSONL records for `ask` and `query_graph` calls; payload bodies are never recorded. The `file_synopsis` postprocess stage attaches a deterministic one-sentence synopsis to file nodes, surfaced in `ask` file lines and `get_context` file targets.

## Graph evidence and path confidence

Every edge carries a provenance label derived at read time from its existing `confidence` and `confidence_tier`: `extracted`, `inferred`, or `ambiguous`. Duplicate `(source, target, kind)` rows fold into one winner plus up to eight bounded `also_seen` evidence entries. `atlas status` and `list_graph_stats` report a `confidence_mix` with per-tier counts (`extracted`/`inferred`/`ambiguous`).

`atlas trace --to` chooses the best-evidenced equal-length shortest route and prints `Path confidence: <label> (weakest hop N: <relation>, score S)`, with `routes_considered` and `routes_capped` in JSON output. When no path is found, the hint suggests `--direction both`.

## Generated docs and artifacts

```bash
atlas docs report                              # .atlas/docs/ARCHITECTURE_REPORT.md
atlas docs wiki                                # community-*.md plus index.md
atlas docs export --format html --output graph.html
```

Report and wiki output is deterministic for a fixed graph and `--timestamp` override, sanitizes every label, and includes coverage, god nodes, cross-community connections, import cycles, and a community table with labels and signatures. HTML export is one self-contained `graph.html` with inline JS, community colors, click-to-filter, and a 5,000-node default cap that switches to an aggregated community view above the cap. Set `[hooks] refresh_docs = true` to regenerate report, wiki, and diagrams after commit/merge.

## Coverage and freshness

`atlas status` and `atlas doctor` report `files_scanned`, `files_represented`, a one-line coverage verdict, and the top unclassified extensions. Status also reports `built_at_commit` plus a compare hint when HEAD moved, per-language extractor revisions, and the number of files the next build will re-extract. Node-count figures use the shared structural-node predicate, so File/Import/Package scaffolding does not inflate community or insight totals.

## Search guard

The installed hook runner can nudge an agent toward `atlas ask` before a broad `Grep` or grep/rg Bash search, or show a file's top symbols before a raw file read:

```toml
[hooks]
search_guard = "nudge"   # off | nudge | strict
```

`nudge` is the default and never blocks. `strict` denies only the first Read/Grep of indexed, fresh code once per session and then downgrades to a nudge. Every guard error path fails open; hints are sanitized, capped, skipped for out-of-project and `.atlas/` targets, and softened when the graph is stale.

## Backups and restore

Every non-dry-run `atlas build` and `atlas update` takes an online, WAL-safe snapshot of `.atlas/worldtree.db` before writing, then runs `PRAGMA quick_check` on the copy. Backup or quick-check failure aborts the run; `--no-backup` skips the snapshot explicitly.

```bash
atlas backup                    # worldtree.db, keep 2
atlas backup --db all --keep 2  # worldtree + context + session
```

Config lives in `.atlas/config.toml`:

```toml
[maintenance]
backup_before_write = true
backup_keep = 2          # valid range 1..=2; larger values are rejected
backup_watch_batches = false
```

At most two `worldtree-<UTC>.db` backups are kept under `.atlas/backups/`; rotation runs after every successful backup. Watch mode takes one backup at start and skips per-batch snapshots unless `backup_watch_batches = true`.

Restore is manual:

1. Stop every Atlas process (CLI, MCP server, watch loop).
2. Copy the chosen backup over `.atlas/worldtree.db`.
3. Run `atlas db-check`, then `atlas status`.

## Call Tracing (`atlas trace`)

`atlas trace` follows call chains from one symbol: upward to its callers, downward to its callees, or both. It follows `calls` edges by default, resolves every hop to a real graph node, and can return the shortest call path to another symbol.

```bash
atlas trace build_graph --direction down --depth 2
atlas trace reconcile_call_targets --direction up
atlas trace build_graph --to resolve_import_target
atlas trace build_graph --edge-kind calls --edge-kind implements
atlas --json trace build_graph --direction down
```

`--direction` accepts `down` (default), `up`, or `both`; `--edge-kind` is repeatable; `--depth` (default 3) and `--max-nodes` (default 200) bound the trace. `FROM` and `--to` accept a symbol name or qualified name; ambiguous names return candidates. Path output includes the weakest-hop confidence line described in [Graph evidence and path confidence](#graph-evidence-and-path-confidence).

## Context Engine (`atlas context`)

`atlas context` builds bounded, machine-readable context around a symbol, file, or change-set.

Common forms:

```bash
atlas context "AuthService"
atlas context "who calls handle_request"
atlas context --file src/auth.rs
atlas context --files src/auth.rs src/session.rs --intent impact
atlas --json context --files src/auth.rs src/session.rs
```

Key knobs:

- `--intent`: `symbol`, `file`, `review`, `impact`, `usage_lookup`, `refactor_safety`, `dead_code_check`, `rename_preview`, `dependency_removal`
- limits: `--max-nodes`, `--max-edges`, `--max-files`, `--depth`
- payload budget: `--token-budget <N>` caps the serialized payload token count for the request
- extra detail: `--code-spans`, `--tests`, `--imports`, `--neighbors`

Default limits: 100 nodes, 100 edges, 20 files, depth 2.

JSON output uses `atlas_cli.v1` and returns request metadata, selected nodes and edges, file spans, truncation info, and optional ambiguity candidates. If target is ambiguous, `ambiguity` is populated instead of direct node results. `atlas review-context` remains available as focused shortcut for review-heavy workflows.

Contract references:

- [Output stability policy](docs/contracts/output-stability.md)
- `schemas/atlas_cli.v1/*.schema.json`

### Payload budgets

Serialized context payloads are bounded by two independent caps:

- **Byte cap** — `context.max_context_payload_bytes` (default from the
  `mcp_cli_payload_serialization.context_payload_bytes` policy) is a transport
  and memory safety limit. It always applies, regardless of token accounting.
- **Token cap** — `context.max_context_tokens_estimate` (or a per-request
  `--token-budget`, capped by the policy ceiling) limits how many tokens the
  serialized payload counts as.

Token accounting uses OpenAI-compatible `tiktoken` encodings by default,
configured under `.atlas/config.toml`:

```toml
[context.tokenizer]
encoding = "o200k_base"   # default; or cl100k_base / p50k_base / r50k_base
# model = "gpt-4o"        # optional metadata + encoding inference
# tokenizer_file = "tokenizers/custom.tiktoken"  # optional local ranks
fallback = "heuristic"   # or "fail_closed"
bytes_per_token = 4      # automatic fallback only
```

- **`tiktoken` mode (default)** — counts with OpenAI-compatible encodings.
  If `encoding` is unset, `model` resolves it (for example `gpt-4o` →
  `o200k_base`); with neither set, Atlas uses `o200k_base`. If both
  `encoding` and `model` are set, they must resolve to the same encoding.
  Vocabulary assets are downloaded on first use from pinned upstream HTTPS
  URLs, verified with sha256, and cached using the upstream `sha1(url)` key
  (`TIKTOKEN_CACHE_DIR`, then `DATA_GYM_CACHE_DIR`, then
  `<temp>/data-gym-cache`). Warm-cache use is fully offline. For air-gapped
  deployments, point `tokenizer_file` at a local `.tiktoken` file; relative
  paths resolve from `.atlas/`.
- **Heuristic fallback (automatic only)** — when the configured encoding
  cannot load, `fallback = "heuristic"` counts `bytes / bytes_per_token` and
  records fallback metadata. The heuristic is not a selectable provider.

When the configured tokenizer cannot be loaded:

- `fallback = "heuristic"` (default) counts with the byte heuristic and marks
  the result as a fallback.
- `fallback = "fail_closed"` fails the command before payload truncation with
  an error naming the relevant `context.tokenizer.*` key and resolved path.

Truncation metadata (`truncation.payload`) reports how tokens were counted so
agents can tell tokenizer-backed counts from heuristic fallback:

```json
{
  "bytes_emitted": 1234,
  "tokens_estimated": 300,
  "token_accounting": {
    "provider": "tiktoken",
    "encoding": "o200k_base",
    "model": "gpt-4o",
    "fallback_used": false
  }
}
```

`tokens_estimated` stays present for compatibility; `token_accounting`
`provider` is `"tiktoken"` (with `encoding` and optional `model`) or
`"heuristic"` (with `bytes_per_token`). `fallback_used`/`fallback_reason` are
set whenever heuristic counting replaced a failed tokenizer load or count.

## Output Modes

Most user-facing commands support machine-readable output:

```bash
atlas --json status
atlas --json detect-changes --base origin/main
atlas --json install
```

## Files Atlas Writes

- `.atlas/config.toml`
- `.atlas/worldtree.db`
- `AGENTS.md` for the managed Atlas instruction block
- `.agents/skills/atlas/SKILL.md` for the discovery skill stub
- `.atlas/hooks/atlas-hook` for the generic hook runner
- `.git/hooks/*` for installed git hooks

## Insights

Atlas also exposes deterministic insight reports through CLI:

```bash
atlas insights architecture
atlas insights metrics --limit 20
atlas insights risk src/service.rs::fn::compute
atlas insights patterns --limit 20
atlas insights large-functions --threshold 80 --mode large-or-complex
atlas insights complex-functions --complexity-threshold 15
atlas insights similar-functions src/service.rs::fn::compute --limit 10
atlas insights duplicates --min-score 0.7
atlas insights infer-modules
atlas insights label-components --files packages/atlas-cli/src/commands/changes.rs
atlas --json insights metrics
```

Thresholds and layer rules live under `.atlas/config.toml`:

```toml
[insights]
large_function_loc = 80
high_fan_in = 20
high_fan_out = 10
high_coupling = 15
deep_chain_length = 6
repeated_call_chain_min_length = 3
risk_medium_threshold = 35.0
risk_high_threshold = 70.0

[[insights.layer_rules]]
name = "api"
path_prefixes = ["src/api"]
module_prefixes = []

[[insights.layer_rules]]
name = "domain"
path_prefixes = ["src/domain"]
module_prefixes = []
```

Layer rules can also live in a separate `.atlas/layer-rules.toml` file so they
change without editing the main config. Point `insights.layer_rules_file` at
it (relative paths resolve from `.atlas/`); when set, it replaces inline
`[[insights.layer_rules]]` entries:

```toml
[insights]
layer_rules_file = "layer-rules.toml"
```

`.atlas/layer-rules.toml`:

```toml
[[layer_rules]]
name = "api"
path_prefixes = ["src/api"]
module_prefixes = []

[[layer_rules]]
name = "domain"
path_prefixes = ["src/domain"]
module_prefixes = []
```

Missing, unreadable, or malformed layer-rules files fail config load with
actionable errors naming `insights.layer_rules_file` and the resolved path.

## MCP Tools

The MCP server (`atlas serve`) exposes these tools to agents:

| Tool | Description |
|------|-------------|
| `list_communities` | Persisted Louvain communities with member counts; optional capped node list |
| `list_flows` | User-curated named flows with ordered members; filter by name or node_qn |
| `list_graph_stats` | Node/edge counts and language breakdown |
| `tool_list` | Compact runtime inventory of visible exported MCP tools |
| `tool_search` | Search visible exported MCP tools by name/title/description with explicit score factors and typo-tolerant fuzzy name matching |
| `tool_help` | Runtime manual for one visible exported MCP tool by exact name |
| `man` | Namespace-aware manual alias for exported MCP tools |
| `ask_graph` | Natural-language question → deterministic, token-budgeted subgraph with seeds, nodes, edges, and provenance evidence |
| `query_graph` | Keyword search with optional `regex` SQL-UDF filter; returns compact symbol list |
| `list_symbols` | Paginated symbol inventory with kind/language/subpath filters and total counts |
| `batch_query_graph` | Run up to 20 `query_graph` searches in a single round-trip |
| `search_files` | File-path discovery for config, templates, SQL, Markdown, and other non-code assets |
| `search_content` | Literal or regex content search outside graph-symbol lookup |
| `read_file_excerpt` | Repo-scoped file excerpt reads by line range or line-with-context |
| `get_docs_section` | Markdown section lookup by heading path/slug or line number |
| `read_file_around_match` | Grouped snippets around literal or regex matches in one file |
| `search_templates` | Discover HTML, Jinja, Handlebars, Tera, and related template files |
| `search_text_assets` | Discover SQL, config, env, and prompt files |
| `broker_status` | Lightweight broker liveness probe: PID, uptime, version |
| `get_metrics` | In-process build/parser/query/MCP counters and histograms |
| `status` | Compact graph health summary with machine-readable failure state |
| `doctor` | Full repo health checks: git, config, DB, build, and retrieval index |
| `db_check` | SQLite integrity plus orphan-node and dangling-edge scan |
| `debug_graph` | Graph internals: node/edge kinds, top files, and anomalies |
| `explain_query` | Explain how `query_graph` will tokenize and execute a request |
| `resolve_symbol` | Resolve a symbol or QN alias to canonical `qualified_name` |
| `analyze_architecture` | Deterministic architecture report with cycles, layers, and coupling hotspots |
| `analyze_metrics` | Deterministic metrics report with outliers and complexity hotspots |
| `assess_risk` | Deterministic risk assessment for one symbol with factor evidence |
| `analyze_patterns` | Deterministic pattern detection for repeated chains and isolated structures |
| `analyze_safety` | Refactor-safety analysis with callers, fan-out, and test adjacency |
| `analyze_remove` | Removal-impact analysis with bounded evidence |
| `analyze_dead_code` | Dead-code candidate detection with certainty tiers and blockers |
| `analyze_dependency` | Dependency-removal validation for a symbol |
| `find_large_functions` | Deterministic large/complex function discovery with thresholds and ranked evidence |
| `find_complex_functions` | Deterministic complex-function discovery with complexity thresholds |
| `find_similar_functions` | Similar callable discovery with score breakdown |
| `find_duplicates` | Near-duplicate callable detection |
| `infer_modules` | Explainable module inference from paths and graph |
| `label_components` | Rule-based Atlas component labeling |
| `get_impact_radius` | Graph traversal from changed files |
| `get_review_context` | Review bundle: symbols, neighbors, risk summary |
| `get_context` | General context engine: symbol, file, review, impact |
| `detect_changes` | Git diff → changed-file list with node counts |
| `build_graph` | Full repository graph scan |
| `update_graph` | Incremental graph update from explicit change source |
| `embed_chunks` | Generate and persist vectors for un-embedded retrieval chunks |
| `postprocess_graph` | Refresh derived graph analytics after build/update without reparsing |
| `traverse_graph` | Bi-directional graph traversal from a qualified name |
| `trace_calls` | Directional call-chain trace: callers, callees, or shortest path to a target |
| `get_minimal_context` | Auto-detect changes and return compact impact bundle |
| `explain_change` | Advanced impact: risk, change kinds, boundary/test gaps |
| `get_session_status` | Current session identity, event count, and resume state |
| `record_session_event` | Hook-equivalent MCP fallback capture for session/prompt/tool/stop events |
| `wake_up` | Bounded session-start recall: focus, decisions, memories, readiness |
| `repo_registry` | Persisted multi-repo registry inventory, relationships, trust, and warnings |
| `compact_session` | Compact session event ledger: merge, decay, dedup, promote |
| `resume_session` | Retrieve and consume current session snapshot |
| `search_saved_context` | Search saved artifacts from prior tool outputs |
| `search_decisions` | Search persisted decision memory for prior conclusions |
| `read_saved_context` | Retrieve full artifact content by source_id with optional paging |
| `save_context_artifact` | Store large context payloads for later retrieval |
| `get_context_stats` | Session/content-store stats and DB paths |
| `purge_saved_context` | Delete saved artifacts by session or age |
| `cross_session_search` | CM11: search saved context across all sessions for this repo |
| `get_global_memory` | CM11: frequent symbols/files/workflows and related past sessions |
| `memory_store` | ICM-A/VM2: store a memory record or apply an EUA search/replace patch |
| `memory_link` | M1: add a directed memory-map link between two memories |
| `memory_ops` | VM1: show the bounded typed-operator history for one memory row |
| `memory_recall` | ICM-A/VM3: two-path recall with visibility rules, score breakdown, and retrieval hints |
| `experience_inspect` | VR4: inspect query-conditioned experience edges for one atlas:// URI |
| `feedback_record` | ICM-C: record a correction when an analysis prediction was wrong |
| `memoir_create` | ICM-F: create a memoir concept graph in the separate knowledge layer |
| `memoir_add_concept` | ICM-F: add a concept to an existing memoir graph |
| `memoir_link` | ICM-F: link concepts with a controlled relation type |
| `memoir_inspect` | ICM-F: bounded concept inspection with direction and evidence ids |
| `memoir_delete` | ICM-F: delete a memoir graph, its concepts, and relations |
| `overview_export` | ICM-G: export bounded overview analysis packets with subject ids and freshness |
| `overview_ingest` | ICM-G: ingest external overview analysis with packet and subject validation |
| `overview_search` | ICM-G: search overview memory with FTS and explicit ranking evidence |
| `overview_show` | ICM-G: show one overview record with ambiguity handling |
| `overview_refresh_plan` | ICM-G: read-only freshness refresh planning for changed subjects |
| `symbol_neighbors` | Immediate callers, callees, tests, and nearby graph nodes |
| `cross_file_links` | Files semantically linked to a file by shared symbol references |
| `concept_clusters` | Related file groups around seed files by coupling density |

Graph tools answer code structure questions; content tools answer non-code context-adjacent questions (docs, config, templates, SQL, prompts). Use both as companion surfaces, not as a fallback chain.

Manual surface:

- MCP `tool_list` lists current visible exported tools in compact runtime form
- MCP `tool_search` ranks likely tool matches with explicit lexical/fuzzy score factors when exact name is unclear or misspelled
- MCP `tool_help` returns runtime docs for one exact exported tool name without executing it
- `atlas man mcp <mcp_tool_name>` prints same runtime docs through CLI
- MCP `man` remains namespace-aware alias for callers that already use `namespace` + `tool_name`

Resource docs surface:

- `resources/read { uri: "atlas://docs/index" }` returns Atlas docs index with discovery flow plus per-tool and per-prompt docs links
- `resources/read { uri: "atlas://tool-docs/query_graph" }` returns generated Markdown docs with examples and usage for one tool
- `resources/read { uri: "atlas://prompt-docs/review_change" }` returns generated Markdown docs and default body for one prompt
- `resources/templates/list` exposes `atlas://tool-docs/{name}`, `atlas://prompt-docs/{name}`, and `atlas://docs/{file}#{heading}` templates

Search tool selection rules:

1. `query_graph`: use for symbol names, definitions, and qualified-name discovery. For callers, callees, or tests, resolve symbol then call `symbol_neighbors`; use `get_context` for bounded broader context.
2. `search_files`: companion lookup for config, template, SQL, Markdown, and other non-code assets not indexed as graph symbols.
3. `search_content`: companion lookup for text matches; use alongside graph results when changed files include embedded constants, config keys, SQL fragments, or error strings.
4. `read_file_excerpt`: use when file path is already known and you need precise line ranges or one line with bounded surrounding context.
5. `get_docs_section`: use for Markdown docs when section identity matters more than raw line ranges.
6. `read_file_around_match`: use when file path is known and you need grouped context around matched lines.
7. `search_templates`: companion lookup for HTML, Jinja, Handlebars, and related template files when changed files include templates.
8. `search_text_assets`: companion lookup for SQL, config, `.env`, and prompt files when changed files or graph evidence points to non-code assets. Merge results with `get_context` using `target: { kind: "files", files: [...] }` under bounded selection policy.

## MCP Prompts

The MCP server also exposes prompt templates for external LLM clients that support `prompts/list` and `prompts/get`:

| Prompt | Purpose |
|------|-------------|
| `review_change` | Guide review flow through `detect_changes`, `get_minimal_context`, `get_review_context`, `explain_change`, and `get_impact_radius` |
| `inspect_symbol` | Guide symbol lookup through `query_graph`, `symbol_neighbors`, `get_context`, and `traverse_graph` |
| `plan_refactor` | Guide refactor planning through context, impact, coupling, and safety checks |
| `resume_prior_session` | Guide continuity recovery through session status, resume snapshot, and saved-context retrieval |

These prompts are guidance only. Atlas still keeps graph, context, impact, and continuity logic in tools rather than hard-coding behavior into prompt text.

Output defaults:

- stable-object MCP tools return authoritative `structuredContent`; `content` is display text
- use `tool_help` for exact current input and output contracts
- do not pass legacy format-selector arguments; JSON is implicit

`get_context` accepts `target: { kind: "query", query: ... }`, `target: { kind: "file", file: ... }`, or `target: { kind: "files", files: [...] }` plus intent and limit controls. Response is compact `PackagedContextResult` with counts, selected nodes and edges, files, truncation fields, and optional ambiguity candidates.

Recommended agent workflow:

1. `detect_changes`
2. `get_minimal_context` or `get_review_context`
3. `get_impact_radius` or `explain_change`
4. `query_graph` or `get_context`
5. when changed files include docs, config, templates, SQL, or prompts: call `search_text_assets` or `search_templates` as companion lookup, then pass results into `get_context` with `target: { kind: "files", files: [...] }` to merge under bounded selection policy
6. do not use content search before graph tools for symbol questions

## Contributing

Contributions welcome.

Current repo expectations:

- keep diffs focused and avoid unrelated refactors
- prefer small safe changes over broad churn
- add or update tests for behavior changes
- run `cargo test` and `cargo clippy -- -D warnings` before sending changes
- check `ISSUES.md` for existing tracked work before starting

Useful commands:

```bash
cargo test
cargo clippy --workspace -- -D warnings
```

## License

See [LICENSE](LICENSE) and [LICENSE-APACHE](LICENSE-APACHE) for repository license texts.
