# Atlas Memory Recall Improvement Plan (LOCOMO-Driven)

Status: proposed

Scope: improve Atlas `memory recall` quality without changing the benchmark
harness, dataset, scoring, top-k protocol, or QA model. The target surface is
`packages/atlas-session` recall and its derived markdown-memory index; the
LOCOMO suite remains an external measurement tool.

This plan focuses on legitimate Atlas-side improvements: query preparation,
candidate scoring, bounded re-ranking, and only later index changes. It does
not modify `benchmarks/suites/locomo.py`, its QA prompt, its gold evidence, or
its metrics.

## 1. Objective

Raise LOCOMO top-10 retrieval quality and, as a consequence, QA quality while
keeping the official comparison protocol fixed:

- same 300-question sample, seed 42, top-10
- same 10 conversations and 5,882 ingested turns
- same reader/judge model for before/after QA
- same recall and key-fact coverage formulas
- no benchmark-source edits

Primary success measure:

- `recall@10` on all 300 questions
- answerable `all-gold` retrieval
- zero-recall question count
- category 1 and category 3 recall
- QA key-fact coverage and full-coverage rate with a fixed model

Token-F1 is secondary because the current answers are verbose while gold
answers are short.

## 2. Measured Baseline

Baselines recorded on 2026-11-27 with `target/release/atlas`.

| Run | Setting | recall@k | all-gold | answerable all-gold | zero-recall |
|---|---|---:|---:|---:|---:|
| `run-20261127T080759Z` | top-10, QA on | 0.5969 | 0.557 | 0.5482 | 105 |
| `run-20261127T085400Z` | top-20, retrieval | 0.6464 | 0.600 | — | 87 |
| `run-20261127T090033Z` | top-50, retrieval | 0.7362 | 0.683 | 0.6623 | 61 |

Top-10 category recall:

| Category | Top-10 | Top-20 | Top-50 |
|---|---:|---:|---:|
| 1 — multi-hop | 0.3273 | 0.4265 | 0.4877 |
| 2 — temporal | 0.7206 | 0.7696 | 0.8676 |
| 3 — open-ended | 0.2885 | 0.3654 | 0.4615 |
| 4 — single-hop | 0.6847 | 0.7097 | 0.7931 |
| 5 — adversarial | 0.5833 | 0.6389 | 0.7500 |

Top-10 QA baseline:

| Metric | Value |
|---|---:|
| graded questions | 228 |
| skipped adversarial | 72 |
| key-fact coverage | 0.5855 |
| fully covered (`correct_rate`) | 0.5088 |
| token F1 | 0.0960 |
| model calls / tokens | 456 / 322k |
| ingest | 206.8 s |
| recall + QA | 2,242.2 s |

## 3. Diagnosis

1. **QA is retrieval-limited.** Answerable top-10 all-gold is 0.5482 and QA
   full coverage is 0.5088. The model loses only a few points relative to the
   evidence it receives.
2. **Top-k is not the only issue.** Moving from top-10 to top-50 raises
   answerable all-gold to 0.6623 and cuts zero-recall from 105 to 61, but
   category 1 remains below 0.49 and category 4 still has 23/120 questions
   with no gold turn.
3. **Atlas already retrieves a wide candidate set.** For `limit=10`,
   `candidate_limit()` fetches up to 256 candidates, then ranks them. The
   official top-10 gap is therefore substantially a ranking and query-match
   problem, not merely candidate depth.
4. **Current query handling is brittle.**
   - Tokens are lowercased, split on non-alphanumeric characters, sorted, and
     deduplicated, but not stopword-filtered or stemmed.
   - The first FTS query joins every token with `AND`; `OR` is used only when
     the strict query returns zero rows.
   - Question words such as `what`, `did`, `when`, and `how` participate in the
     FTS expression but carry no retrieval signal.
   - Morphological variants (`hike` / `hikes` / `hiking`) and dialogue
     paraphrases are not normalized.
5. **Current ranking is mostly tier-driven.** Exact/partial topic and title
   tiers sort before the composite score; the BM25 contribution inside the
   composite is small. For a single-topic memory set, most candidates share the
   same topic tier, so content-level ranking is the deciding factor.
6. **Evidence can span adjacent turns.** Some answers need the turn before or
   after the retrieved hit. Top-50 gains in category 1/3 support this, but
   context expansion must be measured separately from top-k scaling.

## 4. Core Design Rules

These rules are mandatory for every phase.

- **No benchmark edits.** Do not edit `benchmarks/suites/locomo.py`,
  `benchmarks/data/`, gold evidence, QA prompts, or scoring for the official
  row. Diagnostic scripts may analyze existing ledgers, but the measured
  protocol stays fixed.
- **No benchmark-specific logic in Atlas.** Do not hardcode LOCOMO names,
  conversation ids, turn tags, answers, or category-specific rules. Stopwords,
  stemming, entity extraction, and ranking features must be general memory
  recall behavior.
- **Top-10 is the official row.** Top-20/top-50 runs are diagnostics only.
  Any protocol change is reported separately and never mixed into the
  top-10 comparison.
- **Same model for QA comparisons.** Keep the reader and judge fixed while
  evaluating retrieval changes. Do not tune retrieval against a different QA
  model and call it a retrieval win.
- **Deterministic.** Fixed tie-breaks, stable ordering, bounded query
  expansion, no clock-dependent ranking changes unless explicitly part of the
  existing policy, no LLM or network calls in recall.
- **Storage boundaries hold.** Markdown memories remain the source of truth;
  the derived FTS/index tables live in `session.db`. Do not add a fourth
  database or move memory state into `worldtree.db`.
- **Keep files below 1,000 LOC.** Split `memory_recall.rs` or index modules
  rather than growing them past the limit.
- **Preserve existing behavior unless measured.** Changes ship behind tests and
  default values only after the full regression matrix passes.
- **No scoring on the validation sample.** Tune deterministic rules on a
  conversation-level development subset, then validate on the full 300 and a
  second seed.

## 5. Phase Plan

### Phase 0 — Freeze the baseline and build a diagnostic loop

Goal: make every later result comparable and expose ranking failures without
changing the harness.

Tasks:

- Record the current commit, release binary hash, and the three baseline run
  directories in the tracking issue.
- Add Rust unit/integration fixtures for memory recall using isolated temporary
  stores:
  - exact-topic query
  - multi-word question
  - stopword-heavy question
  - plural/gerund variant
  - single relevant row among many distractors
  - same-topic rows with identical title
- Add a diagnostic path that reports, for a query, how many candidates were
  fetched, which candidates ranked above/below the requested limit, and the
  scoring features. This may be a test helper or an internal debug CLI surface;
  it must not be required by the benchmark harness.
- Create an offline analysis script outside the measured path that reads
  `locomo.json` and reports per-category zero-recall, rank distribution, and
  all-gold questions. Do not modify `locomo.py`.
- Define the development/validation split by conversation id (for example 7
  conversations for rule design, all 10 for reporting). The same split applies
  to every phase.
- Record latency and memory-index size for the baseline ingest.

Exit gate:

- Baseline commands reproduce the top-10/top-20/top-50 numbers above.
- Diagnostic output explains at least one zero-recall case end to end.
- No production behavior changed.

### Phase 1 — Query normalization and stopword handling

Goal: remove noise before ranking and normalize common word forms without
requiring an index migration.

Tasks:

- Add a small, general English stopword set to the query path. Do not remove
  content-bearing terms; preserve names, dates, numbers, nouns, and verbs.
- Preserve the original query for exact-phrase matching even when stopwords are
  removed from the lexical expression.
- Add conservative morphological expansion:
  - plural/singular variants
  - `-ing` / `-ed` variants
  - only when the normalized term is non-empty and bounded
- Keep query expansion bounded (for example at most 12–16 terms) and
  deterministic.
- Rework the FTS expression path:
  - exact phrase tier
  - content-term `AND` tier
  - entity/content `OR` fallback
  - final broad `OR` only when earlier tiers are empty
- Preserve the existing `AND`-first behavior where it is demonstrably better;
  compare the plans on the development split before replacing it.
- Add ranking evidence for the selected query plan so failures are auditable.
- Add tests for stopword-only queries, quoted phrases, hyphenated terms,
  Unicode text, and expansion caps.

Exit gate:

- Top-10 retrieval improves on the development split, or at minimum shows no
  regression and a lower zero-recall count.
- Full 300-question top-10 run is recorded.
- LongMemEval and PersonaMem retrieval-only runs show no material regression.

### Phase 2 — Entity and date-aware query planning

Goal: recover questions whose wording differs from the stored dialogue but
whose names, dates, and entities are present.

Tasks:

- Extract deterministic query evidence:
  - capitalized names and multi-word names
  - ISO and month-name dates
  - numeric quantities and years
  - quoted strings
  - code-like or hyphenated terms
- Build a query plan where each extracted entity/date is a required term only
  when the query is short enough; otherwise use weighted `OR` expansion.
- Add a title/tag/date field boost only if the memory index exposes those
  fields without changing the stored truth. Do not invent metadata.
- Keep entity matching case-insensitive at match time but preserve the
  original text in diagnostics.
- Add a cap on generated terms and a deterministic dedupe order.
- Add tests for:
  - `Jolene` + date question
  - date-only question
  - surname/first-name variants
  - entity with punctuation
  - entity not present in memory

Exit gate:

- Category 1 and category 4 improve together; do not trade one for the other.
- Query expansion cannot increase the candidate expression beyond the bound.
- FTS query construction remains deterministic.

### Phase 3 — Candidate re-ranking on the existing 256 candidates

Goal: improve top-10 ordering without increasing the context budget.

Tasks:

- Add deterministic content features on top of the current composite:
  - normalized query-term coverage
  - inverse-document-frequency weighted coverage
  - exact phrase presence
  - entity/date overlap
  - title/topic match (already present; keep as a tier)
  - source-backed and importance signals (keep existing policy behavior)
- Avoid adding a second full retrieval pass in this phase. The candidate pool is
  already wide; first make the ranker use it better.
- Keep a deterministic tie-break chain ending in memory id.
- Expose the feature vector in ranking evidence for debugging, but keep the
  public recall JSON contract compatible.
- Evaluate with the same top-10 harness:
  - candidate recall (any gold in the 256 internally)
  - rank of first gold
  - all-gold rate
  - category 1/3 recall
- Add regression tests for score ordering and tie stability.

Exit gate:

- Top-10 `recall` increases without lowering top-20/top-50 recall.
- QA smoke (`--n 20`, fixed model) does not regress.
- No new non-determinism or clock-based tie.

### Phase 4 — Bounded expansion and session context

Goal: address multi-turn evidence after query/ranking gains are measured.

Tasks:

- Add a bounded second-pass retrieval only when the first pass has weak coverage
  or a near-tie:
  - alternate normalized forms
  - entity-only query
  - exact phrase
  - merge and dedupe with the primary pass
- Consider neighbor/session expansion only if it can be expressed generically:
  - same topic
  - adjacent insertion order or explicit adjacency metadata
  - never parse LOCOMO-specific `turn:` tags in production code
- If neighbor expansion returns extra rows, measure it as a separate
  `recall@10 + context` metric; never mix it into `recall@10`.
- If context expansion only changes the QA prompt, put it behind an explicit
  recall policy/flag and report it separately from the official retrieval row.
- Add tests for empty-neighborhood, boundary turns, duplicate neighbors, and
  expansion budget exhaustion.

Exit gate:

- Context expansion demonstrates a QA gain at fixed top-10 context size, or is
  dropped.
- Official top-10 retrieval remains reproducible with the option disabled.
- No benchmark-only behavior enters Atlas.

### Phase 5 — Index-side lexical improvements (conditional)

Goal: improve matching when query-side changes plateau.

Only start this phase if Phases 1–3 miss the retrieval target.

Options, in increasing risk:

1. Add a deterministic secondary lexical index or query fallback for
   morphological variants and typos. Prefer a bounded trigram/character
   fallback over a model or network dependency.
2. Adjust `memory_index_fts` column weights or add derived lexical fields
   (title/topic/body weights) without changing markdown truth.
3. Change the FTS tokenizer or add a stemmed shadow index. This requires a
   schema migration and a full derived-index rebuild; measure ingest time,
   index size, and production migration behavior.
4. Add an optional hybrid/vector path only as a separate experimental row.
   This plan does not make embeddings a default requirement.

Tasks for whichever option is chosen:

- Add an additive migration, not an in-place destructive rewrite.
- Ensure `memory recall` rebuilds or rehydrates the derived index safely.
- Keep the markdown files authoritative and recoverable.
- Add a backup/rollback note for `session.db` before migration.
- Measure indexing time, index size, recall, and top-10 latency.

Exit gate:

- Full retrieval matrix improves, not just one category.
- Migration is deterministic and recoverable.
- No benchmark harness change.

## 6. Evaluation Matrix

Every phase is measured with the same matrix.

### Retrieval-only

```bash
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-eval \
    run --suite locomo --n 300 --topk 10 --seed 42
```

Diagnostics:

```bash
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-top20 \
    run --suite locomo --n 300 --topk 20 --seed 42

python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-top50 \
    run --suite locomo --n 300 --topk 50 --seed 42
```

### QA smoke

Fixed reader and judge for every comparison:

```bash
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-qa-smoke \
    run --suite locomo --n 20 --topk 10 --seed 42 --with-qa
```

Full QA only after the retrieval gates pass:

```bash
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-locomo-qa \
    run --suite locomo --n 300 --topk 10 --seed 42 --with-qa
```

### Cross-suite regression

Run retrieval-only:

```bash
python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-lme-regression \
    run --suite longmemeval --n 50 --topk 10 --seed 42

python3 benchmarks/benchmark.py --atlas target/release/atlas \
    --work /dev/shm/atlas-personamem-regression \
    run --suite personamem --n 0 --topk 10 --seed 42
```

### Metrics

| Metric | Required |
|---|---|
| top-10 recall | primary |
| answerable all-gold recall | primary |
| zero-recall count | primary |
| category 1 / 3 / 4 recall | primary |
| top-20 / top-50 recall | diagnostic |
| QA coverage / full coverage | fixed-model gate |
| recall phase latency | budget gate |
| ingest time and index size | only for index phases |
| LongMemEval session recall | no-regression gate |
| PersonaMem session-doc recall | no-regression gate |

### Validation split

- Use a conversation-level development subset for rule design.
- Report the full 300-question sample and a second seed (for example seed 43)
  as validation.
- Never report only the development subset.
- Any rule that helps only one category but lowers another is rejected or
  isolated behind a measured policy.

## 7. Acceptance Criteria

Official top-10, seed 42, unchanged benchmark:

- `recall@10` improves by at least **+0.02 absolute** over 0.5969.
- answerable `all-gold` improves by at least **+0.02 absolute** over 0.5482.
- zero-recall questions drop by at least **10%**.
- category 1 and category 4 do not regress; at least one improves.
- category 3 does not fall below its baseline.
- QA smoke does not regress, and full QA is recorded when retrieval gates pass.
- LongMemEval-S session recall@10 stays within **0.01** of 0.9193.
- PersonaMem session-document recall@10 stays within **0.01** of 0.6409.
- Recall phase latency stays within **+25%** of the baseline.
- Output is deterministic across repeated runs with the same store.
- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and
  workspace tests pass.

Secondary targets, not gates:

- category 1 recall ≥ 0.36
- category 3 recall ≥ 0.33
- answerable top-10 all-gold ≥ 0.58
- QA full coverage ≥ 0.53 with the fixed model

## 8. Risks and Mitigations

| Risk | Mitigation |
|---|---|
| Overfitting to LOCOMO wording | general stopwords/stemming only; development split; cross-suite regression |
| Query expansion adds noise | bounded term count; tiered plans; score/coverage gates |
| Re-ranking disrupts existing agent-memory recall | keep tier behavior; add features additively; full memory test suite |
| Recency/importance weights hurt dialogue recall | measure features independently; do not change default policy without cross-suite proof |
| Index migration breaks derived state | additive migration; rebuild from markdown truth; backup note; migration tests |
| Top-k gains mistaken for ranking gains | always report top-10 separately from top-20/top-50 |
| Benchmark-only special cases | review for dataset names/tags; reject any hardcoded LOCOMO logic |
| Latency grows with extra passes | cap candidates and passes; report recall-phase time |

## 9. Non-Goals

- Editing the benchmark suite, dataset, gold evidence, QA prompt, or scoring.
- Tuning the official top-10 row by changing top-k.
- Adding LOCOMO-specific logic to Atlas.
- Adding an LLM or network requirement to memory recall.
- Replacing markdown memories with opaque blobs.
- Adding a fourth database.
- Treating token-F1 as the primary quality metric.
- Claiming a hybrid/vector result as a default lexical result.

## 10. Suggested Execution Order

1. Phase 0 — freeze baseline and diagnostics.
2. Phase 1 — stopwords and normalization.
3. Phase 2 — entity/date query planner.
4. Phase 3 — re-rank the existing 256 candidates.
5. Re-measure top-10, top-20, top-50, QA smoke, and cross-suite regressions.
6. Phase 4 only if multi-turn evidence remains the dominant miss.
7. Phase 5 only if query/ranking work plateaus.
8. Full QA and release documentation after the gates pass.

Do not start Phase 4 or Phase 5 before Phase 1–3 results are recorded; otherwise
the source of any gain cannot be attributed.
