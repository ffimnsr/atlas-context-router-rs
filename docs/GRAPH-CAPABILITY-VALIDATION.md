# Graph capability validation

Manual release-walkthrough evidence for the Graph Capability Improvement Patch.
Commands ran against `target/release/atlas` in this repository on 2026-11-27.

## Baseline

Recorded before the final phase-13/16 work:

- `cargo test --workspace`: green.
- release `atlas`: 41,778,816 bytes.
- graph snapshot: 30,659 nodes, 121,345 edges, coverage 1,258/1,583 files.
- pre-patch `atlas --json status` excerpt: `ok=true`, `health_class=healthy`,
  `build_state=built`, `node_count=30,659`, `edge_count=121,345`,
  `coverage.files_scanned=1,583`, `coverage.files_represented=1,258`.
- ask corpus, community-churn run, and the `query_graph` natural-language
  rejection contract were already captured with phases 1-12, 14, and 15.

Current post-patch snapshot:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --
  -D warnings`, and `cargo test --workspace`: green (final gate run).
- current `atlas --json status` excerpt: `ok=true`, `health_class=healthy`,
  `build_state=built`, `node_count=30,684`, `edge_count=110,036`,
  `built_at_commit=98a148fe37648cf2cd62361d4bc4f5215e59d086`,
  `coverage.files_scanned=1,589`, `coverage.files_represented=1,263`.
- release `atlas`: 42,992,256 bytes (+1,213,440, +2.90% vs baseline).
- graph snapshot: 30,684 nodes, 110,036 edges, coverage 1,263/1,589 tracked
  files.
- `atlas db-check`: `ok=true`, `health_class=healthy`, zero orphan nodes and
  zero dangling edges after the doc-mention provenance fix.
- healthy-path `atlas update` backup: 275,132,416 bytes, `quick_check_ok=true`;
  rotation left two backups on disk.

## Ask and path evidence

- `atlas ask "how does backup rotation keep two copies" --budget 800` run twice
  produced byte-identical output (`cmp` clean).
- `atlas ask "new"` refused with candidates and exit code 3.
- `atlas ask "zzzznotarealsymbol"` returned no match and exit code 4.
- `atlas ask "BuildSummary UpdateSummary"` answered with seeds and 20 nodes,
  showing the refusal path is label-exact rather than any multi-word question.
- Trace baseline JSON for
  `packages/atlas-engine/src/build.rs::fn::build_graph` ->
  `packages/atlas-engine/src/backup.rs::fn::pre_write_backup`:

```json
{
  "path_confidence": {
    "label": "inferred",
    "weakest_hop_index": 1,
    "weakest_edge_qn": "calls#packages/atlas-engine/src/build.rs::fn::build_graph->packages/atlas-engine/src/backup.rs::fn::pre_write_backup",
    "score": 0.65
  },
  "routes_considered": 1,
  "routes_capped": false
}
```

The text surface printed the corresponding
`Path confidence: INFERRED (weakest hop 1: ..., score 0.65)` line.

## Generated artifacts

- `atlas docs report --output <dir> --timestamp 2026-11-27T00:00:00Z` twice:
  `diff -r` clean; report includes corpus coverage, god nodes, surprising
  connections, import cycles, communities, and suggested questions.
- `atlas docs wiki ...` twice after community detection: `diff -r` clean;
  360 files (index plus 359 community pages).
- `atlas docs export --format html` twice with the 5,000-node cap: `cmp` clean.
- `atlas communities detect` twice: identical community arrays; the second run
  reported `partition_cache_hit: true`. `atlas communities list` was
  byte-identical across runs, including ids, names, and signatures.

## Guard and MCP config ingest

- `pre-tool-use` payload `{"tool_name":"Grep","tool_input":{"pattern":"backup
  rotation"}}` returned `guard.deny=false` with a suggested `atlas ask` command
  and five bounded graph matches.
- Fixture repo with two MCP servers sharing `@scope/shared-pkg` and
  `SHARED_TOKEN` produced `mcp::package::@scope/shared-pkg`,
  `mcp::command::npx`, `mcp::command::uvx`, `.mcp.json::mcp_server::alpha`,
  `.mcp.json::mcp_server::beta`, and one shared
  `mcp::env::SHARED_TOKEN` constant.
- `grep -a` over the fixture `worldtree.db` for both secret env values reported
  `SECRET_CLEAN`.

## Benchmark

`atlas benchmark --limit 3 --json` produced a local ledger:
`query_count=3`, `raw_tokens=101,158`, `context_tokens=24,365`,
`token_reduction_percent=75.91`, `total_duration_ms=219`. The CI ask-accuracy
floor is covered by the retrieval bench tests.
