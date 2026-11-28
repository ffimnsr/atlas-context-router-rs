#!/usr/bin/env bash
# Run the codegraph-bench B1 suite over all 9 pinned subject repos and emit one
# aggregate table. Truth keys come from the frozen data-v1 release; fixtures,
# scorer, and thresholds are never modified here.
#
# Usage:
#   benchmarks/scripts/codegraph_all.sh [--atlas PATH] [--skip-build]
#
# Environment overrides:
#   ATLAS_BIN, CODEGRAPH_REPOS_DIR, CODEGRAPH_TRUTH_DIR, CODEGRAPH_WORK_DIR,
#   CODEGRAPH_OUT_DIR
#
# The pipeshub-py / pipeshub-ts subjects live in subdirectories of one fork.
# Until explicit --repo root authority lands, they are indexed as their own
# git roots (the same rule codegraph-bench uses when it runs SCIP with cwd at
# the subject directory).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ATLAS_BIN="${ATLAS_BIN:-$ROOT/target/release/atlas}"
REPOS_DIR="${CODEGRAPH_REPOS_DIR:-$ROOT/benchmarks/.work/codegraph/repos}"
TRUTH_DIR="${CODEGRAPH_TRUTH_DIR:-$ROOT/benchmarks/datasets/codegraph-bench/truth}"
WORK_DIR="${CODEGRAPH_WORK_DIR:-$ROOT/benchmarks/.work/codegraph/work-all}"
OUT_DIR="${CODEGRAPH_OUT_DIR:-$ROOT/benchmarks/.work/codegraph/runs}"
SKIP_BUILD=0

while [ $# -gt 0 ]; do
  case "$1" in
    --atlas) ATLAS_BIN="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

[ -x "$ATLAS_BIN" ] || { echo "atlas binary not executable: $ATLAS_BIN" >&2; exit 2; }
mkdir -p "$REPOS_DIR" "$WORK_DIR" "$OUT_DIR"

TRUTH_TARBALL="$ROOT/benchmarks/datasets/codegraph-bench/truth.tar.gz"
TRUTH_SHA256="c3b0edb90c619dab8150f69c065dee858912cd8df05f9de991d51921e7019cc5"
if [ -f "$TRUTH_TARBALL" ]; then
  actual="$(sha256sum "$TRUTH_TARBALL" | cut -d' ' -f1)"
  [ "$actual" = "$TRUTH_SHA256" ] || {
    echo "truth checksum mismatch: $actual != $TRUTH_SHA256" >&2; exit 1; }
  echo "[codegraph] truth checksum ok"
else
  echo "[codegraph] truth tarball absent; using unpacked keys under $TRUTH_DIR"
fi
[ -f "$TRUTH_DIR/django/edges.jsonl" ] || {
  echo "truth keys missing under $TRUTH_DIR" >&2; exit 1; }

# name|checkout relative path|pinned commit|clone url
SUBJECTS=(
  "requests|requests|611c6162cbc4ac2020a2f91c7cfa4f3abf9bbb60|https://github.com/psf/requests"
  "django|django|d430084791a61b31cecec132bce3dca19194f7f2|https://github.com/django/django"
  "excalidraw|excalidraw|4c37956ba5f04ec342a9d9d5891a38f22c5b7b4e|https://github.com/excalidraw/excalidraw"
  "gin|gin|0f09c3a9b4626d9fe9979cf4d0521d6ae32ab646|https://github.com/gin-gonic/gin"
  "client-go|client-go|c2b21233505d3f4704d3f12b7e228191727c16f5|https://github.com/kubernetes/client-go"
  "spring-petclinic|spring-petclinic|500158f732419217507c7656904b8e6aa1bcc0d6|https://github.com/spring-projects/spring-petclinic"
  "guava|guava|5e82f2f528fbbd970e00748025b48e3eb42ed702|https://github.com/google/guava"
  "pipeshub-py|pipeshub-ai/backend/python|ec75f1812ef22850e2abcebe02b2a6d39182c3fb|https://github.com/tushar1245/pipeshub-ai"
  "pipeshub-ts|pipeshub-ai/frontend|ec75f1812ef22850e2abcebe02b2a6d39182c3fb|https://github.com/tushar1245/pipeshub-ai"
)

ensure_checkout() {
  local rel="$1" sha="$2" url="$3"
  local top="$REPOS_DIR/${rel%%/*}"
  if [ ! -d "$top/.git" ]; then
    mkdir -p "$top"
    git init -q "$top"
    git -C "$top" remote add origin "$url"
    git -C "$top" fetch -q --depth 1 origin "$sha"
    git -C "$top" checkout -q FETCH_HEAD
  fi
  local dir="$REPOS_DIR/$rel"
  # Subject subdirectories must be their own roots for truth path parity.
  if [ "$dir" != "$top" ] && [ ! -d "$dir/.git" ]; then
    git -C "$dir" init -q
  fi
  local head
  head="$(git -C "$dir" rev-parse --verify -q HEAD 2>/dev/null || true)"
  if [ -z "$head" ]; then
    head="$(git -C "$top" rev-parse --verify HEAD)"
  fi
  if [ "$head" != "$sha" ]; then
    echo "pin mismatch for $rel: $head != $sha" >&2
    return 1
  fi
}

# Explicit build budget: the default 30s wall limit degrades large subjects
# (django, pipeshub) and makes accuracy runs non-reproducible. Budgets are
# harness setup, not scoring input.
write_budget_config() {
  local repo="$1"
  mkdir -p "$repo/.atlas"
  cat > "$repo/.atlas/config.toml" <<'TOML'
[build]
parse_batch_size = 128
max_files_per_run = 50000
max_total_bytes_per_run = 536870912
max_file_bytes = 67108864
max_parse_failures = 10000
max_parse_failure_ratio = 1.0
max_wall_time_ms = 300000
TOML
}

failures=0
for subject in "${SUBJECTS[@]}"; do
  IFS='|' read -r name rel sha url <<< "$subject"
  echo "[codegraph] === $name ($rel)"
  ensure_checkout "$rel" "$sha" "$url" || { failures=$((failures + 1)); continue; }
  repo="$REPOS_DIR/$rel"
  write_budget_config "$repo"
  truth="$TRUTH_DIR/$name"
  [ -d "$truth" ] || { echo "[codegraph] missing truth for $name" >&2; failures=$((failures + 1)); continue; }
  run_out="$OUT_DIR/$name"
  mkdir -p "$run_out"
  args=(run --suite codegraph --codegraph-repo "$repo" --truth-dir "$truth")
  [ "$SKIP_BUILD" -eq 1 ] && args+=(--skip-build)
  if ! python3 "$ROOT/benchmarks/benchmark.py" \
      --atlas "$ATLAS_BIN" --work "$WORK_DIR/$name" --out "$run_out" \
      "${args[@]}"; then
    failures=$((failures + 1))
  fi
done

python3 - "$OUT_DIR" "${#SUBJECTS[@]}" <<'PY'
import json
import pathlib
import sys

out_root = pathlib.Path(sys.argv[1])
expected = int(sys.argv[2])
rows = []
for subject_dir in sorted(p for p in out_root.iterdir() if p.is_dir()):
    runs = sorted(subject_dir.glob("run-*"))
    if not runs:
        continue
    report = runs[-1] / "codegraph.json"
    if not report.exists():
        rows.append((subject_dir.name, None))
        continue
    data = json.loads(report.read_text())
    rows.append((subject_dir.name, data))

print()
print("| repo | calls | heritage | imports | imports_from | micro P | micro R | micro F1 |")
print("| --- | --- | --- | --- | --- | --- | --- | --- |")
tp = fp = fn = 0
for name, data in rows:
    if data is None:
        print(f"| {name} | error | error | error | error | — | — | — |")
        continue
    per = data["per_relation"]
    overall = data["overall"]
    tp += overall["tp"]
    fp += overall["predicted"] - overall["tp"]
    fn += overall["truth"] - overall["tp"]
    def f1(key):
        rel = per.get(key) or {}
        return "—" if rel.get("truth", 0) == 0 else f"{rel['f1']:.3f}"
    print(f"| {name} | {f1('calls')} | {f1('heritage')} | "
          f"{f1('imports_symbol')} | {f1('imports_file')} | "
          f"{overall['precision']:.3f} | {overall['recall']:.3f} | "
          f"{overall['f1']:.3f} |")
if tp or fp or fn:
    precision = tp / (tp + fp) if tp + fp else 0.0
    recall = tp / (tp + fn) if tp + fn else 0.0
    f1 = 2 * precision * recall / (precision + recall) if precision + recall else 0.0
    print(f"| **micro (all subjects)** | | | | | {precision:.3f} | "
          f"{recall:.3f} | {f1:.3f} |")
if len(rows) != expected:
    print(f"warning: {len(rows)} of {expected} subjects produced output", file=sys.stderr)
PY

exit "$failures"
