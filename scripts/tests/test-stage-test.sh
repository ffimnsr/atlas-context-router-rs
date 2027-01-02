#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
stage_script="$repo_root/scripts/test-stage.sh"

bash -n "$stage_script"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

cat >"$tmp_dir/list.txt" <<'EOF'
     Running tests/cli_quality_gates.rs (target/debug/deps/cli_quality_gates-abc)
zeta::test_two: test
alpha::test_one: test
core::health::test_a: test
core::health::test_b: test
core::serve::test_c: test
ignored::test_d: test
docs::test_e: test

7 tests, 0 benchmarks
EOF

ATLAS_TEST_STAGE_LIST_FILE="$tmp_dir/list.txt" bash "$stage_script" --print-shard 1/3 >"$tmp_dir/s1.txt"
ATLAS_TEST_STAGE_LIST_FILE="$tmp_dir/list.txt" bash "$stage_script" --print-shard 2/3 >"$tmp_dir/s2.txt"
ATLAS_TEST_STAGE_LIST_FILE="$tmp_dir/list.txt" bash "$stage_script" --print-shard 3/3 >"$tmp_dir/s3.txt"

# Verify disjoint and complete partition of all 7 discovered tests.
cat "$tmp_dir/s1.txt" "$tmp_dir/s2.txt" "$tmp_dir/s3.txt" | LC_ALL=C sort >"$tmp_dir/union.txt"
cat "$tmp_dir/s1.txt" "$tmp_dir/s2.txt" "$tmp_dir/s3.txt" | LC_ALL=C sort -u >"$tmp_dir/unique.txt"
diff -u "$tmp_dir/union.txt" "$tmp_dir/unique.txt"
[[ "$(wc -l < "$tmp_dir/union.txt" | tr -d ' ')" == "7" ]]
[[ "$(wc -l < "$tmp_dir/s1.txt" | tr -d ' ')" == "3" ]]
[[ "$(wc -l < "$tmp_dir/s2.txt" | tr -d ' ')" == "2" ]]
[[ "$(wc -l < "$tmp_dir/s3.txt" | tr -d ' ')" == "2" ]]

# Verify invalid shard specs fail closed.
if ATLAS_TEST_STAGE_LIST_FILE="$tmp_dir/list.txt" bash "$stage_script" --print-shard 0/3 >/dev/null 2>&1; then
    printf 'FAIL shard 0/3 must fail\n' >&2
    exit 1
fi
if ATLAS_TEST_STAGE_LIST_FILE="$tmp_dir/list.txt" bash "$stage_script" --print-shard 4/3 >/dev/null 2>&1; then
    printf 'FAIL shard 4/3 must fail\n' >&2
    exit 1
fi
if bash "$stage_script" unknown-stage >/dev/null 2>&1; then
    printf 'FAIL unknown stage must fail\n' >&2
    exit 1
fi

# Mock cargo to verify exact commands emitted for workspace and quality-gates stages.
cat >"$tmp_dir/cargo" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$ATLAS_STAGE_CARGO_ARGS"
if [[ "$*" == *"-- --list"* ]]; then
    cat "$ATLAS_STAGE_MOCK_LIST"
fi
EOF
chmod +x "$tmp_dir/cargo"

ATLAS_STAGE_CARGO_ARGS="$tmp_dir/workspace.args" PATH="$tmp_dir:$PATH" \
    bash "$stage_script" workspace >"$tmp_dir/workspace.log"
grep -Fxq 'test --workspace --exclude atlas-cli --locked --quiet' "$tmp_dir/workspace.args"
grep -Fxq 'test -p atlas-cli --locked --bins --quiet' "$tmp_dir/workspace.args"

ATLAS_STAGE_CARGO_ARGS="$tmp_dir/qg.args" ATLAS_STAGE_MOCK_LIST="$tmp_dir/list.txt" PATH="$tmp_dir:$PATH" \
    bash "$stage_script" quality-gates-1/3 >"$tmp_dir/qg.log"
grep -Fxq 'test -p atlas-cli --locked --test cli_quality_gates -- --list' "$tmp_dir/qg.args"
grep -Fxq 'test -p atlas-cli --locked --test cli_quality_gates --quiet -- --exact alpha::test_one core::serve::test_c zeta::test_two' "$tmp_dir/qg.args"

printf 'PASS test stage sharding\n'
