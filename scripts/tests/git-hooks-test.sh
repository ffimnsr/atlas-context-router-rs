#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
pre_commit_hook="$repo_root/.githooks/pre-commit"
pre_push_hook="$repo_root/.githooks/pre-push"

bash -n "$pre_commit_hook"
bash -n "$pre_push_hook"

grep -Fq 'cargo fmt --all --check' "$pre_commit_hook"
grep -Fq 'cargo clippy --workspace --all-targets --all-features --locked -- -D warnings' "$pre_commit_hook"
if grep -Fq 'scope_args' "$pre_commit_hook"; then
    printf 'FAIL pre-commit must always lint full workspace without scope_args\n' >&2
    exit 1
fi
if grep -Fq 'test-workspace-summary.sh' "$pre_commit_hook" || grep -Fq 'cargo test' "$pre_commit_hook"; then
    printf 'FAIL pre-commit must not run workspace tests\n' >&2
    exit 1
fi

grep -Fq 'cargo test --workspace --locked --quiet' "$pre_push_hook"
if grep -Fq 'test-workspace-summary.sh' "$pre_push_hook"; then
    printf 'FAIL pre-push must run cargo test directly instead of test-workspace-summary.sh\n' >&2
    exit 1
fi

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT
cat >"$tmp_dir/cargo" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$ATLAS_HOOK_CARGO_ARGS"
printf 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n'
EOF
cat >"$tmp_dir/atlas" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$tmp_dir/cargo" "$tmp_dir/atlas"

ATLAS_PRE_COMMIT_FULL=1 ATLAS_HOOK_CARGO_ARGS="$tmp_dir/pre-commit.args" PATH="$tmp_dir:$PATH" bash "$pre_commit_hook" >"$tmp_dir/pre-commit.log"
grep -Fxq 'fmt --all --check' "$tmp_dir/pre-commit.args"
grep -Fxq 'clippy --workspace --all-targets --all-features --locked -- -D warnings' "$tmp_dir/pre-commit.args"
grep -Fq '[pre-commit] lint (--workspace)' "$tmp_dir/pre-commit.log"

ATLAS_HOOK_CARGO_ARGS="$tmp_dir/cargo.args" PATH="$tmp_dir:$PATH" bash "$pre_push_hook" >"$tmp_dir/pre-push.log"
grep -Fxq 'test --workspace --locked --quiet' "$tmp_dir/cargo.args"
grep -Fq '[pre-push] test passed' "$tmp_dir/pre-push.log"

grep -Fq 'git commit -m "release: $tag_name"' "$repo_root/scripts/release.sh"
grep -Fq 'git commit --no-verify -m "release: $tag_name"' "$repo_root/scripts/release.sh"
grep -Fq 'git push "$REMOTE_NAME" HEAD "refs/tags/$tag_name"' "$repo_root/scripts/release.sh"
grep -Fq 'git push --no-verify "$REMOTE_NAME" HEAD "refs/tags/$tag_name"' "$repo_root/scripts/release.sh"
if grep -Fq 'cargo test' "$repo_root/scripts/release.sh"; then
    printf 'FAIL release script must defer tests to pre-push\n' >&2
    exit 1
fi

printf 'PASS git hook test placement\n'
