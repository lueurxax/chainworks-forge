#!/usr/bin/env bash
# P081 Phase 1 boundary coverage guardrail.
# Usage: ./scripts/check-boundary-coverage.sh [--base <ref>]
# Exit 0 = pass, 1 = missing fixture/doc/citation/no-op label, 2 = usage error.

set -euo pipefail

BASE_REF="main"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --base) BASE_REF="$2"; shift 2 ;;
        *) echo "Usage: $0 [--base <ref>]" >&2; exit 2 ;;
    esac
done

note_exit() { echo "check-boundary-coverage: $2" >&2; exit "$1"; }

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if git -C "$REPO_ROOT" rev-parse --verify "origin/$BASE_REF" >/dev/null 2>&1; then
    BASE="origin/$BASE_REF"
elif git -C "$REPO_ROOT" rev-parse --verify "$BASE_REF" >/dev/null 2>&1; then
    BASE="$BASE_REF"
elif [[ "${BOUNDARY_COVERAGE_SKIP_MISSING_BASE:-0}" == "1" ]]; then
    note_exit 0 "base ref '$BASE_REF' not found; BOUNDARY_COVERAGE_SKIP_MISSING_BASE=1; skipping"
else
    note_exit 1 "base ref '$BASE_REF' not found; cannot enforce boundary coverage (set BOUNDARY_COVERAGE_SKIP_MISSING_BASE=1 to bypass locally)"
fi

CHANGED_FILES=$(git -C "$REPO_ROOT" diff --name-only "$BASE"...HEAD 2>&1) \
    || note_exit 1 "git diff failed; cannot enforce boundary coverage"
[[ -n "$CHANGED_FILES" ]] || note_exit 0 "no changed files relative to $BASE; skipping"

IN_SCOPE_PATTERNS=(
    "control-plane/crates/auth/"
    "control-plane/crates/graphql-server/"
    "control-plane/crates/mcp-server/"
    "control-plane/crates/engine/"
    "control-plane/crates/db/src/repos/audit_log"
    "control-plane/crates/db/migrations/0"{68,69,70,71,72,73,74,75}"_p081"
)
FIXTURE_PATH="docs/reference/boundary-first-api-auth-contract.json"
DOC_PATH="docs/reference/boundary-first-api-auth-contract.md"

fixture_touched=false
doc_touched=false
in_scope_touched=false
while IFS= read -r file; do
    [[ -z "$file" ]] && continue
    [[ "$file" == "$FIXTURE_PATH" ]] && fixture_touched=true
    [[ "$file" == "$DOC_PATH" ]] && doc_touched=true
    for pattern in "${IN_SCOPE_PATTERNS[@]}"; do
        if [[ "$file" == $pattern* ]]; then
            in_scope_touched=true
            break
        fi
    done
done <<< "$CHANGED_FILES"

$in_scope_touched || note_exit 0 "no in-scope boundary files changed; check passes"
if $fixture_touched && $doc_touched; then
    note_exit 0 "fixture and doc both touched — PASS"
fi

# Check added/modified lines in changed .rs files for structured matrix_row or boundary-no-op markers.
has_no_op_label=false
has_matrix_row_citation=false
while IFS= read -r file; do
    [[ "$file" == *.rs ]] || continue
    changed_lines=$(git -C "$REPO_ROOT" diff "$BASE"...HEAD -- "$file" 2>/dev/null | grep '^+' | grep -v '^+++' || true)
    if grep -qE '//[[:space:]]*boundary-no-op:[[:space:]]+[^[:space:]]' <<< "$changed_lines"; then has_no_op_label=true; fi
    if grep -qE '//[[:space:]]*matrix_row:[[:space:]]+p081\.[a-z0-9_]+\.[a-z0-9_]+\.[a-z0-9_]+' <<< "$changed_lines"; then has_matrix_row_citation=true; fi
done <<< "$CHANGED_FILES"

$has_matrix_row_citation && note_exit 0 "matrix_row citation found in changed source — PASS"
$has_no_op_label && note_exit 0 "boundary-no-op label found in changed source — PASS"

cat >&2 <<EOF
check-boundary-coverage: FAIL
  In-scope boundary files changed but none of the following were satisfied:
    - Both $FIXTURE_PATH and $DOC_PATH touched
    - A '// matrix_row: <row_id>' citation in changed .rs files
    - A '// boundary-no-op: <reason>' label in changed .rs files

  Options:
    1. Update the fixture and doc to reflect the boundary contract change.
    2. Add '// matrix_row: <p081.row_id>' to the boundary-specific test.
    3. Add '// boundary-no-op: <reason>' to confirm no boundary contract change.
EOF
exit 1
