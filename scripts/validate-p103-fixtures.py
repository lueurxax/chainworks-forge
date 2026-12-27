#!/usr/bin/env python3
"""validate-p103-fixtures.py: documentary fixture validator for Proposal 103.

Exit 0: all documentary fixtures pass validation.
Exit 1: one or more validation errors detected.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
ROLLOUT_DIR = REPO_ROOT / "control-plane/contracts/rollout"
POSITIVE_FIXTURE_PATH = ROLLOUT_DIR / "operator-readback/p103-full-surface.fixture.json"
NEGATIVE_MUTATION_PATH = ROLLOUT_DIR / "negative/p103-mutation-boundary-violation.json"
NEGATIVE_IDENTITY_PATH = ROLLOUT_DIR / "negative/p103-missing-execution-identity.json"
SIDECAR_CONTRACT_PATH = ROLLOUT_DIR / "p103-rollout-contract.json"

REQUIRED_SNAKE_FIELDS = [
    "schema_version", "status", "backend_decision", "failure_reasons",
    "waiver_state", "waiver_expires_at", "waiver", "enforcement_mode",
    "enforcement_mode_reason", "hold_conditions", "rollback_disposition",
    "source_lane", "enabled_state", "disabled_reason_code", "action_id",
    "operator_message", "projection_integrity", "cutover_policy_revision",
    "diagnostic_redaction", "next_steps",
]


def _to_camel(name: str) -> str:
    parts = name.split("_")
    return parts[0] + "".join(p.capitalize() for p in parts[1:])


CAMEL_MAP = {field: _to_camel(field) for field in REQUIRED_SNAKE_FIELDS}
COMPARABLE_DECISION_FIELDS = [f for f in REQUIRED_SNAKE_FIELDS if f != "source_lane"]

CANONICAL_PREFLIGHT_MESSAGE = "Rollout contract preflight passed; implementation scheduling may continue."
CANONICAL_NEXT_STEPS = ["continue_implementation_scheduling"]
CANONICAL_HOLD_CONDITIONS = (
    "Any GraphQL mutation added to timeline code paths.",
    "Execution identity scramble upon refetch.",
    "Auto-scroll event stealing focus during user inspection.",
    "Synthetic watchdog status rendered without server authority.",
    "Conflation of observation stream loss with agent silence.",
)


def _load_json(path: Path, missing_label: str) -> tuple[dict | None, str | None]:
    if not path.exists():
        return None, f"Missing {missing_label}: {path}"
    try:
        return json.loads(path.read_text(encoding="utf-8")), None
    except Exception as exc:
        return None, f"Malformed JSON in {path}: {exc}"


def normalize_rollback_disposition(val: dict | None) -> dict | None:
    if not isinstance(val, dict):
        return val
    remap = {"dataLossRisk": "data_loss_risk", "schemaVersion": "schema_version"}
    return {remap.get(k, k): v for k, v in val.items()}


def validate_rollback_disposition_shape(lane_name: str, rb: dict | None) -> list[str]:
    errors: list[str] = []
    if not isinstance(rb, dict):
        return [f"Lane {lane_name} rollback_disposition must be a dictionary, got {type(rb).__name__}"]

    if lane_name == "graphql":
        for bad, good in (("schemaVersion", "schema_version"), ("data_loss_risk", "dataLossRisk")):
            if bad in rb:
                errors.append(f"Lane graphql rollback_disposition must use raw key '{good}' per producer contract, got '{bad}'")
            if good not in rb:
                errors.append(f"Lane graphql rollback_disposition missing required raw key '{good}'")

    schema_ver = rb.get("schema_version") if "schema_version" in rb else rb.get("schemaVersion")
    if schema_ver != "rollback_disposition_v1":
        errors.append(f"Lane {lane_name} rollback_disposition schema_version expected 'rollback_disposition_v1', got {schema_ver!r}")
    if rb.get("mode") != "revert_to_p036_flat_timeline_rendering":
        errors.append(f"Lane {lane_name} rollback_disposition mode expected 'revert_to_p036_flat_timeline_rendering', got {rb.get('mode')}")
    risk = rb.get("data_loss_risk") if "data_loss_risk" in rb else rb.get("dataLossRisk")
    if risk != "none":
        errors.append(f"Lane {lane_name} rollback_disposition data_loss_risk expected 'none', got {risk}")
    steps = rb.get("steps")
    if not isinstance(steps, list) or not steps or not all(isinstance(s, str) and s for s in steps):
        errors.append(f"Lane {lane_name} rollback_disposition steps must be a non-empty list of strings")
    return errors


def _validate_lane(lane_name: str, lane: object, is_graphql: bool) -> list[str]:
    prefix = "GraphQL lane" if is_graphql else f"Lane {lane_name}"
    if not isinstance(lane, dict):
        return [f"{prefix} is not a dictionary"]
    errors: list[str] = []
    key_of = (lambda f: CAMEL_MAP[f]) if is_graphql else (lambda f: f)
    missing_fmt = (
        "GraphQL lane missing camelCase field '{k}'" if is_graphql else f"Lane {lane_name} missing required wire field '{{k}}'"
    )
    for field in REQUIRED_SNAKE_FIELDS:
        k = key_of(field)
        if k not in lane:
            errors.append(missing_fmt.format(k=k))
    for field, expected in (
        ("schema_version", "operator_readback_v1"),
        ("source_lane", lane_name),
        ("operator_message", CANONICAL_PREFLIGHT_MESSAGE),
    ):
        k = key_of(field)
        if lane.get(k) != expected:
            errors.append(f"{prefix} {k} mismatch: expected '{expected}', got '{lane.get(k)}'")
    nk = key_of("next_steps")
    if lane.get(nk) != CANONICAL_NEXT_STEPS:
        errors.append(f"{prefix} {nk} mismatch: expected {CANONICAL_NEXT_STEPS}, got {lane.get(nk)}")
    errors.extend(validate_rollback_disposition_shape(lane_name, lane.get(key_of("rollback_disposition"))))
    return errors


def validate_positive_fixture() -> list[str]:
    data, err = _load_json(POSITIVE_FIXTURE_PATH, "positive fixture")
    if err or data is None:
        return [err or f"Malformed JSON in {POSITIVE_FIXTURE_PATH}"]
    errors: list[str] = []
    if data.get("schema_version") != "operator_readback_v1":
        errors.append(f"Invalid schema_version in positive fixture: {data.get('schema_version')}")

    parity_lanes = data.get("parity_lanes")
    if not isinstance(parity_lanes, dict):
        return errors + ["Missing or invalid parity_lanes dictionary"]

    expected_lanes = {"run_report", "mcp", "release_receipt", "graphql"}
    actual_lanes = set(parity_lanes.keys())
    if actual_lanes != expected_lanes:
        errors.append(f"Parity lanes mismatch. Expected {expected_lanes}, got {actual_lanes}")

    for lane_name in ("run_report", "mcp", "release_receipt"):
        errors.extend(_validate_lane(lane_name, parity_lanes.get(lane_name), False))
    gql_lane = parity_lanes.get("graphql")
    errors.extend(_validate_lane("graphql", gql_lane, True))

    ref_lane = parity_lanes.get("run_report") or {}
    comparisons = [
        ("mcp", parity_lanes.get("mcp") or {}, False),
        ("release_receipt", parity_lanes.get("release_receipt") or {}, False),
        *( [("graphql", gql_lane, True)] if isinstance(gql_lane, dict) else [] ),
    ]
    for comp, target, is_gql in comparisons:
        for f in COMPARABLE_DECISION_FIELDS:
            tkey = CAMEL_MAP[f] if is_gql else f
            ref_val, target_val = ref_lane.get(f), target.get(tkey)
            if f == "rollback_disposition":
                ref_val, target_val = normalize_rollback_disposition(ref_val), normalize_rollback_disposition(target_val)
            if ref_val != target_val:
                label = f"'{f}' / '{tkey}'" if is_gql else f"'{f}'"
                errors.append(f"Value disparity between run_report and {comp} for field {label}: {ref_val!r} vs {target_val!r}")
    return errors


def evaluate_negative_fixture_semantics(data: dict) -> tuple[str, str | None, list[str]]:
    """Derives evaluation status and reason code directly from fixed timeline policy and actual key cardinalities (OPS-002)."""
    violation = data.get("contract_violation")
    if violation == "mutation_boundary_violation":
        call_site = data.get("simulated_call_site")
        if not isinstance(call_site, dict):
            return "error", None, ["Missing or invalid 'simulated_call_site' dictionary"]
        attempted, authorized = call_site.get("attempted_mutation"), call_site.get("authorized_mutations")
        errors = []
        if not isinstance(attempted, str) or not attempted:
            errors.append("simulated_call_site missing or invalid 'attempted_mutation'")
        if not isinstance(authorized, list):
            errors.append("simulated_call_site missing or invalid 'authorized_mutations' list")
        if errors:
            return "error", None, errors
        return ("rejected", "MUTATION_NOT_PERMITTED_IN_TIMELINE", []) if attempted not in authorized else ("passed", None, [])

    if violation == "missing_execution_identity":
        executions, failure = data.get("simulated_executions"), data.get("simulated_presenter_failure")
        if not isinstance(executions, list) or not executions:
            return "error", None, ["Missing or invalid 'simulated_executions' list"]
        if not isinstance(failure, dict):
            return "error", None, ["Missing or invalid 'simulated_presenter_failure' dictionary"]
        keyed_by = failure.get("keyed_by")
        if keyed_by != "stageID:agentID":
            return "error", None, [f"simulated_presenter_failure keyed_by expected 'stageID:agentID', got {keyed_by!r}"]
        compound_keys, lossy_keys = set(), set()
        for e in executions:
            stage_exec = e.get("stageExecutionID") or e.get("stage_id") or "unknown_stage"
            agent_id = e.get("agentID") or e.get("agent_id") or "unknown_agent"
            exec_id = e.get("id") or e.get("agentExecutionID") or agent_id
            attempt = e.get("attempt") or e.get("attempt_number") or 1
            compound_keys.add((stage_exec, exec_id, attempt))
            lossy_keys.add((e.get("stageID") or e.get("stage_id") or "stage", agent_id))
        if len(compound_keys) > len(lossy_keys) or (keyed_by == "stageID:agentID" and len(compound_keys) > 1):
            return "rejected", "COMPOUND_EXECUTION_KEY_REQUIRED", []
        return "passed", None, []

    return "error", None, [f"Unrecognized contract_violation: {violation}"]


def validate_negative_fixture_dict(data: dict, path_name: str, expected_violation: str) -> list[str]:
    errors: list[str] = []
    if not data.get("scenario") or not isinstance(data.get("scenario"), str):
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
    for field, derived in (("status", derived_status), ("reason_code", derived_reason)):
        if expected_eval.get(field) != derived:
            errors.append(
                f"{path_name} evaluated {field} mismatch: scenario derived {derived!r}, "
                f"expected_evaluation declares {expected_eval.get(field)!r}"
            )
    return errors


def validate_negative_fixtures() -> list[str]:
    errors: list[str] = []
    for path, violation in (
        (NEGATIVE_MUTATION_PATH, "mutation_boundary_violation"),
        (NEGATIVE_IDENTITY_PATH, "missing_execution_identity"),
    ):
        data, err = _load_json(path, "negative fixture")
        if err or data is None:
            errors.append(err or f"Malformed JSON in {path}")
        else:
            errors.extend(validate_negative_fixture_dict(data, path.name, violation))
    return errors


def validate_hold_conditions_list(hold_conditions: list) -> list[str]:
    if not isinstance(hold_conditions, list):
        return ["Sidecar rollout contract 'hold_conditions' must be a list"]
    errors: list[str] = []
    if len(hold_conditions) != len(set(hold_conditions)):
        seen, duplicates = set(), set()
        for hc in hold_conditions:
            (duplicates if hc in seen else seen).add(hc)
        errors.append(f"Sidecar rollout contract hold_conditions contains duplicates: {sorted(duplicates)}")
    if len(hold_conditions) != len(CANONICAL_HOLD_CONDITIONS):
        errors.append(
            f"Sidecar rollout contract expected exactly {len(CANONICAL_HOLD_CONDITIONS)} hold conditions, "
            f"got {len(hold_conditions)}"
        )
    missing = set(CANONICAL_HOLD_CONDITIONS) - set(hold_conditions)
    if missing:
        errors.append(f"Sidecar rollout contract hold_conditions missing required conditions: {sorted(missing)}")
    unexpected = set(hold_conditions) - set(CANONICAL_HOLD_CONDITIONS)
    if unexpected:
        errors.append(f"Sidecar rollout contract hold_conditions contains unexpected conditions: {sorted(unexpected)}")
    return errors


def validate_sidecar_contract() -> list[str]:
    data, err = _load_json(SIDECAR_CONTRACT_PATH, "rollout contract sidecar")
    return [err] if err or data is None else validate_hold_conditions_list(data.get("hold_conditions"))


def test_hold_conditions_validator() -> list[str]:
    """Self-test verifying that hold_conditions validator catches deletions and duplicate substitutions (P2-02)."""
    errs: list[str] = []
    if (res := validate_hold_conditions_list(list(CANONICAL_HOLD_CONDITIONS))):
        errs.append(f"Self-test: canonical hold conditions failed validation: {res}")
    if not any("missing required conditions" in e and CANONICAL_HOLD_CONDITIONS[4] in e for e in validate_hold_conditions_list(list(CANONICAL_HOLD_CONDITIONS[:4]))):
        errs.append("Self-test: deleting condition 5 was not detected with missing report")
    substituted = list(CANONICAL_HOLD_CONDITIONS)
    substituted[3] = substituted[0]
    sub_errs = validate_hold_conditions_list(substituted)
    if not any("contains duplicates" in e for e in sub_errs):
        errs.append("Self-test: duplicate substitution did not report duplicate error")
    if not any("missing required conditions" in e and CANONICAL_HOLD_CONDITIONS[3] in e for e in sub_errs):
        errs.append("Self-test: duplicate substitution did not report missing condition 4")
    return errs


def test_negative_fixtures_evaluator() -> list[str]:
    """Self-test verifying executable evaluation of negative fixtures and failure detection (OPS-001)."""
    cases = (
        (NEGATIVE_MUTATION_PATH, "test-mut", "mutation_boundary_violation", lambda d: d["simulated_call_site"].__setitem__("attempted_mutation", "approveApproval"), "evaluated status mismatch", "authorized mutation in negative fixture was not detected as status mismatch", "mutation fixture"),
        (NEGATIVE_MUTATION_PATH, "test-mut", "mutation_boundary_violation", lambda d: d["expected_evaluation"].__setitem__("reason_code", "ARBITRARY_WRONG_REASON"), "evaluated reason_code mismatch", "tampered reason_code in negative fixture was not detected", "reason code tamper"),
        (NEGATIVE_IDENTITY_PATH, "test-ident", "missing_execution_identity", lambda d: d.__setitem__("simulated_executions", [d["simulated_executions"][0]]), "evaluated status mismatch", "non-collapsing execution in identity fixture was not detected", "identity fixture"),
    )
    test_errors: list[str] = []
    for path, name, violation, mutate, expected_token, fail_msg, setup_label in cases:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            mutate(data)
            if not any(expected_token in e for e in validate_negative_fixture_dict(data, name, violation)):
                test_errors.append(f"Self-test: {fail_msg}")
        except Exception as exc:
            test_errors.append(f"Self-test: {setup_label} setup failed: {exc}")
    return test_errors


def main() -> int:
    all_errors: list[str] = []
    for check in (
        test_hold_conditions_validator, test_negative_fixtures_evaluator,
        validate_positive_fixture, validate_negative_fixtures, validate_sidecar_contract,
    ):
        all_errors.extend(check())
    if all_errors:
        print(f"FAIL: {len(all_errors)} validation errors detected in P103 documentary fixtures:", file=sys.stderr)
        for err in all_errors:
            print(f"  • {err}", file=sys.stderr)
        return 1
    print("PASS: P103 documentary fixtures and rollout contract validated successfully.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
