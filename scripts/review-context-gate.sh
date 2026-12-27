#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPORT_DIR="${CHAINWORKS_GATE_REPORT_DIR:-${TMPDIR:-/tmp}/chainworks-test-gates}/review-context"
mkdir -p "$REPORT_DIR"
RUNTIME_REPORT_DIR="${CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT:-$(mktemp -d "$REPORT_DIR/runtime.XXXXXXXX")}"
mkdir -p "$RUNTIME_REPORT_DIR"
if [[ -e "$RUNTIME_REPORT_DIR/daemon.json" || -e "$RUNTIME_REPORT_DIR/files.json" || -e "$RUNTIME_REPORT_DIR/versioned_api.json" ]]; then
    printf 'Runtime proof directory must be empty before this gate\n' >&2
    exit 1
fi
export CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT="$RUNTIME_REPORT_DIR"
unset CHAINWORKS_VALIDATE_RUNTIME_EXPORTS
export CHAINWORKS_REVIEW_CONTEXT_ARCHIVE_REPORT="${CHAINWORKS_REVIEW_CONTEXT_ARCHIVE_REPORT:-$REPORT_DIR/archive-replay.json}"
export RUST_MIN_STACK="${RUST_MIN_STACK:-8388608}"

"$ROOT_DIR/scripts/lint-rollout-contract" "$ROOT_DIR/control-plane/contracts/rollout/review-context/rollout-contract.json"
python3 - "$ROOT_DIR" <<'PY'
import json
from pathlib import Path
import sys
root = Path(sys.argv[1])
contract = json.loads((root / 'control-plane/contracts/rollout/review-context/rollout-contract.json').read_text())
assert contract['gate_aliases'] == ['review-context']
fixture = json.loads((root / contract['readback_fixture']).read_text())
lanes = fixture['parity_lanes']
for lane in ('mcp', 'release_receipt'):
    for key, value in lanes['run_report'].items():
        if key != 'source_lane':
            assert lanes[lane][key] == value, (lane, key)
assert set(lanes) == {'run_report', 'mcp', 'release_receipt', 'graphql'}
cases = json.loads((root / contract['negative_fixtures']['admission_delivery_and_decision_cases']).read_text())['cases']
assert len({case['case_id'] for case in cases}) == len(cases)
assert len(cases) == 10
print('Review context declaration and normative fixture structure passed')
PY

# Produce the final daemon image under the same compiler environment/profile
# used by the native lanes. This probe exits before opening a database or port.
gate_profile="${CHAINWORKS_REVIEW_CONTEXT_GATE_PROFILE:-dev}"
(
    cd "$ROOT_DIR/control-plane"
    "$ROOT_DIR/scripts/cargo-managed" run --quiet --profile "$gate_profile" -p daemon \
        --bin control-plane -- --review-context-build-identity
) > "$RUNTIME_REPORT_DIR/daemon.json"

run_tests() {
    local label="$1"
    shift
    local logfile="$REPORT_DIR/$label.log"
    local status=0
    (
        cd "$ROOT_DIR/control-plane"
        "$ROOT_DIR/scripts/cargo-managed" test --profile "$gate_profile" "$@"
    ) > "$logfile" 2>&1 || status=$?
    tail -n 16 "$logfile"
    if [[ "$status" != 0 ]]; then return "$status"; fi
    if ! grep -Eq 'test result: ok\. [1-9][0-9]* passed' "$logfile"; then
        printf 'No executed tests in %s\n' "$logfile" >&2
        return 1
    fi
}

run_tests domain -p domain --test review_context
run_tests fragment-selector -p domain --lib review_evidence
run_tests storage -p db --test review_context
run_tests side-effect-page -p db --lib side_effect_page
run_tests native-source-lookup -p db --lib native_release_partner_lookups_stay_bounded
run_tests native-provider-key -p db --test workflow_outputs native_release_prefix_on_provider_submit_remains_readable
run_tests workflow -p workflow --test review_context
run_tests engine -p engine --lib review_context
run_tests input-boundary -p acp --lib review_context_
run_tests execution-flow -p engine --test review_context
run_tests continuation -p daemon --test proposal_086_mcp_continuation_live_reuse p086_mcp_continue_work_ -- --test-threads=1
run_tests provider-lifecycle -p engine --test integration -- p049_input_context_resurrection_rejects steward_executor_tests
run_tests quarantine-daemon -p daemon --test review_context_quarantine
run_tests native-receipt -p engine --test release review_context_native_ -- --test-threads=1
export CHAINWORKS_VALIDATE_RUNTIME_EXPORTS=1
run_tests runtime-proof -p engine --lib review_context_activation::tests::validate_runtime_reports_from_environment -- --exact
unset CHAINWORKS_VALIDATE_RUNTIME_EXPORTS
# This file-backed regression builds the same small final target twice, sharing
# its library dependencies and changing only final-target debug assertions.
if ! "$ROOT_DIR/scripts/tests/review-context-deployment.sh" > "$REPORT_DIR/deployment-replacement.log" 2>&1; then
    tail -n 40 "$REPORT_DIR/deployment-replacement.log" >&2
    exit 1
fi
tail -n 12 "$REPORT_DIR/deployment-replacement.log"
run_tests enrollment -p engine --test integration review_context_start_run -- --test-threads=1
run_tests access -p db --test review_source_access
run_tests evidence-api -p mcp-server --test review_evidence
run_tests attach-readback -p mcp-server --lib attach_receipt_get
run_tests attach-contract -p graphql-server --test proposal_086_continuation_readback p086_graphql_attach_receipt
run_tests side-effect-readback -p mcp-server --test proposal_078_effects_tools proposal_078_effects_reconcile
run_tests side-effect-receipt -p mcp-server --test proposal_078_effects_tools native_git_recovery
run_tests timeline -p graphql-server --lib runtime_timeline_p093
run_tests routing-regression -p engine --test integration p060 -- --test-threads=1
printf 'Review context gate passed. Reports in %s\n' "$REPORT_DIR"
