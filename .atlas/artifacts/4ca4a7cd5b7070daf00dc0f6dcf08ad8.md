---
id: 4ca4a7cd5b7070daf00dc0f6dcf08ad8
label: i7-release-validation-handoff
source_type: handoff
session_id: 37c572fbdf19010b928e654c054fed12c4fec03cb7ceb1c1be3703963fc02bfb
agent_id: null
content_type: text/markdown
identity_kind: artifact_label
identity_value: i7-release-validation-handoff
repo_fingerprints:
  - repo_fp_a4fb107a063ac068
created_at: 2026-12-28T16:22:43.797883483Z
---
# Phase I7 handoff — Release validation

- Fixed `context::tests::budget::token_budget_refill_restores_units_that_still_fit`: budget 650 -> 600 so trim drops edge+node and refill restores the edge that still fits.
- Validation: `cargo fmt --all -- --check` clean; `cargo clippy --workspace --all-targets -- -D warnings` clean (14.07s); `cargo test --workspace` 3,515 passed, 0 failed, 4 ignored.
- Release timings (engine / wall): fresh 6.10s / 8.10s; rebuild 6.22s / 7.86s; 1-file no-backup 0.14s / 0.55s; 1-file backup 0.22s / 0.88s stale-TTL and 1.38s / 1.77s fresh-TTL; no-op 0.02s / 0.29s; fresh DB 181,592,064 B (173.2 MiB).
- Baseline parity vs pre-patch 1.7.21 binary on same tree: nodes identical (32,497); edges = old 119,289 + 882 markdown_mention/path edges (Phase I4 multi-heading fix); confidence mix same except extracted +882; trace byte-identical; query result sets/order match.
- Completion criteria left unticked: fresh <=5.5s, rebuild <=6.0s, DB <=120MB; update gates mixed under wall timing.
- Files: `packages/atlas-review/src/context/tests/budget.rs`, `ISSUES.md`, phase memory `[REDACTED]`.
