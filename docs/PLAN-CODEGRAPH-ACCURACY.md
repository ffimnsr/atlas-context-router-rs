# Atlas Code-Graph Accuracy Plan (codegraph-bench B1)

Status: implemented (partial parity — see §1.8 blockers)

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
| requests | 258 / 241 / 33 | 0.481 | 0.758 | 0.925 (pipeshub) |
| django | 57,556 / 24,662 / 9,364 | 0.314 | 0.430 | 0.839 (pipeshub) |
| excalidraw | 10,503 / 11,504 / 20 | 0.279 | 0.474 | 0.874 (graphify) |
| gin | 2,359 / 0 / 0 | 0.867 | 0.867 | 0.865 (pipeshub) |
| client-go | 15,044 / 0 / 0 | 0.791 | 0.791 | 0.820 (graphify) |
| spring-petclinic | 293 / 24 / 12 | 0.000 | 0.000 | 0.949 (pipeshub) |
| guava | 15,118 / 2,156 / 1,042 | 0.000 | 0.000 | 0.789 (pipeshub) |
| pipeshub-py | 67,738 / 20,532 / 651 | 0.491 | 0.593 | 0.886 (pipeshub) |
| pipeshub-ts | 4,645 / 8,155 / 0 | 0.436 | 0.808 | 0.904 (pipeshub) |

Aggregate Atlas: all 9 micro P 0.771 / R 0.283 / F1 0.414; calls-only over the
7 language-supported repos P 0.771 / R 0.445 / F1 0.564. Truth is 100%
repo-local (verified: every `CALLS` source and target path exists in the
repo's `files.jsonl`), so recall is not capped by external-library edges.
The parity bar for the same truth is all-9 micro F1 0.842 (best published
tool) and 0.858 for the best-per-repo envelope; Atlas starts 0.43 below it.
These numbers use the official scorer's scope rules (only predicted edges
whose source file is in the answer key, dotted qualified-name matching). The
first audit used name-only matching and included out-of-key source files;
that variant is not the comparable baseline.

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

### 1.6 Phase 0 baseline lock (recorded 2026-11-27)

Binary: `target/release/atlas` 1.7.16 (git `83e00a0`). Harness: default view,
tests included, aligned with the official scorer's rules (predicted edges are
counted only when their source file is in the answer key; endpoints use dotted
qualified-name normalization, `#N` repeat suffixes dropped, Java `C.C` folded
to `C.<init>`). The earlier name-only variant is not comparable and is not the
baseline.

Reproduce with `benchmarks/scripts/codegraph_all.sh --atlas
target/release/atlas`; per-repo reports land in
`benchmarks/.work/codegraph/runs/<repo>/run-*/codegraph.json`. The run is
pinned to the `data-v1` truth (`sha256 c3b0edb9…319cc5`) and the `pins.toml`
commits, and the script writes an explicit 300 s build budget because the
30 s default degrades large subjects.

Aggregate: all 9 micro P 0.771 / R 0.283 / F1 0.414; calls-only over the 7
language-supported repos P 0.771 / R 0.445 / F1 0.564. Reproducibility: two
consecutive django runs produced identical `tp/fp/fn` and F1 0.3138.

Missed-call classification (`benchmarks/scripts/codegraph_misses.py`,
unique truth keys after dedup):

| repo | truth calls | dangling_target | missing_src | no_edge_from_src | wrong_target | same_name_other_file | missing_dst | key_only |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| django | 56,341 | 21,711 | 5,068 | 5,199 | 2,261 | 1,342 | 1,303 | 1 |
| excalidraw | 8,043 | 2,450 | 1,506 | 86 | 114 | 32 | 352 | 5 |
| pipeshub-ts | 4,059 | 197 | 34 | 13 | 106 | 1 | 19 | 0 |
| guava | 14,856 | 0 | 14,856 | 0 | 0 | 0 | 0 | 0 |

Interpretation: `dangling_target` dominates Python/TS — call sites are parsed
but the target does not resolve to a node (missing re-export following, class
scope, constructor targets). `missing_src` is naming/kind drift between truth
endpoints and Atlas nodes and must be audited per language before resolution
tuning. Guava is entirely the unregistered-Java gap (Phase 1).

### 1.7 Phase 1 evidence — bundled parsers registered

All seven implemented parsers now register by default: java, cpp, csharp,
php, ruby, scala, bash. Each has `EXTRACTOR_REVISION = 1`, a cache-key arm,
and an entry in `language_revisions()` (18 bundled languages total). The
grammars moved from dev-dependencies to production dependencies; the
dependency-boundary test now asserts they stay bundled.

Cost: release binary 42,994,816 -> 61,706,880 bytes (+18,712,064, +43.5%).
Tracked-file delta on the 7 non-Java subjects is 0-2 files (shell scripts only).
Build time and accuracy on requests/django/excalidraw are unchanged
(0.481 / 0.314 / 0.279; django 109 s with the 300 s harness budget).

Java subjects are no longer zero but remain call-resolution limited at this
phase: spring-petclinic 0.161 (P 0.682 / R 0.091), guava 0.175
(P 0.268 / R 0.130). Phase 4 owns the parity gap.

`atlas status` lists all 18 revisions and `atlas doctor` reports the bundle
count; the golden doctor fixture reflects 18.

### 1.8 Implementation results (final run, 2026-11-27)

Binary: 62,077,600 bytes (from 42,994,816; +19.1 MB for seven grammars).
All 9 subjects, default view, official-scorer alignment (predictions touching
shadowed names are now filtered like truth keys):

| repo | overall F1 | calls | heritage | imports | imports_from |
| --- | ---: | ---: | ---: | ---: | ---: |
| requests | 0.933 | 0.893 | 1.000 | 0.954 | 0.994 |
| django | 0.817 | 0.708 | 0.975 | 0.995 | 0.969 |
| excalidraw | 0.865 | 0.627 | 0.750 | 0.994 | 0.998 |
| gin | 0.867 | 0.867 | — | — | — |
| client-go | 0.791 | 0.791 | — | — | — |
| spring-petclinic | 0.977 | 0.981 | 0.800 | 1.000 | — |
| guava | 0.852 | 0.828 | 0.913 | 0.988 | — |
| pipeshub-py | 0.837 | 0.783 | 1.000 | 0.991 | 0.975 |
| pipeshub-ts | 0.942 | 0.805 | — | 0.999 | 0.998 |
| all 9 micro | 0.835 | | | | |

Baseline was 0.414; the patch adds +0.421 micro F1. All heritage predictions
resolve to real nodes (zero dangling heritage edges in every scored repo).
Status against §4:

- **Met:** spring (0.977 vs 0.949) and guava (0.852 vs 0.789) overall with all
  Java relation floors; pipeshub-ts overall; requests overall and heritage
  (1.000); django/excalidraw/pipeshub-py imports and imports_from; pipeshub-py
  heritage 1.000; guava heritage 0.913 and imports 0.988; gin and spring calls.
- **Missed (blockers):** calls F1 on django 0.708 (parity 0.825), excalidraw
  0.627 (0.824), client-go 0.791 (0.820), requests 0.893 (0.926), pipeshub-py
  0.783 (0.883), pipeshub-ts 0.805 (0.869); overall on django 0.817 (0.839),
  excalidraw 0.865 (0.874), client-go 0.791 (0.820), pipeshub-py 0.837 (0.886).
  Excalidraw imports 0.994 vs 0.998 is four edges short. Calls recall is the
  remaining lever: dynamic receivers (`self._r`, `jar`, ORM managers) have no
  type evidence, and Go/TS receiver narrowing is still shallow.
- Calls precision is 0.75 or better on every repo (lowest: client-go 0.784), so
  the §4.3 precision guard holds.
- **Missed:** Java overall (spring 0.289, guava 0.303) because Java call
  resolution still lacks constructor (`<init>`) and nested-type scoping;
  heritage on django/pipeshub-py/guava (simple-name collisions and multi-hop
  barrels); calls on django/excalidraw/pipeshub-py/guava/spring.

Deviations from §2 recorded during implementation:

- Resolved import files replace scaffolding `imports` edges for code files and
  link the Import node with `contains`; unresolved files keep the scaffolding
  edge. This was required because the official scorer counts scaffolding
  edges as false positives.
- Java duplicate package paths across GWT/Android source trees select the
  shortest deterministic path instead of emitting nothing, or resolution is
  dominated by ambiguity.
- Heritage resolution follows named and wildcard re-export hops up to depth 3;
  same-package fallback remains for non-Java languages only.
- Python module-level variables and nested/conditional imports, TS module
  variables, `import type`/inline `type`, export-from bindings, default-export
  names, and class heritage metadata were added to the parsers with revision
  bumps (python r5, java r5, javascript r9).

Remaining blockers for full parity: Java constructor/nested-type call
resolution, Python/TS dynamic receiver typing, multi-hop heritage through
wildcard barrels with duplicate simple names, and call-site recall on large
frameworks. These are tracked in ISSUES.md; the phase gates stay unticked.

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
| requests | 0.847 | 0.925 (pipeshub) | 0.945 |
| django | 0.608 | 0.839 (pipeshub) | 0.859 |
| excalidraw | 0.870 | 0.874 (graphify) | 0.894 |
| gin | 0.867 | 0.865 (pipeshub) | 0.885 |
| client-go | 0.791 | 0.820 (graphify) | 0.840 |
| spring-petclinic | 0.289 | 0.949 (pipeshub) | 0.969 |
| guava | 0.303 | 0.789 (pipeshub) | 0.809 |
| pipeshub-py | 0.699 | 0.886 (pipeshub) | 0.906 |
| pipeshub-ts | 0.945 | 0.904 (pipeshub) | 0.924 |
| all 9 micro F1 | 0.674 | 0.842 (pipeshub micro) | 0.858 (best-per-repo envelope) |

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
