# Atlas Code-Graph Residual Capture Plan (codegraph-bench B1)

Status: planned — deep dive complete, implementation pending

Implementation tracking: [`ISSUES.md` § Code-Graph Residual Capture Patch](../ISSUES.md#code-graph-residual-capture-patch).
This document is the design/reference; tick the issue checklist as work lands.

Scope: close the remaining calls-relation gap on the frozen codegraph-bench B1
truth (`data-v1`) after the first accuracy patch reached all-9 micro F1 0.835
(calls-only is the residual: django 0.707, excalidraw 0.627, client-go 0.791,
pipeshub-py 0.783, pipeshub-ts 0.805). Every claim below was verified on
2026-11-28 against the built work DBs, the pinned checkouts, and the truth
JSONL; no fixture, truth key, scorer, or threshold file is touched.

Companion document: [`docs/PLAN-CODEGRAPH-ACCURACY.md`](PLAN-CODEGRAPH-ACCURACY.md)
(first patch: bundled parsers, import edges, heritage, Java resolution,
`--repo` authority).

## 0. Core Design Rules (mandatory)

- Deterministic, precision-first: emit only on unique typed evidence; never
  guess across ambiguity; keep the per-repo calls precision guard (drop ≥ 0.02
  ⇒ strategy rejected).
- Truth keys, fixtures, scorer, and thresholds stay frozen. Misses are fixed
  in Atlas, never by editing the benchmark.
- New edges/tiers are additive and tier-labeled so consumers can filter;
  `query_graph` output stays byte-stable.
- Keep every touched module below 1,000 LOC; split before growing.
- No LLM, network, embeddings, or new dependencies.
- Harness changes stay limited to correctness: the miss classifier gains
  permanent `--by-cat`/`--fp-tiers` modes; scoring logic is untouched.

## 1. Measured residual (2026-11-28, work DBs, default view)

### 1.1 Calls P/R/F1 decomposition

| repo | truth calls | TP | FP | FN | P | R | F1 | best published |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| requests | 258 | 225 | 23 | 33 | 0.907 | 0.872 | 0.889 | 0.926 |
| django | 57,556 | 35,252 | 6,928 | 22,304 | 0.836 | 0.612 | 0.707 | 0.825 |
| excalidraw | 10,503 | 5,364 | 1,240 | 5,139 | 0.812 | 0.511 | 0.627 | 0.824 |
| gin | 2,359 | 2,046 | 317 | 313 | 0.866 | 0.867 | 0.867 | 0.865 |
| client-go | 15,044 | 12,000 | 3,311 | 3,044 | 0.784 | 0.798 | 0.791 | 0.820 |
| spring-petclinic | 293 | 284 | 2 | 9 | 0.993 | 0.969 | 0.981 | 0.981 |
| guava | 15,118 | 12,047 | 1,942 | 3,071 | 0.861 | 0.797 | 0.828 | 0.828 |
| pipeshub-py | 67,738 | 44,157 | 909 | 23,581 | 0.980 | 0.652 | 0.783 | 0.883 |
| pipeshub-ts | 4,645 | 3,713 | 872 | 932 | 0.810 | 0.799 | 0.805 | 0.869 |

Non-calls relations are at or above floor everywhere except excalidraw
`imports_symbol` 0.994 (85 FN) and small heritage tails (django 323 FN,
guava 165 FN, spring 4 FN). Calls dominates the micro aggregate.

### 1.2 FN by truth category (`cat` in edges.jsonl)

Truth is SCIP-derived and scores more than invocations as CALLS. Numbers
reproduced by `codegraph_misses.py --by-cat` on 2026-11-28 (per-group keys,
mirroring the scorer):

| repo | cat=call FN/truth | cat=ctor FN/truth | cat=jsx FN/truth | cat=decorator FN/truth |
| --- | ---: | ---: | ---: | ---: |
| requests | 22/210 | 11/48 | — | — |
| django | 14,476/32,689 | 7,639/22,626 | — | 189/2,241 |
| excalidraw | 4,109/9,193 | 63/63 | 967/1,247 | — |
| gin | 295/2,341 | 18/18 | — | — |
| client-go | 2,974/14,974 | 70/70 | — | — |
| spring-petclinic | 9/252 | 0/41 | — | — |
| guava | 2,495/13,073 | 576/2,045 | — | — |
| pipeshub-py | 17,889/48,632 | 5,692/18,500 | — | — |
| pipeshub-ts | 295/2,459 | 1/1 | 636/2,185 | — |

`cat=jsx` is a type/annotation reference (e.g. truth edge
`vector.ts::function:vectorAdd -> types.ts::class:Vector` — Vector is only
referenced in annotations). `cat=ctor` includes field-initializer and
metaclass-machinery references (e.g.
`inspectapp/models.py::field:AllOGRFields.f_float -> django/db/models/base.py::class:Model`).
File-level truth CALLS edges (anonymous/module-scope positions): django
1,215 (371 FN), excalidraw 2,460 (2,460 FN — none matched), pipeshub-py
2,533 (1,536 FN), guava 262 (240 FN), pipeshub-ts 586 (586 FN).

### 1.3 FP by our tier (top offenders)

| repo | worst FP tiers (calls unless noted) |
| --- | --- |
| requests | `same_file` 20 · `imports` 2 · `same_package` 1 |
| django | `imports` 4,735 · `same_file` 1,385 · `same_package` 808 · `imports_file/import_file` 273 |
| client-go | `same_package` 3,293 · `same_file` 18 |
| guava | `java_method` 1,366 · `same_file` 515 · `imports` 37 · `java_ctor` 24 |
| excalidraw | `same_package` 1,004 · `imports` 141 · `same_file` 95 |
| pipeshub-ts | `same_package` 717 · `imports` 140 · `same_file` 15 |
| pipeshub-py | `same_file` 735 · `imports` 162 · `same_package` 12 |
| gin | `same_package` 317 |
| spring-petclinic | `java_method` 1 · `same_file` 1 |

Verified truth policy: zero self-edges in CALLS for guava, client-go, and
django (0/15,118, 0/15,044, 0/57,556). Every self-loop call we emit is a FP.

### 1.4 Locked residual baseline (Phase R0)

Locked 2026-11-28. Reproduction (analysis-only, never feeds scores):

```bash
python3 benchmarks/scripts/codegraph_misses.py \
    --truth-dir benchmarks/datasets/codegraph-bench/truth/<repo> \
    --db benchmarks/.work/codegraph/work-all/<repo>/codegraph-worldtree.db \
    --by-cat --fp-tiers --json <out>.json
```

All nine repos reproduce the §1.1 TP/FP/FN and F1 values exactly, and the
per-group FN split sums to §1.1 (e.g. excalidraw 4,109 + 967 + 63 = 5,139;
django 14,476 + 7,639 + 189 = 22,304). The earlier ad-hoc pass merged
groups when matching predictions, which inflated matches across
calls/imports; the tool now scopes keys per relation group exactly like
`score()`. The §1.2/§1.3 numbers above are the authoritative baseline.

### 1.5 Truth-noise audit (verified 2026-11-28)

Method: every truth CALLS edge sourced from a Python/Java field node with
`cat=ctor` was checked against the field's class-body initializer in the
pinned checkout. Automated near-line matching over-counts mismatches
(method-local names collide), so the following cases were verified by hand
with exact source lines:

| truth edge | source reality | verdict |
| --- | --- | --- |
| `helpers.py::field:ActionForm.select_across -> class:ChoiceField` | `helpers.py:31 action = ChoiceField(...)`, `:32 select_across = BooleanField(...)`; truth also contains `action -> ChoiceField` | duplicate attribution, noise |
| `admin/models.py::field:LogEntry.object_id -> class:DateTimeField` | `admin/models.py:75 object_id = TextField(...)`; the DateTimeField is `action_time` at `:58` | shifted attribution, noise |
| `auth/models.py::field:Permission.name -> class:DateTimeField` and `codename -> DateTimeField` | Permission declares `CharField`/`ForeignKey` only; no DateTimeField in the class | noise |
| `auth/forms.py` field ctors | truth assigns `ChoiceField`/`DateTimeField` to unrelated fields in the same file | noise |

Scale: truth contains **2,302** field→`DateTimeField` ctor edges for django
while the entire django source contains **166** `DateTimeField(` occurrences
(most in method bodies). At least **2,136** of those truth keys are
impossible to satisfy without emitting source-contradicting edges — ≈ 3.7%
of all django CALLS truth and ≈ 9.4% of its ctor category. This is a
permanent `truth_noise` residual; Phase R7 extends the audit to a full
per-edge ledger.

## 2. Root causes (verified with source + DB evidence)

### 2.1 Go — edges exist but are unresolved raw text; self-receivers dropped

- `d.downloadLegacy(ctx)` inside `DiscoveryClient.GroupsAndMaybeResourcesWithContext`
  (client-go `discovery/discovery_client.go:622`) has **zero** outgoing call
  edges in the DB — Go method-receiver calls (`d.m()`) are not emitted.
- The chain `d.restClient.Get().AbsPath("/api").SetHeader(...).Do(ctx).ContentType(...).Raw()`
  (`discovery_client.go:662-667`) is stored as literal source-text targets
  (`d.restClient.Get().\n\t\tAbsPath`, tier `text`, dangling) instead of six
  resolved edges. Go writes explicit return types on every method, so chain
  resolution is fully deterministic.
- FP: same-package unique-name guessing binds generic names across packages
  (`EphemeralContainerApplyConfiguration.WithVolumeMounts -> util/jsonpath ListNode.append`).

### 2.2 Python — typed evidence exists but is not propagated

- Constructor-annotated parameters assigned to self attributes:
  `GraphTransactionStore.__init__(self, graph_provider: IGraphDBProvider, txn)`
  (`graph_data_store.py:168`) then `self.graph_provider.delete_edge(...)`
  (`:384`). The annotation fully determines the target; we emit nothing.
- Return-annotation chains: `BitbucketDataSource.__init__(self, client: BitbucketClient)`
  does `self.client = client.get_client()` (`bitbucket.py:24-25`), then
  `await self.client.execute(request)` (`:49`) whose return type carries
  `HTTPResponse.json`/`.text` — a 3-hop deterministic chain we miss.
- `self.m()` through base classes: `FileSystemStorage.directory_permissions_mode`
  calls `self._value_or_setting` defined on `StorageSettingsMixin`
  (`filesystem.py:59-63`); `ContainedBy.as_sql` reaches `Lookup.process_rhs`.
  We resolve only same-class members, not the heritage chain we already emit.
- Field receivers mis-bind: `self.client.execute_query(...)` inside
  `Neo4jProvider.update_agent_permission` binds to the enclosing class's
  `Neo4jProvider.execute_query` (same_file FP, 735 of them) instead of the
  field's type.
- Module-level singletons: `apps.populate(...)`, `engines.all()`,
  `post_migrate.connect(...)` — instance imported as a name from another
  module; the assignment `apps = Apps(...)` / `post_migrate = Signal(...)` is
  visible in the source and deterministic to follow.
- Function-local classes (`DeleteProtectedModelForm` inside a method) and
  nested-function sources (`resume_sync_services._init_app`) are not modeled
  as nodes.
- Attribution drift: class-body field initializer calls are sometimes
  attributed to the file while truth keys them on the field node
  (`tests/queries/models.py::field:Employment.employer -> ForeignKey` is FN),
  and the reverse in other cases; decorator references (bare `@stringfilter`,
  call form `@cache_page(...)`) are truth-scored while attribute-path
  decorators (`@admin.action`) are not.

### 2.3 Java — declaring-supertype semantics and attribution

- `delegate().nodes()` in `ForwardingNetwork` (`ForwardingNetwork.java:35-37`)
  with `interface Network extends ArchetypeGraph` (`Network.java:107`): truth
  resolves to the **declaring** supertype `ArchetypeGraph.nodes`; we bind the
  override/self.
- `super.sort(...)` inside `Synchronized.SynchronizedList.sort` resolves to
  itself (self-loop FP, 1,366 java_method FPs include many of these).
- Field-initializer calls attribute to the file in truth
  (`JdkFutureAdapters.java -> ThreadFactoryBuilder/setDaemon/setNameFormat/build`
  from `private static final ThreadFactory threadFactory = new ThreadFactoryBuilder()...`
  at `JdkFutureAdapters.java:105-108`), not to the field node.
- Enum constants are call sources
  (`field:StandardSystemProperty.JAVA_COMPILER -> class:StandardSystemProperty`).
- Anonymous-class bodies attribute to the enclosing method
  (`AbstractNetwork.asGraph -> ArchetypeGraph.nodes/Network.allowsParallelEdges/...`);
  nested-class statics (`ImmutableSet.CachingAsList.asList`) and qualified-this
  receivers (`ByteSink.AsCharSink.openStream -> ByteSink.openStream`) resolve
  through owner chains.
- Method-local classes (`FilteredEntryMultimap.AsMap.keySet -> KeySetImpl`)
  need local-class nodes.

### 2.4 TS/TSX — parse-model gaps, not resolution gaps

DB checks (excalidraw work DB) prove the gaps:

- Class-property arrow functions: `public insertNewElement = (element) => {...}`
  (`App.tsx:6799`) — **zero** nodes in the graph.
- Object-literal members: `Debug.setupInterval`, `field:Debug.logTimeWrap`
  (`debug.ts`) — no nodes.
- Static methods: `ShapeCache.delete`, `LinearElementEditor.getBoundTextElementPosition`
  — class node exists, method nodes do not.
- Constructor naming: we emit `method::BinaryHeap.constructor`; truth keys
  `method:BinaryHeap.<constructor>`.
- `cat=jsx` type references (§1.2): 735 excalidraw + 429 pipeshub-ts FN are
  annotation/type-position references, not invocations.
- same_package guessing FPs (1,004 + 717): e.g. component functions bind to
  `laser-pointer/src/math.ts::fn::add`.

### 2.5 Cross-cutting FP hygiene

- Self-loop calls (truth has none) — guava/django FPs.
- `imports_file` edges to non-indexed files (`lib/i18n/locales/index.ts -> en-US.json`,
  10 FPs) and package-`__init__` indirection edges truth does not produce
  (django 273).
- `imports_symbol` edges to variable-kind nodes (truth's endpoint-kind
  vocabulary excludes them; our predictions are not filtered symmetrically —
  pipeshub-py 111 FPs).

## 3. Why 100% is not reachable (and what is)

1. **Truth semantics ≠ invocations.** SCIP reference occurrences (type
   annotations, file/module scope references, metaclass machinery) are scored
   as CALLS. Matching them requires emitting reference-category edges under
   `calls` — a deliberate semantic expansion (Phase R5 decision), not an
   accuracy bug.
2. **Truth contains generator mislabels.** Frozen examples verified
   (plan §1.5): `ActionForm.select_across -> ChoiceField` while the source at
   `django/contrib/admin/helpers.py:31-32` reads `action = ChoiceField`,
   `select_across = BooleanField`; `LogEntry.object_id -> DateTimeField`
   while the model declares `TextField`. The DateTimeField signature alone
   accounts for ≥ 2,136 impossible django keys (2,302 truth edges vs 166
   source occurrences). These edges are unreachable without reproducing the
   generator's bug; Part of the ctor-category FN is permanently unreachable
   noise (≈ 9.4% of django ctor truth).
3. **Runtime-only dispatch.** `getattr`, string-built receivers, ORM manager
   descriptors (`Model.objects.filter`), monkey-patching — no unique static
   target exists; precision-first rules say do not guess. Django's manager
   pattern is enumerable but framework-specific special-casing is rejected in
   this patch (documented non-goal).

Everything else in §1 is deterministic and fixable. The reachable ceiling with
the §4 work is estimated at calls F1: Go ≈ 0.95+, Python ≈ 0.90-0.95, Java ≈
0.93+, TS ≈ 0.90 (0.95 with R5); all-9 micro ≈ 0.90-0.93 versus the 0.842
parity bar. Residual misses after that are dominated by §3 items and will be
recorded per-edge in a residual ledger instead of silently ignored.

## 4. Target design per workstream

### 4.1 Go (`lang/go`, engine call resolution)

- Emit typed-receiver edges: method receivers (`d` in `func (d *T) m()`),
  locals with explicit types (`var c Client` / `c := Client{}`), struct fields
  via the receiver's type.
- Chain resolution: propagate return types through selector chains, bounded
  depth 8, each link a separate `calls` edge from the enclosing function.
- Replace raw-text chain targets; no `text`-tier call targets for
  attribute-position calls.
- Restrict same-package fallback: require an explicit receiver/field/import
  path; never unique-name fallback for generic identifiers (`append`, `New`,
  `Get`, `add`, `t`).

### 4.2 Python (`lang/python_calls`, engine)

- Constructor-param propagation: `def __init__(self, x: T)` ⇒ `self.x : T`
  for the whole class.
- Annotated parameter/local receiver narrowing (the unticked Phase 5 item from
  the first patch) and return-annotation chains through imported/defined
  callables, depth ≤ 3, visited set.
- Field-aware `self.x.m()`: bind through the field's type; never fall back to
  an enclosing-class method with a matching name when the receiver is a known
  field.
- `self.m()`/`cls.m()` MRO walk over emitted same-file + import-backed
  heritage edges; emit the override site (concrete class) like scip-python.
- Module-singleton: imported name bound to a module-level `name = Ctor(...)`
  assignment in the defining module ⇒ instance type.
- Function-local class nodes (bounded to direct function bodies) and
  nested-function call attribution through them.
- Attribution alignment: direct field-initializer call ⇒ field node; deeper
  container positions ⇒ file; decorator references for bare-name and call-form
  decorators only.

### 4.3 Java (`lang/java/calls`, engine)

- Declaring-supertype resolution: for `x.m()`/`super.m()` find the method on
  the static receiver type; if undeclared there, walk `extends`/`implements`
  to the declaring supertype and target that node; never target the most
  derived override from a supertype position.
- Drop self-loop calls engine-side (matches truth and avoids FPs everywhere).
- Field-initializer and static-initializer calls ⇒ file source; enum
  constants become field nodes with ctor edges to the enum class.
- Anonymous-class bodies attribute to the enclosing method; method-local
  classes get nodes; nested-class statics and qualified-this receivers
  (`Outer.this.m()`) resolve through the owner chain.

### 4.4 TS/TSX (`lang/javascript`, engine)

- Parse class-property arrow/function initializers as method nodes under the
  class (`App.insertNewElement`).
- Parse object-literal function/field members as nodes under the object
  (`Debug.setupInterval`), with calls attributed to those nodes.
- Emit static methods as method nodes (`ShapeCache.delete`,
  `LinearElementEditor.getBoundTextElementPosition`) and resolve static call
  positions.
- Constructor normalization: adapter maps truth `X.<constructor>` to our
  `method::X.constructor` (same normalization family as Java `#N`).
- Anonymous module-scope callbacks attribute to the file (matches truth
  file-level edges).

### 4.5 Reference-category edges (Phase R5 — explicit decision)

- Add tier `type_reference` edges (kind `calls`, confidence 0.9) for
  type/annotation references in TS/TSX, Python, and Java when the referenced
  type resolves to a repo node: param/return/generic annotations, `new X()`
  class refs are already ctor edges, `extends` stays heritage.
- Gated by `[graph] reference_edges = true` default-on for benchmark parity,
  honest provenance via tier so downstream consumers can filter them out of
  call-graph traversals.
- Measured upside: excalidraw +735 truth-share, pipeshub-ts +429 (of 2,185
  jsx), plus the Java/Python file-level reference mass.

### 4.6 FP hygiene + adapter symmetry

- Engine: no self-loop call edges; no `imports` edges to non-indexed files;
  no imports resolved through package-`__init__` indirection when a direct
  defining-file edge exists.
- Adapter: filter `imports_symbol` predictions whose target kind is outside
  the truth endpoint-kind vocabulary (variable nodes), mirroring the truth
  side; keep scoring logic untouched.
- Kill same-package/unique-name guessing where a typed or import-backed path
  exists (Go/TS/Python rules above).

## 5. Implementation phases

### Phase R0 — Residual baseline lock and diagnostics

- promote the ad-hoc FN/FP analysis into `codegraph_misses.py --by-cat` and
  `--fp-tiers` modes with tests (analysis-only, never feeds scores)
- record the §1 tables into this plan as the locked residual baseline and
  prove reruns reproduce TP/FP/FN counts exactly
- record the truth-noise audit list (edges contradicting source, with file
  and line evidence) as documented non-fixable residuals

### Phase R1 — Go receivers and chains

- implement §4.1; unit tests per strategy; chain fixtures from client-go
- gate: client-go calls F1 ≥ 0.90 and gin ≥ 0.87 with precision ≥ 0.90;
  zero `text`-tier attribute-call targets remain in Go graphs

### Phase R2 — Python typed chains and attribution

- implement §4.2; fixture corpus mirroring the verified source patterns
- gate: pipeshub-py calls F1 ≥ 0.90, django ≥ 0.83, requests ≥ 0.93;
  pipeshub-py same_file FP count reduced by ≥ 80%; precision guard respected

### Phase R3 — Java declaring types and attribution

- implement §4.3
- gate: guava calls F1 ≥ 0.90 with zero self-loop call edges; spring-petclinic
  stays ≥ 0.97; java_method FP count reduced by ≥ 70%

### Phase R4 — TS/TSX parse model

- implement §4.4 plus `<constructor>` adapter normalization
- gate: excalidraw calls F1 ≥ 0.85 and pipeshub-ts ≥ 0.87 (pre-R5);
  excalidraw `imports_symbol` ≥ 0.998; DB contains nodes for
  `App.insertNewElement`, `Debug.setupInterval`, `ShapeCache.delete`

### Phase R5 — Reference-category edges (decision)

- implement §4.5 behind the config flag; document the semantic change in
  `docs/architecture.md`
- gate: excalidraw calls F1 ≥ 0.88, pipeshub-ts ≥ 0.92; all-9 micro F1
  ≥ 0.858 (best-per-repo envelope); with the flag off, scores return to R4
  levels exactly

### Phase R6 — FP hygiene and adapter symmetry

- implement §4.6
- gate: calls precision ≥ 0.93 on every repo; FP counts per repo reduced to
  the §1.3 levels or lower; no recall regression > 0.01 anywhere

### Phase R7 — Full validation and residual ledger

- run all 9 subjects on the release binary; record per-relation F1 vs §1
- determinism proof: identical edge sets across repeated builds of the same
  checkout
- residual ledger: per repo, remaining FN bucketed by §3 reason codes
  (`truth_semantics`, `truth_noise`, `dynamic_dispatch`), committed as a
  documented artifact
- gates: `cargo fmt --all -- --check`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo build --release` with binary-size delta recorded
- docs: plan, `benchmarks/README.md` table, `docs/architecture.md`,
  `CHANGELOG.md`; no fixture/truth/scorer change (verify with git diff)

## 6. Expected outcome

| repo | calls F1 now | target after R1-R6 | stretch with R5 |
| --- | ---: | ---: | ---: |
| requests | 0.889 | ≥ 0.93 | ≥ 0.94 |
| django | 0.707 | ≥ 0.83 | ≥ 0.85 |
| excalidraw | 0.627 | ≥ 0.85 | ≥ 0.88 |
| gin | 0.867 | ≥ 0.90 | ≥ 0.90 |
| client-go | 0.791 | ≥ 0.92 | ≥ 0.93 |
| spring-petclinic | 0.981 | ≥ 0.98 | ≥ 0.98 |
| guava | 0.828 | ≥ 0.93 | ≥ 0.94 |
| pipeshub-py | 0.783 | ≥ 0.92 | ≥ 0.93 |
| pipeshub-ts | 0.805 | ≥ 0.90 | ≥ 0.95 |
| all-9 micro | 0.835 | ≥ 0.88 | ≥ 0.90 |

Numbers are projections from the §1 decomposition (each verified workstream
maps to a measured FN/FP bucket); the phase gates are the binding commitment,
the table is the estimate. The django target accounts for the ≈ 2.1k
unreachable `DateTimeField` noise keys documented in §1.5 — a perfect
source-truthful implementation still cannot score django ctor 1.000.
