#!/usr/bin/env python3
"""Fail-closed static gate for P031 thin GraphQL-only UI coverage."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
import unittest
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable

INVENTORY_PATH = Path("docs/reference/p031-thin-ui-inventory.json")
WRITE_PATH_GUIDE_PATH = Path("docs/reference/p031-operator-write-path-guide.json")
PHASE0_MANIFEST_PATH = Path("docs/reference/p031-phase-0-artifact-manifest.json")
REQUIRED_SCHEMA_VERSION = "p031-thin-ui-inventory-v1"
REQUIRED_WRITE_PATH_GUIDE_SCHEMA_VERSION = "p031-operator-write-path-guide-v1"
REQUIRED_PHASE0_MANIFEST_SCHEMA_VERSION = "p031-phase-0-artifact-manifest-v1"
GRAPHQL_DOCUMENT_GLOBS = ("**/*.graphql", "**/*.gql")
EXCLUDED_REPO_FILE_PREFIXES = (
    ".build/", ".chainworks/", ".git/", ".swiftpm/",
    "chainworks/", "control-plane/target/", "reports/", "tmp/",
)

REQUIRED_TOP_LEVEL_KEYS = {
    "schema_version", "governed_swift_files", "governed_graphql_documents",
    "embedded_graphql_documents", "generated_graphql_outputs",
    "degraded_fail_closed_files", "explicit_exclusions", "forbidden_pattern_groups",
}
REQUIRED_MANIFEST_ENTRY_IDS = {
    "governing_contract", "p043_reconciliation_evidence", "p031_gate_evidence",
    "ui_inventory", "schema_decision_record", "operator_write_path_guide",
    "degraded_state_evidence", "freshness_baseline", "report_payload_priority_decision",
    "ux_accessibility_signoff", "dogfood_signoff_template", "p041_parity_evidence",
}

P041_RUNTIME_ROW_PATH = Path("control-plane/target/parity/publication/current/p031-phase-0-manifest-row.json")
P041_RUNTIME_DETAIL_PATH = Path("control-plane/target/parity/publication/current/p031-p041-parity-evidence.json")
P041_ROW_SCHEMA_VERSION = "p031-phase-0-runtime-manifest-row.v1"
P041_DETAIL_SCHEMA_VERSION = "p031-p041-parity-evidence.v1"
P041_READY_STATUS = "ready_same_tree_verified"

EVIDENCE_BLOCKING_STATUSES = {"blocked", "deferred", "failed", "missing", "not_ready", "pending", "waiver_pending"}
PHASE0_MANIFEST_READY_STATUS = "ready"

REQUIRED_FORBIDDEN_GROUPS = {
    "mcp", "graphql_mutations", "local_write_fallback",
    "command_plumbing", "raw_truth_probing", "removed_write_controls",
}
REQUIRED_WRITE_PATH_ROW_KEYS = {
    "removed_control_id", "removed_control_label", "external_workflow_kind",
    "external_workflow_name_or_tool", "required_identifiers", "minimum_parameter_shape",
    "unavailable_reason", "expected_success_output", "follow_up_id",
    "operator_notes", "validation_status",
}
ALLOWED_EXTERNAL_WORKFLOW_KINDS = {
    "mcp_terminal", "cli", "automation", "non_p031_ui", "temporarily_unavailable",
}
ALLOWED_VALIDATION_STATUSES = {
    "validated", "pending", "not_validated", "unvalidated", "failed", "invalid",
}
REMOVED_WRITE_CONTROL_IDS = [
    "ideas.create", "runs.start", "runs.cancel", "stages.retry", "approvals.resolve",
    "steward.run_analysis", "session.reset", "session.resume", "runs.clone",
    "runs.compare", "experiments.launch", "runtime.health", "agents.reset",
]
REQUIRED_IDENTIFIERS_BY_CONTROL = {
    **{
        cid: {"run_id"}
        for cid in (
            "runs.cancel", "steward.run_analysis", "session.reset", "session.resume",
            "runs.clone", "runs.compare", "experiments.launch", "runtime.health", "agents.reset",
        )
    },
    "runs.start": {"idea_id"},
    "stages.retry": {"run_id", "stage_id"},
    "approvals.resolve": {"approval_id", "run_id", "stage_id"},
}
INITIAL_GOVERNED_SURFACES = [
    f"Chainworks Forge/Views/{name}.swift"
    for name in (
        "RunsHomeView", "RunDetailPanel", "StageDetailView", "ApprovalGateView",
        "ArtifactInspectorView", "RunArtifactHierarchyView", "RunReportView",
        "BlockedRunRecoveryView", "RecoverySheet", "RunComparisonView",
        "WorkflowInspectorView", "WorkflowMapView", "DaemonLifecycleSurface",
    )
]

DEFAULT_FORBIDDEN_PATTERNS = {
    "mcp": [
        r"\bMCPCommandClient\b", r"\bMCPPolicyRuntime\b", r"\bMCPTransport\b",
        r"\bMCPTool\b", r"\bimport\s+\w*MCP\w*\b",
    ],
    "graphql_mutations": [
        r"(?m)^\s*mutation\b", r"\bmutation\s+[A-Za-z_][A-Za-z0-9_]*",
        r"\bGraphQLMutation\b", r"\.mutate\s*\(", r"\.perform\s*\(\s*mutation\s*:",
        r"\bMutation[A-Za-z0-9_]*SelectionSet\b",
    ],
    "local_write_fallback": [
        r"\bExecutionService\b", r"\bRecoveryCoordinator\b", r"\bRunPlanCompiler\b",
        r"\bSwiftData\b", r"\b@Query\b", r"\bModelContext\b", r"\bresolveApproval\b",
        r"\bstartRun\b", r"\bcancelRun\b", r"\bretryStage\b", r"\bresetSession\b",
        r"\bresumeRun\b", r"\bcloneRun\b", r"\bcompareRuns\b", r"\blaunchExperiment\b",
        r"\bruntimeHealth\b", r"\bagentReset\b", r"\bresetAgent\b",
    ],
    "command_plumbing": [
        r"\bActionInvocationIdentity\b", r"\bclient_command_id\b",
        r"\bCommandReceipt\b", r"\bCommandHandler\b", r"\bCommandLegality\b",
    ],
    "raw_truth_probing": [
        r"\bcontentsOfDirectory\b", r"\bString\s*\(\s*contentsOf\s*:",
        r"\bRunPlanFile\b", r"\brawArtifact",
    ],
    "removed_write_controls": [
        r"\bideas\.create\b", r"\bruns\.start\b", r"\bruns\.cancel\b",
        r"\bstages\.retry\b", r"\bapprovals\.resolve\b", r"\bsteward\.run_analysis\b",
        r"\bsession\.reset\b", r"\bsession\.resume\b", r"\bruns\.clone\b",
        r"\bruns\.compare\b", r"\bexperiments\.launch\b", r"\bruntime\.health\b",
        r"\bagents\.reset\b", r"\bagent\.reset\b", r"\bruntime-health\b",
        r"\bagent-reset\b", r"\breset-session\b", r"\bresume-session\b",
        r"(?mi)^\s*(query|subscription)\s+[A-Za-z0-9_]*(CreateIdea|StartRun|CancelRun|RetryStage|ResolveApproval|RunSteward|ResetSession|ResumeRun|CloneRun|CompareRun|LaunchExperiment|RuntimeHealth|AgentReset|ResetAgent|CommandReceipt|ClientCommandID)[A-Za-z0-9_]*\b",
        r"Button\s*\(\s*\"Approve\"", r"Button\s*\(\s*\"Reject\"",
        r"Button\s*\(\s*\"Start Run\"", r"Button\s*\(\s*\"Cancel Run\"",
        r"Button\s*\(\s*\"Retry Stage\"",
    ],
}


@dataclass(frozen=True)
class GateResult:
    errors: list[str]

    @property
    def ok(self) -> bool:
        return not self.errors


def normalize_path(value: str) -> str:
    return value.strip().lstrip("./")


def normalize_identifier(value: str) -> str:
    return value.strip().lower().replace("-", "_").replace(" ", "_").replace(".", "_")


NORMALIZED_REQUIRED_IDENTIFIERS_BY_CONTROL = {
    normalize_identifier(cid): ids for cid, ids in REQUIRED_IDENTIFIERS_BY_CONTROL.items()
}


def non_empty_string(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip())


def entry_path(entry: Any) -> str | None:
    if isinstance(entry, str):
        return normalize_path(entry)
    if isinstance(entry, dict) and isinstance(entry.get("path"), str):
        return normalize_path(entry["path"])
    return None


def _load_json_object(path: Path, missing_msg: str, label: str) -> tuple[dict[str, Any] | None, str | None]:
    if not path.is_file():
        return None, missing_msg
    try:
        data = json.loads(path.read_text())
    except json.JSONDecodeError as exc:
        return None, f"proposal-031: {label} is not valid JSON: {exc}"
    if not isinstance(data, dict):
        return None, f"proposal-031: {label} must be a JSON object"
    return data, None


def collect_paths(entries: Any, key: str, errors: list[str]) -> set[str]:
    if not isinstance(entries, list):
        errors.append(f"inventory key {key} must be an array")
        return set()
    paths: set[str] = set()
    for index, entry in enumerate(entries):
        path = entry_path(entry)
        if not path:
            errors.append(f"inventory key {key}[{index}] must be a string or object with path")
        elif Path(path).is_absolute() or ".." in Path(path).parts:
            errors.append(f"inventory key {key}[{index}] must be a repo-relative path: {path}")
        else:
            paths.add(path)
    return paths


def validate_degraded_fail_closed_entries(entries: Any, errors: list[str]) -> None:
    if not isinstance(entries, list):
        return
    contract_flags = (
        ("degraded_state_only", True),
        ("control_plane_truth_only", True),
        ("restores_local_orchestration", False),
        ("restores_local_writes", False),
    )
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"degraded_fail_closed_files[{index}] must be an object with a fail-closed contract")
            continue
        for field, expected in contract_flags:
            if entry.get(field) is not expected:
                errors.append(f"degraded_fail_closed_files[{index}] must set {field} to {str(expected).lower()}")


def validate_explicit_exclusion_entries(entries: Any, errors: list[str]) -> None:
    if not isinstance(entries, list):
        return
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"explicit_exclusions[{index}] must be an object with path and reason")
        elif not non_empty_string(entry.get("reason")):
            errors.append(f"explicit_exclusions[{index}] must include a non-empty reason")


def paths_overlap(left: str, right: str) -> bool:
    return (
        left == right
        or left.startswith(f"{right.rstrip('/')}/")
        or right.startswith(f"{left.rstrip('/')}/")
    )


def validate_category_overlap(named_sets: dict[str, set[str]], errors: list[str]) -> None:
    seen: list[tuple[str, str]] = []
    for category, paths in named_sets.items():
        for path in sorted(paths):
            overlapped = next(((sp, sc) for sp, sc in seen if paths_overlap(path, sp)), None)
            if overlapped:
                seen_path, seen_category = overlapped
                errors.append(f"inventory path {path} overlaps {seen_path} in both {seen_category} and {category}")
            else:
                seen.append((path, category))


def collect_group_ids(entries: Any, errors: list[str]) -> set[str]:
    if not isinstance(entries, list):
        errors.append("inventory key forbidden_pattern_groups must be an array")
        return set()
    group_ids: set[str] = set()
    for index, entry in enumerate(entries):
        group_id = entry if isinstance(entry, str) else (entry.get("id") or entry.get("name") if isinstance(entry, dict) else None)
        if not isinstance(group_id, str) or not group_id:
            errors.append(f"forbidden_pattern_groups[{index}] must name a group id")
            continue
        group_ids.add(group_id)
    return group_ids


def extra_patterns_by_group(entries: Any) -> dict[str, list[str]]:
    extra: dict[str, list[str]] = {}
    if not isinstance(entries, list):
        return extra
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        group_id = entry.get("id") or entry.get("name")
        patterns = entry.get("patterns")
        if isinstance(group_id, str) and isinstance(patterns, list):
            extra[group_id] = [pattern for pattern in patterns if isinstance(pattern, str)]
    return extra


def allowed_static_guard_matches(entries: Any, errors: list[str]) -> list[dict[str, str]]:
    if entries is None:
        return []
    if not isinstance(entries, list):
        errors.append("inventory key allowed_static_guard_matches must be an array when present")
        return []
    allowed: list[dict[str, str]] = []
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"allowed_static_guard_matches[{index}] must be an object")
            continue
        path, group_id, line_contains, reason = (
            entry.get("path"), entry.get("group_id"), entry.get("line_contains"), entry.get("reason")
        )
        if not all(non_empty_string(v) for v in (path, group_id, line_contains, reason)):
            errors.append(f"allowed_static_guard_matches[{index}] must include path, group_id, line_contains, and reason")
            continue
        allowed.append({"path": normalize_path(path), "group_id": group_id.strip(), "line_contains": line_contains.strip()})
    return allowed


def is_allowed_static_match(
    rel_path: str, group_id: str, line_text: str, allowed_matches: list[dict[str, str]]
) -> bool:
    return any(
        rel_path == e["path"] and group_id == e["group_id"] and e["line_contains"] in line_text
        for e in allowed_matches
    )


def validate_embedded_graphql_documents(
    entries: Any, governed_paths: set[str], repo_root: Path, errors: list[str]
) -> set[str]:
    if not isinstance(entries, list):
        errors.append("inventory key embedded_graphql_documents must be an array")
        return set()
    paths: set[str] = set()
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"embedded_graphql_documents[{index}] must be an object")
            continue
        path = entry_path(entry)
        if not path:
            errors.append(f"embedded_graphql_documents[{index}] must include path")
            continue
        if path not in governed_paths:
            errors.append(f"embedded_graphql_documents[{index}] path must be governed by inventory: {path}")
        if not non_empty_string(entry.get("owner")):
            errors.append(f"embedded_graphql_documents[{index}] must include owner")
        operation_names = entry.get("operation_names")
        if not isinstance(operation_names, list) or not all(non_empty_string(item) for item in operation_names):
            errors.append(f"embedded_graphql_documents[{index}] operation_names must be an array of strings")
        paths.add(path)

    for rel_path in sorted(governed_paths):
        path = repo_root / rel_path
        if not path.is_file():
            continue
        try:
            text = path.read_text()
        except UnicodeDecodeError:
            continue
        if "P031GraphQLDocuments" in text and rel_path not in paths:
            errors.append(f"P031 embedded GraphQL documents are not inventoried: {rel_path}")
    return paths


def repo_files(repo_root: Path, glob: str) -> set[str]:
    files: set[str] = set()
    if glob in GRAPHQL_DOCUMENT_GLOBS:
        suffix = Path(glob).suffix
        excluded_dirs = tuple(prefix.rstrip("/") for prefix in EXCLUDED_REPO_FILE_PREFIXES)
        for dirpath, dirnames, filenames in os.walk(repo_root):
            rel_dir = normalize_path(Path(dirpath).relative_to(repo_root).as_posix())
            rel_dir = "" if rel_dir == "." else rel_dir
            dirnames[:] = [
                d for d in dirnames
                if not normalize_path(f"{rel_dir}/{d}".lstrip("/")).startswith(excluded_dirs) and d != "target"
            ]
            for filename in filenames:
                if not filename.endswith(suffix):
                    continue
                rel = normalize_path((Path(dirpath) / filename).relative_to(repo_root).as_posix())
                if not rel.startswith(EXCLUDED_REPO_FILE_PREFIXES) and "/target/" not in f"/{rel}/":
                    files.add(rel)
        return files

    for path in repo_root.glob(glob):
        if path.is_file():
            rel = normalize_path(path.relative_to(repo_root).as_posix())
            if not rel.startswith(EXCLUDED_REPO_FILE_PREFIXES) and "/target/" not in f"/{rel}/":
                files.add(rel)
    return files


def p031_owned_swift_files(repo_root: Path) -> set[str]:
    owned: set[str] = set()
    p031_symbol = re.compile(r"\bP031[A-Za-z0-9_]*\b")
    for rel_path in repo_files(repo_root, "Chainworks Forge/**/*.swift"):
        if Path(rel_path).name.lower().startswith("p031"):
            owned.add(rel_path)
            continue
        try:
            text = (repo_root / rel_path).read_text()
        except UnicodeDecodeError:
            continue
        if p031_symbol.search(text):
            owned.add(rel_path)
    return owned


def is_path_covered(repo_root: Path, rel_path: str, covered_paths: set[str]) -> bool:
    if rel_path in covered_paths:
        return True
    return any(
        (repo_root / covered).is_dir() and rel_path.startswith(f"{covered.rstrip('/')}/")
        for covered in covered_paths
    )


def scan_targets(repo_root: Path, rel_path: str) -> tuple[list[Path], str | None]:
    path = repo_root / rel_path
    if path.is_file():
        return [path], None
    if path.is_dir():
        return sorted(candidate for candidate in path.rglob("*") if candidate.is_file()), None
    return [], f"governed path does not exist: {rel_path}"


def scan_forbidden_patterns(
    repo_root: Path, paths: Iterable[str], inventory: dict[str, Any], errors: list[str]
) -> None:
    group_ids = collect_group_ids(inventory.get("forbidden_pattern_groups"), errors)
    extra_patterns = extra_patterns_by_group(inventory.get("forbidden_pattern_groups"))
    allowed_matches = allowed_static_guard_matches(inventory.get("allowed_static_guard_matches"), errors)
    patterns_by_group: dict[str, list[re.Pattern[str]]] = {}
    for group_id in sorted(group_ids):
        compiled: list[re.Pattern[str]] = []
        for raw_pattern in DEFAULT_FORBIDDEN_PATTERNS.get(group_id, []) + extra_patterns.get(group_id, []):
            try:
                compiled.append(re.compile(raw_pattern))
            except re.error as exc:
                errors.append(f"forbidden pattern {group_id}:{raw_pattern!r} is invalid: {exc}")
        patterns_by_group[group_id] = compiled

    for inventory_path in sorted(paths):
        targets, target_error = scan_targets(repo_root, inventory_path)
        if target_error:
            errors.append(target_error)
            continue
        for path in targets:
            rel_path = normalize_path(path.relative_to(repo_root).as_posix())
            try:
                text = path.read_text()
            except UnicodeDecodeError:
                errors.append(f"governed path is not UTF-8 text: {rel_path}")
                continue
            lines = text.splitlines()
            for group_id, patterns in patterns_by_group.items():
                for pattern in patterns:
                    match = pattern.search(text)
                    if match:
                        line_number = text.count("\n", 0, match.start()) + 1
                        line_text = lines[line_number - 1] if lines else ""
                        if not is_allowed_static_match(rel_path, group_id, line_text, allowed_matches):
                            errors.append(f"{rel_path}:{line_number}: forbidden P031 {group_id} pattern matched {pattern.pattern!r}")


def validate_inventory(repo_root: Path) -> GateResult:
    inventory, load_err = _load_json_object(
        repo_root / INVENTORY_PATH,
        "proposal-031: missing docs/reference/p031-thin-ui-inventory.json; "
        "P031 gate fails closed until the docs-owned inventory artifact exists",
        "inventory",
    )
    if load_err or inventory is None:
        return GateResult([load_err or "proposal-031: inventory must be a JSON object"])

    errors: list[str] = []
    missing_keys = sorted(REQUIRED_TOP_LEVEL_KEYS - set(inventory))
    if missing_keys:
        errors.append(f"inventory missing required keys: {', '.join(missing_keys)}")
    if inventory.get("schema_version") != REQUIRED_SCHEMA_VERSION:
        errors.append(f"inventory schema_version must be {REQUIRED_SCHEMA_VERSION!r}, got {inventory.get('schema_version')!r}")

    categories = {
        key: collect_paths(inventory.get(key, []), key, errors)
        for key in (
            "governed_swift_files", "governed_graphql_documents",
            "generated_graphql_outputs", "degraded_fail_closed_files", "explicit_exclusions",
        )
    }
    governed = categories["governed_swift_files"]
    graphql_docs = categories["governed_graphql_documents"]
    generated_graphql = categories["generated_graphql_outputs"]
    degraded = categories["degraded_fail_closed_files"]
    validate_degraded_fail_closed_entries(inventory.get("degraded_fail_closed_files", []), errors)
    validate_explicit_exclusion_entries(inventory.get("explicit_exclusions", []), errors)
    validate_category_overlap(categories, errors)
    covered = set().union(*categories.values())

    group_ids = collect_group_ids(inventory.get("forbidden_pattern_groups", []), errors)
    missing_groups = sorted(REQUIRED_FORBIDDEN_GROUPS - group_ids)
    if missing_groups:
        errors.append(f"inventory missing forbidden pattern groups: {', '.join(missing_groups)}")

    validate_embedded_graphql_documents(
        inventory.get("embedded_graphql_documents", []), governed | generated_graphql, repo_root, errors
    )

    for rel_path in INITIAL_GOVERNED_SURFACES:
        if (repo_root / rel_path).is_file() and rel_path not in governed:
            errors.append(f"initial P031 governed surface is not in governed_swift_files: {rel_path}")

    graphql_files = set().union(*(repo_files(repo_root, g) for g in GRAPHQL_DOCUMENT_GLOBS))
    for candidates, msg_prefix in (
        (repo_files(repo_root, "Chainworks Forge/Views/**/*.swift"), "Swift view lacks P031 inventory coverage"),
        (p031_owned_swift_files(repo_root), "P031-owned Swift file lacks inventory coverage"),
        (graphql_files, "GraphQL operation lacks P031 inventory coverage"),
    ):
        for rel_path in sorted(p for p in candidates if not is_path_covered(repo_root, p, covered)):
            errors.append(f"{msg_prefix}: {rel_path}")

    scan_forbidden_patterns(repo_root, governed | graphql_docs | generated_graphql | degraded, inventory, errors)
    return GateResult(errors)


def validate_write_path_guide(repo_root: Path) -> GateResult:
    guide, load_err = _load_json_object(
        repo_root / WRITE_PATH_GUIDE_PATH,
        "proposal-031: missing docs/reference/p031-operator-write-path-guide.json; "
        "P031 gate fails closed until the docs-owned operator write-path guide exists",
        "operator write-path guide",
    )
    if load_err or guide is None:
        return GateResult([load_err or "proposal-031: operator write-path guide must be a JSON object"])

    errors: list[str] = []
    if guide.get("schema_version") != REQUIRED_WRITE_PATH_GUIDE_SCHEMA_VERSION:
        errors.append(
            f"operator write-path guide schema_version must be "
            f"{REQUIRED_WRITE_PATH_GUIDE_SCHEMA_VERSION!r}, got {guide.get('schema_version')!r}"
        )
    rows = guide.get("rows")
    if not isinstance(rows, list):
        errors.append("operator write-path guide key rows must be an array")
        return GateResult(errors)

    seen_control_ids: dict[str, int] = {}
    for index, row in enumerate(rows):
        prefix = f"operator write-path guide rows[{index}]"
        if not isinstance(row, dict):
            errors.append(f"{prefix} must be an object")
            continue

        missing_keys = sorted(REQUIRED_WRITE_PATH_ROW_KEYS - set(row))
        if missing_keys:
            errors.append(f"{prefix} missing required keys: {', '.join(missing_keys)}")

        raw_control_id = row.get("removed_control_id")
        if not non_empty_string(raw_control_id):
            errors.append(f"{prefix} removed_control_id must be non-empty")
            continue
        control_id = normalize_identifier(raw_control_id)
        if control_id in seen_control_ids:
            errors.append(
                f"operator write-path guide duplicate removed_control_id "
                f"{raw_control_id!r} at rows[{index}] and rows[{seen_control_ids[control_id]}]"
            )
        seen_control_ids[control_id] = index

        if not non_empty_string(row.get("removed_control_label")):
            errors.append(f"{prefix} removed_control_label must be non-empty")

        workflow_kind = row.get("external_workflow_kind")
        norm_kind = normalize_identifier(workflow_kind) if isinstance(workflow_kind, str) else ""
        if norm_kind not in ALLOWED_EXTERNAL_WORKFLOW_KINDS:
            errors.append(f"{prefix} external_workflow_kind must be one of {', '.join(sorted(ALLOWED_EXTERNAL_WORKFLOW_KINDS))}")

        identifiers = row.get("required_identifiers")
        if not isinstance(identifiers, list) or not all(non_empty_string(item) for item in identifiers):
            errors.append(f"{prefix} required_identifiers must be an array of strings")
            norm_ids: set[str] = set()
        else:
            norm_ids = {normalize_identifier(item) for item in identifiers}
            if not norm_ids:
                errors.append(f"{prefix} required_identifiers must not be empty")

        required_for_control = NORMALIZED_REQUIRED_IDENTIFIERS_BY_CONTROL.get(control_id)
        if required_for_control:
            missing_ids = sorted(
                normalize_identifier(item) for item in required_for_control if normalize_identifier(item) not in norm_ids
            )
            if missing_ids:
                errors.append(f"{prefix} for {raw_control_id} missing required identifiers: {', '.join(missing_ids)}")

        val_status = row.get("validation_status")
        if (normalize_identifier(val_status) if isinstance(val_status, str) else "") not in ALLOWED_VALIDATION_STATUSES:
            errors.append(f"{prefix} validation_status must be one of {', '.join(sorted(ALLOWED_VALIDATION_STATUSES))}")

        has_param = non_empty_string(row.get("minimum_parameter_shape"))
        has_unavail = non_empty_string(row.get("unavailable_reason"))
        has_output = non_empty_string(row.get("expected_success_output"))
        has_followup = non_empty_string(row.get("follow_up_id"))
        if not has_param and not has_unavail:
            errors.append(f"{prefix} must include minimum_parameter_shape or unavailable_reason")
        if not has_output and not has_followup:
            errors.append(f"{prefix} must include expected_success_output or follow_up_id")

        if norm_kind == "temporarily_unavailable":
            if not has_unavail or not has_followup:
                errors.append(f"{prefix} temporarily_unavailable rows must include unavailable_reason and follow_up_id")
        elif norm_kind in ALLOWED_EXTERNAL_WORKFLOW_KINDS:
            if not non_empty_string(row.get("external_workflow_name_or_tool")):
                errors.append(f"{prefix} external_workflow_name_or_tool must be non-empty for available external workflows")
            if not has_output:
                errors.append(f"{prefix} expected_success_output must be non-empty for available external workflows")

    required_control_ids = {normalize_identifier(item) for item in REMOVED_WRITE_CONTROL_IDS}
    present_control_ids = set(seen_control_ids)
    missing_controls = [cid for cid in REMOVED_WRITE_CONTROL_IDS if normalize_identifier(cid) not in present_control_ids]
    if missing_controls:
        errors.append(f"operator write-path guide missing removed-control coverage: {', '.join(missing_controls)}")
    unknown_controls = sorted(present_control_ids - required_control_ids)
    if unknown_controls:
        errors.append(f"operator write-path guide contains unknown removed_control_id values: {', '.join(unknown_controls)}")
    return GateResult(errors)


def evidence_status(path: Path) -> str | None:
    if not path.is_file():
        return None
    try:
        for line in path.read_text().splitlines()[:20]:
            if line.startswith("Status:"):
                return line.split(":", 1)[1].strip().lower()
    except UnicodeDecodeError:
        return None
    return None


def validate_phase0_manifest(repo_root: Path) -> GateResult:
    manifest, load_err = _load_json_object(
        repo_root / PHASE0_MANIFEST_PATH,
        "proposal-031: missing docs/reference/p031-phase-0-artifact-manifest.json; "
        "P031 gate fails closed until Phase 0 artifacts are inventoried",
        "Phase 0 manifest",
    )
    if load_err or manifest is None:
        return GateResult([load_err or "proposal-031: Phase 0 manifest must be a JSON object"])

    errors: list[str] = []
    if manifest.get("schema_version") != REQUIRED_PHASE0_MANIFEST_SCHEMA_VERSION:
        errors.append(
            f"Phase 0 manifest schema_version must be "
            f"{REQUIRED_PHASE0_MANIFEST_SCHEMA_VERSION!r}, got {manifest.get('schema_version')!r}"
        )
    entries = manifest.get("entries")
    if not isinstance(entries, list):
        errors.append("Phase 0 manifest key entries must be an array")
        return GateResult(errors)

    entries_by_id: dict[str, dict[str, Any]] = {}
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"Phase 0 manifest entries[{index}] must be an object")
            continue
        entry_id = entry.get("id")
        if not non_empty_string(entry_id):
            errors.append(f"Phase 0 manifest entries[{index}] must include id")
            continue
        if entry_id in entries_by_id:
            errors.append(f"Phase 0 manifest duplicate entry id: {entry_id}")
        entries_by_id[entry_id] = entry
        for key in ("path", "owner_role", "validation_status", "blocking_phase"):
            if not non_empty_string(entry.get(key)):
                errors.append(f"Phase 0 manifest entry {entry_id} missing {key}")
        raw_path = entry.get("path")
        if non_empty_string(raw_path):
            artifact_path = repo_root / normalize_path(raw_path)
            if not artifact_path.is_file():
                errors.append(f"Phase 0 manifest entry {entry_id} points at missing artifact {raw_path}")
            status = evidence_status(artifact_path)
            val_status = normalize_identifier(str(entry.get("validation_status", "")))
            if status in EVIDENCE_BLOCKING_STATUSES and val_status == "ready":
                errors.append(f"Phase 0 manifest entry {entry_id} is marked ready but evidence status is {status.upper()}")

    missing_entries = sorted(REQUIRED_MANIFEST_ENTRY_IDS - set(entries_by_id))
    if missing_entries:
        errors.append(f"Phase 0 manifest missing required entries: {', '.join(missing_entries)}")

    for entry_id, entry in sorted(entries_by_id.items()):
        if normalize_identifier(str(entry.get("validation_status", ""))) == PHASE0_MANIFEST_READY_STATUS:
            continue
        if str(entry.get("blocking_phase", "")).strip().lower() not in {"phase 0d", "phase 3"}:
            errors.append(
                f"Phase 0 manifest entry {entry_id} blocks {entry.get('blocking_phase')}: "
                f"{entry.get('validation_status')} ({entry.get('path')})"
            )
    return GateResult(errors)


def _git_rev(repo_root: Path, ref: str) -> str:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", ref], cwd=str(repo_root), stderr=subprocess.DEVNULL, text=True
        ).strip()
    except (subprocess.CalledProcessError, FileNotFoundError):
        return ""


def _git_status_snapshot(repo_root: Path) -> tuple[str, int, str] | None:
    try:
        status = subprocess.check_output(
            ["git", "status", "--porcelain=v1", "--untracked-files=all"],
            cwd=str(repo_root), stderr=subprocess.DEVNULL, text=True,
        )
    except (subprocess.CalledProcessError, FileNotFoundError):
        return None
    line_count = sum(1 for line in status.splitlines() if line)
    return status, line_count, hashlib.sha256(status.encode()).hexdigest()


def _require_ready_provenance(
    errors: list[str],
    label: str,
    provenance: Any,
    live_commit: str,
    live_tree: str,
    live_status_line_count: int,
    live_status_sha256: str,
) -> None:
    if not isinstance(provenance, dict):
        errors.append(f"P041 {label} provenance must be an object for ready_same_tree_verified")
        return

    commit_sha, tree_id = provenance.get("commit_sha"), provenance.get("tree_id")
    status_sha256 = provenance.get("status_snapshot_sha256")
    status_line_count = provenance.get("status_snapshot_line_count")

    for field, value in (("commit_sha", commit_sha), ("tree_id", tree_id), ("status_snapshot_sha256", status_sha256)):
        if not non_empty_string(value):
            errors.append(f"P041 {label} provenance requires non-empty {field} for ready_same_tree_verified live git provenance")

    if commit_sha and commit_sha != live_commit:
        errors.append(
            f"P041 {label} provenance commit_sha {commit_sha[:12]} does not match "
            f"live HEAD {live_commit[:12]}; rerun './scripts/test-gate.sh proposal-041'"
        )
    if tree_id and tree_id != live_tree:
        errors.append(
            f"P041 {label} provenance tree_id {tree_id[:12]} does not match "
            f"live HEAD^{{tree}} {live_tree[:12]}; rerun './scripts/test-gate.sh proposal-041'"
        )
    if provenance.get("tree_clean") is not True:
        errors.append(f"P041 {label} provenance must set tree_clean=true for ready_same_tree_verified")
    if status_line_count != 0:
        errors.append(f"P041 {label} provenance status_snapshot_line_count is {status_line_count} (expected 0) for ready_same_tree_verified")
    if status_line_count != live_status_line_count:
        errors.append(
            f"P041 {label} provenance status_snapshot_line_count {status_line_count} "
            f"does not match live status line count {live_status_line_count}"
        )
    if status_sha256 and status_sha256 != live_status_sha256:
        errors.append(f"P041 {label} provenance status_snapshot_sha256 does not match the live git status snapshot")


def _validate_p041_detail_path(row: dict[str, Any], field: str, canonical: str, errors: list[str]) -> None:
    value = row.get(field, "")
    if not value:
        errors.append(f"P041 row missing {field}")
    elif not isinstance(value, str):
        errors.append(f"P041 row.{field} must be a string, got: {type(value).__name__}")
    elif value.startswith("/") or ".." in value:
        errors.append(f"P041 row.{field} must be a relative canonical path with no '..', got: {value!r}")
    elif value != canonical:
        errors.append(f"P041 row.{field} must equal {canonical!r}, got: {value!r}")


def validate_p041_parity_row(repo_root: Path) -> GateResult:
    errors: list[str] = []
    row_path = repo_root / P041_RUNTIME_ROW_PATH
    if not row_path.is_file():
        return GateResult([
            f"P041 runtime row not found at {P041_RUNTIME_ROW_PATH}; "
            "run './scripts/test-gate.sh proposal-041' on a clean tree first"
        ])
    try:
        row = json.loads(row_path.read_text())
    except (json.JSONDecodeError, OSError) as exc:
        return GateResult([f"P041 runtime row unreadable: {exc}"])

    if row.get("schema_version") != P041_ROW_SCHEMA_VERSION:
        errors.append(f"P041 runtime row schema_version mismatch: expected {P041_ROW_SCHEMA_VERSION}, got {row.get('schema_version')}")
    if row.get("detail_schema_version") != P041_DETAIL_SCHEMA_VERSION:
        errors.append(f"P041 runtime row detail_schema_version mismatch: expected {P041_DETAIL_SCHEMA_VERSION}, got {row.get('detail_schema_version')}")

    _validate_p041_detail_path(row, "runtime_detail_path", str(P041_RUNTIME_DETAIL_PATH), errors)
    _validate_p041_detail_path(row, "reference_detail_path", "docs/reference/p031-p041-parity-evidence.json", errors)

    ready = row.get("validation_status") == P041_READY_STATUS
    if not ready:
        errors.append(
            f"P041 runtime row validation_status is {row.get('validation_status')!r}, not {P041_READY_STATUS!r}; "
            "P031 acceptance requires ready_same_tree_verified — rerun './scripts/test-gate.sh proposal-041' on a clean tree first"
        )
    live_commit = _git_rev(repo_root, "HEAD")
    live_tree = _git_rev(repo_root, "HEAD^{tree}")
    live_status = _git_status_snapshot(repo_root) if ready else None
    prov = row.get("provenance", {})
    row_commit, row_tree = prov.get("commit_sha", ""), prov.get("tree_id", "")

    if live_commit and row_commit and row_commit != live_commit:
        errors.append(f"P041 runtime row commit_sha {row_commit[:12]} does not match live HEAD {live_commit[:12]}; rerun './scripts/test-gate.sh proposal-041'")
    if live_tree and row_tree and row_tree != live_tree:
        errors.append(f"P041 runtime row tree_id {row_tree[:12]} does not match live HEAD^{{tree}} {live_tree[:12]}; rerun './scripts/test-gate.sh proposal-041'")

    if ready:
        if not live_commit or not live_tree or live_status is None:
            errors.append("P041 ready_same_tree_verified requires live git provenance (HEAD, HEAD^{tree}, and status snapshot) to be available")
        else:
            _, live_lines, live_sha = live_status
            if live_lines != 0:
                errors.append("P041 ready_same_tree_verified requires a clean live git status snapshot")
            _require_ready_provenance(errors, "runtime row", prov, live_commit, live_tree, live_lines, live_sha)

    detail_path = repo_root / P041_RUNTIME_DETAIL_PATH
    if detail_path.is_file():
        try:
            detail = json.loads(detail_path.read_text())
            if detail.get("schema_version") != P041_DETAIL_SCHEMA_VERSION:
                errors.append(f"P041 runtime detail schema_version mismatch: expected {P041_DETAIL_SCHEMA_VERSION}, got {detail.get('schema_version')}")
            if row.get("validation_status") != detail.get("overall_status"):
                errors.append(f"P041 row.validation_status does not equal detail.overall_status: {row.get('validation_status')} != {detail.get('overall_status')}")
            for field in ("publication_state", "publication_generation_id"):
                if row.get(field) != detail.get(field):
                    errors.append(f"P041 row.{field} does not equal detail.{field}")
            if ready:
                detail_prov = detail.get("provenance", {})
                for pfield in ("commit_sha", "tree_id", "tree_clean", "status_snapshot_sha256", "status_snapshot_line_count"):
                    dv, rv = detail_prov.get(pfield), prov.get(pfield)
                    if dv != rv:
                        errors.append(
                            f"P041 detail.provenance.{pfield} ({dv!r}) does not match row.provenance.{pfield} ({rv!r}); "
                            "row and detail provenance must agree for ready publication"
                        )
                if live_commit and live_tree and live_status is not None:
                    _, live_lines, live_sha = live_status
                    _require_ready_provenance(errors, "runtime detail", detail_prov, live_commit, live_tree, live_lines, live_sha)
        except (json.JSONDecodeError, OSError) as exc:
            errors.append(f"P041 runtime detail unreadable: {exc}")
    elif ready:
        errors.append(f"P041 ready_same_tree_verified requires runtime detail at {P041_RUNTIME_DETAIL_PATH}")
    return GateResult(errors)


def validate_p031_contracts(repo_root: Path) -> GateResult:
    errors: list[str] = []
    for validator in (validate_inventory, validate_write_path_guide, validate_phase0_manifest, validate_p041_parity_row):
        errors.extend(validator(repo_root).errors)
    return GateResult(errors)


def run_gate(repo_root: Path) -> int:
    result = validate_p031_contracts(repo_root)
    if result.ok:
        print("proposal-031: thin UI inventory, static guards, and write-path guide passed")
        return 0
    for error in result.errors:
        print(error)
    return 1


class P031ThinUIGateTests(unittest.TestCase):
    def make_repo(self, view_text: str | None = None) -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "docs/reference").mkdir(parents=True)
        (root / "Chainworks Forge/Views").mkdir(parents=True)
        if view_text is not None:
            (root / "Chainworks Forge/Views/RunsHomeView.swift").write_text(view_text)
        return root

    def write_file(self, root: Path, rel_path: str, text: str) -> None:
        target = root / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def write_inventory(self, root: Path, **updates: Any) -> None:
        inventory: dict[str, Any] = {
            "schema_version": REQUIRED_SCHEMA_VERSION,
            "governed_swift_files": ["Chainworks Forge/Views/RunsHomeView.swift"],
            "governed_graphql_documents": [],
            "embedded_graphql_documents": [],
            "generated_graphql_outputs": [],
            "degraded_fail_closed_files": [],
            "explicit_exclusions": [],
            "forbidden_pattern_groups": sorted(REQUIRED_FORBIDDEN_GROUPS),
        }
        inventory.update(updates)
        (root / INVENTORY_PATH).write_text(json.dumps(inventory))

    def complete_guide_rows(self) -> list[dict[str, Any]]:
        rows: list[dict[str, Any]] = []
        for cid in REMOVED_WRITE_CONTROL_IDS:
            ids = (
                ["approval_id", "run_id", "stage_id"] if cid == "approvals.resolve"
                else ["idea_id"] if cid in {"ideas.create", "runs.start"}
                else ["run_id", "stage_id"] if cid == "stages.retry"
                else ["run_id"]
            )
            rows.append({
                "removed_control_id": cid, "removed_control_label": cid,
                "external_workflow_kind": "temporarily unavailable",
                "external_workflow_name_or_tool": None, "required_identifiers": ids,
                "minimum_parameter_shape": None, "unavailable_reason": "P031-FOLLOWUP-WRITE-PATH",
                "expected_success_output": None, "follow_up_id": "P031-FOLLOWUP-WRITE-PATH",
                "operator_notes": None, "validation_status": "pending",
            })
        return rows

    def write_guide(self, root: Path, rows: list[dict[str, Any]] | None = None, **updates: Any) -> None:
        guide: dict[str, Any] = {
            "schema_version": REQUIRED_WRITE_PATH_GUIDE_SCHEMA_VERSION,
            "rows": rows if rows is not None else self.complete_guide_rows(),
        }
        guide.update(updates)
        (root / WRITE_PATH_GUIDE_PATH).write_text(json.dumps(guide))

    def write_manifest(self, root: Path, entries: list[dict[str, Any]], **extra: Any) -> None:
        data: dict[str, Any] = {"schema_version": REQUIRED_PHASE0_MANIFEST_SCHEMA_VERSION, "entries": entries}
        data.update(extra)
        (root / PHASE0_MANIFEST_PATH).write_text(json.dumps(data))

    def write_p041_runtime(
        self, root: Path, row_updates: dict[str, Any] | None = None, detail_updates: dict[str, Any] | None = None
    ) -> None:
        pub = root / "control-plane/target/parity/publication/current"
        pub.mkdir(parents=True)
        prov = {"commit_sha": "", "tree_id": "", "tree_clean": True, "status_snapshot_sha256": "", "status_snapshot_line_count": 0}
        row: dict[str, Any] = {
            "schema_version": P041_ROW_SCHEMA_VERSION, "id": "p041_parity_evidence",
            "runtime_detail_path": str(P041_RUNTIME_DETAIL_PATH),
            "reference_detail_path": "docs/reference/p031-p041-parity-evidence.json",
            "validation_status": P041_READY_STATUS, "publication_state": "published_ready",
            "publication_generation_id": "gen-test", "detail_schema_version": P041_DETAIL_SCHEMA_VERSION,
            "provenance": dict(prov),
        }
        detail: dict[str, Any] = {
            "schema_version": P041_DETAIL_SCHEMA_VERSION, "overall_status": P041_READY_STATUS,
            "publication_state": "published_ready", "publication_generation_id": "gen-test",
            "provenance": dict(prov),
        }
        if row_updates:
            row.update(row_updates)
        if detail_updates:
            detail.update(detail_updates)
        (pub / "p031-phase-0-manifest-row.json").write_text(json.dumps(row))
        (pub / "p031-p041-parity-evidence.json").write_text(json.dumps(detail))

    def _assert_p041_row_error(self, row_updates: dict[str, Any], *tokens: str) -> None:
        root = self.make_repo()
        self.write_p041_runtime(root, row_updates=row_updates)
        result = validate_p041_parity_row(root)
        self.assertFalse(result.ok)
        self.assertTrue(any(all(t in e for t in tokens) for e in result.errors), f"expected {tokens} in {result.errors}")

    def _assert_forbidden_snippets(self, group: str, snippets: list[tuple[str, str]]) -> None:
        for name, snippet in snippets:
            with self.subTest(name=name):
                root = self.make_repo(f"{snippet}\n")
                self.write_inventory(root)
                result = validate_inventory(root)
                self.assertFalse(result.ok)
                self.assertTrue(any(f"forbidden P031 {group} pattern" in e for e in result.errors), result.errors)

    def _assert_inventory_fails(self, root: Path, *tokens: str) -> None:
        result = validate_inventory(root)
        self.assertFalse(result.ok)
        self.assertTrue(any(all(t in e for t in tokens) for e in result.errors), result.errors)

    def test_missing_inventory_fails_closed(self) -> None:
        result = validate_inventory(self.make_repo())
        self.assertFalse(result.ok)
        self.assertIn("missing docs/reference/p031-thin-ui-inventory.json", result.errors[0])

    def test_missing_write_path_guide_fails_closed(self) -> None:
        result = validate_write_path_guide(self.make_repo())
        self.assertFalse(result.ok)
        self.assertIn("missing docs/reference/p031-operator-write-path-guide.json", result.errors[0])

    def test_p041_non_ready_row_is_rejected_directly(self) -> None:
        for status in (
            "blocked_missing_evidence", "blocked_divergence", "blocked_dirty_tree",
            "blocked_timeout", "blocked_interrupted", "blocked_in_progress", "blocked_manual_recovery",
        ):
            with self.subTest(validation_status=status):
                root = self.make_repo()
                self.write_p041_runtime(
                    root,
                    row_updates={"validation_status": status, "publication_state": "blocked"},
                    detail_updates={"overall_status": status, "publication_state": "blocked"},
                )
                result = validate_p041_parity_row(root)
                self.assertFalse(result.ok, f"expected error for status {status}")
                self.assertTrue(any(status in e for e in result.errors), result.errors)
                self.assertTrue(any("ready_same_tree_verified" in e for e in result.errors), result.errors)

    def test_p041_ready_runtime_requires_live_git_provenance(self) -> None:
        self._assert_p041_row_error({}, "live git provenance")

    def test_p041_row_runtime_detail_path_rejects_absolute(self) -> None:
        self._assert_p041_row_error({"runtime_detail_path": "/absolute/path/p031-p041-parity-evidence.json"}, "runtime_detail_path", "relative")

    def test_p041_row_runtime_detail_path_rejects_traversal(self) -> None:
        self._assert_p041_row_error({"runtime_detail_path": "control-plane/../target/parity/publication/current/p031-p041-parity-evidence.json"}, "runtime_detail_path", "..")

    def test_p041_row_runtime_detail_path_rejects_mismatched(self) -> None:
        self._assert_p041_row_error({"runtime_detail_path": "wrong/path/parity-evidence.json"}, "runtime_detail_path")

    def test_p041_row_runtime_detail_path_rejects_missing(self) -> None:
        self._assert_p041_row_error({"runtime_detail_path": ""}, "runtime_detail_path")

    def test_p041_row_runtime_detail_path_rejects_non_string(self) -> None:
        self._assert_p041_row_error({"runtime_detail_path": 42}, "runtime_detail_path", "string")

    def test_p041_row_reference_detail_path_rejects_absolute(self) -> None:
        self._assert_p041_row_error({"reference_detail_path": "/docs/reference/p031-p041-parity-evidence.json"}, "reference_detail_path", "relative")

    def test_p041_row_reference_detail_path_rejects_traversal(self) -> None:
        self._assert_p041_row_error({"reference_detail_path": "docs/../reference/p031-p041-parity-evidence.json"}, "reference_detail_path", "..")

    def test_p041_row_reference_detail_path_rejects_mismatched(self) -> None:
        self._assert_p041_row_error({"reference_detail_path": "docs/reference/other-evidence.json"}, "reference_detail_path")

    def test_p041_row_reference_detail_path_rejects_non_string(self) -> None:
        self._assert_p041_row_error({"reference_detail_path": 42}, "reference_detail_path", "string")

    def test_valid_write_path_guide_passes(self) -> None:
        root = self.make_repo()
        self.write_guide(root)
        self.assertTrue(validate_write_path_guide(root).ok)

    def test_write_path_guide_requires_complete_removed_control_coverage(self) -> None:
        root = self.make_repo()
        self.write_guide(root, rows=[r for r in self.complete_guide_rows() if r["removed_control_id"] != "runs.cancel"])
        result = validate_write_path_guide(root)
        self.assertFalse(result.ok)
        self.assertTrue(any("runs.cancel" in e for e in result.errors), result.errors)

    def test_write_path_guide_rows_require_contract_fields(self) -> None:
        root = self.make_repo()
        rows = self.complete_guide_rows()
        rows[0] = {
            "removed_control_id": "ideas.create", "removed_control_label": "",
            "external_workflow_kind": "CLI", "external_workflow_name_or_tool": "",
            "required_identifiers": [], "validation_status": "unknown",
        }
        self.write_guide(root, rows=rows)
        result = validate_write_path_guide(root)
        self.assertFalse(result.ok)
        for token in ("missing required keys", "removed_control_label must be non-empty", "required_identifiers must not be empty"):
            self.assertTrue(any(token in e for e in result.errors), result.errors)

    def test_write_path_guide_approval_resolution_requires_copied_identifiers(self) -> None:
        root = self.make_repo()
        rows = self.complete_guide_rows()
        for row in rows:
            if row["removed_control_id"] == "approvals.resolve":
                row["required_identifiers"] = ["approval_id", "run_id"]
        self.write_guide(root, rows=rows)
        result = validate_write_path_guide(root)
        self.assertFalse(result.ok)
        self.assertTrue(any("stage_id" in e for e in result.errors), result.errors)

    def test_write_path_guide_requires_identifiers_for_normalized_approval_control_id(self) -> None:
        root = self.make_repo()
        rows = self.complete_guide_rows()
        for row in rows:
            if row["removed_control_id"] == "approvals.resolve":
                row["removed_control_id"] = "approvals resolve"
                row["required_identifiers"] = ["approval_id", "run_id"]
        self.write_guide(root, rows=rows)
        result = validate_write_path_guide(root)
        self.assertFalse(result.ok)
        self.assertTrue(any("stage_id" in e for e in result.errors), result.errors)

    def test_write_path_guide_removed_controls_require_control_specific_identifiers(self) -> None:
        for cid, ids, missing in (
            ("runs.cancel", ["stage_id"], "run_id"), ("stages.retry", ["run_id"], "stage_id"),
            ("runs.start", ["run_id"], "idea_id"), ("agents.reset", ["agent_id"], "run_id"),
        ):
            with self.subTest(control_id=cid):
                root = self.make_repo()
                rows = self.complete_guide_rows()
                for row in rows:
                    if row["removed_control_id"] == cid:
                        row["required_identifiers"] = ids
                self.write_guide(root, rows=rows)
                result = validate_write_path_guide(root)
                self.assertFalse(result.ok)
                self.assertTrue(any(missing in e for e in result.errors), result.errors)

    def test_valid_inventory_passes_clean_view(self) -> None:
        root = self.make_repo("import SwiftUI\nstruct RunsHomeView {}\n")
        self.write_inventory(root)
        self.assertTrue(validate_inventory(root).ok)

    def test_inventory_can_govern_p031_support_boundary_with_explicit_contract_literals(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        support_path = "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift"
        self.write_file(root, support_path, "\n".join([
            "enum P031GraphQLDocuments {",
            '  static let runsHome = """query P031RunsHome { runs { id } }"""',
            "}",
            'let rejectedMessage = "P031 UI must not execute GraphQL mutation operation"',
            'let removedControlIDs = ["ideas.create", "runs.start", "approvals.resolve"]',
        ]))
        self.write_inventory(
            root,
            governed_swift_files=["Chainworks Forge/Views/RunsHomeView.swift", support_path],
            embedded_graphql_documents=[{"path": support_path, "owner": "P031GraphQLDocuments", "operation_names": ["P031RunsHome"]}],
            allowed_static_guard_matches=[
                {"path": support_path, "group_id": "graphql_mutations", "line_contains": "must not execute GraphQL mutation operation", "reason": "validator rejection copy names the forbidden operation kind"},
                {"path": support_path, "group_id": "removed_write_controls", "line_contains": "removedControlIDs", "reason": "write-path guide contract enumerates removed controls as data"},
            ],
        )
        self.assertTrue(validate_inventory(root).ok)

    def test_manifest_requires_phase0d_and_release_evidence_entries(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_inventory(root)
        self.write_guide(root)
        self.write_manifest(root, [{
            "id": "governing_contract", "path": "docs/reference/query-projections-and-client-consumption-contract.md",
            "owner_role": "P031 release owner", "validation_status": "ready", "blocking_phase": "Phase 1",
        }], status="ready")
        result = validate_p031_contracts(root)
        self.assertFalse(result.ok)
        self.assertTrue(any("manifest missing required entries" in e for e in result.errors), result.errors)
        self.assertTrue(any("degraded_state_evidence" in e for e in result.errors), result.errors)

    def test_manifest_ready_entry_cannot_point_at_blocked_evidence(self) -> None:
        root = self.make_repo()
        evidence_path = "docs/evidence/p031-freshness-baseline.md"
        self.write_file(root, evidence_path, "# P031 Freshness Baseline\n\nStatus: BLOCKED\nOwner: P031 macOS thin UI owner\nBlocking Phase: Phase 0d")
        self.write_manifest(root, [{
            "id": "freshness_baseline", "path": evidence_path,
            "owner_role": "P031 macOS thin UI owner", "validation_status": "ready", "blocking_phase": "Phase 0d",
        }])
        result = validate_phase0_manifest(root)
        self.assertFalse(result.ok)
        self.assertTrue(any("evidence status is BLOCKED" in e for e in result.errors), result.errors)

    def test_manifest_allows_later_phase_blockers_when_they_are_not_marked_ready(self) -> None:
        root = self.make_repo()
        evidence_path = "docs/evidence/p031-dogfood-signoff.md"
        self.write_file(root, evidence_path, "# P031 Dogfood Sign-Off Template\n\nStatus: BLOCKED\nOwner: P031 release owner\nBlocking Phase: Phase 3")
        self.write_manifest(root, [{
            "id": "dogfood_signoff_template", "path": evidence_path,
            "owner_role": "P031 release owner", "validation_status": "blocked", "blocking_phase": "Phase 3",
        }])
        result = validate_phase0_manifest(root)
        self.assertTrue(all("Phase 0 manifest entry dogfood_signoff_template blocks" not in e for e in result.errors), result.errors)

    def test_degraded_fail_closed_entries_require_control_plane_truth_contract(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        degraded_path = "Chainworks Forge/Views/DegradedRunsHomeView.swift"
        self.write_file(root, degraded_path, "struct DegradedRunsHomeView {}\n")
        self.write_inventory(root, degraded_fail_closed_files=[degraded_path])
        self._assert_inventory_fails(root, "degraded_fail_closed_files[0] must be an object")
        self.write_inventory(root, degraded_fail_closed_files=[{
            "path": degraded_path, "degraded_state_only": True, "control_plane_truth_only": True,
            "restores_local_orchestration": False, "restores_local_writes": False,
        }])
        self.assertTrue(validate_inventory(root).ok)

    def test_degraded_fail_closed_files_are_scanned_for_local_orchestration(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        degraded_path = "Chainworks Forge/Views/DegradedRunsHomeView.swift"
        self.write_file(root, degraded_path, "let service: ExecutionService\n")
        self.write_inventory(root, degraded_fail_closed_files=[{
            "path": degraded_path, "degraded_state_only": True, "control_plane_truth_only": True,
            "restores_local_orchestration": False, "restores_local_writes": False,
        }])
        self._assert_inventory_fails(root, degraded_path, "forbidden P031 local_write_fallback pattern")

    def test_inventory_path_category_overlap_fails_closed(self) -> None:
        view_path = "Chainworks Forge/Views/RunsHomeView.swift"
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_inventory(root, explicit_exclusions=[view_path])
        self._assert_inventory_fails(root, "overlaps")

    def test_inventory_path_category_nested_overlap_fails_closed(self) -> None:
        view_path = "Chainworks Forge/Views/RunsHomeView.swift"
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_inventory(root, governed_swift_files=["Chainworks Forge/Views"], explicit_exclusions=[{"path": view_path, "reason": "attempted nested exclusion"}])
        self._assert_inventory_fails(root, "overlaps")

    def test_explicit_exclusions_require_review_reason(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        excluded_path = "Chainworks Forge/Views/DebugOnlyView.swift"
        self.write_file(root, excluded_path, "struct DebugOnlyView {}\n")
        self.write_inventory(root, explicit_exclusions=[excluded_path])
        self._assert_inventory_fails(root, "explicit_exclusions[0] must be an object")
        self.write_inventory(root, explicit_exclusions=[{"path": excluded_path, "reason": "debug-only diagnostic surface"}])
        self.assertTrue(validate_inventory(root).ok)

    def test_uncovered_view_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_file(root, "Chainworks Forge/Views/NewThinView.swift", "struct NewThinView {}\n")
        self.write_inventory(root)
        self._assert_inventory_fails(root, "NewThinView.swift")

    def test_uncovered_p031_support_file_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_file(root, "Chainworks Forge/Support/P031ThinStore.swift", "struct P031ThinStore {}\n")
        self.write_inventory(root)
        self._assert_inventory_fails(root, "P031ThinStore.swift")

    def test_uncovered_p031_support_symbol_fails_even_without_p031_filename(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        support_path = "Chainworks Forge/Support/ThinWorkflowReadStore.swift"
        self.write_file(root, support_path, "struct ThinWorkflowReadStore: P031WorkflowReadStore {}\n")
        self.write_inventory(root)
        self._assert_inventory_fails(root, support_path)

    def test_forbidden_pattern_fails(self) -> None:
        root = self.make_repo("let client = MCPCommandClient()\n")
        self.write_inventory(root)
        self._assert_inventory_fails(root, "forbidden P031 mcp pattern")

    def test_removed_write_control_patterns_fail(self) -> None:
        self._assert_forbidden_snippets("removed_write_controls", [
            ("ideas_create", "ideas.create([:])"), ("runs_start", "runs.start(id)"),
            ("runs_cancel", "runs.cancel(id)"), ("stages_retry", "stages.retry(id)"),
            ("approvals_resolve", "approvals.resolve(id)"), ("steward_run_analysis", "steward.run_analysis(id)"),
            ("session_reset", "session.reset()"), ("session_resume", "session.resume()"),
            ("runs_clone", "runs.clone(id)"), ("runs_compare", "runs.compare(lhs, rhs)"),
            ("experiments_launch", "experiments.launch(template)"), ("runtime_health", "runtime.health()"),
            ("agents_reset", "agents.reset(id)"), ("agent_reset", "agent.reset(id)"),
            ("approve_button", 'Button("Approve") {}'), ("reject_button", 'Button("Reject") {}'),
            ("start_run_button", 'Button("Start Run") {}'), ("cancel_run_button", 'Button("Cancel Run") {}'),
            ("retry_stage_button", 'Button("Retry Stage") {}'),
        ])

    def test_local_write_fallback_patterns_fail(self) -> None:
        self._assert_forbidden_snippets("local_write_fallback", [
            ("execution_service", "let service: ExecutionService"), ("recovery_coordinator", "let recovery = RecoveryCoordinator()"),
            ("run_plan_compiler", "RunPlanCompiler.compile(path)"), ("swift_data", "import SwiftData"),
            ("model_context", "@Environment(\\.modelContext) var modelContext: ModelContext"),
            ("resolve_approval", "resolveApproval(id)"), ("start_run", "startRun(request)"),
            ("cancel_run", "cancelRun(id)"), ("retry_stage", "retryStage(id)"),
            ("reset_session", "resetSession()"), ("resume_run", "resumeRun(id)"),
            ("clone_run", "cloneRun(id)"), ("compare_runs", "compareRuns(lhs, rhs)"),
            ("launch_experiment", "launchExperiment(config)"), ("runtime_health", "runtimeHealth.refresh()"),
            ("agent_reset", "agentReset(id)"), ("reset_agent", "resetAgent(id)"),
        ])

    def test_command_plumbing_patterns_fail(self) -> None:
        self._assert_forbidden_snippets("command_plumbing", [
            ("action_invocation_identity", "let identity = ActionInvocationIdentity()"),
            ("client_command_id", 'let id = "client_command_id"'),
            ("command_receipt", "let receipt: CommandReceipt"),
            ("command_handler", "let handler: CommandHandler"),
            ("command_legality", "CommandLegality.allowed"),
        ])

    def test_raw_truth_probing_patterns_fail(self) -> None:
        self._assert_forbidden_snippets("raw_truth_probing", [
            ("contents_of_directory", "try contentsOfDirectory(atPath: path)"),
            ("string_contents", "try String(contentsOf: url)"),
            ("run_plan_file", "let plan: RunPlanFile"),
            ("raw_artifact", "let rawArtifactPath = path"),
        ])

    def test_bundled_resource_data_load_is_not_raw_truth_probing(self) -> None:
        root = self.make_repo("let data = url.flatMap { try? Data(contentsOf: $0) }\n")
        self.write_inventory(root)
        self.assertTrue(validate_inventory(root).ok)

    def test_generated_graphql_mutation_output_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        generated_path = "Chainworks Forge/Generated/GraphQL/Mutations.swift"
        self.write_file(root, generated_path, "struct StartRunMutation: GraphQLMutation {}\n")
        self.write_inventory(root, generated_graphql_outputs=[generated_path])
        self._assert_inventory_fails(root, "forbidden P031 graphql_mutations pattern")

    def test_governed_graphql_mutation_document_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        doc = "Chainworks Forge/GraphQL/StartRun.graphql"
        self.write_file(root, doc, "mutation StartRun { startRun(input: {}) { run { id } } }\n")
        self.write_inventory(root, governed_graphql_documents=[doc])
        self._assert_inventory_fails(root, doc, "forbidden P031 graphql_mutations pattern")

    def test_uncovered_gql_document_fails_closed(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        doc = "Chainworks Forge/GraphQL/RunsHome.gql"
        self.write_file(root, doc, "query RunsHome { runs { id } }\n")
        self.write_inventory(root)
        self._assert_inventory_fails(root, doc)

    def test_governed_gql_mutation_document_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        doc = "Chainworks Forge/GraphQL/StartRun.gql"
        self.write_file(root, doc, "mutation StartRun { startRun(input: {}) { run { id } } }\n")
        self.write_inventory(root, governed_graphql_documents=[doc])
        self._assert_inventory_fails(root, doc, "forbidden P031 graphql_mutations pattern")

    def test_governed_graphql_document_with_removed_control_operation_name_fails(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        doc = "Chainworks Forge/GraphQL/StartRunReadback.graphql"
        self.write_file(root, doc, "query StartRunReadback { runs { id } }\n")
        self.write_inventory(root, governed_graphql_documents=[doc])
        self._assert_inventory_fails(root, doc, "forbidden P031 removed_write_controls pattern")

    def test_directory_inventory_entry_covers_nested_view(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_file(root, "Chainworks Forge/Views/Thin/RunSummaryView.swift", "struct RunSummaryView {}\n")
        self.write_inventory(root, governed_swift_files=["Chainworks Forge/Views/RunsHomeView.swift", "Chainworks Forge/Views/Thin"])
        self.assertTrue(validate_inventory(root).ok)

    def test_generated_graphql_output_directory_is_scanned(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        gen_dir = "Chainworks Forge/Generated/GraphQL"
        gen_path = f"{gen_dir}/Mutations.swift"
        self.write_file(root, gen_path, "struct StartRunMutation: GraphQLMutation {}\n")
        self.write_inventory(root, generated_graphql_outputs=[gen_dir])
        self._assert_inventory_fails(root, gen_path, "forbidden P031 graphql_mutations pattern")

    def test_provider_toolchain_graphql_cache_is_not_repo_surface(self) -> None:
        root = self.make_repo("struct RunsHomeView {}\n")
        self.write_file(
            root,
            "chainworks/toolchains/providers/codex/session/rust/cargo/registry/src/async-graphql/tests/services/minimal.graphql",
            "query ThirdPartyFixture { __typename }\n",
        )
        self.write_inventory(root)
        self.assertTrue(validate_inventory(root).ok)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", default=".", help="Repository root to validate")
    parser.add_argument("--self-test", action="store_true", help="Run script self-tests")
    args = parser.parse_args()
    if args.self_test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(P031ThinUIGateTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1
    return run_gate(Path(args.repo_root).resolve())


if __name__ == "__main__":
    raise SystemExit(main())
