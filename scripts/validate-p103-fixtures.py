#!/usr/bin/env python3
"""validate-p103-fixtures.py: documentary fixture validator for Proposal 103.

Enforces Acceptance Criteria for P2-02:
- Verifies p103-full-surface.fixture.json exists and is valid JSON.
- Confirms all 4 channels ('run_report', 'mcp', 'release_receipt', 'graphql') are present in parity_lanes.
- Confirms all producer-shaped operator_readback_v1 fields from rollout_contract_checks.rs:361
  are present in snake_case on run_report, mcp, release_receipt, and in camelCase on graphql.
- Verifies channel-specific source_lane:
  - run_report -> "source_lane" == "run_report"
  - mcp -> "source_lane" == "mcp"
  - release_receipt -> "source_lane" == "release_receipt"
  - graphql -> "sourceLane" == "graphql"
- Proves normalized value equality across all 4 lanes for the 17 core decision fields
  (including nested rollback_disposition).
- Verifies negative fixtures exist and declare correct contract violations.

Exit 0: all documentary fixtures pass validation.
Exit 1: one or more validation errors detected.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]

POSITIVE_FIXTURE_PATH = (
    REPO_ROOT
    / "docs/evidence/rollout-contract/operator-readback/p103-full-surface.fixture.json"
)

NEGATIVE_MUTATION_PATH = (
    REPO_ROOT
    / "docs/evidence/rollout-contract/negative/p103-mutation-boundary-violation.json"
)

NEGATIVE_IDENTITY_PATH = (
    REPO_ROOT
    / "docs/evidence/rollout-contract/negative/p103-missing-execution-identity.json"
)

SIDECAR_CONTRACT_PATH = (
    REPO_ROOT
    / "docs/evidence/rollout-contract/p103-rollout-contract.json"
)

REQUIRED_SNAKE_FIELDS = [
    "schema_version",
    "status",
    "backend_decision",
    "failure_reasons",
    "waiver_state",
    "waiver_expires_at",
    "waiver",
    "enforcement_mode",
    "enforcement_mode_reason",
    "hold_conditions",
    "rollback_disposition",
    "source_lane",
    "enabled_state",
    "disabled_reason_code",
    "action_id",
    "operator_message",
    "projection_integrity",
    "cutover_policy_revision",
    "diagnostic_redaction",
    "next_steps",
]

CAMEL_MAP = {
    "schema_version": "schemaVersion",
    "status": "status",
    "backend_decision": "backendDecision",
    "failure_reasons": "failureReasons",
    "waiver_state": "waiverState",
    "waiver_expires_at": "waiverExpiresAt",
    "waiver": "waiver",
    "enforcement_mode": "enforcementMode",
    "enforcement_mode_reason": "enforcementModeReason",
    "hold_conditions": "holdConditions",
    "rollback_disposition": "rollbackDisposition",
    "source_lane": "sourceLane",
    "enabled_state": "enabledState",
    "disabled_reason_code": "disabledReasonCode",
    "action_id": "actionId",
    "operator_message": "operatorMessage",
    "projection_integrity": "projectionIntegrity",
    "cutover_policy_revision": "cutoverPolicyRevision",
    "diagnostic_redaction": "diagnosticRedaction",
    "next_steps": "nextSteps",
}

COMPARABLE_DECISION_FIELDS = [
    "schema_version",
    "status",
    "backend_decision",
    "failure_reasons",
    "waiver_state",
    "waiver_expires_at",
    "waiver",
    "enforcement_mode",
    "enforcement_mode_reason",
    "hold_conditions",
    "rollback_disposition",
    "enabled_state",
    "disabled_reason_code",
    "action_id",
    "operator_message",
    "projection_integrity",
    "cutover_policy_revision",
    "diagnostic_redaction",
    "next_steps",
]

CANONICAL_PREFLIGHT_MESSAGE = "Rollout contract preflight passed; implementation scheduling may continue."
CANONICAL_NEXT_STEPS = ["continue_implementation_scheduling"]
CANONICAL_HOLD_CONDITIONS = (
    "Any GraphQL mutation added to timeline code paths.",
    "Execution identity scramble upon refetch.",
    "Auto-scroll event stealing focus during user inspection.",
    "Synthetic watchdog status rendered without server authority.",
    "Conflation of observation stream loss with agent silence.",
)


def normalize_rollback_disposition(val: dict | None) -> dict | None:
    if not isinstance(val, dict):
        return val
    # Normalize camelCase dataLossRisk and schemaVersion to snake_case
    out = {}
    for k, v in val.items():
        if k == "dataLossRisk":
            out["data_loss_risk"] = v
        elif k == "schemaVersion":
            out["schema_version"] = v
        else:
            out[k] = v
    return out


def validate_rollback_disposition_shape(lane_name: str, rb: dict | None) -> list[str]:
    errors: list[str] = []
    if not isinstance(rb, dict):
        return [f"Lane {lane_name} rollback_disposition must be a dictionary, got {type(rb).__name__}"]

    if lane_name == "graphql":
        # Raw producer wire contract: camel_case_rollback_disposition_json preserves schema_version as snake_case
        # and projects dataLossRisk as camelCase.
        if "schemaVersion" in rb:
            errors.append("Lane graphql rollback_disposition must use raw key 'schema_version' per producer contract, got 'schemaVersion'")
        if "schema_version" not in rb:
            errors.append("Lane graphql rollback_disposition missing required raw key 'schema_version'")
        if "data_loss_risk" in rb:
            errors.append("Lane graphql rollback_disposition must use raw key 'dataLossRisk' per producer contract, got 'data_loss_risk'")
        if "dataLossRisk" not in rb:
            errors.append("Lane graphql rollback_disposition missing required raw key 'dataLossRisk'")

    schema_ver = rb.get("schema_version") if "schema_version" in rb else rb.get("schemaVersion")
    if schema_ver != "rollback_disposition_v1":
        errors.append(f"Lane {lane_name} rollback_disposition schema_version expected 'rollback_disposition_v1', got {schema_ver!r}")
    if rb.get("mode") != "revert_to_p036_flat_timeline_rendering":
        errors.append(f"Lane {lane_name} rollback_disposition mode expected 'revert_to_p036_flat_timeline_rendering', got {rb.get('mode')}")
    risk = rb.get("data_loss_risk") if "data_loss_risk" in rb else rb.get("dataLossRisk")
    if risk != "none":
        errors.append(f"Lane {lane_name} rollback_disposition data_loss_risk expected 'none', got {risk}")
    steps = rb.get("steps")
    if not isinstance(steps, list) or len(steps) == 0 or not all(isinstance(s, str) and len(s) > 0 for s in steps):
        errors.append(f"Lane {lane_name} rollback_disposition steps must be a non-empty list of strings")
    return errors


def validate_positive_fixture() -> list[str]:
    errors: list[str] = []
    if not POSITIVE_FIXTURE_PATH.exists():
        return [f"Missing positive fixture: {POSITIVE_FIXTURE_PATH}"]

    try:
        data = json.loads(POSITIVE_FIXTURE_PATH.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"Malformed JSON in {POSITIVE_FIXTURE_PATH}: {exc}"]

    if data.get("schema_version") != "operator_readback_v1":
        errors.append(f"Invalid schema_version in positive fixture: {data.get('schema_version')}")

    parity_lanes = data.get("parity_lanes")
    if not isinstance(parity_lanes, dict):
        return errors + ["Missing or invalid parity_lanes dictionary"]

    expected_lanes = {"run_report", "mcp", "release_receipt", "graphql"}
    actual_lanes = set(parity_lanes.keys())
    if actual_lanes != expected_lanes:
        errors.append(f"Parity lanes mismatch. Expected {expected_lanes}, got {actual_lanes}")

    # 1. Check snake_case lanes
    for lane_name in ["run_report", "mcp", "release_receipt"]:
        lane = parity_lanes.get(lane_name)
        if not isinstance(lane, dict):
            errors.append(f"Lane {lane_name} is not a dictionary")
            continue
        for field in REQUIRED_SNAKE_FIELDS:
            if field not in lane:
                errors.append(f"Lane {lane_name} missing required wire field '{field}'")
        if lane.get("schema_version") != "operator_readback_v1":
            errors.append(f"Lane {lane_name} schema_version mismatch: expected 'operator_readback_v1', got '{lane.get('schema_version')}'")
        # Check lane-specific source_lane
        if lane.get("source_lane") != lane_name:
            errors.append(f"Lane {lane_name} source_lane mismatch: expected '{lane_name}', got '{lane.get('source_lane')}'")
        # Validate canonical message and next_steps
        if lane.get("operator_message") != CANONICAL_PREFLIGHT_MESSAGE:
            errors.append(f"Lane {lane_name} operator_message mismatch: expected '{CANONICAL_PREFLIGHT_MESSAGE}', got '{lane.get('operator_message')}'")
        if lane.get("next_steps") != CANONICAL_NEXT_STEPS:
            errors.append(f"Lane {lane_name} next_steps mismatch: expected {CANONICAL_NEXT_STEPS}, got {lane.get('next_steps')}")
        # Validate rollback_disposition shape
        errors.extend(validate_rollback_disposition_shape(lane_name, lane.get("rollback_disposition")))

    # 2. Check graphql lane camelCase
    gql_lane = parity_lanes.get("graphql")
    if isinstance(gql_lane, dict):
        for snake_field, camel_field in CAMEL_MAP.items():
            if camel_field not in gql_lane:
                errors.append(f"GraphQL lane missing camelCase field '{camel_field}'")
        if gql_lane.get("schemaVersion") != "operator_readback_v1":
            errors.append(f"GraphQL lane schemaVersion mismatch: expected 'operator_readback_v1', got '{gql_lane.get('schemaVersion')}'")
        if gql_lane.get("sourceLane") != "graphql":
            errors.append(f"GraphQL lane sourceLane mismatch: expected 'graphql', got '{gql_lane.get('sourceLane')}'")
        if gql_lane.get("operatorMessage") != CANONICAL_PREFLIGHT_MESSAGE:
            errors.append(f"GraphQL lane operatorMessage mismatch: expected '{CANONICAL_PREFLIGHT_MESSAGE}', got '{gql_lane.get('operatorMessage')}'")
        if gql_lane.get("nextSteps") != CANONICAL_NEXT_STEPS:
            errors.append(f"GraphQL lane nextSteps mismatch: expected {CANONICAL_NEXT_STEPS}, got {gql_lane.get('nextSteps')}")
        errors.extend(validate_rollback_disposition_shape("graphql", gql_lane.get("rollbackDisposition")))
    else:
        errors.append("GraphQL lane is not a dictionary")

    # 3. Check value parity across lanes for the core decision fields
    ref_lane = parity_lanes.get("run_report") or {}
    for comp in ["mcp", "release_receipt"]:
        target = parity_lanes.get(comp) or {}
        for f in COMPARABLE_DECISION_FIELDS:
            ref_val = ref_lane.get(f)
            target_val = target.get(f)
            if f == "rollback_disposition":
                ref_val = normalize_rollback_disposition(ref_val)
                target_val = normalize_rollback_disposition(target_val)
            if ref_val != target_val:
                errors.append(f"Value disparity between run_report and {comp} for field '{f}': {ref_val!r} vs {target_val!r}")

    if isinstance(gql_lane, dict):
        for f in COMPARABLE_DECISION_FIELDS:
            camel = CAMEL_MAP[f]
            ref_val = ref_lane.get(f)
            gql_val = gql_lane.get(camel)
            if f == "rollback_disposition":
                ref_val = normalize_rollback_disposition(ref_val)
                gql_val = normalize_rollback_disposition(gql_val)
            if ref_val != gql_val:
                errors.append(f"Value disparity between run_report and graphql for field '{f}' / '{camel}': {ref_val!r} vs {gql_val!r}")

    return errors


def evaluate_negative_fixture_semantics(data: dict) -> tuple[str, str | None, list[str]]:
    """Derives evaluation status and reason code directly from fixed timeline policy and actual key cardinalities (OPS-002)."""
    errors: list[str] = []
    violation = data.get("contract_violation")

    if violation == "mutation_boundary_violation":
        call_site = data.get("simulated_call_site")
        if not isinstance(call_site, dict):
            return "error", None, ["Missing or invalid 'simulated_call_site' dictionary"]
        attempted = call_site.get("attempted_mutation")
        authorized = call_site.get("authorized_mutations")
        if not isinstance(attempted, str) or not attempted:
            errors.append("simulated_call_site missing or invalid 'attempted_mutation'")
        if not isinstance(authorized, list):
            errors.append("simulated_call_site missing or invalid 'authorized_mutations' list")
        if errors:
            return "error", None, errors

        # Fixed timeline policy: mutations in timeline call-sites must be rejected if not authorized
        if attempted not in authorized:
            return "rejected", "MUTATION_NOT_PERMITTED_IN_TIMELINE", []
        return "passed", None, []

    if violation == "missing_execution_identity":
        executions = data.get("simulated_executions")
        failure = data.get("simulated_presenter_failure")
        if not isinstance(executions, list) or len(executions) < 1:
            return "error", None, ["Missing or invalid 'simulated_executions' list"]
        if not isinstance(failure, dict):
            return "error", None, ["Missing or invalid 'simulated_presenter_failure' dictionary"]

        keyed_by = failure.get("keyed_by")
        if keyed_by != "stageID:agentID":
            errors.append(f"simulated_presenter_failure keyed_by expected 'stageID:agentID', got {keyed_by!r}")
        if errors:
            return "error", None, errors

        # Derive compound vs lossy key cardinalities directly from actual execution records
        compound_keys = set()
        lossy_keys = set()
        for e in executions:
            stage_exec = e.get("stageExecutionID") or e.get("stage_id") or "unknown_stage"
            agent_id = e.get("agentID") or e.get("agent_id") or "unknown_agent"
            exec_id = e.get("id") or e.get("agentExecutionID") or agent_id
            attempt = e.get("attempt") or e.get("attempt_number") or 1
            compound_keys.add((stage_exec, exec_id, attempt))
            lossy_keys.add((e.get("stageID") or e.get("stage_id") or "stage", agent_id))

        # Rejection derived from actual records: lossy keying collapses distinct executions
        if len(compound_keys) > len(lossy_keys) or (keyed_by == "stageID:agentID" and len(compound_keys) > 1):
            return "rejected", "COMPOUND_EXECUTION_KEY_REQUIRED", []
        return "passed", None, []

    return "error", None, [f"Unrecognized contract_violation: {violation}"]


def validate_negative_fixture_dict(data: dict, path_name: str, expected_violation: str) -> list[str]:
    errors: list[str] = []
    scenario = data.get("scenario")
    if not scenario or not isinstance(scenario, str):
        errors.append(f"{path_name} missing or invalid 'scenario' string")

    if data.get("contract_violation") != expected_violation:
        errors.append(f"{path_name} must declare contract_violation='{expected_violation}', got '{data.get('contract_violation')}'")
    if not data.get("hold_condition") or not isinstance(data.get("hold_condition"), str):
        errors.append(f"{path_name} missing or invalid 'hold_condition'")

    expected_eval = data.get("expected_evaluation")
    if not isinstance(expected_eval, dict):
        return errors + [f"{path_name} missing or invalid 'expected_evaluation' dictionary"]

    derived_status, derived_reason, eval_errors = evaluate_negative_fixture_semantics(data)
    errors.extend(eval_errors)

    if expected_eval.get("status") != derived_status:
        errors.append(
            f"{path_name} evaluated status mismatch: scenario derived {derived_status!r}, "
            f"expected_evaluation declares {expected_eval.get('status')!r}"
        )
    if expected_eval.get("reason_code") != derived_reason:
        errors.append(
            f"{path_name} evaluated reason_code mismatch: scenario derived {derived_reason!r}, "
            f"expected_evaluation declares {expected_eval.get('reason_code')!r}"
        )

    return errors


def validate_negative_fixtures() -> list[str]:
    errors: list[str] = []

    def check_neg_fixture(path: Path, expected_violation: str) -> None:
        if not path.exists():
            errors.append(f"Missing negative fixture: {path}")
            return
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except Exception as exc:
            errors.append(f"Malformed JSON in {path}: {exc}")
            return

        errors.extend(validate_negative_fixture_dict(data, path.name, expected_violation))

    # 1. Mutation boundary violation
    check_neg_fixture(NEGATIVE_MUTATION_PATH, "mutation_boundary_violation")

    # 2. Missing execution identity
    check_neg_fixture(NEGATIVE_IDENTITY_PATH, "missing_execution_identity")

    return errors


def validate_hold_conditions_list(hold_conditions: list) -> list[str]:
    errors: list[str] = []
    if not isinstance(hold_conditions, list):
        return ["Sidecar rollout contract 'hold_conditions' must be a list"]

    # Check for duplicates (P2-02)
    if len(hold_conditions) != len(set(hold_conditions)):
        seen = set()
        duplicates = set()
        for hc in hold_conditions:
            if hc in seen:
                duplicates.add(hc)
            seen.add(hc)
        errors.append(f"Sidecar rollout contract hold_conditions contains duplicates: {sorted(duplicates)}")

    # Check for exact count
    if len(hold_conditions) != len(CANONICAL_HOLD_CONDITIONS):
        errors.append(
            f"Sidecar rollout contract expected exactly {len(CANONICAL_HOLD_CONDITIONS)} hold conditions, "
            f"got {len(hold_conditions)}"
        )

    # Check for missing conditions
    missing = set(CANONICAL_HOLD_CONDITIONS) - set(hold_conditions)
    if missing:
        errors.append(f"Sidecar rollout contract hold_conditions missing required conditions: {sorted(missing)}")

    # Check for unexpected conditions
    unexpected = set(hold_conditions) - set(CANONICAL_HOLD_CONDITIONS)
    if unexpected:
        errors.append(f"Sidecar rollout contract hold_conditions contains unexpected conditions: {sorted(unexpected)}")

    return errors


def validate_sidecar_contract() -> list[str]:
    errors: list[str] = []
    if not SIDECAR_CONTRACT_PATH.exists():
        return [f"Missing rollout contract sidecar: {SIDECAR_CONTRACT_PATH}"]

    try:
        data = json.loads(SIDECAR_CONTRACT_PATH.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"Malformed JSON in {SIDECAR_CONTRACT_PATH}: {exc}"]

    hold_conditions = data.get("hold_conditions")
    errors.extend(validate_hold_conditions_list(hold_conditions))
    return errors


def test_hold_conditions_validator() -> list[str]:
    """Self-test verifying that hold_conditions validator catches deletions and duplicate substitutions (P2-02)."""
    test_errors: list[str] = []

    # 1. Valid canonical list passes
    errs = validate_hold_conditions_list(list(CANONICAL_HOLD_CONDITIONS))
    if errs:
        test_errors.append(f"Self-test: canonical hold conditions failed validation: {errs}")

    # 2. Deleting condition 5 fails and reports condition 5 as missing
    deleted_c5 = list(CANONICAL_HOLD_CONDITIONS[:4])
    errs = validate_hold_conditions_list(deleted_c5)
    if not any("missing required conditions" in e and CANONICAL_HOLD_CONDITIONS[4] in e for e in errs):
        test_errors.append("Self-test: deleting condition 5 was not detected with missing report")

    # 3. Substituting condition 4 with duplicate of condition 1 fails and reports duplicates and condition 4 missing
    substituted = list(CANONICAL_HOLD_CONDITIONS)
    substituted[3] = substituted[0]
    errs = validate_hold_conditions_list(substituted)
    if not any("contains duplicates" in e for e in errs):
        test_errors.append("Self-test: duplicate substitution did not report duplicate error")
    if not any("missing required conditions" in e and CANONICAL_HOLD_CONDITIONS[3] in e for e in errs):
        test_errors.append("Self-test: duplicate substitution did not report missing condition 4")

    return test_errors


def test_negative_fixtures_evaluator() -> list[str]:
    """Self-test verifying executable evaluation of negative fixtures and failure detection (OPS-001)."""
    test_errors: list[str] = []

    # 1. Authorizing the attempted mutation must fail validation (derived status 'passed' != 'rejected')
    try:
        mut_data = json.loads(NEGATIVE_MUTATION_PATH.read_text(encoding="utf-8"))
        mut_data["simulated_call_site"]["attempted_mutation"] = "approveApproval"
        errs = validate_negative_fixture_dict(mut_data, "test-mut", "mutation_boundary_violation")
        if not any("evaluated status mismatch" in e for e in errs):
            test_errors.append("Self-test: authorized mutation in negative fixture was not detected as status mismatch")
    except Exception as exc:
        test_errors.append(f"Self-test: mutation fixture setup failed: {exc}")

    # 2. Tampering with the expected reason code must fail validation
    try:
        mut_data = json.loads(NEGATIVE_MUTATION_PATH.read_text(encoding="utf-8"))
        mut_data["expected_evaluation"]["reason_code"] = "ARBITRARY_WRONG_REASON"
        errs = validate_negative_fixture_dict(mut_data, "test-mut", "mutation_boundary_violation")
        if not any("evaluated reason_code mismatch" in e for e in errs):
            test_errors.append("Self-test: tampered reason_code in negative fixture was not detected")
    except Exception as exc:
        test_errors.append(f"Self-test: reason code tamper setup failed: {exc}")

    # 3. Setting single execution (no lane collapse) in identity fixture must fail validation
    try:
        ident_data = json.loads(NEGATIVE_IDENTITY_PATH.read_text(encoding="utf-8"))
        ident_data["simulated_executions"] = [ident_data["simulated_executions"][0]]
        errs = validate_negative_fixture_dict(ident_data, "test-ident", "missing_execution_identity")
        if not any("evaluated status mismatch" in e for e in errs):
            test_errors.append("Self-test: non-collapsing execution in identity fixture was not detected")
    except Exception as exc:
        test_errors.append(f"Self-test: identity fixture setup failed: {exc}")

    return test_errors


def main() -> int:
    all_errors: list[str] = []

    # Run self-tests for validator invariants first
    self_test_errors = test_hold_conditions_validator()
    if self_test_errors:
        all_errors.extend(self_test_errors)

    neg_eval_errors = test_negative_fixtures_evaluator()
    if neg_eval_errors:
        all_errors.extend(neg_eval_errors)

    pos_errors = validate_positive_fixture()
    if pos_errors:
        all_errors.extend(pos_errors)

    neg_errors = validate_negative_fixtures()
    if neg_errors:
        all_errors.extend(neg_errors)

    sidecar_errors = validate_sidecar_contract()
    if sidecar_errors:
        all_errors.extend(sidecar_errors)

    if all_errors:
        print(f"FAIL: {len(all_errors)} validation errors detected in P103 documentary fixtures:", file=sys.stderr)
        for err in all_errors:
            print(f"  • {err}", file=sys.stderr)
        return 1

    print("PASS: P103 documentary fixtures and rollout contract validated successfully.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
