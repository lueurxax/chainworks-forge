#!/usr/bin/env python3
"""Strict P081 boundary-policy canary validator.

Accepts only the documented `boundary_policy_canaries_v1` subset without a YAML
dependency and fails closed on duplicate keys, unknown fields, malformed items,
missing matrix rows, and report drift.
"""
from __future__ import annotations

import argparse
import json
import pathlib
import tempfile
from dataclasses import dataclass

TOP_LEVEL_KEYS = {"schema_version", "proposal_id", "matrix_id", "generated_from", "canaries"}
CANARY_KEYS = {"row_id", "test_id", "expected_decision"}
EXPECTED_DECISIONS = {"allow", "allow_redacted", "deny"}


@dataclass(frozen=True)
class Canary:
    row_id: str
    test_id: str
    expected_decision: str


def _require(cond: bool, message: str) -> None:
    if not cond:
        raise ValueError(message)


def parse_scalar(line: str) -> tuple[str, str]:
    _require(":" in line, f"expected key: value line, got {line!r}")
    key, value = (part.strip() for part in line.split(":", 1))
    _require(bool(key), f"expected non-empty key and value, got {line!r}")
    return key, value.strip('"').strip("'")


def parse_canaries(path: pathlib.Path) -> tuple[dict[str, str], list[Canary]]:
    top: dict[str, str] = {}
    canaries: list[dict[str, str]] = []
    current: dict[str, str] | None = None
    seen_top: set[str] = set()

    for line_no, raw in enumerate(path.read_text().splitlines(), start=1):
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        if raw.startswith(("  - ", "    ")):
            if raw.startswith("  - "):
                if current is not None:
                    canaries.append(current)
                current = {}
            else:
                _require(current is not None, f"{path}:{line_no}: canary field before list item")
            key, value = parse_scalar(raw[4:])
            _require(key in CANARY_KEYS, f"{path}:{line_no}: unknown canary field {key!r}")
            _require(key not in current, f"{path}:{line_no}: duplicate canary field {key!r}")
            current[key] = value
            continue
        _require(not raw.startswith(" "), f"{path}:{line_no}: unsupported indentation")

        if current is not None:
            canaries.append(current)
            current = None
        key, value = parse_scalar(raw)
        _require(key in TOP_LEVEL_KEYS, f"{path}:{line_no}: unknown top-level field {key!r}")
        _require(key not in seen_top, f"{path}:{line_no}: duplicate top-level field {key!r}")
        seen_top.add(key)
        if key == "canaries":
            _require(value in ("", "[]"), f"{path}:{line_no}: canaries must be a list, not scalar {value!r}")
        else:
            top[key] = value

    if current is not None:
        canaries.append(current)

    parsed: list[Canary] = []
    for index, item in enumerate(canaries, start=1):
        _require(not (missing := CANARY_KEYS - item.keys()), f"{path}: canary #{index} missing fields {sorted(missing)}")
        _require(not (extra := item.keys() - CANARY_KEYS), f"{path}: canary #{index} has unknown fields {sorted(extra)}")
        _require(
            item["expected_decision"] in EXPECTED_DECISIONS,
            f"{path}: canary #{index} has invalid expected_decision {item['expected_decision']!r}",
        )
        parsed.append(Canary(row_id=item["row_id"], test_id=item["test_id"], expected_decision=item["expected_decision"]))
    return top, parsed


def validate(root: pathlib.Path, canary_path: pathlib.Path, matrix_path: pathlib.Path, report_path: pathlib.Path) -> None:
    top, canaries = parse_canaries(canary_path)
    matrix, report = json.loads(matrix_path.read_text()), json.loads(report_path.read_text())
    for actual, expected, msg in (
        (top.get("schema_version"), "boundary_policy_canaries_v1", "P081: canary schema_version mismatch"),
        (top.get("proposal_id"), "proposal-081", "P081: canary proposal_id mismatch"),
        (top.get("matrix_id"), matrix.get("matrix_id"), "P081: canary matrix_id does not match boundary matrix"),
        (report.get("schema_version"), "boundary_policy_shadow_coverage_report_v1", "P081: shadow coverage report schema_version mismatch"),
        (report.get("matrix_id"), matrix.get("matrix_id"), "P081: shadow coverage matrix_id mismatch"),
    ):
        _require(actual == expected, msg)

    matrix_ids = {row["row_id"] for row in matrix.get("rows") or []}
    canary_ids = [c.row_id for c in canaries]
    _require(not (dup := sorted({rid for rid in canary_ids if canary_ids.count(rid) > 1})), f"P081: duplicate canary row ids: {dup}")
    _require(not (missing := sorted(matrix_ids - set(canary_ids))), f"P081: canaries missing matrix rows: {missing}")
    _require(not (extra := sorted(set(canary_ids) - matrix_ids)), f"P081: canaries reference unknown matrix rows: {extra}")

    by_row = {c.row_id: c for c in canaries}
    report_rows = report.get("rows") or []
    report_ids = {row.get("row_id") for row in report_rows}
    _require(not (matrix_ids - report_ids), f"P081: shadow report missing matrix rows: {sorted(matrix_ids - report_ids)}")
    for row in report_rows:
        row_id = row.get("row_id")
        _require(row_id in by_row, f"P081: shadow report references non-canary row {row_id!r}")
        canary = by_row[row_id]
        _require(row.get("canary_covered") is True, f"P081: shadow row {row_id} must be canary_covered=true")
        _require(
            row.get("required_test_id") == canary.test_id,
            f"P081: shadow row {row_id} required_test_id {row.get('required_test_id')!r} does not match canary {canary.test_id!r}",
        )
        _require(int(row.get("shadow_disagreement_count") or 0) == 0, f"P081: shadow row {row_id} has disagreement")

    _require(any(c.expected_decision == "allow_redacted" for c in canaries), "P081: canaries must include allow_redacted observer proof")
    print(f"P081: structured canary validation passed for {len(canaries)} rows against {canary_path.relative_to(root)}")


def self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp)
        matrix, report, canary = root / "matrix.json", root / "report.json", root / "canaries.yaml"
        matrix.write_text(json.dumps({"matrix_id": "m", "rows": [{"row_id": "a"}, {"row_id": "b"}]}))
        report.write_text(json.dumps({
            "schema_version": "boundary_policy_shadow_coverage_report_v1", "matrix_id": "m",
            "rows": [
                {"row_id": "a", "canary_covered": True, "shadow_disagreement_count": 0, "required_test_id": "ta"},
                {"row_id": "b", "canary_covered": True, "shadow_disagreement_count": 0, "required_test_id": "tb"},
            ],
        }))
        canary.write_text(
            "schema_version: boundary_policy_canaries_v1\nproposal_id: proposal-081\n"
            "matrix_id: m\ngenerated_from: matrix.json\ncanaries:\n"
            "  - row_id: a\n    test_id: ta\n    expected_decision: allow\n"
            "  - row_id: b\n    test_id: tb\n    expected_decision: allow_redacted\n"
        )
        validate(root, canary, matrix, report)
        canary.write_text(canary.read_text().replace("    test_id: tb", "    unknown: tb"))
        try:
            validate(root, canary, matrix, report)
        except ValueError as exc:
            if "unknown canary field" not in str(exc):
                raise
        else:
            raise AssertionError("self-test expected unknown field failure")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=pathlib.Path, required=True)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    root = args.root
    validate(
        root,
        root / "docs/evidence/boundary-policy-shadow-coverage/boundary-policy-canaries.yaml",
        root / "docs/reference/boundary-first-api-auth-contract.json",
        root / "docs/evidence/boundary-policy-shadow-coverage/report.json",
    )


if __name__ == "__main__":
    main()
