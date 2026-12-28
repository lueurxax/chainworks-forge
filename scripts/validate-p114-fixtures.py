#!/usr/bin/env python3
"""Check P114 declaration and synthetic readback parity; no runtime proof is inferred."""

from __future__ import annotations

import argparse
import copy
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
DECLARATION = "control-plane/contracts/rollout/p114-rollout-contract.json"
READBACK = "control-plane/contracts/rollout/operator-readback/p114-full-surface.fixture.json"
NEGATIVE = "control-plane/contracts/rollout/negative/p114-unproven-recovery.json"
CORE_FIELDS = (
    "schema_version", "status", "backend_decision", "failure_reasons", "waiver_state",
    "waiver_expires_at", "enforcement_mode", "enforcement_mode_reason", "hold_conditions",
    "rollback_disposition", "source_lane", "enabled_state", "disabled_reason_code", "action_id",
    "operator_message", "projection_integrity", "cutover_policy_revision", "diagnostic_redaction", "next_steps",
)
FLAT_FIELDS = {
    "rollout_contract_status": "status",
    "rollout_contract_decision": "backend_decision",
    **{f"rollout_contract_{field}": field for field in CORE_FIELDS
       if field not in {"schema_version", "status", "backend_decision"}},
}
LANES = {"run_report", "mcp", "release_receipt", "graphql"}


def normalize(value):
    if isinstance(value, dict):
        return {re.sub(r"(?<!^)(?=[A-Z])", "_", key).lower(): normalize(item)
                for key, item in value.items()}
    if isinstance(value, list):
        return [normalize(item) for item in value]
    return value


def fixture_issues(declaration: dict, fixture: dict) -> list[str]:
    issues = []
    if set(declaration.get("gate_aliases", [])) != {"proposal-114", "p114"}:
        issues.append("P114 declaration must register both gate aliases")
    if set(declaration.get("readback_lanes", [])) != LANES:
        issues.append("P114 declaration must name all four readback lanes")
    if set(declaration.get("readback_fields", [])) != set(FLAT_FIELDS):
        issues.append("P114 declaration flattened readback fields differ from operator_readback_v1")
    if set(declaration.get("operator_report_fields", [])) != set(FLAT_FIELDS):
        issues.append("P114 declaration operator report fields differ from readback fields")
    if declaration.get("readback_fixture") != READBACK:
        issues.append("P114 declaration points to another readback fixture")
    if fixture.get("fixture_kind") != "prospective_design_expectation":
        issues.append("synthetic fixture must retain its prospective evidence classification")
    if fixture.get("schema_version") != "operator_readback_v1":
        issues.append("readback schema_version must be operator_readback_v1")
    if fixture.get("status") != "fail" or fixture.get("backend_decision") != "hold":
        issues.append("synthetic fixture must retain HOLD while live acceptance is unproven")
    if fixture.get("hold_conditions") != declaration.get("hold_conditions"):
        issues.append("readback hold conditions differ from declaration")
    if fixture.get("rollback_disposition") != declaration.get("rollback_disposition"):
        issues.append("readback rollback disposition differs from declaration")
    pending = {"p114_behavioral_gate_or_trial_evidence_missing", "p114_stock_writer_restore_unproven"}
    if not pending.issubset(set(fixture.get("failure_reasons", []))):
        issues.append("synthetic fixture lost its unproven trial/stock-writer holds")
    lanes = fixture.get("parity_lanes", {})
    if not isinstance(lanes, dict) or set(lanes) != LANES:
        issues.append("readback fixture must contain exactly four parity lanes")
        return issues
    for name, lane in [("root", fixture), *lanes.items()]:
        if not isinstance(lane, dict):
            issues.append(f"{name} readback is not an object")
            continue
        lane = normalize(lane)
        for field in CORE_FIELDS:
            if field not in lane:
                issues.append(f"{name} is missing {field}")
            elif field != "source_lane" and lane[field] != fixture.get(field):
                issues.append(f"{name} decision parity mismatch: {field}")
        if lane.get("source_lane") != ("run_report" if name == "root" else name):
            issues.append(f"{name} source_lane mismatch")
        for flat, core in FLAT_FIELDS.items():
            if flat not in lane or lane[flat] != lane.get(core):
                issues.append(f"{name} flattened parity mismatch: {flat}")
    return issues


def declaration_issues(root: Path) -> list[str]:
    issues = []
    for relative, expected_code, expected_output in [
        (DECLARATION, 0, "PASS"),
        (NEGATIVE, 1, "FAIL: missing_hold_conditions: hold_conditions is required when applicability=required"),
    ]:
        result = subprocess.run(
            [sys.executable, str(root / "scripts/lint-rollout-contract"), str(root / relative)],
            cwd=root, capture_output=True, text=True, timeout=30,
        )
        if result.returncode != expected_code or result.stdout.strip() != expected_output or result.stderr:
            issues.append(f"unexpected canonical rollout validator result for {relative}")
    return issues


def self_test(declaration: dict, fixture: dict) -> None:
    assert not fixture_issues(declaration, fixture), "unmodified synthetic fixture must pass"
    for label, mutate in [
        ("missing lane", lambda value: value["parity_lanes"].pop("mcp")),
        ("source lane mismatch", lambda value: value["parity_lanes"]["mcp"].update(source_lane="run_report")),
        ("lane decision drift", lambda value: value["parity_lanes"]["graphql"].update(backendDecision="release")),
        ("flattened decision drift", lambda value: value["parity_lanes"]["mcp"].update(rollout_contract_decision="release")),
        ("missing flattened field", lambda value: value["parity_lanes"]["graphql"].pop("rolloutContractNextSteps")),
        ("claimed live acceptance", lambda value: value.update(fixture_kind="live_acceptance")),
    ]:
        candidate = copy.deepcopy(fixture)
        mutate(candidate)
        assert fixture_issues(declaration, candidate), label


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    declaration = json.loads((ROOT / DECLARATION).read_bytes())
    fixture = json.loads((ROOT / READBACK).read_bytes())
    if args.self_test:
        self_test(declaration, fixture)
    issues = declaration_issues(ROOT) + fixture_issues(declaration, fixture)
    if issues:
        for issue in issues:
            print(f"FAIL: {issue}", file=sys.stderr)
        return 1
    print("P114 synthetic declaration/readback parity passed; runtime and live trial proof are separate.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
