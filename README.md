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

Atlas scans repository code, builds a code graph, stores it in SQLite, and serves graph-aware context to CLI workflows and MCP-based coding agents.

| Area | What Atlas gives you |
|------|----------------------|
| Graph build | tracked-file scan, parse, persist into `.atlas/worldtree.db` |
| Incremental update | rebuild only from git or working-tree changes |
| Search and impact | symbol lookup, call/risk traversal, review context |
| Agent tooling | MCP broker/daemon server, install helpers, repo hooks, editor integration |

Bundled parsers: Rust, Go, Python, JavaScript, TypeScript, JSON, TOML, HTML, CSS, C, Markdown. PHP, C++, C#, Java, Scala, Ruby, and Bash stay available through runtime extractor profiles — see the [External Languages wiki page](https://github.com/ffimnsr/atlas-context-router-rs/wiki/external-languages).

Complete reference documentation lives in the [project wiki](https://github.com/ffimnsr/atlas-context-router-rs/wiki). This README stays short on purpose: quickstart, benchmark highlights, installation, development, and contributing.

## Quick Start

Inside any git repository:

```bash
atlas init            # default --profile auto: tunes config to your hardware and repo
atlas build
atlas status
atlas query "symbol_name"
```

`atlas init --profile auto` (the default) writes an active `config.toml` tuned
from detected cores/RAM and the repo's tracked file count — build wall-time and
byte budgets, MCP worker threads, context/search limits, and an insights
ignore-list for docs/data files. All tuned values stay within policy safe maxima;
`minimal`, `standard`, and `full` templates remain available via `--profile`.
The generated config leaves `search.embedding.url` empty; set it to your backend
URL only when you want embeddings. Running `atlas build` on a repo with no
`.atlas/config.toml` bootstraps the same `.atlas/` layout and `.gitignore` first.

Review recent work against mainline:

```bash
atlas update --base origin/main
atlas impact --base origin/main
atlas review-context --base origin/main
atlas review-context --base origin/main --format markdown
```

Register the stdio MCP server with your coding tool (`command: atlas`,
`args: ["serve"]`, or pin one repository with
`args: ["--repo", "/abs/path/to/repo", "serve"]`), then run it:

```bash
atlas serve
```

Agent-facing guidance ships inside the binary and always matches your
installed version:

```bash
atlas skills get core   # Atlas-first workflow, tool map, escalation order, trust checks
atlas skills list       # every guide this Atlas version serves
```

More: [CLI Reference](https://github.com/ffimnsr/atlas-context-router-rs/wiki/cli-reference) · [MCP Reference](https://github.com/ffimnsr/atlas-context-router-rs/wiki/mcp-reference) · [Setup and Installation](https://github.com/ffimnsr/atlas-context-router-rs/wiki/setup-and-installation).

## Benchmarks

Local smoke benchmark on this repository (Linux 6.19, AMD Ryzen 5 5600X, 12
logical CPUs, `target/release/atlas` with a prebuilt `.atlas/worldtree.db`).
Numbers are best read as order-of-magnitude guidance, not a portable guarantee.

Symbol lookup for `WatchRunner`, 30 warm runs:

| Tool | Avg wall time | Output size |
|------|---------------|-------------|
| `grep` | 6.8 ms | 1.3 KiB |
| `rg` | 6.8 ms | 1.3 KiB |
| `atlas query` | 9.1 ms | 20.4 KiB |

Context gathering for `WatchRunner`, raw nearby text against bounded graph
context:

| Tool | Avg wall time | Context payload | Compression vs raw text |
|------|---------------|-----------------|-------------------------|
| `grep` (related symbols, `-C 8`) | 3.3 ms | 47.8 KiB | baseline |
| `rg` (related symbols, `-C 8`) | 5.6 ms | 47.8 KiB | baseline |
| `atlas context` | 35.5 ms | 3.1 KiB | 93.5% smaller |

Use `grep` or `rg` for raw text search. Use Atlas when caller/callee links,
impact, review context, or MCP token budgets matter more than the fastest line
scan.

External suite highlights (reference runs 2026-11-27, `target/release/atlas`):

| Suite | Atlas | External reference | Notes |
|---|---|---|---|
| LOCOMO recall@10 (n=300, seed 42, top-10) | **0.597** | graphify 0.497 (published, graph-expand), BM25 baseline 0.362 | turn-granularity lexical recall |
| LongMemEval-S (n=50, seed 42) | **0.919** recall@10, **0.980** hit rate@10 | graphify published 76% | graphify row is QA accuracy, not retrieval recall |
| PersonaMem 32k (589 questions) | **0.641** recall@10, **1.000** hit rate@10 | ICM published 81.7% | ICM row is MCQ accuracy with full history in context, not recall@k |
| codegraph-bench B1 (9 pinned subject repos) | **0.674** micro F1 | — | frozen `data-v1` truth, official scorer scope |

Reproduce the context row offline with `atlas benchmark`: queries derived from
the highest-degree real symbols, raw-file token estimates against bounded
context payload token estimates, no network, model, or embedding call:

```bash
atlas benchmark
atlas --json benchmark --limit 20
atlas benchmark --query build_graph --query tool_get_context
```

Datasets, fairness rules, QA-accuracy commands (`--with-qa`, OpenCode Go
endpoint rules), and the verified output contract:
[`benchmarks/README.md`](benchmarks/README.md). Codegraph methodology and the
full B1 table: [`docs/PLAN-CODEGRAPH-ACCURACY.md`](docs/PLAN-CODEGRAPH-ACCURACY.md).

## Installation

Latest release — archives are published for Linux musl, macOS x86_64, and
macOS arm64, and `install.sh` verifies downloaded archive checksums before
install:

```bash
curl -fsSLO https://github.com/ffimnsr/atlas-context-router-rs/releases/latest/download/install.sh
curl -fsSLO https://github.com/ffimnsr/atlas-context-router-rs/releases/latest/download/install.sh.sha256

sha256sum -c install.sh.sha256 2>/dev/null || shasum -a 256 -c install.sh.sha256
sh install.sh
```

From source:

```bash
cargo install --path packages/atlas-cli
```

Container image (pinned immutable Chainguard digests; `docker build` works too):

```bash
podman build -f Containerfile -t atlas .
```

Workspace-run mode, container base-image overrides, digest refresh scripts, and
install modes: [Setup and Installation wiki page](https://github.com/ffimnsr/atlas-context-router-rs/wiki/setup-and-installation).

## Development

Workspace gates:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Targeted loops:

```bash
cargo test -p atlas-cli
cargo test -p atlas-parser
cargo test -p atlas-store-sqlite
```

Parser goldens refresh with `ATLAS_UPDATE_GOLDENS=1 cargo test -p atlas-parser`.
Local dev commands, fixture layout, error-handling rules, and file/ignore
behavior: [Development and Contributing wiki page](https://github.com/ffimnsr/atlas-context-router-rs/wiki/development-and-contributing).

## Contributing

Contributions welcome. Current repo expectations:

- keep diffs focused and avoid unrelated refactors
- prefer small safe changes over broad churn
- add or update tests for behavior changes
- run `cargo test` and `cargo clippy -- -D warnings` before sending changes
- check `ISSUES.md` for existing tracked work before starting, and tick
  matching items when done

Supporting docs at the repository root:
[CONTRIBUTING.md](CONTRIBUTING.md) · [SECURITY.md](SECURITY.md) ·
[SUPPORT.md](SUPPORT.md) · [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) ·
[CHANGELOG.md](CHANGELOG.md) · [docs/error_codes.md](docs/error_codes.md).

## Wiki

Complete documentation is split into wiki pages:

| Topic | Wiki page |
|-------|-----------|
| Install paths, MCP registration, hooks, config, completions | [Setup and Installation](https://github.com/ffimnsr/atlas-context-router-rs/wiki/setup-and-installation) |
| Every CLI command and flag | [CLI Reference](https://github.com/ffimnsr/atlas-context-router-rs/wiki/cli-reference) |
| MCP tools, prompts, schemas, result contracts | [MCP Reference](https://github.com/ffimnsr/atlas-context-router-rs/wiki/mcp-reference) |
| Canonical MCP call shapes for agents | [MCP Agent Ergonomics](https://github.com/ffimnsr/atlas-context-router-rs/wiki/mcp-agent-ergonomics) |
| Bounded context, payload budgets, token accounting | [Context Engine](https://github.com/ffimnsr/atlas-context-router-rs/wiki/context-engine) · [Context Telemetry](https://github.com/ffimnsr/atlas-context-router-rs/wiki/context-telemetry) |
| Impact, dead code, refactors, flows, communities | [Analysis and Refactoring](https://github.com/ffimnsr/atlas-context-router-rs/wiki/analysis-and-refactoring) |
| Architecture, crates, graph schema, storage model | [Architecture and Data Model](https://github.com/ffimnsr/atlas-context-router-rs/wiki/architecture-and-data-model) |
| Offloaded languages, extractors, plugin parsers, extension aliases | [External Languages](https://github.com/ffimnsr/atlas-context-router-rs/wiki/external-languages) |
| Backups, rotation, restore | [Backups and Restore](https://github.com/ffimnsr/atlas-context-router-rs/wiki/backups-and-restore) |
| Session memory without native hooks | [Session Memory Fallback](https://github.com/ffimnsr/atlas-context-router-rs/wiki/session-memory-fallback) |
| Per-host hook wiring | [Claude](https://github.com/ffimnsr/atlas-context-router-rs/wiki/hooks-claude) · [Codex](https://github.com/ffimnsr/atlas-context-router-rs/wiki/hooks-codex) · [Copilot](https://github.com/ffimnsr/atlas-context-router-rs/wiki/hooks-copilot) |
| Memory layers, overview memory | [Memory Architecture](https://github.com/ffimnsr/atlas-context-router-rs/wiki/memory-architecture) · [Overview Memory](https://github.com/ffimnsr/atlas-context-router-rs/wiki/overview-memory) |
| Ranking, reachability, retrieval evaluation | [Ranking and Trimming Primitives](https://github.com/ffimnsr/atlas-context-router-rs/wiki/ranking-and-trimming-primitives) · [Reachability](https://github.com/ffimnsr/atlas-context-router-rs/wiki/reachability) · [Retrieval Evaluation](https://github.com/ffimnsr/atlas-context-router-rs/wiki/retrieval-evaluation) |
| Product rules, design decisions, canonical path identity | [Rules and Decisions](https://github.com/ffimnsr/atlas-context-router-rs/wiki/rules-and-decisions) |
| Dev workflow, fixtures, validation gates | [Development and Contributing](https://github.com/ffimnsr/atlas-context-router-rs/wiki/development-and-contributing) |

## License

See [LICENSE](LICENSE) and [LICENSE-APACHE](LICENSE-APACHE) for repository license texts.
