# Atlas Code-Graph Accuracy Plan (codegraph-bench B1)

Status: proposed

Implementation tracking: [`ISSUES.md` § Code-Graph Accuracy Patch](../ISSUES.md#code-graph-accuracy-patch).
This document is the design/reference; tick the issue checklist as work lands.

Scope: raise Atlas edge accuracy on the published
[pipeshub-ai/codegraph-bench](https://github.com/pipeshub-ai/codegraph-bench)
B1 answer keys (`data-v1`) by fixing three verified capability gaps and one
root-resolution bug, without changing the SQLite storage model, the
`query_graph` contract, or the benchmark fixtures.

Source audit basis (measured 2026-11-27, Atlas 1.7.16, run dirs under
`benchmarks/results/`):

- truth keys: release `data-v1` `truth.tar.gz`, sha256
  `c3b0edb90c619dab8150f69c065dee858912cd8df05f9de991d51921e7019cc5`
- repo checkouts: `pins.toml` `[subjects]` commits, shallow clone per subject
- harness: `benchmarks/suites/codegraph.py` (default view, tests included)
- comparison reports: `expected/reports/b1-v2/<tool>/<repo>/report.json`

| repo | truth edges (calls/imports/inherits) | atlas overall F1 | atlas calls F1 | best published |
| --- | --- | ---: | ---: | --- |
| requests | 258 / 241 / 33 | 0.384 | 0.536 | 0.925 (pipeshub) |
| django | 57,556 / 24,662 / 9,364 | 0.346 | 0.474 | 0.839 (pipeshub) |
| excalidraw | 10,503 / 11,504 / 20 | 0.281 | 0.477 | 0.874 (graphify) |
| gin | 2,359 / 0 / 0 | 0.868 | 0.868 | 0.865 (pipeshub) |
| client-go | 15,044 / 0 / 0 | 0.799 | 0.799 | 0.820 (graphify) |
| spring-petclinic | 293 / 24 / 12 | 0.000 | 0.000 | 0.949 (pipeshub) |
| guava | 15,118 / 2,156 / 1,042 | 0.000 | 0.000 | 0.789 (pipeshub) |
| pipeshub-py | 67,738 / 20,532 / 651 | 0.473 | 0.574 | 0.886 (pipeshub) |
| pipeshub-ts | 4,645 / 8,155 / 0 | 0.424 | 0.768 | 0.904 (pipeshub) |

Aggregate Atlas: all 9 micro P 0.777 / R 0.288 / F1 0.420; calls-only over the
7 language-supported repos P 0.777 / R 0.455 / F1 0.573. Truth is 100%
repo-local (verified: every `CALLS` source and target path exists in the
repo's `files.jsonl`), so recall is not capped by external-library edges.
The parity bar for the same truth is all-9 micro F1 0.842 (best published
tool) and 0.858 for the best-per-repo envelope; Atlas starts 0.42 below it.

Goal: be **on par with or better than every published code-graph tool on
every subject repo and every scored relation**, measured on the frozen
`data-v1` truth under the same harness. The fixture, truth keys, scorer, and
test-path policy are frozen; only Atlas code and harness adapter correctness
change. Parity is measured by rerunning the same truth locally, not by
trusting vendor summaries: the published per-tool `report.json` files are
fetched from `expected/reports/b1-v2/` and used only as the bar to match.

Definition of done: no subject repo and no relation with truth edges sits
below the best published tool for that cell. A missed floor is a release
blocker with per-relation evidence, never a footnote and never fixed by
editing a fixture or a threshold.

Non-goals:

- no benchmark fixture, truth-key, scoring-rule, or threshold edits to raise
  scores; no `--exclude-tests` cherry-picking in headline numbers
- no LLM, network, embeddings, or fuzzy semantic matching in resolution
- no replacement of SQLite storage, edge tables, or existing MCP payloads
- no new dependency: all grammars used here are already declared in
  `packages/atlas-parser/Cargo.toml`
- no speculative type inference: resolution stays deterministic and
  precision-first, emitting an edge only when the target is unique

## 0. Core Design Rules (mandatory)

- **Additive edges only.** Existing `file -> import-node` scaffolding edges
  stay. New resolved edges are added alongside them and deduped by the
  existing fold pass. Removing scaffolding edges is a separate decision.
- **Precision first.** Emit a resolved edge only when exactly one candidate
  target remains after filtering. Ambiguity emits nothing and is counted.
- **Determinism.** Sort candidate paths and qualified names before choosing.
  Repeated builds on unchanged input produce byte-identical edge sets.
- **Idempotent passes.** Every new pass deletes its own previously emitted
  edges before re-emitting, so update and watch cannot accumulate duplicates.
- **Full-repo reconcile on build and update.** Resolution depends on the whole
  file set: a symbol added in one file can resolve imports in another. Passes
  run over all graph files, not only changed ones, with bounded cost.
- **No tier rewrites.** New confidence tiers are added to the provenance
  mapping; existing tiers and `query_graph` output stay stable.
- **Explicit `--repo` is authoritative.** Git-root discovery remains the
  fallback only when no `--repo` is given.
- **1,000 LOC ceiling.** Split before growing: `call_resolution.rs` and
  `registry.rs` are already near the limit.

## 1. Root causes (verified)

### 1.1 Seven bundled parsers are never registered

`ParserRegistry::with_defaults()` registers 12 languages
(`packages/atlas-parser/src/registry.rs:34`): rust, go, python, javascript,
typescript, tsx, mcp_config, json, toml, html, css, markdown, c.

Implemented modules `java.rs` (642 LOC), `cpp.rs` (591), `csharp.rs` (671),
`php.rs` (735), `ruby.rs` (620), `scala.rs` (701), and `bash.rs` (547) are
declared in `lang/mod.rs` and their grammar crates are already dependencies.
The registry test asserts the opposite of what parity needs:
`assert!(!reg.supports("src/Main.java"))`.

Consequence: `.java` files are not tracked. `spring-petclinic` indexed 15
non-Java files (css/html), `guava` indexed 9. Both score 0.000. None of the
seven has an `EXTRACTOR_REVISION`, so they are absent from
`language_revisions()` and `language_cache_key()`
(`packages/atlas-parser/src/cache_key.rs:12`).

### 1.2 Import edges never resolve to files or symbols

Every code parser emits `file -> import-node` edges
(`python.rs:505 emit_import`, `java.rs:430`, `go/declarations.rs:343`).
`nodes.extra_json` carries `source` and `bindings`, but no persisted edge
names the imported file or symbol.

The engine already has the machinery to resolve them for call targets:
`resolve_import_target` (`call_resolution.rs:549`),
`resolve_import_files` (`:632`), `resolve_python_import_files` (`:669`),
`resolve_go_import_files` (`:692`), `resolve_js_ts_import_files` (`:649`),
`python_import_candidates` (`:781`), and `follow_js_ts_reexports` (`:859`).
It is used only to rewrite `calls` edges, never to persist `imports` edges.

Consequence: the codegraph suite must skip these edges because their endpoint
is an `Import` node, not the `(path, name)` truth endpoint. Skipped counts:
14,141 pipeshub-py, 11,691 django, 5,479 excalidraw, 615 gin. All
`IMPORTS`/`IMPORTS_FROM` scores are 0 by construction, although imports are
24,662 of django's 91,582 truth edges and 11,504 of excalidraw's 22,027.

### 1.3 Heritage edges are emitted only by the Rust parser

`EdgeKind` already has `Implements` and `Extends`
(`packages/atlas-core/src/kinds.rs:111`). Only
`packages/atlas-parser/src/lang/rust/emitter.rs:382` emits them. Python, JS,
TS, Java, Go, and the unregistered languages emit none.

Truth heritage counts: django 9,364; guava 1,042; requests 33; excalidraw 20;
spring 12. Atlas predicted 0 for all. Python classes
(`python.rs` `visit_class_with_decorators`) and Java/JS/TS class nodes exist
without base-type edges.

### 1.4 Explicit `--repo` is re-rooted to the git root

`resolve_repo` (`packages/atlas-cli/src/commands/mod.rs:400`) correctly treats
`--repo` as authoritative. `atlas build` and `atlas update` then discard it:
`packages/atlas-cli/src/commands/graph/build.rs:105` and
`graph/update.rs:505` call `find_repo_root(repo)` and pass that as the build
root. Same pattern exists in status, watch, docs, insights, postprocess.

Consequence: building `pipeshub-ai/backend/python` stored paths as
`backend/python/app/...` while truth uses `app/...`; the first run scored
0.000 with 86,589 calls. Workaround used for the baseline was `git init`
inside the subject subdirectory.

### 1.5 Calls resolution depth (the remaining "low score" lever)

Where the language is supported, recall is the gap, not precision:
django calls P 0.625 / R 0.382; excalidraw calls P 0.819 / R 0.337;
requests P 0.427 / R 0.722; pipeshub-ts P 0.744 / R 0.794 (already close to
published, its gap is imports). Verified miss shape on django:
`shortcuts.resolve_url` calls `reverse` imported via
`from django.urls import reverse`, where `django/urls/__init__.py` re-exports
the symbol from `django/urls/base.py`.
`python_import_candidates` yields only `django/urls/__init__.py`, which has no
`reverse` definition, so `unique_node` fails. Re-export following exists only
for JS/TS (`follow_js_ts_reexports`). Comparable Python/class-scope gaps are
expected and must be classified before tuning (Phase 0 diagnostics).

## 2. Target design

### 2.1 Bundled language registration

- Register all implemented bundled parsers in `with_defaults()`: `JavaParser`,
  `CppParser`, `CSharpParser`, `PhpParser`, `RubyParser`, `ScalaParser`,
  `BashParser`.
- Add `pub const EXTRACTOR_REVISION: u32 = 1;` beside each module's parser
  with a one-line reason comment, matching the existing modules.
- Extend `language_cache_key()` and `language_revisions()` with the new
  languages. `bash` and `sql` are distinct: `sql.rs` stays an external-profile
  extractor and is not registered as a bundled parser.
- Reverse the registry negative tests into positive support assertions and
  keep an unsupported-extension negative (`unknown.xyz`).
- Tracked-file coverage changes intentionally; `status`/`doctor` coverage
  numbers update in the same phase.

### 2.2 Import resolution edges

New engine pass `packages/atlas-engine/src/import_edges.rs` (target < 600
LOC), invoked from `build.rs` and `update.rs` after `refresh_owner_graphs` and
before `reconcile_call_targets`.

Inputs: import nodes (`extra_json.source`, `bindings`, `relative_level`) for
every file in the repo. For each binding:

1. Resolve candidate files with the existing per-language resolver
   (`resolve_import_files`; widen to Java in Phase 4).
2. Emit `Imports` **file -> file** for each unique candidate file:
   confidence `1.0`, tier `import_file`, `extra_json.source`.
3. When the binding names a symbol (`from x import y`, `import {y} from x`,
   TS named/default import), look up callable/type nodes named `y` inside the
   candidate files. Emit `Imports` **file -> symbol** only when unique:
   confidence `0.95`, tier `import_symbol`.
4. Follow one level of re-export when the target file has no definition:
   Python `__init__.py` `from ... import y` and TS `export { y } from ...`
   (reuse `follow_js_ts_reexports`; add the Python equivalent).
5. Wildcard imports emit file edges only; never guess a symbol.

Idempotency: delete edges whose tier starts with `import_` for the repo
before re-emitting (`Store::delete_edges_by_tier_prefix_for_repo`), inside the
same transaction as the pass. Existing scaffolding edges are untouched.

Provenance: add `import_file`, `import_symbol` to `provenance_label` as
`Extracted`.

Determinism: candidate paths and qualified names sorted; unique target only;
output ordered by `(source_qn, target_qn, tier)`.

### 2.3 Heritage edges

Parser output (same-file, no guessing):

| language | node | edge |
| --- | --- | --- |
| python | `class_definition` superclasses | `Extends` per resolvable base |
| javascript/typescript | class `extends` | `Extends` |
| typescript | class/interface `implements`/extends clause | `Implements` / `Extends` |
| java | `superclass` | `Extends` |
| java | `super_interfaces` | `Implements` |

Each parser resolves local type names only (pattern:
`rust/emitter.rs:382`). Confidence `1.0`, tier `heritage_same_file`. If the
base name is not local, emit nothing from the parser; the engine pass resolves
it cross-file.

New engine pass `reconcile_heritage_targets` in `call_resolution.rs` (or
`heritage.rs` if the file would exceed the LOC ceiling): for every heritage
edge whose name is unresolved, reuse import bindings + same-package candidate
lookup, emit `import` / `same_package` tiers with confidences `0.9` / `0.8`.
Unresolved heritage edges are dropped (dangling edges are not allowed) and
counted in the build summary.

Provenance tiers to map as `Extracted`: `heritage_same_file`,
`heritage_import`, `heritage_same_package`; `heritage_same_package` also
`Inferred` if the same-package tier already maps that way.

### 2.4 Java import resolution

Add `resolve_java_import_files` in `call_resolution.rs`:

- `import a.b.C;` -> `a/b/C.java`; `import a.b.*;` -> all `a/b/*.java`;
  static imports resolve to the owning type file.
- Nested types `a.b.C.D` fall back to `a/b/C.java` when `a/b/C/D.java` is
  absent.
- Only repo-existing paths are returned, matching `existing_repo_paths`.
- Wire into `resolve_import_files` for language `java` so both the import-edge
  pass and call resolution use it.

Java calls then resolve through the existing import-binding path
(`resolve_import_target`), no new resolver strategy required. C#, PHP, Ruby,
and Scala import resolution are explicitly deferred; their parser
registration still delivers same-file calls and heritage.

### 2.5 Calls resolution depth

Phase 0 diagnostics classify every missed truth call into:

- `no_edge_from_src` — parser did not emit a call edge,
- `dangling_target` — call edge exists, target not a graph node,
- `wrong_target` — resolved to a different node,
- `same_name_other_file` — unique-name resolution picked the wrong file.

Then, in priority order:

1. **Python re-export following** (highest measured yield on django): mirror
   `follow_js_ts_reexports` for Python: when the import target file only
   re-exports the name, follow `from <module> import <name>` one hop (bounded
   depth 3, visited set).
2. **Python class scope**: `self.m()` / `cls.m()` inside a class resolves to
   the enclosing class's method before global same-name lookup. Requires the
   emitter to tag calls with `owner_class` metadata; use `extra_json`.
3. **Python module alias attributes**: `module.func()` where `module` is an
   import binding already works via receiver matching; add the missing
   `import a.b as m` candidates and package `__init__` fallback.
4. **Constructors**: `Foo()` resolves to the class node and to `__init__`
   when the truth key targets the constructor; do not double-emit.
5. **TS/Python receiver narrowing (bounded)**: when a receiver is a
   function/class parameter with an explicit type annotation that names a
   repo type, filter candidates to that type. No inference beyond explicit
   annotations.
6. **Precision guard**: keep `unique_node`; never replace a high-confidence
   import-backed target with a weaker same-package guess. Track P per repo and
   stop any strategy that drops precision by more than 0.02.

Phase 0 diagnostics live in the harness, not in production code:
`benchmarks/scripts/codegraph_misses.py` writes FN classification JSON per
repo. It is analysis-only and never feeds scores.

### 2.6 Explicit repository root

- Replace the redundant `find_repo_root(repo)` calls in `atlas build`,
  `update`, `status`, `watch`, `docs`, `insights`, and `postprocess` with the
  already-resolved `repo` path. `resolve_repo` keeps git-root discovery for
  the no-`--repo` case.
- Add a CLI regression test: `--repo <subdir>` inside a git repo records
  `repo_root == <subdir>`, file paths are relative to the subdir, and
  `git ls-files` scoped to that directory is used.
- Add a no-`--repo` test proving cwd-based git-root discovery is unchanged.
- Migration note: an existing database built through the old re-rooting is
  keyed by the git-root path; after the fix, a subdir build produces a new
  repo id and needs one rebuild. Normal root builds are unaffected.

### 2.7 Benchmark protocol and diagnostics

- Keep `benchmarks/suites/codegraph.py` honest: fixtures frozen, no score
  thresholds lowered, no `--exclude-tests` headline switching.
- Land the two harness correctness fixes already applied during baseline:
  create `work_dir` before opening the db (a missing directory previously
  surfaced as a false "store is physically corrupt" error) and print the real
  grouped edge count instead of `len(dict) == 4`.
- Add `benchmarks/scripts/codegraph_all.sh`: loops the 9 subjects, expects
  checkouts under `benchmarks/.work/codegraph/repos/`, writes per-repo JSON
  and one aggregate table. It uses the pinned SHAs from this document.
- Add `benchmarks/scripts/codegraph_misses.py`: classifies false negatives as
  in §2.5 and prints the top 20 per category.
- Document the setup in `benchmarks/README.md`: truth release + checksum,
  pinned SHAs, requirement that `pipeshub-py`/`pipeshub-ts` are indexed as
  their own roots (a `git init` in the subdir is the temporary workaround
  until §2.6 lands), and the disclosure that Atlas builds with `--no-backup`.
- Headline reporting rule: report per-relation and micro overall; report calls
  separately; never mix top-k recall with graph accuracy.

## 3. Implementation phases

### Phase 0 — Baseline lock and miss diagnostics

- record this document's baseline numbers from the committed harness
- land the two harness correctness fixes and the frozen-fixture statement
- add `benchmarks/scripts/codegraph_all.sh` + `codegraph_misses.py`
- capture FN category counts for django, pipeshub-ts, excalidraw, guava
- verify the frozen truth checksum and pinned SHAs in the script

Gate: rerunning the 9 repos on the unchanged binary reproduces the baseline
within ±0.005 F1; no source or truth file differs.

### Phase 1 — Register bundled parsers

- register the 7 implemented languages; add revisions + cache keys
- update registry, cache-key, `status`/`doctor` revision tests
- add per-language parse fixtures proving nodes, imports, and same-file calls
- re-run spring-petclinic and guava

Gate: spring and guava are non-zero; their calls F1 is measured and recorded;
no supported-repo regression.

### Phase 2 — Import resolution edges

- add `import_edges.rs`, tier-prefix delete, provenance mapping, tests
- wire into build, update, watch; report `import_edges_resolved` /
  `import_edges_unresolved` in the build summary
- re-run requests, django, pipeshub-py, excalidraw, pipeshub-ts, gin,
  client-go

Gate: `IMPORTS_FROM` and `IMPORTS` reach the published parity floor in §4
on every repo with that relation present (requests, django, excalidraw,
pipeshub-py, pipeshub-ts); no precision drop > 0.02 on calls.

### Phase 3 — Heritage edges

- parser emitters for python/js/ts/java + engine reconcile pass
- provenance tiers + tests; build summary counts
- re-run the 7 supported repos

Gate: heritage parity per §4: requests ≥ 0.985, django ≥ 0.855,
excalidraw ≥ 0.750, pipeshub-py ≥ 0.998; spring ≥ 0.800 and guava ≥ 0.901
are re-checked in Phase 4; zero dangling heritage edges.

### Phase 4 — Java resolution

- `resolve_java_import_files`, wire calls + imports + heritage
- tests: explicit, wildcard, static, nested-type fallback
- re-run spring-petclinic and guava

Gate: spring overall F1 ≥ 0.949 and guava overall F1 ≥ 0.789 (published
parity); Java calls/imports/heritage at or above their §4 relation floors.

### Phase 5 — Calls depth

- classify misses from Phase 0; implement strategies in the order in §2.5
- one strategy per commit-sized change with per-repo F1 before/after
- precision guard enforced; no strategy ships if P drops > 0.02

Gate: calls F1 at or above the published best on every calls-bearing repo
(requests ≥ 0.926, django ≥ 0.825, excalidraw ≥ 0.824, gin ≥ 0.865,
client-go ≥ 0.820, pipeshub-py ≥ 0.883, pipeshub-ts ≥ 0.869); precision guard
respected.

### Phase 6 — Repository root authority

- remove redundant re-rooting in build/update/status/watch/docs/insights/
  postprocess; add regression tests; document the subdir rebuild note
- rerun pipeshub-py/pipeshub-ts without nested `.git`

Gate: `--repo <subdir>` paths match truth directly; no-`--repo` behavior
unchanged.

### Phase 7 — Full validation

- full 9-repo run with the frozen fixtures; publish the table in
  `benchmarks/README.md` and `docs/architecture.md`
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
  warnings`, `cargo test --workspace`, `cargo build --release` + binary-size
  delta
- update `CHANGELOG.md`, README benchmark section, and AGENTS skill-data only
  if a new query surface is added (none planned)

Gate: parity-or-better table in §4.1 met for all 9 repos (requests ≥ 0.925,
django ≥ 0.839, excalidraw ≥ 0.874, gin ≥ 0.865, client-go ≥ 0.820,
spring ≥ 0.949, guava ≥ 0.789, pipeshub-py ≥ 0.886, pipeshub-ts ≥ 0.904,
all-9 micro ≥ 0.842), all gates above re-verified on the release binary, and
the better targets reported separately.

## 4. Acceptance targets (parity-or-better)

Policy: the **parity floor is the best published tool's F1 for that repo or
relation** on the same frozen truth; the **better target is parity + 0.02**
(or the best-per-repo envelope for the aggregate). Reaching parity only with
the best single published tool is the minimum; Atlas should aim above it.
The numbers below are read from `expected/reports/b1-v2/<tool>/<repo>/report.json`
(pipeshub, graphify, cgc, cbm), not from vendor prose.

### 4.1 Overall F1 per repo

| repo | current | parity floor (best tool) | better target |
| --- | ---: | ---: | ---: |
| requests | 0.384 | 0.925 (pipeshub) | 0.945 |
| django | 0.346 | 0.839 (pipeshub) | 0.859 |
| excalidraw | 0.281 | 0.874 (graphify) | 0.894 |
| gin | 0.868 | 0.865 (pipeshub) | 0.885 |
| client-go | 0.799 | 0.820 (graphify) | 0.840 |
| spring-petclinic | 0.000 | 0.949 (pipeshub) | 0.969 |
| guava | 0.000 | 0.789 (pipeshub) | 0.809 |
| pipeshub-py | 0.473 | 0.886 (pipeshub) | 0.906 |
| pipeshub-ts | 0.424 | 0.904 (pipeshub) | 0.924 |
| all 9 micro F1 | 0.420 | 0.842 (pipeshub micro) | 0.858 (best-per-repo envelope) |

### 4.2 Relation F1 per repo (parity floors)

Cells without truth edges are not scored. Values are the best published F1
for that relation on that repo.

| repo | calls | imports | imports_from | heritage |
| --- | ---: | ---: | ---: | ---: |
| requests | 0.926 | 0.893 | 0.994 | 0.985 |
| django | 0.825 | 0.893 | 0.962 | 0.855 |
| excalidraw | 0.824 | 0.998 | 0.998 | 0.750 |
| gin | 0.865 | — | — | — |
| client-go | 0.820 | — | — | — |
| spring-petclinic | 0.968 | 1.000 | — | 0.800 |
| guava | 0.751 | 0.967 | — | 0.901 |
| pipeshub-py | 0.883 | 0.946 | 0.958 | 0.998 |
| pipeshub-ts | 0.869 | 0.886 | 0.998 | — |

### 4.3 Additional gates

- parity or better on **every** cell in 4.1 and 4.2; a single missed cell is a
  release blocker unless the gap is reported as a blocker with evidence
- calls precision stays ≥ 0.75 per repo while reaching the recall needed for
  the parity floors
- repeated runs on an unchanged graph produce identical edge sets
- the published table states the frozen truth checksum, pinned SHAs, harness
  version, and default-view policy so anyone can reproduce it

If a floor is missed after Phase 5, the gap is reported per relation with
fp/fn samples and root cause. The plan is never "passed" by editing a
fixture, a truth key, the scorer, or the threshold. Reaching parity with the
best tool is the floor, not the finish line.

## 5. Risks and mitigations

| risk | mitigation |
| --- | --- |
| Registering 7 languages changes tracked-file counts, coverage, and build time | record before/after file counts and build seconds per repo; keep budgets unchanged |
| New import/heritage edges change degree, communities, impact, and golden output | additive only; refresh goldens in the same phase; determinism test on fixed input |
| Duplicate edges across updates | tier-prefix delete before re-emit; fold pass; idempotency test |
| Unique-name resolution picks wrong targets and lowers precision | precision guard + ambiguity counted, never guessed |
| Python re-export recursion loops | visited set, depth 3 |
| Java package resolution misses multi-module layouts | resolve by package path suffix; unique-only; measured per repo |
| Repo-root fix changes repo ids for subdir builds | documented one-time rebuild; root builds unaffected |
| A parity floor is missed in a phase | report the per-relation fp/fn gap as a blocker; never relax the floor or edit the truth key |
| `call_resolution.rs` / `registry.rs` grow past 1,000 LOC | split into `import_edges.rs`, `heritage.rs`, and per-language resolver modules first |

## 6. Validation

Per phase: `cargo fmt --all`, targeted `cargo test -p <package> <test>`,
package tests, `cargo clippy -p <package> --all-targets -- -D warnings`, then
the codegraph runs for the repos the phase names.

Final: the §4 table, workspace-wide fmt/clippy/tests, release build with
binary-size delta, and a repeat run proving byte-identical edge output on an
unchanged graph.

## 7. Rejected levers

- editing `benchmarks/data/crosstool_erpnext.json` or any truth key
- changing `fact_covered`, edge-kind grouping, shadowed handling, or test-path
  filters to change scores
- reporting `--exclude-tests` only, or mixing top-k retrieval recall with
  graph accuracy
- LLM/embedding-assisted resolution: not reproducible and not needed; the
  measured misses are structural
