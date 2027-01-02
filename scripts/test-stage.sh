#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage:
  scripts/test-stage.sh workspace
  scripts/test-stage.sh quality-gates-<shard>/<total>
  scripts/test-stage.sh --print-shard <shard>/<total>

Stages:
  workspace                    Run all workspace crate tests (excluding atlas-cli),
                               atlas-cli bin unit tests, and any non-quality-gate
                               atlas-cli integration tests.
  quality-gates-<shard>/<total>
                               Run deterministic round-robin shard of atlas-cli
                               cli_quality_gates integration tests (1-indexed).
EOF
}

collect_quality_gate_tests() {
    local list_output
    if [[ -n "${ATLAS_TEST_STAGE_LIST_FILE:-}" ]]; then
        list_output="$(cat "$ATLAS_TEST_STAGE_LIST_FILE")"
    else
        list_output="$(cargo test -p atlas-cli --locked --test cli_quality_gates -- --list)"
    fi

    printf '%s\n' "$list_output" \
        | awk '/: test$/ { sub(/: test$/, ""); print }' \
        | LC_ALL=C sort
}

parse_shard_spec() {
    local spec="$1"
    if [[ ! "$spec" =~ ^([0-9]+)/([0-9]+)$ ]]; then
        printf 'Invalid shard spec %q (expected <shard>/<total>, e.g. 1/3)\n' "$spec" >&2
        exit 2
    fi

    SHARD_INDEX="${BASH_REMATCH[1]}"
    SHARD_TOTAL="${BASH_REMATCH[2]}"
    if (( SHARD_INDEX < 1 || SHARD_TOTAL < 1 || SHARD_INDEX > SHARD_TOTAL )); then
        printf 'Invalid shard range %q (expected 1 <= shard <= total)\n' "$spec" >&2
        exit 2
    fi
}

select_quality_gate_shard() {
    local spec="$1"
    parse_shard_spec "$spec"

    local listed
    listed="$(collect_quality_gate_tests)"

    ALL_QUALITY_GATE_TESTS=()
    local line
    while IFS= read -r line; do
        [[ -n "$line" ]] && ALL_QUALITY_GATE_TESTS+=("$line")
    done <<< "$listed"

    if (( ${#ALL_QUALITY_GATE_TESTS[@]} == 0 )); then
        printf 'No tests discovered in cli_quality_gates\n' >&2
        exit 1
    fi

    SELECTED_QUALITY_GATE_TESTS=()
    local i
    for (( i = 0; i < ${#ALL_QUALITY_GATE_TESTS[@]}; i++ )); do
        if (( (i % SHARD_TOTAL) + 1 == SHARD_INDEX )); then
            SELECTED_QUALITY_GATE_TESTS+=("${ALL_QUALITY_GATE_TESTS[$i]}")
        fi
    done
}

run_workspace_stage() {
    printf '[test-stage] workspace crates (excluding atlas-cli)\n'
    cargo test --workspace --exclude atlas-cli --locked --quiet

    printf '[test-stage] atlas-cli bin unit tests\n'
    cargo test -p atlas-cli --locked --bins --quiet

    local extra_cli_tests=()
    local test_file stem
    for test_file in packages/atlas-cli/tests/*.rs; do
        [[ -e "$test_file" ]] || continue
        stem="$(basename "$test_file" .rs)"
        if [[ "$stem" != "cli_quality_gates" ]]; then
            extra_cli_tests+=(--test "$stem")
        fi
    done

    if (( ${#extra_cli_tests[@]} > 0 )); then
        printf '[test-stage] atlas-cli additional integration tests\n'
        cargo test -p atlas-cli --locked "${extra_cli_tests[@]}" --quiet
    fi
}

run_quality_gates_stage() {
    local spec="$1"
    select_quality_gate_shard "$spec"

    printf '[test-stage] cli_quality_gates shard %d/%d (%d/%d tests)\n' \
        "$SHARD_INDEX" "$SHARD_TOTAL" "${#SELECTED_QUALITY_GATE_TESTS[@]}" "${#ALL_QUALITY_GATE_TESTS[@]}"

    if (( ${#SELECTED_QUALITY_GATE_TESTS[@]} == 0 )); then
        return 0
    fi

    cargo test -p atlas-cli --locked --test cli_quality_gates --quiet -- --exact "${SELECTED_QUALITY_GATE_TESTS[@]}"
}

main() {
    if [[ "$#" -lt 1 ]]; then
        usage >&2
        exit 2
    fi

    local repo_root
    repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
    cd "$repo_root"

    case "$1" in
        workspace)
            if [[ "$#" -ne 1 ]]; then
                usage >&2
                exit 2
            fi
            run_workspace_stage
            ;;
        quality-gates-*)
            if [[ "$#" -ne 1 ]]; then
                usage >&2
                exit 2
            fi
            run_quality_gates_stage "${1#quality-gates-}"
            ;;
        --print-shard)
            if [[ "$#" -ne 2 ]]; then
                usage >&2
                exit 2
            fi
            select_quality_gate_shard "$2"
            if (( ${#SELECTED_QUALITY_GATE_TESTS[@]} > 0 )); then
                printf '%s\n' "${SELECTED_QUALITY_GATE_TESTS[@]}"
            fi
            ;;
        -h|--help)
            usage
            ;;
        *)
            printf 'Unknown test stage: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
}

main "$@"
