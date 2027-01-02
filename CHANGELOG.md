# Changelog

All notable changes to this project should be recorded in this file.

Versioning policy may evolve while Atlas is still moving quickly, but release notes should still group changes by user-visible impact.

## Unreleased

### Features

- raise code-graph benchmark accuracy across all nine frozen B1 subjects: all-9 micro F1 0.9212 (calls-only 0.8892) via Go/Python/Java/TS typed-receiver resolution, class-property and object-member nodes, enum/local-class nodes, `<constructor>` endpoints, import re-export fixes, and precision-first weak-edge removal; see `docs/CODEGRAPH-RESIDUAL-LEDGER.md` for the residual buckets (truth-noise, SCIP reference semantics, dynamic dispatch)
- add opt-in `[graph] reference_edges` with tier `type_reference` for deterministic type/annotation references; off by default because source-level reference selection does not match SCIP answer-key selection closely enough

- add `ask_graph` MCP tool and `atlas ask` CLI surface: deterministic lexical question scoring plus BFS/DFS traversal, seed evidence, ambiguity refusal (exit 3), and no-match exit 4; `query_graph` keeps its exact-symbol contract
- expose edge provenance (`extracted`/`inferred`/`ambiguous`) and folded `also_seen` evidence on `symbol_neighbors`, `trace_calls`, `ask_graph`, `list_graph_stats`, and `atlas status`; duplicate edge rows now fold into one winner at the end of build/update
- rank equal-length trace routes by weakest-hop provenance and import-hub penalty, and report `path_confidence`, routes considered, and a direction retry hint
- resolve Markdown inline-code citations to `References` edges with path-qualified confidence 1.0, bare-mention confidence 0.95, and no-guess ambiguity counting
- add `.mcp.json`/`claude_desktop_config.json`/`mcp.json`/`mcp_servers.json` ingestion: servers, commands, packages, and env var names with shared global nodes; env values and args are never persisted
- persist community member signatures, remap names by signature/strict-majority overlap, add hub-exclusion and cohesion/oversize split passes, and downweight ambiguous edges
- capture `NOTE:`/`WHY:`/`HACK:`/`RATIONALE:` and docstring rationale on graph nodes, redacted before truncation; link decision bodies to code spans in `decision_symbol_links`
- add per-language extractor revisions and `files.parser_key` so a single-language rule change re-extracts only that language; `atlas status` reports revisions and next-build drift
- add `[hooks] search_guard` (off/nudge/strict, fails open) and shared `text_safe` sanitizer/redaction helpers
- add backup-before-write safety: every non-dry-run build/update takes an online WAL-safe `worldtree.db` snapshot, verifies it with `PRAGMA quick_check`, and keeps at most two backups; add `atlas backup --db worldtree|context|session|all`, `--no-backup`, `[maintenance]` config, doctor inventory, and `.atlas/.gitignore` `backups/` policy
- add `atlas docs report` (architecture report), `atlas docs wiki` (community pages plus index), and self-contained HTML export with community colors, bounded node/edge counts, sanitized labels, and `[hooks] refresh_docs` regeneration
- add `atlas benchmark`: offline query ledger comparing raw file-read token estimates against bounded context payloads, plus an ask-seed accuracy eval with a CI-visible floor
- report corpus coverage, top unclassified extensions, `built_at_commit`, parser revisions, next-build re-extract counts, and `confidence_mix` in `status`/`doctor`; use one structural-node predicate for every node-count figure
- add opt-in `[search] query_log_path` metadata JSONL for `ask`/`query_graph` and a deterministic `file_synopsis` postprocess stage surfaced in ask and get_context file targets
- add the SQL external extractor profile with no grammar or DB client, the `atlas-scip-plugin` example adapter for SCIP JSON over `atlas-parser.v1`, and `[parsers] extension_language` aliases validated across dispatch, coverage, and `parser_key` cache reuse with `atlas doctor` alias suggestions

- bundle Java, C++, C#, PHP, Ruby, Scala, and Bash parsers by default (18 bundled languages), with per-language extractor revisions and production grammar dependencies; this reverses the earlier external-only offload for these seven languages
- resolve import bindings to repo files and unique symbols (`import_file` 1.0, `import_symbol` 0.95) with Python/TS re-export and wildcard-barrel following; import declarations stay queryable through `contains` links
- emit `extends`/`implements` edges from Python, JavaScript/TypeScript, and Java base metadata with same-file, import, and same-package tiers; zero dangling heritage targets; codegraph-bench B1 now scores heritage 1.000 requests, 0.975 django, 0.913 guava, 1.000 pipeshub-py
- add Java owner-chain nested-type QNs, field and constructor nodes, constructor call targets, typed receiver resolution (locals, fields, parameters, `this`/`super`, `new`) with inheritance-aware method lookup, interface-extends capture, and static-import owner-type edges; spring-petclinic 0.977 and guava 0.852 overall
- add Python function-local imports, class-body field nodes, container-initializer file sources, decorator call edges, `super()` resolution, constructor-assigned receiver types, and bounded package re-export following for calls; same-package fallback rejects unknown receivers and method targets for bare calls
- match Java imports on the full package path only (no basename fallback), never emit `import_file` for Java (answer keys model type imports), and skip annotation pseudo-nodes when resolving imported types
- codegraph-bench B1 micro F1 rises from 0.414 to 0.835; the harness now drops predictions touching shadowed names exactly like truth keys, matching the documented official-scorer behavior
- parse Python imports nested in try/if/with/for blocks, Python module variables, TS/JS module variables, `import type`/inline type specifiers, export-from bindings, and default-export names
- make an explicit `--repo` path authoritative for build/update/status/watch/docs/insights/postprocess instead of re-rooting to the git root

- add `ExternalExtractor` profile defaults, `ExternalLangParser::from_language` for preloaded grammars, and shared external parser validation; offloaded parser goldens stay byte-identical
- add an `atlas doctor` warning for tracked files that use offloaded extensions without a registered parser (now always satisfied by the bundled registry)
- add SCM query/capture mode for external parsers: `query_path`/inline `query`, `@atlas.*` capture mapping for definitions, names, imports, attributes, calls, receivers, params/return, references, `.atlas/` query path resolution, and construction-time query/capture validation
- add out-of-process parser plugins speaking `atlas-parser.v1` JSON/stdio: argv spawn without a shell, repo-root working directory, per-file timeout with kill, stdout/stderr caps, and protocol/path/hash/file-path validation; plugin failures surface as per-file parse errors through `LangParser::parse_checked`
- document runtime grammar loading, profile migration, path resolution, and trusted-code boundaries

- `atlas init --profile auto` (new default) tunes `[build]`/`[search]`/`[mcp]`/`[context]`/`[insights]` from hardware (cores, RAM via `sysinfo`) and repo size (git-tracked file count + bytes), with all values clamped to policy safe maxima and a tuning summary in `--json` output
- `[insights] ignore_files` accepts glob patterns (`*.md`, `*.json`) in addition to legacy exact/prefix entries, with load-time glob validation; invalid globs are rejected at config load
- accept repo-relative, repo-dir-prefixed, and absolute-under-root file paths on every MCP and CLI file-path surface (discovery tools, context/change-source tools, graph and analysis tools, `docs-section`, `context`, `impact`, `review-context`, `explain-change`, `update --files`, `insights --files`, `analyze dead-code --subpath`, `query --subpath`) with structured not-found/ambiguity errors
- support canonical relative, `~`, `$HOME`, and `${HOME}` repository paths for portable editor configuration
- make change traceability a mandatory capture rule in the served core workflow: every upgrade, dependency bump, feature, or behavior fix closes with a committed `decision`/`handoff` artifact (what changed, why, verification) plus a project memory row with `upgrade`-style recall tags and the artifact `source_id`, so `memory_recall` + `read_saved_context` trace the change back across sessions and clones
- serve seven failure-triage and lifecycle workflow patterns in the core guide and workflows reference — Debug a failure, Test alongside a change, Perform an upgrade or dependency bump, Prepare a release, Scaffold a new component, Coordinate parallel agents, and Run periodic hygiene — with release and upgrade sections recording through Atlas continuity tools only and leaving repository changelog and agent-instruction files to repo policy

### Fixes

- rank `memory recall` candidates by BM25 before recency so older but strongly matching rows are not displaced by newer unrelated rows, keep the BM25 direction correct in the composite score, and backfill the primary quota when auxiliary memoir recall returns no hits
- skip the full-repo supersession rescan when a stored memory carries no `supersedes` link, which made bulk memory ingest quadratic and took a 5.8k-turn benchmark ingest from 30+ minutes to under 4 minutes
- fix the external benchmark harness for the real LOCOMO layout: parse the `session_<n>` conversation dict, `dia_id` turn ids, `sample_id` conversation ids, and packed evidence strings; default to a persistent MCP ingest session with phase progress, restore per-suite `--n` defaults and the documented dataset root, and use multiset token F1
- fix the LongMemEval suite for the real `longmemeval_s` schema: parallel session id/date/turn lists, multi-session gold from `answer_session_ids`, one memory row per haystack session, session-level recall@k plus hit rate, and the renamed Hugging Face dataset file
- add a PersonaMem 32k suite over the official MIT dataset: session documents split at system turns, per-persona topics, session-document recall@k, and optional four-choice MCQ accuracy with `--with-qa`
- support multi-file dataset specs and add the PersonaMem CSV/JSONL download
- stamp repo provenance on Markdown mention edges written after build/update so `atlas db-check` reports a healthy graph instead of `missing_repo_provenance`
- record MCP `build_graph`/`update_graph` lifecycle state and `atlas doctor` file hashes under the stable repo identity; `postprocess_graph` now fails closed with `legacy_repo_identity` instead of falling back to legacy rows
- reject `source_repo_id = 'legacy'` graph rows as `logical_inconsistency`; explicit build/update quarantines and rebuilds them under the stable identity; migration 019 drops the legacy column default from graph tables
- resolve unscoped store lookups (file owners, node signatures, rename/delete) through a single stable repo identity and fail closed when the store holds several
- canonicalize the repo root before reasoning build-state and insights-snapshot lookups so symlinked roots (git `--show-toplevel` resolves, for example, macOS `/var` -> `/private/var`) still resolve `assess_risk` targets; covered by a symlinked-root regression test
- repair a private intra-doc link in `atlas-repo` that failed the docs job under `RUSTDOCFLAGS=-D warnings`
- publish `serve-daemon` runtime metadata only after the socket transport installs shutdown signals, closing a startup race where a fast SIGTERM killed the daemon with the default disposition and failed `serve_daemon_clears_runtime_state_on_sigterm`
- install broker SIGINT/SIGTERM handling before lock acquisition and daemon startup so a signal during `atlas serve` startup exits cleanly instead of dying by default disposition; the relay registers its socket for interruption and the SIGINT test no longer pads with a fixed sleep
- make the broker daemon spawn helper shared between the Unix and Windows brokers so `win_spawn_and_wait_for_daemon` resolves it; the helper was `#[cfg(unix)]` while already being called from Windows-gated code
- require at least one digit in the base64-like redaction heuristic so long digit-free runs such as `packages/atlas-cli/skill-data/core/SKILL.md` survive artifact redaction while real base64 secrets (which virtually always contain digits) stay redacted

### Maintenance

- upgrade `rmcp` to 3.11.0, adopt the non-blocking `stdio_pipes` transport, treat pre-initialize EOF from discovery-only sessions as a clean shutdown, honor SSE fallback when progress notifications precede a tool result, and refresh the MCP 2025-11-25 golden fixtures
- replace hand-rolled Levenshtein edit-distance code in MCP tool suggestions, contentstore vocabulary correction, and search fuzzy matching with `strsim`, preserving the `cap + 1` early-exit contract in `atlas-search`
- consolidate duplicated helper implementations into shared modules: parser call-edge builders and file nodes (`lang/common.rs`, `ast_helpers.rs`), Tarjan SCC (`engine/scc.rs`), per-file repo/owner annotation (`annotate.rs`), store row queries (`store/helpers.rs`), and the decision lookup query (`atlas-review`)
- repair the `cargo deny` gate: drop obsolete per-section `version` keys in `deny.toml`, declare the workspace `MIT OR Apache-2.0` license on all crates, pin workspace path dependencies with versions, allow permissive transitive licenses (BSD-3-Clause, CC0-1.0, CDLA-Permissive-2.0, ISC), and clear all advisories (`anyhow`, `crossbeam-epoch`, `rustls`, `rustls-webpki`, yanked `chacha20`); three no-upgrade unmaintained transitives are narrowly ignored with rationale
- upgrade the tree-sitter stack to 0.27 (`tree-sitter`, `tree-sitter-loader`, `tree-sitter-highlight`, `tree-sitter-tags`) and align `fuzz`; the core crate and loader must move in lockstep because both link the native `tree-sitter` library, which previously made `cargo outdated`'s latest-version probe fail with a `links` resolution conflict
- drop the unused `parser` feature from `tree-sitter-md` so it no longer links a second `tree-sitter` runtime, and migrate to the `QueryMatch::captures()` accessor added in tree-sitter 0.27
- remove the obsolete `jsonschema` `draft202012` feature and move the `atlas-cli`/`atlas-mcp` dev-dependency to 0.58; contract tests now use `jsonschema::validator_for` draft auto-detection
- refresh direct dependencies: `console` 0.16, `dialoguer` 0.12, `indicatif` 0.18, `signal-hook` 0.4, `jsonwebtoken` 11 (`aws-lc-rs` backend), `reqwest` 0.13 (rustls), `rmcp` 3.5, `ignore` 0.4.33, `grep-searcher` 0.1.17, `tokio` 1.53, `tokio-stream` 0.1.19, `libc` 0.2.190, `windows-sys` 0.61; `tower-http` 0.7 stays blocked because `reqwest` 0.13 and `rmcp` 3.5 both pin 0.6
- drop the unused `windows-sys` target dependency from `atlas-cli` and the stale `#[allow(deprecated)]` around `std::env::home_dir`; allow `Zlib` in `deny.toml` for `foldhash` 0.2 and remove the obsolete `number_prefix` advisory ignore now that `indicatif` 0.18 no longer pulls it
- extract the Unix stdio broker (daemon attach/spawn, stdio relay, reconnect loop) and its signal handling into `commands/platform/broker.rs` / `commands/platform/broker_signals.rs`, bringing `platform.rs` back under the 1K LOC threshold

## 1.7.23 - 2027-01-02

### Features

- replace progress bar with mk-rs-style spinner (`29ed043`)


### CI

- skip CI jobs on release commit pushes (`d672b2b`)
- parallelize test stages and release verification gates (`3684809`)


### Maintenance

- simplify pre-commit lint and use locked quiet cargo test on pre-push (`6dcddbe`)
- install atlas-cli to ~/.local/bin in release script (`de28312`)


## 1.7.22 - 2026-12-29

### Fixes

- quote markdown frontmatter string scalars (`b8aafee`)


### Documentation

- add Ingestion & Update Performance Patch roadmap (`ac9f989`)
- update decisions in atlas (`27f2c29`)
- update memory research for using turso db (`5f1fc54`)


### Tests

- fix refill budget fixture and complete Phase I7 validation (`ece5497`)
- canonicalize fixture root in build/update parity test (`806e498`)


### Maintenance

- implement Phases I1-I3 ingestion speedup (`46fcc02`)
- implement ingestion and update optimization phases I4-I6 (`29d6e41`)


## 1.7.21 - 2026-12-18

### Features

- bootstrap .atlas state on first build and blank embedding URL (`cda99e0`)


### Tests

- exclude FTS5 operators from safe query proptest terms (`3e195f0`)


## 1.7.20 - 2026-12-12

### Features

- update atlas for portability (`a0d0e02`)
- cleanup repo roots (`f93ffe2`)
- remove repo_root reference from artifacts/memory/decisions (`0f8102f`)


### CI

- fix canonical dir path correction for tests (`e8ed7da`)


## 1.7.19 - 2026-11-30

### Features

- add --no-verify and reliable release push (`f9811c0`)


### Fixes

- mark macOS clonefile extern block unsafe for rust 2024 (`48c1dcb`)
- use libc::Ioctl for FICLONE request so musl release build compiles (`231e17c`)


### Documentation

- slim README to quickstart, benchmarks, install, development, contributing (`4f651c6`)


## 1.7.18 - 2026-11-30

### Features

- add interactive build progress reporting (`1a7a554`)
- add progress reporting and clean-repo fast path to atlas update (`2851bd5`)


### Fixes

- add rollback on metadata failure and clean migration deduplication (`dc70234`)


### Maintenance

- unify progress bar rendering between build and history (`9305d0e`)
- pipeline build parsing and isolate history database (`e38931a`)


## 1.7.17 - 2026-11-29

### Features

- add graphify-derived graph capabilities and pre-write backups (`ec29d68`)
- add external benchmark harness (locomo, longmemeval, crosstool, codegraph, rag, perf) (`ff36dce`)
- finish graph capability patch phases 3-12, 14-15 (`98a148f`)
- complete graph capability improvement patch (`83ed531`)
- add personamem benchmark suite (`88dfe68`)
- load benchmark QA credentials from benchmarks/.env (`b94a029`)
- raise code-graph edge accuracy to b1 parity envelope (`f95c544`)
- raise code-graph accuracy across codegraph-bench B1 subjects (`89d9414`)


### Fixes

- repair locomo benchmark and memory recall ranking (`83e00a0`)
- correct longmemeval benchmark to session-level recall (`cd3f298`)
- repair crosstool benchmark retrieval and agent wiring (`09b1270`)
- identify benchmark client to OpenCode Go (`0336c4a`)
- create crosstool work dir and document ERPNext build budget (`387b456`)
- repair intra-doc link in atlas-core and update fuzz options (`f020085`)
- stamp repo provenance during edge rewrites (`31c6648`)


### Documentation

- add graph capability improvement plan and issue checklist (`f36bb55`)
- plan Atlas memory recall quality improvements (`019b594`)
- add plan to update accuracy of code graph (`a618a6c`)
- add build performance and query cache optimization roadmap (`4fa6199`)


### Maintenance

- cache compiled static tree-sitter queries in atlas-parser (`be7c892`)
- tune sqlite bulk writes and cache parser regexes (`c68ded3`)
- switch to mimalloc and eliminate redundant ast metadata clones (`0a08417`)


### Other Changes

- update erpnext seed crosstool bench (`d4f226b`)


## 1.7.16 - 2026-11-23

### Features

- offload external grammars to runtime profiles, queries, and plugins (`dcd1d68`)
- add split-large-files agent skill (`a5f41d6`)
- enforce import and export hygiene in split-large-files skill (`4e545c5`)


### Fixes

- stabilize mcp spec fixtures and daemon metadata writes (`9c599fb`)
- align http initialize test with 2026-07-28 lifecycle (`8698dd6`)
- align canonical repo root and fuzz parser support checks (`352df1d`)


### Documentation

- add new plan for external parsers (`80a3726`)


### Maintenance

- replace aws-lc with ring and disable dev debug info (`f86e674`)
- split oversized modules below 1000 LOC (`d086f0f`)


### Other Changes

- add skill for impl phases (`4f657b1`)


## 1.7.15 - 2026-11-22

### Features

- port tiktoken and switch context accounting default (`2aa41a8`)
- upgrade rmcp to 3.11 and fix MCP transport lifecycle (`58f632c`)
- ship .atlas/.gitignore state policy via init/install (`e068f13`)
- mandate change traceability for every behavior change (`cddaa14`)
- serve seven failure-triage and lifecycle workflows (`db9c80e`)
- migrate Go parser to query-backed extraction (`c4a0984`)
- migrate Go parser to query-backed extraction (`f12c9b2`)


### Fixes

- require a digit in base64-like redaction heuristic (`e1d9082`)
- find out io::copy probability and fixes (`728987a`)


### Maintenance

- bump version of tokenizer (`5764170`)


### Other Changes

- add skill to ship issues (`d2b0379`)


## 1.7.14 - 2026-11-21

### Features

- add communities/flows MCP read surface and postprocess freshness signal (`da2bd83`)


## 1.7.13 - 2026-11-20

### Features

- add atlas-store-markdown crate (M0 markdown continuity storage) (`06c7da5`)
- move continuity truth to markdown with derived sqlite indexes (`d0978ff`)


### Fixes

- harden markdown truth reconciliation and rebuild paths (`dbe1623`)
- give trace_calls, embed_chunks, explain_query, list_symbols tailored guidance (`011a6f8`)
- canonicalize memory repo root in quality gates (`4b4e5c1`)
- direct agents to persist exploration findings (`c8aef87`)
- make feedback FTS external-content so update/delete triggers work (`05fb8d5`)


### Documentation

- add markdown continuity storage plan (`ae30677`)
- update issues.md for cleanup (`1e5388b`)
- add plan persistence and workflow patterns to core guide (`4ae7f49`)
- expand continuity and tool workflows into multi-sentence guidance (`704bfd5`)
- close remaining tool guidance gaps (`3b81a8c`)


### Tests

- reject duplicate documented tools (`417ab71`)


## 1.7.12 - 2026-11-16

### Fixes

- sqlite-vec not compiling on musl (`8baa7e4`)


### Maintenance

- remove MCP setup from AGENTS.md block and enforce strict Atlas-first rule (`bb37b7d`)


## 1.7.11 - 2026-11-16

### Fixes

- remove lint errors (`1356235`)


## 1.7.10 - 2026-11-16

### Features

- update to support latest rust version (`e1ca61c`)


## 1.7.9 - 2026-11-15

### Features

- add skills and move the core agent instruction to cli (`f6d02d9`)
- add skills core reference with option (`c7a388a`)
- update skill setup (`5f4b96b`)
- add correct golden tests (`6d0ea0d`)


### Fixes

- prioritize impact direction and bound session telemetry (`1813eba`)
- bound backlog reporting and downgrade unresolved dead code (`6b47ec3`)


### Documentation

- update ISSUES.md for new findings (`812db44`)


## 1.7.8 - 2026-11-13

### Features

- make atlas install tool-agnostic (`fe34d65`)
- improve cross session recall quality (`49bea7c`)
- add memoir concept graph layer (`5819888`)
- add code overview memory with external analysis handoff (`5ef245e`)
- add typed memory operator algebra and operator history surfaces (`821f12b`)
- add non-destructive consolidation, eua patching, and two-path recall (`3542efd`)
- add uri hierarchy, dsq retrieval, sufficiency escalation, and experience edges (`c4655bf`)
- complete dsq scope, triehi indexing, and rag evidence coverage (`12e4c36`)
- strengthen mcp tool guidance metadata and annotations (`0b3a185`)
- add optional memory embeddings and hybrid recall (`f908938`)
- add context telemetry, payload slimming, and runtime event classification (`8268c5d`)
- add weak-edge reachability measurement and Rust module guard (`bce2946`)
- complete embedding workflow (`e0b7a51`)
- auto-embed pending chunks after build and update (`a1b8b55`)
- add optional sqlite-vec KNN index for retrieval vectors (`a7d3190`)
- accelerate scoped vector search with vec0 rowid filters (`d5d3e47`)
- add directional call tracing (`c96aa43`)
- execute query intents and fix resolution/traversal contracts (`8c53f17`)
- add graph/session/content index migrations for hot SQLite paths (`f2a290b`)


### Fixes

- preserve chunk embeddings across incremental updates (`2e1de86`)
- bound insight, context, and manual payloads (`9c96135`)
- enforce export parity and clean introspection discovery (`2203fe5`)
- unify schema probes, counting, and wire parity (`a8c1c32`)
- expand file context and repair analysis contracts (`24c6379`)
- add content commands and close run-01 P1/P2 defects (`0b388ac`)
- close run-02 P0 error contract and context budget defects (`4fc22ec`)
- close run-02 P1 report shape and counting parity defects (`63ab2a9`)
- resolve MCP tool sweep defects (`8db5186`)
- resolve verified MCP sweep defects and CLI parity gaps (`d5123aa`)
- resolve review-context and analysis-quality sweep defects (`0df6559`)
- resolve overview, memoir, resource, and CLI parity defects (`e87d6f4`)
- resolve MCP readiness latency, protocol docs, and memoir deletion (`c89eeb2`)
- exclude nested testdata manifests from release version gate (`24ed3db`)


### Documentation

- add new docs for next features (`3627665`)
- move shipped roadmap items into SHIPPED.md (`e1c2182`)
- replace post-retrieval compaction experiment with context payload telemetry (`696fecd`)
- trim runtime event patch to classification and resume grouping (`c22a85f`)
- split reachability work into measurement and Rust guard (`cfa7eff`)
- trim escalation patch and defer runtime policy surface (`ddb358e`)
- close deferred memory-operator wiring (`72885de`)
- move shipped patches from ISSUES.md to SHIPPED.md (`5fa6e24`)
- add agents test doc (`7b54eac`)
- update llm mcp test again (`a169fd5`)
- update ISSUES.md with findings (`7a36f66`)
- removed the finished problems on MCP (`10e982e`)
- remove completed items in ISSUES.md (`b00cc97`)
- add docs to improve sql and implement a tokenizer (`7ef1e5d`)
- update tokenizer plan (`e22b916`)
- add new tool defects for fixing (`8cd7474`)
- update findings on new mcp run (`3751ca0`)


## 1.7.7 - 2026-10-05

### Features

- remove legacy processing to only legacy migration (`add62f2`)
- unify the some functions and change handrolled impl with well tested crate (`067a5b6`)
- update docs and fix ci error (`85da9de`)
- add metrics for tooling (`55a3da9`)


### Maintenance

- fix all errors on CI and windows runner (`339905e`)


## 1.7.6 - 2026-09-10

### Features

- modify atlas update to sync the insights (`d9e5867`)
- update for external parsers (`9059ab5`)
- path resolution for relative and absolute (`28be0fe`)
- add auto configure config.toml checking hardware setup (`c58349e`)


### Fixes

- lint and warnings (`ff12d18`)
- chuncks not repo scoped and global uniques on nodes (`a4655f3`)


### Tests

- fix the saved context state test (`12fbc14`)
- fix another flaky test for escaped queries (`2c42c54`)


## 1.7.5 - 2026-09-03

### Features

- update repo flag to accept env and relative path (`8d5024c`)
- update the insights tool as it doesn't update (`c6d0878`)


### Fixes

- update worker threads to have unified config (`549af74`)
- lint errors on atlas retrieval (`aafd5f0`)


### Tests

- update wake up tests as its flaky in macos (`cd09498`)
- update all test that fails (`971ed8a`)


### Maintenance

- update task runner (`dc52d2b`)


## 1.7.4 - 2026-08-14

### Features

- update githooks (`1b55a49`)
- add tokenizer for token budgets (`617a4bf`)
- update the build and update graph command separate the two (`77fe04e`)
- update tooling and context mcp tools docs (`d97e5d2`)
- update stale docs and test that comes along it (`0f4a349`)


## 1.7.3 - 2026-08-07

### Fixes

- update flow when client doesn't support tasks (`832a6c7`)


### Documentation

- update ISSUES.md (`06b6b50`)


## 1.7.2 - 2026-08-05

### Features

- large sqlite store update for fixing corrupt db (`01d49b6`)


## 1.7.1 - 2026-08-04

### Features

- support 2 last versions of mcp (`5af60e5`)


## 1.7.0 - 2026-08-04

### Features

- add docs generation to atlas (`8f4289b`)
- add memory tools for any decisions that can be recalled (`9873747`)
- add official mcp sdk to have stable footing (`4d54e6f`)
- cleanup and modularize large files (`43accfc`)


### Maintenance

- fix the formatting to satisfy ci (`93aa2f3`)


## 1.6.1 - 2026-08-02

### Features

- add hook alternative for universal solution (`4d051ba`)
- add hook stabilization (`1f416d3`)


## 1.6.0 - 2026-07-31

### Features

- add install update agents (`35e1ac9`)
- add multi repo update (`ec5dded`)
- simplify mcp tools params (`299bd50`)
- update macos ci (`ddb2ae5`)
- harden parts on test that interacts with tempdir (`f69db41`)


### Documentation

- update docs for new stable tools issue (`0d9d0d6`)


### Tests

- update a lint error on a test (`5f28934`)


### CI

- another update on github ci (`0bde7b5`)


## 1.5.2 - 2026-07-30

### Features

- add initial base for upgrade to latest mcp spec (`afeafb2`)
- remove deprecated roots and add mrtr on messages (`cfbb65b`)
- update to phase 8 of MCP2026 (`5070970`)
- use mcp2026 as default (`d16314f`)
- full update for mcp2026 with fixes (`235a26c`)


### Documentation

- add new issues for new latest MCP spec (`112527e`)


## 1.5.1 - 2026-07-22

### Features

- add tool searches and tool list on mcp (`7dbd170`)
- lay the foundation for a stable mcp tool output (`17b622b`)
- stabilize mcp tools part 2 (`16bc2a2`)
- update mcp tools stability part 3 (`b0bf35f`)
- do the 5th mcp tool stabilization (`836e05b`)
- update tools stability part 5 (`425bee2`)
- cleanup on tool response fields (`d208514`)


## 1.5.0 - 2026-07-10

### Features

- update and harden some tools (`5cf327f`)
- refactor the transport.rs to module (`569f89c`)
- refactor discovery tools from monolithic to modular (`91b0c28`)
- use dynamic root captured from client root list (`39545a4`)
- update the tests path canonicalization and fix lint errors (`86b44f6`)
- add cwd fallback if there's no dynamic root (`1e03c82`)
- add man tools (`9f4dccc`)


### Documentation

- add new feature man tool for help docs on mcp (`f0e99e5`)
- update new issues.md (`a5f9317`)


## 1.4.2 - 2026-07-07

### Features

- add correct error response (`49fdff7`)


## 1.4.1 - 2026-07-07

### Features

- add roots/list instead of repo flag on serve (`919f53e`)


## 1.4.0 - 2026-07-07

### Features

- add bench and proptests and fix some bugs (`a85c6e9`)
- fix ci errors and benches (`50ea37b`)
- update the serve tool to have new direct stdio flag (`114b851`)
- add new issues for mcp spec (`31c5686`)
- implement MCP spec first phase (`bd4f8ce`)
- add changes for second and third phase of MCP upgrade (`5ed91e7`)
- add new tools and completions for the new spec (`dd6b13b`)
- implement the phase 5 mcp changes (`8771a38`)
- add all gates test (`5ebb6bb`)
- complete the phase 7 of MCP upgrade implementation (`da17b2c`)
- add fixes for mcp upgrade (`8ef8b4d`)


### CI

- update bench for git init and ci workflow (`f42a277`)


## 1.3.0 - 2026-05-11

### Features

- update history build/update progress bar for saving to store (`71e3a3f`)
- update history build and update to have proper estimate with recompute (`2abd0a8`)
- add new item section for insights (`1efd702`)
- add insights complete phase (`65baa30`)
- update rust parser to use tree-sitter scm (`25c68ab`)
- update golden as now it emits proper on rust (`c7a49da`)
- update dead code analysis for code only (`f74a81a`)
- fix fuzz crashes on invariant (`16c85b4`)


### CI

- add fuzzing on workflow (`129d497`)
- update fuzz workflow (`36a883b`)


### Maintenance

- update rustfmt (`7ed14ae`)


## 1.2.2 - 2026-05-07

### Features

- add preflight estimates and confirmation for history operations (`41d1dcb`)


### Fixes

- error on CI bug (`e13719a`)


## 1.2.1 - 2026-05-06

### Features

- query explanation & retrieval mode diagnostics (`aad1eb0`)
- ship ranking evidence, docs/postprocess/readiness patches; add embedding dimension freeze and backend capabilities (`9e80471`)
- implement graph/content companion contract with unified ranking (`1f02a86`)


## 1.2.0 - 2026-05-06

### Features

- move embedding configuration from env vars to .atlas/config.toml (`d4ffe64`)
- implement canonical graph readiness source-of-truth (Patch S) (`f8a2f01`)


## 1.1.2 - 2026-05-05

### Features

- add docs section discovery surfaces (`3755be5`)
- expand fuzz harness coverage and add new fuzz targets (`4f2490d`)


### Maintenance

- move shell completions installation to install.sh (`8e9a6f3`)


## 1.1.1 - 2026-04-29

### Features

- daemon crash recovery with exponential backoff and panic handling (`5eb9012`)


### Fixes

- serialize embed env-var tests to prevent race condition (`f3da333`)


### Maintenance

- consolidate summary output formatting (`48428bb`)


## 1.1.0 - 2026-04-28

### Features

- embed integration and schema generation (`1052a75`)


### Fixes

- reset accepted socket to blocking mode on macOS (`9fa30ae`)
- canonicalize tempdir in path test for macOS /var symlink (`b97b298`)


### Maintenance

- update cli, engine, and supporting infrastructure (`d1ae6a9`)
- documentation, tests, and infrastructure updates (`d6e1183`)


## 1.0.2 - 2026-04-28

### Features

- update wiki reference (`a9ef2a2`)
- implement agent-scoped context and session management (`9266ed3`)


### Documentation

- move Phase CM14 and CM15 to SHIPPED (`34dec7f`)


### Maintenance

- rename 'Repo root' to 'Atlas scope', add git root detection (`b539f93`)
- update release script (`015aafa`)
