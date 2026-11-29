# Atlas external benchmark harness

Reproducible performance and accuracy measurement for Atlas against the
public benchmarks used by comparable systems (graphify, codegraph-bench,
OpenViking RAG, LongMemEval/LOCOMO). Stdlib-only Python; drives the
installed `atlas` binary through its CLI and MCP stdio server.

Every run is isolated: suites pass `--repo` and `--db` pointing at scratch
checkouts and scratch databases under `benchmarks/.work/`. The developer's
`.atlas/` state is never opened or rebuilt.

## Quick start

```bash
cd <repo root>

# 1. fetch datasets (downloaded into benchmarks/datasets/, gitignored)
python3 benchmarks/benchmark.py datasets --dataset locomo
python3 benchmarks/benchmark.py datasets --dataset longmemeval_s
python3 benchmarks/benchmark.py datasets --dataset personamem_32k

# 2. deterministic suites (no LLM, no API keys)
python3 benchmarks/benchmark.py run --suite locomo --n 300
python3 benchmarks/benchmark.py run --suite longmemeval --n 50
python3 benchmarks/benchmark.py run --suite perf --perf-repo /tmp/requests-clone

# LOCOMO ingest is one MCP memory_store call per turn. Keep the scratch
# repo on tmpfs to avoid ~1 s/write fsync stalls on some disks:
python3 benchmarks/benchmark.py --work /dev/shm/atlas-bench \
    run --suite locomo --n 300

# 3. QA accuracy needs one reader/judge model. Configure benchmarks/.env
# once (see "QA accuracy with OpenCode Go"), then:
python3 benchmarks/benchmark.py run --suite locomo --n 300 --with-qa

# 4. codegraph accuracy needs a truth key from codegraph-bench + matching checkout
python3 benchmarks/benchmark.py run --suite codegraph \
    --codegraph-repo /tmp/django --truth-dir ~/codegraph-bench/bench/truth/django \
    --exclude-tests

# 5. everything whose prerequisites exist
python3 benchmarks/benchmark.py run --suite all
```

## QA accuracy with OpenCode Go

Deterministic suites never call a model. `--with-qa` enables the reader and
judge passes; without it, `ATLAS_BENCH_LLM_*` values are ignored. The client is
plain OpenAI-compatible: it posts to
`{ATLAS_BENCH_LLM_BASE_URL}/chat/completions` with `Authorization: Bearer`, so
OpenCode Go works without a harness change.

The harness reads `benchmarks/.env` on startup (stdlib parser, no
python-dotenv). Only `ATLAS_BENCH_*` keys are applied, so the file cannot
rewrite `PATH` or other process-wide state. Copy the template and fill in the
key:

```bash
cp benchmarks/.env.example benchmarks/.env
${EDITOR:-vi} benchmarks/.env
```

```dotenv
ATLAS_BENCH_LLM_BASE_URL=https://opencode.ai/inference/go/openai/v1
ATLAS_BENCH_LLM_API_KEY=<opencode-go-api-key>
ATLAS_BENCH_LLM_MODEL=glm-5.3
ATLAS_BENCH_JUDGE_MODEL=glm-5.3
```

`benchmarks/.env` is gitignored. Existing shell variables override the file, so
one-off runs can still use `export` or flags. Do not commit the key.

Smoke test the endpoint before a long run (LongMemEval `--n 1` ingests one item,
while LOCOMO ingests all conversations regardless of sample size):

```bash
python3 benchmarks/benchmark.py --work /dev/shm/atlas-qa-smoke \
    run --suite longmemeval --n 1 --topk 10 --seed 42 --with-qa
```

Run QA suites:

```bash
python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-locomo-qa \
    run --suite locomo --n 300 --topk 10 --seed 42 --with-qa

python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-lme-qa \
    run --suite longmemeval --n 50 --topk 10 --seed 42 --with-qa

python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-personamem-qa \
    run --suite personamem --n 0 --topk 10 --seed 42 --with-qa
```

Endpoint and model rules:

- Base URL must include `/openai/v1`; the client appends `/chat/completions`.
  `https://opencode.ai/inference/go` alone returns 404.
- Pass raw model ids (`glm-5.3`, `kimi-k3`, `qwen3.8-max`). Do not use the
  OpenCode config prefix `opencode-go/<id>`.
- Free model ids are OpenCode-client only; use Go-covered paid models for
  direct API calls.
- List available ids:
  `curl -H "Authorization: Bearer $ATLAS_BENCH_LLM_API_KEY" https://opencode.ai/inference/go/v1/models`
- Pay-as-you-go Console instead of Go: use
  `https://opencode.ai/inference/openai/v1`.
- `--llm-model` and `--judge-model` override the env values; the judge falls
  back to the reader model when `ATLAS_BENCH_JUDGE_MODEL` is unset.

Limits and failure behavior:

- QA makes two calls per question (answer + judge), plus context tokens, so
  Go's 5-hour, weekly, and monthly limits apply.
- The client sends `User-Agent: atlas-benchmark/0.1` and one stable
  `x-opencode-session` per run. OpenCode Go/Cloudflare blocks Python's default
  `Python-urllib` user agent with `403 error code: 1010`.
- A 403 from another provider usually means key, entitlement, or model mismatch;
  the suite error now includes the response body.
- `temperature` is fixed at `0.0`. Models that reject it need a different Go
  model.
- A failed LLM call after three retries aborts the suite instead of marking a
  single row skipped; run the one-question smoke test first.

The token ledger from each QA run is written to the suite JSON as
`qa.token_ledger`, so cost can be compared across runs.

Results land in `benchmarks/results/run-<UTC timestamp>/` as one JSON ledger
per suite plus `summary.json` with headline metrics. Suites print phase
progress with counts, elapsed time, and the current item so a long ingest
is distinguishable from a hang. `--n` omitted means the suite default
(locomo 300, longmemeval 50); `--n 0` means every question in the dataset.

## Reference run: LOCOMO (2026-11-27)

Command (scratch repo on tmpfs; dataset in `benchmarks/datasets/`):

```bash
python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-bench-work \
    run --suite locomo --n 300 --topk 10 --seed 42
```

| Metric | Value |
| --- | --- |
| recall@10 (all sampled questions) | **0.5969** |
| recall@10 (questions with a gold answer) | 0.6012 |
| recall by category 1/2/3/4/5 | 0.327 / 0.721 / 0.289 / 0.685 / 0.583 |
| ingest | 5,882 turns, 10 conversations, 218 s (MCP surface) |
| recall | 300 questions, 105 s |
| evidence ids unresolvable in upstream data | 2 |

Published orientation points from graphify's harness: graph-expand 0.497,
BM25 0.362, mem0 0.048. This Atlas row is turn-granularity lexical memory
recall with the default configuration; it is not a QA-accuracy comparison
and does not use embeddings. The ledger and per-question evidence are in
`benchmarks/results/run-20261127T070150Z/`.

## Reference run: LongMemEval-S (2026-11-27)

One memory row per haystack session (2,523 sessions, 24,983 turns), so
`memory recall --limit 10` returns ten sessions and recall is measured at the
session level the dataset defines.

```bash
python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-lme-work \
    run --suite longmemeval --n 50 --topk 10 --seed 42
```

| Metric | Value |
| --- | --- |
| session recall@10 | **0.9193** |
| session hit rate@10 (any gold session retrieved) | 0.9800 |
| recall by type: single-session-user / assistant | 1.000 / 1.000 |
| knowledge-update / multi-session | 0.929 / 0.920 |
| temporal-reasoning / single-session-preference | 0.894 / 0.500 |
| ingest | 50 items, 2,523 sessions, 24,983 turns, 99 s (MCP) |
| recall | 50 questions, 10 s |

Graphify's published LongMemEval-S row is 76% **QA accuracy**, not retrieval
recall, so the two numbers measure different things. QA accuracy here needs
`--with-qa` plus an OpenAI-compatible reader/judge model.
Ledger: `benchmarks/results/run-20261127T072833Z/`.

> Upstream marks the original `longmemeval_s` file deprecated in favour of
> `longmemeval-cleaned`. This run uses the original file for comparability
> with the published graphify row; point the spec at the cleaned file to
> compare against the newer split.

## Reference run: PersonaMem 32k (2026-11-27)

Official MIT dataset, 37 personas, 195 session documents, 6,462 turns, 589
four-option questions. One memory row per session document, topic per
persona; retrieval query is the persona name plus the user message without
the options, matching the upstream PersonaMem adapter.

```bash
python3 benchmarks/benchmark.py \
    --atlas target/release/atlas --work /dev/shm/atlas-personamem-work \
    run --suite personamem --n 0 --topk 10 --seed 42
```

| Metric | Value |
| --- | --- |
| session-document recall@10 | 0.6409 |
| retrieval hit rate@10 (any gold session) | 1.0000 |
| ingest | 195 docs, 6,462 turns, 7 s (MCP) |
| questions | 589 |
| MCQ accuracy | skipped, no answer model configured |

This is **retrieval evidence, not the published MCQ accuracy**. PersonaMem's
headline metric is four-choice answer accuracy over the persona's full session
history. The suite's MCQ mode (`--with-qa`) uses that full history, matching
the AMB/ICM protocol; the recall@10 row above is a separate lexical measure
because Atlas returns only matching sessions. ICM's published 81.7% and the
AMB hybrid baseline's 84.4% are MCQ accuracy with full history in context,
not recall@k.
Ledger: `benchmarks/results/run-20261127T074427Z/`.

## Suites and what they scrutinize

| Suite | Mirrors | Metrics | LLM needed |
| --- | --- | --- | --- |
| `locomo` | graphify LOCOMO rows; OpenViking RAG LOCOMO | recall@10; QA coverage accuracy; token-F1 | only for QA |
| `longmemeval` | graphify LongMemEval-S row | session recall@k + hit rate; QA accuracy (judge) | only for QA |
| `personamem` | ICM/Hindsight AMB PersonaMem 32k | session-document recall@k; MCQ letter accuracy | only for MCQ accuracy |
| `crosstool` | graphify ERPNext cross-tool (n=6) | key-fact coverage `(covered + 0.5*partial)/total`; grep baseline; optional MCP agent mode | only agent mode |
| `codegraph` | codegraph-bench B1 | edge precision/recall/F1 per relation (calls, imports, imports_from, heritage) + micro | no |
| `rag` | OpenViking RAG (Qasper, FinanceBench) | retrieval latency; token-F1; judge accuracy 0-4 normalized | only for QA |
| `perf` | codegraph-bench B2/B3/B3b | build time + peak RSS + graph size; query/context p50/p95; incremental update time; drift vs fresh rebuild (edges missing/extra); MCP tool latency | no |

Published reference points (vendor-run, not directly comparable; read as
orientation only):

- graphify v8: LOCOMO recall@10 0.497 (bm25 0.362, mem0 0.048), QA 45.3%,
  LongMemEval-S 76%, ERPNext cross-tool 82.0% vs grep baseline 70.8%.
- codegraph-bench B1 (SCIP truth): F1 on hand-written code 55.8-94.9 across
  the four tools and nine repos; build times 9 s - 1,880 s; incremental
  consistency reported as "edges missing vs fresh build".
- OpenViking RAG: LOCOMO sample 80 QAs - F1 0.254, recall 0.592, accuracy
  2.4/4; FinanceBench 12 QAs - F1 0.224, recall 0.694, accuracy 2.5/4.

Atlas final codegraph-bench B1 run (release binary, tests included, frozen
`data-v1` keys; per-repo detail and residual buckets in
[`docs/CODEGRAPH-RESIDUAL-LEDGER.md`](../docs/CODEGRAPH-RESIDUAL-LEDGER.md)):

| repo | calls F1 | calls P | calls R | repo micro F1 |
| --- | ---: | ---: | ---: | ---: |
| requests | 0.9595 | 0.9540 | 0.9651 | 0.9653 |
| django | 0.8382 | 0.8588 | 0.8185 | 0.8920 |
| excalidraw | 0.8517 | 0.9449 | 0.7753 | 0.9394 |
| gin | 0.9068 | 0.9085 | 0.9050 | 0.9068 |
| client-go | 0.9183 | 0.9349 | 0.9024 | 0.9183 |
| spring-petclinic | 0.9862 | 1.0000 | 0.9727 | 0.9814 |
| guava | 0.9392 | 0.9531 | 0.9256 | 0.9439 |
| pipeshub-py | 0.9213 | 0.9925 | 0.8596 | 0.9371 |
| pipeshub-ts | 0.8762 | 0.9344 | 0.8248 | 0.9657 |

Aggregate all-9 micro F1 0.9212 (P 0.9516, R 0.8927); calls-only micro F1
0.8892. `[graph] reference_edges` is opt-in and off by default; see the
ledger for the SCIP-reference residual evidence.

## Fairness rules

Same rules as graphify's harness, kept so numbers stay auditable:

- One model plays every LLM role (reader and judge share
  `--llm-model` unless `--judge-model` overrides).
- Deterministic by default: without `--with-qa` nothing calls a model and
  nothing needs a key. Ingest into Atlas memory costs zero LLM credits.
  LOCOMO ingest defaults to one persistent MCP stdio server
  (`--locomo-ingest-surface mcp`); pass `cli` to compare the one-process-
  per-turn path.
- Fixed sample: locomo n=300 and longmemeval n=50, seed 42, matching the
  graphify sample sizes.
- Every run writes a per-suite JSON ledger including token usage when LLM
  steps ran; datasets record sha256 in `MANIFEST.json`.
- Retrieval runs lexical (`atlas memory recall`) unless `--hybrid` is
  passed, which requires an embedding backend configured for the scratch
  repo. Report the flag alongside any number.

## Datasets

| Dataset | Fetch | Layout produced |
| --- | --- | --- |
| LOCOMO | snap-research/LOCOMO | `datasets/locomo/locomo10.json` |
| LongMemEval-S | HF xiaowu0162/longmemeval | `datasets/longmemeval_s/LongMemEval_S.json` |
| PersonaMem 32k | HF bowen-upenn/PersonaMem (MIT) | `datasets/personamem_32k/{questions_32k.csv,shared_contexts_32k.jsonl}` |
| Qasper | allenai/qasper (S3 zip) | `datasets/qasper/qasper-train-dev.json` |
| FinanceBench | patronus-ai/financebench | `datasets/financebench/financebench_open_source.jsonl` |

Datasets are never redistributed (same policy as graphify and OpenViking);
`benchmark.py datasets` downloads them and records url + sha256. If a URL
moves, the error prints the manual layout to produce.

## crosstool question set

`data/crosstool_erpnext.json` is our own graded set of six cross-tool
questions on frappe/erpnext (`version-15`), modeled on graphify's ERPNext
suite (their set is not redistributable). Every key fact carries anchors
(file glob + optional symbol). Coverage in retrieval-first mode counts a
fact when an anchor appears in `atlas query` / `atlas context` hits.

Before trusting a score, verify the anchors resolve in the pinned clone:

```bash
python3 benchmarks/benchmark.py run --suite crosstool --verify-anchors \
    --crosstool-repo /tmp/erpnext
```

Unresolved globs and missing symbol anchors are listed so the data file can be
corrected first. A symbol anchor must appear in one of the files matched by its
glob; a retrieved file alone does not satisfy a fact that requires a function.

ERPNext is ~4,800 tracked files. Atlas's default 30-second build budget stops
early and leaves a degraded graph, which makes retrieval return nothing. Before
scoring, give the scratch repo a larger build budget:

```bash
mkdir -p /tmp/erpnext/.atlas
cat > /tmp/erpnext/.atlas/config.toml <<'EOF'
[build]
parse_batch_size = 512
max_files_per_run = 50000
max_total_bytes_per_run = 536870912
max_file_bytes = 67108864
max_parse_failures = 10000
max_parse_failure_ratio = 1.0
max_wall_time_ms = 300000
EOF
```

Then run the suite. A complete ERPNext build produced 4,664 files,
296,338 nodes, and 397,971 edges in the reference run.

## codegraph truth keys

`--truth-dir` expects a codegraph-bench answer key directory
(`truth/<repo>/` with `edges.jsonl`, `files.jsonl`, `shadowed.json`), either
downloaded from their release `data-v1` or generated with their
`bench/make_truth.sh` (SCIP indexers). Endpoints are matched on
`(path, name)`; kind differences are reported separately and never counted
as missed edges, shadowed names are dropped on both sides, and
`--exclude-tests` reproduces the "hand-written code" view.

`--export-atlas-edges` writes the Atlas edge dump in their common
`edges.jsonl` format so it can be dropped into the codegraph-bench harness
as an adapter output.

### Reproducing the B1 table

Fixtures and truth keys are frozen for accuracy work: `benchmarks/data/`,
`benchmarks/datasets/codegraph-bench/truth/`, `benchmarks/suites/codegraph.py`
scoring rules, and the thresholds in this document must not change to move a
score. Only Atlas code and harness correctness fixes are in scope.

Setup and run:

```bash
# 1. truth keys (data-v1 release, verified by the script)
#    sha256 truth.tar.gz = c3b0edb9…319cc5, unpacked under
#    benchmarks/datasets/codegraph-bench/truth/<repo>/

# 2. pinned checkouts at pins.toml commits are created on demand under
#    benchmarks/.work/codegraph/repos/ (shallow fetch of the exact SHA)

# 3. run all 9 subjects and print the aggregate table
benchmarks/scripts/codegraph_all.sh --atlas target/release/atlas

# 4. classify missed truth edges for one subject (analysis only)
python3 benchmarks/scripts/codegraph_misses.py \
    --truth-dir benchmarks/datasets/codegraph-bench/truth/django \
    --db benchmarks/.work/codegraph/work-all/django/codegraph-worldtree.db \
    --relation CALLS
```

`pipeshub-py` and `pipeshub-ts` are subdirectories of the same fork. They are
indexed as their own roots (a nested `git init` is the temporary workaround)
so persisted paths match the truth keys (`app/...`, `lib/...`). The
`--repo <subdir>` fix replaces that workaround in the accuracy patch.

The script also writes an explicit 300 s build budget into each checkout;
the default 30 s wall limit silently degrades large subjects and makes runs
non-reproducible. Scoring follows the official `score_tool.py` rules: only
predicted edges whose source file is in the answer key are counted, endpoints
use dotted qualified-name normalization, and predictions touching a
`shadowed.json` name are dropped exactly like truth keys.

Atlas builds through the harness use `--no-backup`; this is a benchmark-only
choice and does not change the production backup policy.

Latest Atlas run (2026-11-27, all 9 pinned subjects, 300 s build budget,
official-scorer alignment):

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
| **micro (all 9)** | **0.835** | | | | |

Remaining gap to the published parity floor (0.842) is calls recall on
Python/Go/TS: dynamic receivers have no type evidence, and receiver narrowing
past constructor-assigned locals is not implemented.

## Not automated here: external suites worth running against Atlas

These are separate harnesses; recipes for wiring Atlas in:

- **tau2-bench** (sierra-research/tau2-bench): agent tool-use and policy
  compliance. Wire a custom agent (their Agent Developer Guide) whose tools
  call `atlas serve --direct-stdio` (the `McpSession` client in
  `lib/atlas_mcp.py` is a starting point). The `banking_knowledge` domain is
  the retrieval-relevant cell.
- **codegraph-bench B5a/B5b** (pipeshub-ai/codegraph-bench): SWE-bench
  Lite/Verified file localization, no-LLM retrieval and LLM agent arms.
  Atlas joins through the `--export-atlas-edges` dump or by re-running their
  harness against an Atlas adapter.
- **codegraph-bench B11/B7**: agent QA over VS Code/Django with and without
  docs; same adapter route.
- **ContextBench**: 500 tasks, 8 languages, official scorer; retrieval arm
  comparable to B5c.
- **EnterpriseRAG-Bench**: broader document RAG; use the `rag` suite
  adapters as the Atlas retrieval path.

## Verified output contract (second pass)

The harness parses these exact shapes, verified against the CLI source
(`packages/atlas-cli/src/commands/mod.rs::json_envelope` and the command
implementations), so parsers cannot silently score zero:

- LOCOMO `conversation` is a dict of `session_<n>` turn lists (not a flat
  list); turn ids come from `dia_id`, conversation ids from `sample_id`,
  and packed evidence strings (`"D8:6; D9:17"`) are split, deduped, and
  zero-padding-normalized. Unresolvable gold evidence is reported as
  `evidence_unresolvable` rather than silently lowering recall.
- LOCOMO category 5 (adversarial) rows count toward recall but carry no
  gold answer, so they never enter QA accuracy; `recall_by_category` and
  `recall_answerable_at_k_mean` expose both views.
- LongMemEval rows use parallel `haystack_session_ids` / `haystack_dates` /
  `haystack_sessions` lists and multi-session gold in `answer_session_ids`;
  one memory row per session makes `--limit k` return k sessions. The QA
  judge reads the stored session bodies, never the `has_answer` turn flag.

- every `--json` command prints `{schema_version, command, data}`;
  the harness unwraps `data` and falls back to bracket-scan parsing;
- `memory recall --json` rows are `results: [{memory: {body, tags, ...},
  relevance_score, ...}]` - turn/session ids come from `tags` and the
  `[id]` body prefix, never from top-level keys;
- `query --json` match items are `{qn, kind, file, ...}` - symbol names are
  derived from `qn` when `name` is absent;
- `context --json` node rows nest the Node under `node` with
  `file_path`/`name`, plus `files: [{path}]` and `ranked_symbols:
  [{qn, reason, distance}]`;
- `codegraph` skips Atlas import edges that target Import scaffolding nodes
  and counts them (`atlas_import_node_targets_skipped`) instead of charging
  them to precision, matching the answer-key convention that kind-shape
  differences are reported, not penalized.

## Notes and limits

- The MCP client speaks newline-delimited JSON-RPC over stdio and matches
  tool names from `tools/list` case-insensitively; if the server rejects
  the harness's arguments, the error names the tools it did find.
- `perf` restores the checkout with `git checkout/clean` afterwards; never
  point it at a checkout with uncommitted work you care about.
- LOCOMO/LongMemEval ingest one CLI call per turn; full LOCOMO ingest is
  minutes, not seconds. QA steps dominate wall time when `--with-qa` is on.
- The financebench open-source jsonl may carry only row-level metadata
  (question/answer/evidence) without full document text; the rag suite then
  refuses to score rather than retrieve against empty bodies. Use the
  qasper rag dataset for a runnable RAG row today.
- Graph accuracy (`codegraph`) and agent QA (`crosstool --agent`) measure
  different things, like the PipesHub blog stresses: report them
  separately.
