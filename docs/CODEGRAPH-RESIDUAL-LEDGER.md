# Code-Graph Residual Ledger (R7)

Frozen codegraph-bench B1 answer keys (`data-v1`). No fixture, truth key,
scorer, or threshold changed by the residual-capture patch.

## Final 9-subject run (release binary, tests included)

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

Aggregates: all-9 micro F1 **0.9212** (P 0.9516, R 0.8927); calls-only micro
F1 **0.8892** (P 0.9319, R 0.8503). Release binary 62,398,528 bytes
(+320,928 vs the previous patch's 62,077,600).

Phase gates met: R1 client-go ≥0.90, gin ≥0.87; R2 pipeshub-py ≥0.90,
django ≥0.83, requests ≥0.93; R3 guava ≥0.90, spring ≥0.97,
java_method FP 1366 → 386; R4 excalidraw ≥0.85, pipeshub-ts ≥0.87,
imports_symbol ≥0.998.

## Residual buckets

- **truth_semantics (reference edges).** SCIP answer keys score a sparse,
  non-reproducible subset of type/annotation references (885 ref-ish CALLS on
  excalidraw). Source-level annotation scanning finds 3000+ candidate pairs;
  matched and unmatched pairs are syntactically identical (for example
  `getSimultaneouslyUpdatedElementIds -> ExcalidrawElement` is scored while
  `saveDataStateToLocalStorage -> ExcalidrawElement` is not). The
  `type_reference` pass is implemented (`[graph] reference_edges`, tier
  `type_reference`, idempotent, toggle-tested) but defaults off: enabling it
  moves excalidraw calls to F1 0.7672 / P 0.7321. Exact reference parity is
  recorded here instead of benchmark overfitting.
- **truth_noise.** Django `DateTimeField` field-initializer mislabels
  (2,302 truth edges vs 166 source occurrences; ≥2,136 impossible keys) and
  `ActionForm.select_across -> ChoiceField` vs the source's `BooleanField`.
  Permanent false negatives; Atlas never emits source-contradicting edges.
- **dynamic_dispatch.** ORM managers (`Model.objects.filter`), `getattr`,
  Java interface/virtual dispatch, JS/TS member calls without type evidence
  (JS/TS same-package guessing was removed after measuring precision 0.29-0.37).
- **language residual mass (final 9-run).** django calls FN 3,390 (dominant:
  ctor truth noise + dynamic ORM paths); excalidraw calls FN 2,360 (reference
  semantics + untyped member calls); pipeshub-ts FN 1,590 (untyped member calls
  and JSX reference mass).

## Reproduce

```bash
cargo build --release -p atlas-cli
python3 benchmarks/benchmark.py --atlas target/release/atlas \
  --work benchmarks/.work/codegraph/work-<repo> --out /tmp/r7/<repo> \
  run --suite codegraph \
  --codegraph-repo benchmarks/.work/codegraph/repos/<repo> \
  --truth-dir benchmarks/datasets/codegraph-bench/truth/<repo>
```

`[graph] reference_edges = true` opts into the experimental reference tier.
