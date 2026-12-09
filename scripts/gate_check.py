#!/usr/bin/env python3
"""Shared contract, fixture, and source-surface validators for scripts/test-gate.sh."""
from __future__ import annotations

import argparse
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
import tomllib

ROLLOUT_FIELDS_SNAKE = (
    "rollout_contract_status",
    "rollout_contract_decision",
    "rollout_contract_failure_reasons",
    "rollout_contract_waiver_state",
    "rollout_contract_waiver_expires_at",
    "rollout_contract_enforcement_mode",
    "rollout_contract_enforcement_mode_reason",
    "rollout_contract_hold_conditions",
    "rollout_contract_rollback_disposition",
    "rollout_contract_source_lane",
    "rollout_contract_enabled_state",
    "rollout_contract_disabled_reason_code",
    "rollout_contract_action_id",
    "rollout_contract_operator_message",
    "rollout_contract_projection_integrity",
    "rollout_contract_cutover_policy_revision",
    "rollout_contract_diagnostic_redaction",
    "rollout_contract_next_steps",
)
ROLLOUT_FIELDS_CAMEL = tuple(
    "rolloutContract" + "".join(part.capitalize() for part in f[len("rollout_contract_"):].split("_"))
    for f in ROLLOUT_FIELDS_SNAKE
)
PLACEHOLDER_MARKERS = (
    "placeholder",
    "pending_implementation",
    "must_be_replaced",
    "declared_fixture_placeholder",
    "placeholder_fixture_kind",
)


def fail(prefix: str, msg: str) -> None:
    raise SystemExit(f"{prefix}: {msg}")


def read_text(prefix: str, path: Path, label: str | None = None) -> str:
    if not path.is_file():
        fail(prefix, f"missing {label or path}")
    return path.read_text(encoding="utf-8")


def load_json(prefix: str, path: Path, label: str | None = None) -> dict | list:
    if not path.exists():
        fail(prefix, f"missing {label or path}")
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        fail(prefix, f"invalid JSON in {label or path}: {exc}")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require_terms(prefix: str, text: str, terms: list[str] | tuple[str, ...], label: str) -> None:
    for term in terms:
        if term not in text:
            fail(prefix, f"{label} missing {term!r}")


def forbid_terms(prefix: str, text: str, terms: list[str] | tuple[str, ...], label: str) -> None:
    for term in terms:
        if term in text:
            fail(prefix, f"{label} contains forbidden term {term!r}")


def require_fields(prefix: str, label: str, obj: dict, fields: list[str] | tuple[str, ...]) -> None:
    missing = [f for f in fields if f not in obj]
    if missing:
        fail(prefix, f"{label} missing required fields: {missing}")


def check_closed_shape(
    prefix: str,
    label: str,
    obj: dict,
    required: list[str] | tuple[str, ...],
    known: set[str],
) -> None:
    require_fields(prefix, label, obj, required)
    extra = set(obj.keys()) - known
    if extra:
        fail(prefix, f"{label} unknown fields (strict mode): {extra}")


def check_unique_migrations(prefix: str, root: Path) -> None:
    migrations_dir = root / "control-plane/crates/db/migrations"
    if not migrations_dir.exists():
        fail(prefix, "missing control-plane/crates/db/migrations")
    versions: dict[str, list[str]] = {}
    for mig in sorted(migrations_dir.glob("*.sql")):
        p = mig.name.split("_", 1)[0]
        if p.isdigit():
            versions.setdefault(p, []).append(mig.name)
    dups = {v: names for v, names in versions.items() if len(names) > 1}
    if dups:
        details = "; ".join(f"{v}: {', '.join(names)}" for v, names in sorted(dups.items()))
        fail(prefix, f"duplicate migration version prefix: {details}")


def engine_integration_paths(root: Path) -> list[Path]:
    entry = root / "control-plane/crates/engine/tests/integration.rs"
    paths = [entry]
    for m in re.finditer(r'^include!\("(integration/[A-Za-z0-9_]+\.rs)"\);$', entry.read_text(), re.M):
        paths.append(entry.parent / m.group(1))
    return paths


def engine_integration_text(root: Path, extra_paths: str | None = None) -> str:
    paths = [Path(p) for p in extra_paths.splitlines() if p.strip()] if extra_paths else engine_integration_paths(root)
    return "\n".join(p.read_text(encoding="utf-8") for p in paths)


# ── Guardrails & Xcode helpers ───────────────────────────────────────────────────────────

def check_guard_portability_paths(root: Path, _args: list[str]) -> None:
    app_root = root / "Chainworks Forge"
    test_root = root / "Chainworks ForgeTests"
    violations: list[str] = []
    for f in (
        app_root / "Support/PreviewSupport.swift",
        app_root / "Views/DeliveryPreflightReportView.swift",
        app_root / "Views/ReleaseGateView.swift",
        app_root / "Views/IdeaListView.swift",
        test_root / "Chainworks_ForgeTests.swift",
        test_root / "RuntimeSessionBridgeTests.swift",
    ):
        if f.exists() and "/Users/user/" in f.read_text(encoding="utf-8"):
            violations.append(f"{f.name}: contains hardcoded /Users/user/ path")
    for f in (app_root / "Chainworks_ForgeApp.swift", app_root / "Engine/SampleRunLauncher.swift"):
        if not f.exists():
            continue
        content = f.read_text(encoding="utf-8")
        for frag in (
            "repoRoot: FileManager.default.currentDirectoryPath",
            "run.repoRoot = FileManager.default.currentDirectoryPath",
            "workspaceRootPath: FileManager.default.currentDirectoryPath",
        ):
            if frag in content:
                violations.append(f"{f.name}: derives repo truth from cwd via: {frag}")
    if violations:
        print("Portability violations:", file=sys.stderr)
        for v in violations:
            print(f"  {v}", file=sys.stderr)
        raise SystemExit(1)


def check_guard_xcode_cargo_cache_policy(root: Path, _args: list[str]) -> None:
    helper = root / "scripts" / "cargo-cache-env.sh"
    embed = root / "scripts" / "embed-control-plane-daemon.sh"
    violations: list[str] = []
    if not helper.exists():
        violations.append("missing scripts/cargo-cache-env.sh")
    else:
        helper_text = helper.read_text(encoding="utf-8")
        for frag in (
            "Library/Caches/Chainworks Forge/cargo-target",
            "CHAINWORKS_XCODE_CARGO_TARGET_DIR",
            "CHAINWORKS_SHARED_CARGO_TARGET_DIR",
            "SCCACHE_DIR",
            "SCCACHE_CACHE_SIZE",
            "RUSTC_WRAPPER",
            "sccache",
            "chainworks_gate_cargo_target_dir",
            "CHAINWORKS_GATE_CARGO_TARGET_ROOT",
            "CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR",
            "CHAINWORKS_CARGO_WRAPPER_DIR",
            "CHAINWORKS_REAL_CARGO",
            "CARGO_INCREMENTAL",
            "maybe-clean-build-caches.sh",
        ):
            if frag not in helper_text:
                violations.append(f"cargo-cache-env.sh missing {frag!r}")
    auto_clean = root / "scripts" / "maybe-clean-build-caches.sh"
    if not auto_clean.exists():
        violations.append("missing scripts/maybe-clean-build-caches.sh")
    else:
        auto_clean_text = auto_clean.read_text(encoding="utf-8")
        for frag in (
            "CHAINWORKS_AUTO_CACHE_CLEANUP_INTERVAL_SECONDS",
            "CHAINWORKS_CACHE_MAINTENANCE_DIR",
            "cleanup.lock",
            "last-success",
            "clean-build-caches.sh",
        ):
            if frag not in auto_clean_text:
                violations.append(f"maybe-clean-build-caches.sh missing {frag!r}")
    cargo_managed = root / "scripts" / "cargo-managed"
    if not cargo_managed.exists():
        violations.append("missing scripts/cargo-managed")
    elif "maybe-clean-build-caches.sh" not in cargo_managed.read_text(encoding="utf-8"):
        violations.append("cargo-managed does not service automatic cache cleanup")
    if not embed.exists():
        violations.append("missing scripts/embed-control-plane-daemon.sh")
    else:
        embed_text = embed.read_text(encoding="utf-8")
        if 'source "${SRCROOT}/scripts/cargo-cache-env.sh"' not in embed_text:
            violations.append("embed-control-plane-daemon.sh does not source cargo-cache-env.sh")
        if "${TARGET_TEMP_DIR}/cargo-target" in embed_text:
            violations.append("embed-control-plane-daemon.sh still defaults Cargo target to TARGET_TEMP_DIR")
        if "${CARGO_TARGET_DIR}/${PROFILE_DIR}/control-plane" not in embed_text:
            violations.append("embed-control-plane-daemon.sh does not copy from CARGO_TARGET_DIR profile output")
    clean = root / "scripts" / "clean-build-caches.sh"
    if not clean.exists():
        violations.append("missing scripts/clean-build-caches.sh")
    else:
        clean_text = clean.read_text(encoding="utf-8")
        for frag in (
            ".chainworks/worktrees",
            "control-plane/target",
            "CHAINWORKS_CLEAN_PROTECTED_WORKTREES",
            "CHAINWORKS_SHARED_CARGO_TARGET_MAX_GB",
            "CHAINWORKS_WORKTREE_CARGO_TARGET_MAX_GB",
            "clean_target_pressure",
            "debug/incremental",
            "--protect-worktree",
            "ps -axo pid=,command=",
            "clean_worktree_adhoc_target_dirs",
            "prune_child_dirs_until_budget",
        ):
            if frag not in clean_text:
                violations.append(f"clean-build-caches.sh missing {frag!r}")
    gate_text = (root / "scripts" / "test-gate.sh").read_text(encoding="utf-8")
    if ("CARGO_TARGET_DIR=target/" + "proposal-082-gate") in gate_text:
        violations.append("proposal-082 gate still creates a dedicated target/proposal-082-gate cache")
    if "CHAINWORKS_PROPOSAL_082_CARGO_TARGET_DIR" not in gate_text:
        violations.append("proposal-082 gate does not expose a bounded reusable target dir override")
    for forbidden in (
        'P079_CARGO="${CHAINWORKS_REAL_' + 'CARGO:-cargo}"',
        'unset RUSTC_' + 'WRAPPER',
        'CARGO_TARGET_DIR="$P079_CARGO_TARGET_DIR" "$P079_' + 'CARGO"',
    ):
        if forbidden in gate_text:
            violations.append(f"proposal-079 gate bypasses managed Cargo policy via {forbidden!r}")
    for frag in (
        "chainworks_test_gate_cargo_target_dir",
        "CHAINWORKS_TEST_GATE_REMAP_CARGO_TARGET_DIR",
        'CARGO_TARGET_DIR="$remapped_target" command cargo',
    ):
        if frag not in gate_text:
            violations.append(f"test-gate.sh missing Cargo target remap guard {frag!r}")
    for frag in ("maybe-clean-build-caches.sh", "scripts/tests/cache-lifecycle-test.sh"):
        if frag not in gate_text:
            violations.append(f"test-gate.sh missing cache lifecycle integration {frag!r}")
    if violations:
        print("Xcode Cargo cache policy violations:", file=sys.stderr)
        for v in violations:
            print(f"  • {v}", file=sys.stderr)
        raise SystemExit(1)


def check_guard_plan_tag_sync(root: Path, _args: list[str]) -> None:
    test_dir = root / "Chainworks ForgeTests"
    plans_dir = root / "TestPlans"
    suite_re = re.compile(r"@Suite\([^)]*\)")
    tag_re = re.compile(r"\.tags\(([^)]+)\)")
    struct_re = re.compile(r"struct\s+(\w+)")
    tag_to_suites: dict[str, set[str]] = {}
    for swift_file in sorted(test_dir.glob("*.swift")):
        lines = swift_file.read_text(encoding="utf-8").splitlines()
        for i, line in enumerate(lines):
            m_suite = suite_re.search(line)
            if not m_suite:
                continue
            m_tags = tag_re.search(m_suite.group())
            if not m_tags:
                continue
            tags = [t.strip().lstrip(".") for t in m_tags.group(1).split(",")]
            struct_name = None
            for j in range(i, min(i + 4, len(lines))):
                m_struct = struct_re.search(lines[j])
                if m_struct:
                    struct_name = m_struct.group(1)
                    break
            if struct_name:
                for tag in tags:
                    tag_to_suites.setdefault(tag, set()).add(struct_name)
    errors = []
    for plan_name, expected_tag in (("FastGate.xctestplan", "fast"), ("ProviderGate.xctestplan", "provider")):
        plan_path = plans_dir / plan_name
        if not plan_path.exists():
            errors.append(f"{plan_name}: file not found")
            continue
        plan = json.loads(plan_path.read_text(encoding="utf-8"))
        plan_suites = {
            entry.split("/")[0]
            for target in plan.get("testTargets", [])
            for entry in target.get("selectedTests", [])
        }
        expected_suites = tag_to_suites.get(expected_tag, set())
        missing = expected_suites - plan_suites
        extra = plan_suites - expected_suites
        if missing:
            errors.append(f"{plan_name}: tagged .{expected_tag} in source but missing from selectedTests: {', '.join(sorted(missing))}")
        if extra:
            errors.append(f"{plan_name}: in selectedTests but NOT tagged .{expected_tag} in source: {', '.join(sorted(extra))}")
    if errors:
        print("Test-plan / tag sync violations:", file=sys.stderr)
        for e in errors:
            print(f"  • {e}", file=sys.stderr)
        raise SystemExit(1)


def check_guard_proposal_number_hygiene(root: Path, _args: list[str]) -> None:
    proposals_dir = root / "docs" / "proposals"
    roadmap_path = root / "docs" / "ROADMAP.md"
    violations: list[str] = []
    by_number: dict[str, list[str]] = {}
    for path in sorted(proposals_dir.glob("*.md")):
        m = re.match(r"^(\d{3})-", path.name)
        if not m or "_IMPLEMENTATION_AUDIT_" in path.name or path.name.endswith("_AUDIT.md"):
            continue
        by_number.setdefault(m.group(1), []).append(path.name)
    for num, names in sorted(by_number.items()):
        if len(names) > 1:
            violations.append(f"duplicate proposal number {num}: {', '.join(names)}")
    if roadmap_path.exists():
        text = roadmap_path.read_text(encoding="utf-8")
        for lineno, line in enumerate(text.splitlines(), start=1):
            for link in re.findall(r"\]\(([^)#]+\.md)(?:#[^)]*)?\)", line):
                if link.startswith(("http://", "https://")):
                    continue
                if not (roadmap_path.parent / link).resolve().exists():
                    violations.append(f"docs/ROADMAP.md:{lineno}: broken markdown link {link}")
    if violations:
        print("Proposal-number hygiene violations:", file=sys.stderr)
        for v in violations:
            print(f"  • {v}", file=sys.stderr)
        raise SystemExit(1)
    print("Proposal-number hygiene guard passed")


def check_app_proof(root: Path, args: list[str]) -> None:
    kind, result_path = args[0], Path(args[1])
    payload = load_json(f"Proposal {kind} app proof", result_path)
    result = payload.get("result") or {}
    summary = payload.get("summary") or {}
    if kind == "022":
        checks = [
            (result.get("refineCorpusInputCount") == 5, "refine corpus count must be 5"),
            (result.get("reviewCorpusBundleExists") is True, "review corpus bundle must exist"),
            (result.get("reviewCorpusBundleConsumed") is True, "review corpus bundle must be consumed"),
            (result.get("scoreLiftBacklogExists") is True, "score lift backlog must exist"),
            (result.get("scoreLiftBacklogMergeProvenanceExists") is True, "merge provenance must exist"),
            (result.get("proposalFeedbackCoverageExists") is True, "proposal feedback coverage must exist"),
            (bool(result.get("unresolvedBacklogItemIDs")), "unresolved backlog items must remain visible"),
            (bool((result.get("targetedRerunRationale") or "").strip()), "targeted rerun rationale must be present"),
            ("PASS" in (result.get("proofStatus") or ""), "proof status must be PASS"),
            (summary.get("reviewCorpusBundlePresent") is True, "summary must surface review corpus bundle"),
            ((summary.get("mergeProvenanceItemCount") or 0) > 0, "summary must surface merge provenance"),
        ]
    elif kind == "015":
        checks = [
            (result.get("proofAgentID") == "proposal_reviewer_product_owner", "proof agent id must be proposal_reviewer_product_owner"),
            (result.get("reportSkillRef") == "proposal_review_router_skill", "report skill ref must be proposal_review_router_skill"),
            (result.get("reportSkillRole") == "product_owner", "report skill role must be product_owner"),
            (result.get("comparisonSkillRole") == "architect", "comparison skill role must be architect"),
            (result.get("primaryArtifactName") == "proposal_current", "primary artifact must be proposal_current"),
            (result.get("primaryArtifactExists") is True, "primary artifact must exist on disk"),
            (result.get("summaryMentionsSkillTruth") is True, "summary must mention skill truth"),
            (result.get("injectedSkillHashPresent") is True, "injected skill hash must be present"),
            ("PASS" in (result.get("proofStatus") or ""), "proof status must be PASS"),
        ]
    else:
        raise SystemExit(f"unknown app proof kind: {kind}")
    failed = [m for ok, m in checks if not ok]
    if failed:
        print(f"Proposal {kind} app proof validation failed:", file=sys.stderr)
        for m in failed:
            print(f"  - {m}", file=sys.stderr)
        raise SystemExit(1)
    print(f"Proposal {kind} app proof result: {result_path}")


# ── Early proposals (017, 031, 041, 043, 046, 051, 053, 057, 058, 064, 072) ─────────────

def check_p017(root: Path, args: list[str]) -> None:
    resolver = load_json("P017", root / "docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json")
    entries = resolver.get("entries") or []
    if not entries:
        raise SystemExit("Phase B lead resolver must have at least one attested entry")
    req = ("workflow_source_path", "catalog_source_path", "lead_agent_id", "lead_resolution_contract_ref", "mapping_owner", "entry_attested_by", "reviewed_at")
    seen = set()
    for idx, entry in enumerate(entries, 1):
        missing = [f for f in req if not entry.get(f)]
        if missing:
            raise SystemExit(f"Phase B lead resolver entry {idx} missing: {', '.join(missing)}")
        key = (entry["workflow_source_path"], entry["catalog_source_path"])
        if key in seen:
            raise SystemExit(f"Phase B lead resolver has duplicate workflow/catalog entry: {key[0]} + {key[1]}")
        seen.add(key)

    eng_text = engine_integration_text(root, args[0] if args else None)
    for token in ("p017_mediation_cancel_run_cascade", "p017_mediation_execution_fields_equivalence"):
        if token not in eng_text:
            fail("P017", f"missing {token} in engine integration tests")
    arch_doc = root / "docs/reference/workflow-conflict-evidence/phase-b-mediation-execution-fields-equivalence.md"
    if not arch_doc.is_file():
        fail("P017 ARCH-001", f"missing equivalence record at {arch_doc.relative_to(root)}")
    file_checks = {
        "control-plane/crates/mcp-server/src/tools/reports.rs": [
            "proposal_017_workflow_conflict_lead_mediation_execution_attempts",
            "execution_attempts", "record_report_readback_completeness_tx",
            "list_by_agent_execution", "execution_id_direct",
        ],
        "control-plane/crates/graphql-server/src/schema.rs": ["proposal_017_run_query_exposes_lead_mediation_execution_attempts"],
        "control-plane/crates/graphql-server/src/types/run.rs": ["execution_attempts", "list_by_agent_execution"],
        "control-plane/crates/engine/src/cancellation.rs": ["cancel_active_by_run_tx"],
        "control-plane/crates/engine/src/command_handler.rs": [
            "record_phase_c_validation_outcome_tx", "record_external_catalog_warning_tx",
            "record_phase_c_validation_failure", "record_phase_c_lead_inventory_external_catalog_tx",
            "record_phase_b_dogfood_mediation_completion_rate_tx", "record_phase_b_dogfood_operator_guidance_sufficient_tx",
        ],
        "control-plane/crates/engine/src/executor.rs": [
            "record_lead_mediation_attempt_tx", "update_attempt_attribution",
            "record_mediation_late_output_ignored_tx", "record_mediation_retry_budget_exhausted_tx",
            "mediation.complete_with_attribution", "update_attempt_attribution_tx",
            "artifacts::insert_tx(&mut completion_tx",
        ],
        "control-plane/crates/engine/src/orchestrator.rs": ["record_duplicate_mediation_session_tx"],
        "control-plane/crates/db/migrations/031_p017_metric_inventory_and_attempt_attribution.sql": [
            "transcript_artifact_id", "total_cost_cents", "input_tokens", "output_tokens",
        ],
        "control-plane/crates/db/migrations/032_p017_per_attempt_artifact_linkage.sql": ["agent_execution_id"],
        "control-plane/crates/db/src/repos/artifacts.rs": ["list_by_agent_execution"],
        "control-plane/crates/db/src/repos/workflow_conflicts.rs": [
            "record_phase_c_validation_failure_tx", "record_duplicate_mediation_session_tx",
            "record_report_readback_completeness_tx", "record_phase_c_lead_inventory_external_catalog_tx",
            "record_mediation_late_output_ignored_tx", "record_mediation_retry_budget_exhausted_tx",
            "record_phase_b_dogfood_mediation_completion_rate_tx", "record_phase_b_dogfood_operator_guidance_sufficient_tx",
            "record_advisory_rejection_tx", "record_invalid_next_stage_hint_non_blocking_tx",
            "record_workflow_conflict_current_tx", "record_terminal_unverifiable_tx",
        ],
        "control-plane/crates/db/tests/proposal_017_workflow_conflict_persistence.rs": [
            "p017_phase_c_validation_outcome_metric_emits", "p017_lead_mediation_attempt_metric_emits",
            "p017_external_catalog_warning_metric_emits", "p017_per_attempt_cost_and_transcript_persisted",
            "p017_phase_c_validation_failure_metric_emits_without_run", "p017_duplicate_mediation_session_metric_emits",
            "p017_report_readback_completeness_metric_emits", "p017_phase_c_lead_inventory_external_catalog_metric_emits",
            "p017_mediation_late_output_ignored_metric_emits", "p017_mediation_retry_budget_exhausted_metric_emits",
            "p017_phase_b_dogfood_mediation_completion_rate_metric_emits", "p017_phase_b_dogfood_operator_guidance_sufficient_metric_emits",
            "p017_advisory_rejection_metrics_emit", "p017_workflow_conflict_current_metric_emits",
            "p017_terminal_unverifiable_metric_emits",
        ],
    }
    for rel, terms in file_checks.items():
        require_terms("P017", read_text("P017", root / rel, rel), terms, rel)


def check_p041_post_publish(root: Path, _args: list[str]) -> None:
    cp_root = root / "control-plane"
    fixtures = [
        "proposal-loop-basic", "implementation-refine-review", "approval-pause-resume",
        "retry-recovery-flow", "cancelled-or-blocked-run", "terminal-report-evidence",
        "projection-readback-surface",
    ]
    surfaces = [
        "canonical_domain_state", "projections", "graphql_readback",
        "mcp_report_readback", "artifact_identity", "operator_summary",
    ]
    generation_id = os.environ.get("P041_PUBLICATION_GENERATION_ID", "unscoped-fixture-replay")
    target = cp_root / "target"
    anchor = target.resolve()

    def validate_boundary(path: Path, label: str) -> None:
        if target.is_symlink():
            fail("proposal-041", "target is a symlink; refusing to prune or publish through a redirected root (SEC-P041-003).")
        if path.is_symlink():
            fail("proposal-041", f"{label} is a symlink; refusing to prune or publish through a redirected root (SEC-P041-003).")
        if path.exists() and not str(path.resolve()).startswith(str(anchor)):
            fail("proposal-041", f"{label} resolves outside control-plane/target/; refusing to prune or publish (SEC-P041-003).")

    sys.path.insert(0, os.environ["CHAINWORKS_P041_HELPERS"])
    import p041_control

    parity_root = cp_root / "target/parity"
    control_root = cp_root / "target/parity-control"
    work_root, shadow_root, reports_root = parity_root / "work", parity_root / "shadow", parity_root / "reports"
    generations_root = parity_root / "publication/generations"
    validate_boundary(parity_root, "target/parity")
    validate_boundary(control_root, "target/parity-control")

    def atomic_json(path: Path, value: dict) -> None:
        validate_boundary(path.parent, str(path.parent))
        p041_control.atomic_json(path, value)

    known_generations = {
        entry.name
        for d in (work_root, shadow_root, reports_root, generations_root)
        if d.is_dir()
        for entry in d.iterdir()
        if entry.is_dir()
    }
    ready_gens, blocked_manual_gens, other_blocked_gens = [], [], []
    for gid in sorted(known_generations):
        if gid == generation_id:
            continue
        gd_path = generations_root / gid / "p031-p041-parity-evidence.json"
        status = None
        if gd_path.exists():
            try:
                status = json.loads(gd_path.read_text()).get("overall_status")
            except (json.JSONDecodeError, OSError):
                pass
        if status == "ready_same_tree_verified":
            ready_gens.append(gid)
        elif status == "blocked_manual_recovery":
            blocked_manual_gens.append(gid)
        else:
            other_blocked_gens.append(gid)

    pruned = []
    for bucket in (ready_gens, other_blocked_gens):
        for gid in (sorted(bucket)[:-1] if len(bucket) > 1 else []):
            for sub in (work_root, shadow_root, reports_root):
                gdir = sub / gid
                if gdir.is_dir():
                    for sq in gdir.rglob("parity.sqlite"):
                        for suf in ("", "-wal", "-shm"):
                            try:
                                (sq.parent / (sq.name + suf)).unlink()
                            except FileNotFoundError:
                                pass
                    try:
                        shutil.rmtree(gdir)
                    except OSError as exc:
                        print(f"[WARN] proposal-041: unable to prune {gdir}: {exc}")
            gp = generations_root / gid
            if gp.is_dir():
                try:
                    shutil.rmtree(gp)
                except OSError as exc:
                    print(f"[WARN] proposal-041: unable to prune publication dir {gp}: {exc}")
            pruned.append(gid)
    if pruned:
        print(f"[INFO] proposal-041: pruned {len(pruned)} eligible abandoned generation(s): {pruned}")
    if blocked_manual_gens:
        print(f"[WARN] proposal-041: {len(blocked_manual_gens)} blocked_manual_recovery generation(s) preserved (never auto-pruned): {blocked_manual_gens}")

    def dir_size(d: Path) -> int:
        try:
            return sum(p.stat().st_size for p in d.rglob("*") if p.is_file())
        except OSError:
            return 0

    total_bytes = dir_size(parity_root)
    if total_bytes > 500 * 1024 * 1024:
        print(f"[WARN] proposal-041: parity artifact storage {total_bytes / (1024 * 1024):.1f} MB exceeds 500 MB budget")
        print("[WARN] proposal-041: preserved generation roots:")
        for gid in sorted(known_generations):
            gt = sum(dir_size(d / gid) for d in (work_root, shadow_root, reports_root) if (d / gid).is_dir())
            if gt > 0:
                print(f"[WARN]   generation={gid} size={gt / (1024 * 1024):.1f} MB")

    for idx, fid in enumerate(fixtures, 1):
        print(f"[INFO] [{idx}/7] parity {fid}")
        report_path = reports_root / generation_id / fid / "behavioral-diff-report.json"
        replay_path = work_root / generation_id / fid / "server-replay.json"
        for label_name, fpath, err_msg in (
            ("report", report_path, f"missing generated report target/parity/reports/{generation_id}/{fid}/behavioral-diff-report.json"),
            ("replay", replay_path, f"missing generated server replay target/parity/work/{generation_id}/{fid}/server-replay.json"),
        ):
            if not fpath.is_file():
                rel_p = fpath.relative_to(root)
                print(f"[FAIL] [{idx}/7] missing-evidence {fid} missing_path={rel_p} expected_producer=replay affected_fixture_or_surface={fid} next_action=rerun-after-replay-restored")
                fail("proposal-041", err_msg)
        report = json.loads(report_path.read_text())
        replay = json.loads(replay_path.read_text())
        if report.get("schema_version") != "behavioral-diff-report.v1":
            fail("proposal-041", f"bad schema_version in {report_path}")
        if replay.get("schema_version") != "server-replay.v1":
            fail("proposal-041", f"bad schema_version in {replay_path}")
        if report.get("run_fixture_id") != fid:
            fail("proposal-041", f"fixture mismatch in {report_path}")
        if replay.get("fixture_id") != fid:
            fail("proposal-041", f"fixture mismatch in {replay_path}")
        if report.get("server_replay_ref") != f"control-plane/target/parity/work/{generation_id}/{fid}/server-replay.json":
            fail("proposal-041", f"bad server_replay_ref in {report_path}")
        if report.get("verdict") != "ready":
            fail("proposal-041", f"non-ready verdict in {report_path}")
        if report.get("summary", {}).get("blocking_count") != 0:
            fail("proposal-041", f"blocking divergences in {report_path}")
        compared = {item.get("surface") for item in report.get("surface_comparisons", []) if item.get("status") == "matched"}
        if compared != set(surfaces):
            fail("proposal-041", f"fixture-bound surface comparisons incomplete in {report_path}: {sorted(compared)}")
        by_surf = {item.get("surface"): item for item in report.get("surface_comparisons", [])}
        if "graphql-server::schema::build_schema" not in json.dumps(by_surf["graphql_readback"].get("actual", {})):
            fail("proposal-041", f"graphql_readback was not collected through GraphQL owner in {report_path}")
        if "mcp-server::tools::reports::execute" not in json.dumps(by_surf["mcp_report_readback"].get("actual", {})):
            fail("proposal-041", f"mcp_report_readback was not collected through MCP owner in {report_path}")
        exec_in = report.get("executable_inputs", {})
        for k in ("frozen_workflow_snapshot_ref", "frozen_agent_catalog_snapshot_ref", "provider_profile_ref", "runtime_events_ref", "operator_decisions_ref"):
            if not exec_in.get(k):
                fail("proposal-041", f"missing executable input {k} in {report_path}")
        shadow_path = shadow_root / generation_id / fid / "live-shadow-report.json"
        if not shadow_path.is_file():
            fail("proposal-041", f"missing live shadow report {shadow_path}")
        shadow_rep = json.loads(shadow_path.read_text())
        if shadow_rep.get("schema_version") != "live-shadow-report.v1" or shadow_rep.get("mode") != "live_shadow":
            fail("proposal-041", f"bad live shadow schema_version/mode in {shadow_path}")
        sc = shadow_rep.get("shadow_contract", {})
        if sc.get("settles_production_stages") is not False:
            fail("proposal-041", f"shadow report does not prove non-settlement in {shadow_path}")
        for k in ("source_run_id", "shadow_run_id", "fixture_or_capture_id", "idempotency_key"):
            if not sc.get(k):
                fail("proposal-041", f"shadow report missing correlation key {k} in {shadow_path}")
        if sc.get("fixture_or_capture_id") != fid:
            fail("proposal-041", f"shadow report fixture correlation mismatch in {shadow_path}")
        print(f"[PASS] [{idx}/7] parity {fid}")

    tok_map = {"matched": "PASS", "diverged": "FAIL", "timed_out": "TIMEOUT", "missing_evidence": "MISS"}
    grid = {fid: {s: "MISS" for s in surfaces} for fid in fixtures}
    for fid in fixtures:
        rp = reports_root / generation_id / fid / "behavioral-diff-report.json"
        if rp.is_file():
            for cmp in json.loads(rp.read_text()).get("surface_comparisons", []):
                if cmp.get("surface"):
                    grid[fid][cmp["surface"]] = tok_map.get(cmp.get("status", ""), "FAIL")
    term_w = shutil.get_terminal_size((80, 24)).columns
    max_len = max(len(f) for f in fixtures)
    if term_w >= max_len + 2 + 9 * len(surfaces):
        abbr = ["canonical", "projection", "graphql", "mcp", "artifact", "summary"]
        print(f"[INFO] {'fixture':<{max_len}}  " + "".join(f"{a:<9}" for a in abbr))
        for fid in fixtures:
            print(f"[INFO] {fid:<{max_len}}  " + "".join(f"{grid[fid][s]:<9}" for s in surfaces))
    else:
        abbr = {"canonical_domain_state": "canon", "projections": "proj", "graphql_readback": "gql", "mcp_report_readback": "mcp", "artifact_identity": "art", "operator_summary": "sum"}
        short_tok = {"PASS": "P", "FAIL": "F", "MISS": "M", "SKIP": "S", "TIMEOUT": "T"}
        for fid in fixtures:
            print(f"[INFO] {fid}")
            print("[INFO]   " + " ".join(f"{abbr[s]}={short_tok.get(grid[fid][s], '?')}" for s in surfaces[:3]))
            print("[INFO]   " + " ".join(f"{abbr[s]}={short_tok.get(grid[fid][s], '?')}" for s in surfaces[3:]))
        print("[INFO] Legend: P=PASS F=FAIL\n[INFO] Legend: M=MISS S=SKIP T=TIMEOUT")

    passed_count = sum(1 for fid in fixtures if all(grid[fid][s] == "PASS" for s in surfaces))
    failed_count = sum(1 for fid in fixtures if any(grid[fid][s] not in ("PASS", "TIMEOUT") for s in surfaces))
    missing_count = sum(1 for fid in fixtures if any(grid[fid][s] == "MISS" for s in surfaces))

    row_path = parity_root / "publication/current/p031-phase-0-manifest-row.json"
    detail_path = parity_root / "publication/current/p031-p041-parity-evidence.json"
    row = load_json("proposal-041", row_path, "runtime row")
    detail = load_json("proposal-041", detail_path, "runtime detail")
    if row.get("schema_version") != "p031-phase-0-runtime-manifest-row.v1":
        fail("proposal-041", f"bad row schema_version: {row.get('schema_version')}")
    if detail.get("schema_version") != "p031-p041-parity-evidence.v1":
        fail("proposal-041", f"bad detail schema_version: {detail.get('schema_version')}")
    if row.get("id") != "p041_parity_evidence":
        fail("proposal-041", f"row.id must be p041_parity_evidence, got {row.get('id')}")
    if row.get("detail_schema_version") != detail.get("schema_version"):
        fail("proposal-041", f"row.detail_schema_version {row.get('detail_schema_version')} != detail.schema_version {detail.get('schema_version')}")
    if row.get("validation_status") != detail.get("overall_status"):
        fail("proposal-041", f"row.validation_status {row.get('validation_status')} != detail.overall_status {detail.get('overall_status')}")
    if row.get("publication_state") != detail.get("publication_state"):
        fail("proposal-041", "row.publication_state != detail.publication_state")
    if row.get("publication_generation_id") != detail.get("publication_generation_id"):
        fail("proposal-041", "row.publication_generation_id != detail.publication_generation_id")
    if detail.get("required_fixtures") != fixtures or detail.get("required_surfaces") != surfaces:
        fail("proposal-041", "detail.required_fixtures or required_surfaces mismatch")

    if row.get("validation_status") == "ready_same_tree_verified":
        def git_out(cmd: list[str], label: str) -> str:
            try:
                return subprocess.check_output(cmd, cwd=cp_root, stderr=subprocess.DEVNULL, text=True)
            except (subprocess.CalledProcessError, FileNotFoundError):
                fail("proposal-041", f"ready_same_tree_verified requires live git {label}")

        live_commit = git_out(["git", "rev-parse", "HEAD"], "HEAD").strip()
        live_tree = git_out(["git", "rev-parse", "HEAD^{tree}"], "HEAD^{tree}").strip()
        live_status = git_out(["git", "status", "--porcelain=v1", "--untracked-files=all"], "status snapshot")
        live_lines = sum(1 for ln in live_status.splitlines() if ln)
        live_sha = hashlib.sha256(live_status.encode()).hexdigest()
        if live_lines != 0:
            fail("proposal-041", "ready_same_tree_verified requires clean live git status")

        for art_name, art in (("row", row), ("detail", detail)):
            prov = art.get("provenance", {})
            if not isinstance(prov, dict):
                fail("proposal-041", f"{art_name}.provenance must be an object")
            for k in ("commit_sha", "tree_id", "status_snapshot_sha256"):
                val = prov.get(k, "")
                if not isinstance(val, str) or not val.strip():
                    fail("proposal-041", f"{art_name}.provenance.{k} is required for ready_same_tree_verified")
            if prov.get("commit_sha", "") != live_commit:
                fail("proposal-041", f"{art_name} commit_sha {prov.get('commit_sha', '')[:12]} does not match live HEAD {live_commit[:12]}")
            if prov.get("tree_id", "") != live_tree:
                fail("proposal-041", f"{art_name} tree_id {prov.get('tree_id', '')[:12]} does not match live HEAD^{{tree}} {live_tree[:12]}")
            if not prov.get("tree_clean") or prov.get("status_snapshot_line_count", 1) != 0:
                fail("proposal-041", f"ready_same_tree_verified requires tree_clean=true and status_snapshot_line_count=0 in {art_name}")
            if prov.get("status_snapshot_sha256") != live_sha:
                fail("proposal-041", f"{art_name}.provenance.status_snapshot_sha256 does not match live git status")
        for f in ("commit_sha", "tree_id", "tree_clean", "status_snapshot_sha256", "status_snapshot_line_count"):
            if row["provenance"].get(f) != detail["provenance"].get(f):
                fail("proposal-041", f"row.provenance.{f} != detail.provenance.{f}")

    prefix_map = {
        "ready_same_tree_verified": "PASS", "blocked_missing_evidence": "FAIL",
        "blocked_divergence": "FAIL", "blocked_manual_recovery": "FAIL",
        "blocked_dirty_tree": "WARN", "blocked_timeout": "WARN",
        "blocked_interrupted": "WARN", "blocked_in_progress": "INFO",
    }
    vstatus = row.get("validation_status", "")
    pfx = prefix_map.get(vstatus, "FAIL")
    now_ms = int(time.time() * 1000)
    atomic_json(control_root / "current-step.json", {
        "schema_version": "parity-control-current-step.v1", "generation": generation_id,
        "fixture": None, "step": "final_summary", "surface": None,
        "mode": "gate", "elapsed_ms": 0, "heartbeat_unix_ms": now_ms,
    })
    rel_marker = p041_control.release_marker(generation_id)
    rel_marker.update(overall_status=vstatus, written_at_unix_ms=now_ms)
    atomic_json(control_root / "release-marker.json", rel_marker)
    if vstatus != "ready_same_tree_verified":
        for reason in detail.get("blocking_reasons", []):
            print(f"[{pfx}] blocking_reason={reason}")
        for item in detail.get("missing_evidence", []):
            if isinstance(item, dict):
                print(
                    f"[{pfx}] missing_evidence missing_path={item.get('missing_path', 'unknown')}"
                    f" expected_producer={item.get('expected_producer', 'unknown')}"
                    f" affected_fixture_or_surface={item.get('affected_fixture_or_surface', 'unknown')}"
                    f" next_action={item.get('next_action', 'unknown')}"
                )
            else:
                print(f"[{pfx}] missing_evidence={item}")
    print(f"[{pfx}] status={vstatus} passed_fixtures={passed_count} failed_fixtures={failed_count} missing_evidence={missing_count}")
    print("[INFO] JSON-only evidence")
    print(f"[INFO] row={row_path.relative_to(cp_root)}")
    print(f"[INFO] detail={detail_path.relative_to(cp_root)}")
    if vstatus != "ready_same_tree_verified":
        fail("proposal-041", f"gate status is {vstatus}, not ready_same_tree_verified; inspect runtime detail at {detail_path.relative_to(cp_root)}")


def check_p043(root: Path, _args: list[str]) -> None:
    artifact = root / "docs/reference/query-projections-and-client-consumption-contract.md"
    text = read_text("proposal-043", artifact, "reference contract")
    for cells, label in (
        (["Implementation status", "Implemented"], "implementation status"),
        (["Readiness", "Ready with Risks"], "readiness"),
        (["Contract schema", "`p043-read-contract-v1`"], "contract schema"),
        (["Gate", "`./scripts/test-gate.sh proposal-043`"], "canonical gate"),
        (["Alias", "`./scripts/test-gate.sh p043`"], "gate alias"),
    ):
        row = "| " + " | ".join(cells) + " |"
        if row not in text:
            fail("proposal-043", f"reference contract missing row for {label}: {row}")
    for surface, status in {
        "Runs home": "Implemented", "Run detail": "Implemented", "Stage list / progress": "Implemented",
        "Stage detail": "Implemented", "Approval inbox": "Implemented", "Artifact viewer": "Implemented",
        "Report viewer": "Partial", "Runtime health": "Deferred", "Experiment comparison": "Deferred",
    }.items():
        if not re.search(rf"^\| {re.escape(surface)} \| .* \| {re.escape(status)} \| .* \|$", text, re.M):
            fail("proposal-043", f"matrix row for {surface} must exist with status {status}")
    for budget, (val, frag) in {
        "Initial read timeout": ("5 seconds", "unavailable"),
        "Command-completion refresh timeout": ("3 seconds", "stale"),
        "Foreground/reconnect refresh timeout": ("5 seconds", "refreshing"),
        "Projection-lag grace window": ("2 seconds", "projection_lag"),
        "Subscription disconnect grace window": ("10 seconds", "refreshing_disconnected"),
        "Bounded polling interval without subscription": ("5 seconds", "visible surfaces"),
        "Bounded polling backoff": ("5s, 10s, 20s, then 30s max", "fail closed"),
        "Stale/action-safety disable threshold": ("immediate", "Disable destructive/state-changing controls"),
        "Cutover rollback threshold": ("3 consecutive command-completion refresh timeouts or 2 minutes continuous `unavailable`", "Hold or roll back"),
    }.items():
        if not re.search(rf"^\| {re.escape(budget)} \| {re.escape(val)} \| .*{re.escape(frag)}.* \|$", text, re.M):
            fail("proposal-043", f"freshness budget row invalid or missing for {budget}")
    require_terms("proposal-043", text, [
        "Initial query failure to `unavailable` or `stale`", "Command-completion refresh timeout to `stale`",
        "Foreground/reconnect refresh timeout", "Projection lag action safety",
        "Subscription disconnect action safety", "Bounded polling fallback",
        "Unauthorized read behavior", "Stale/action-safety disable threshold",
        "Projection freshness fields", "`GqlRun` | `projectionPresent`, `projectionUpdatedAt`, `projectionLag`",
        "`GqlStageExecution` | `projectionPresent`, `projectionUpdatedAt`, `projectionLag`",
        "proposal_043_missing_projection_rows_are_explicit_lag_state", "projectionPresent=false", "projectionLag=true",
        "`runStatusChanged(runId:)`", "`stageStatusChanged(runId:)`", "`approvalRequested`",
        "`approvalResolved`", "`runtimeStatusChanged`",
        "Run status subscription", "Stage status subscription", "Approval resolved subscription",
        "Missing projection rows", "Sufficient for P031 event patching",
        "operator-only V1", "Projection parity", "Known holds", "Governed macOS UI surfaces ship",
        "read-only consumer", "Scope boundary:",
    ], "reference contract")
    forbid_terms("proposal-043", text, ["pending_external_readback", "local transcript files as a workaround"], "reference contract")


def check_p031(root: Path, _args: list[str]) -> None:
    req = [
        "docs/reference/p031-thin-ui-inventory.json",
        "docs/reference/p031-operator-write-path-guide.json",
        "docs/reference/p031-phase-0-artifact-manifest.json",
    ]
    for p in req:
        if not (root / p).is_file():
            fail("proposal-031", f"missing required artifact {p}")
    manifest = load_json("proposal-031", root / "docs/reference/p031-phase-0-artifact-manifest.json")
    for entry in manifest.get("entries", []):
        if not (root / entry["path"]).is_file():
            fail("proposal-031", f"missing required artifact {entry['path']}")


def check_p072(root: Path, _args: list[str]) -> None:
    combined = (
        read_text("proposal-072", root / "docs/reference/query-projections-and-client-consumption-contract.md")
        + "\n"
        + read_text("proposal-072", root / "docs/reference/ui-action-boundary.md")
    )
    require_terms("proposal-072", combined, [
        "The governed SwiftUI app is a GraphQL-only observer and approval console.",
        "approveApproval", "rejectApproval", "Non-approval GraphQL mutations are prohibited from governed UI code.",
    ], "stable UI boundary docs")
    forbid_terms("proposal-072", combined, [
        "Approval rows are diagnostic-read-only in P031. Interactive approval decisions require a separate non-MCP, non-GraphQL UI transport proposal.",
        "Governed macOS UI has no MCP calls, no GraphQL mutations, and no local mutation fallback.",
        "GraphQL mutation usage: 0 GraphQL mutations defined or invoked by governed UI code.",
    ], "stable UI boundary docs")
    inv = read_text("proposal-072", root / "docs/reference/p031-thin-ui-inventory.json")
    require_terms("proposal-072", inv, ["P072ApproveApproval", "P072RejectApproval"], "P031 inventory")


def check_p031_readiness(root: Path, _args: list[str]) -> None:
    failures: list[str] = []
    manifest = load_json("proposal-031-readiness", root / "docs/reference/p031-phase-0-artifact-manifest.json")
    if "pending" in str(manifest.get("status", "")).lower():
        failures.append(f"manifest status is not closeout-ready: {manifest.get('status')}")
    entries = {e.get("id"): e for e in manifest.get("entries", [])}
    for req in ("degraded_state_sanitized_screenshot", "report_payload_live_evidence", "dogfood_signoff_template"):
        if req not in entries:
            failures.append(f"manifest missing closeout artifact entry: {req}")
    for aid, entry in entries.items():
        st = str(entry.get("validation_status", ""))
        if re.search(r"(pending|template|limitation)", st, re.I):
            failures.append(f"{aid} validation_status is not closeout-ready: {st}")
    dogfood = (root / "docs/evidence/p031-dogfood-signoff.md").read_text()
    m = re.search(r"^Status:\s*(.+)$", dogfood, re.M)
    ds = m.group(1).strip() if m else "<missing>"
    if not re.search(r"(SIGNED|APPROVED|COMPLETE)", ds, re.I):
        failures.append(f"dogfood signoff is not signed/complete: {ds}")
    if re.search(r"^- \[ \]", dogfood, re.M):
        failures.append("dogfood checklist still has unchecked items")
    for p in ("docs/evidence/p031-degraded-state-evidence.md", "docs/evidence/p031-freshness-baseline.md", "docs/evidence/p031-ux-accessibility-signoff.md"):
        if re.search(r"(waiver pending|dogfood confirmation pending|assistive access limitation|No VoiceOver pass)", (root / p).read_text(), re.I):
            failures.append(f"{p} still contains release-closeout qualification")
    if failures:
        raise SystemExit("proposal-031-readiness failed:\n- " + "\n- ".join(failures))


def check_p046(root: Path, _args: list[str]) -> None:
    for art in ("CHAINWORKS_OUTPUT", "chainworks_output.json", "tmp_chainworks_output.json"):
        if (root / art).exists():
            fail("proposal-046", f"stale output artifact exists outside canonical meta-root: {art}")
    readback_path = root / "docs/evidence/rollout-contract/operator-readback/p046-session-graphql-full-surface.fixture.json"
    data = load_json("proposal-046", readback_path)
    lanes = data.get("parity_lanes", {})
    req_lanes = ["graphql", "run_report", "mcp", "release_receipt"]
    accepted = {"pass", "waived", "not_applicable", "fail", "timeout", "ready_for_phase3", "pending_phase3_validation", "not_applicable_phase3"}
    errors = []
    for lane in req_lanes:
        ld = lanes.get(lane)
        if ld is None:
            errors.append(f"Lane '{lane}' is missing from parity_lanes")
            continue
        st = ld.get("rolloutContractStatus", "missing")
        if st == "missing":
            errors.append(f"Lane '{lane}' is missing rolloutContractStatus")
        elif st == "hold":
            w = ld.get("rolloutContractWaiverState", "none")
            if not w or w == "none":
                errors.append(f"Lane '{lane}' is in hold without a waiver (rolloutContractWaiverState='{w}')")
        elif st not in accepted and not st.startswith(("ready", "pending")):
            errors.append(f"Lane '{lane}' has unrecognized rolloutContractStatus='{st}'")
    if errors:
        for e in errors:
            print(f"ERROR: {e}", file=sys.stderr)
        raise SystemExit(1)
    print(f"All {len(req_lanes)} lanes validated: " + ", ".join(f"{l}={lanes[l].get('rolloutContractStatus')}" for l in req_lanes))

    neg_dir = root / "docs/evidence/rollout-contract/negative"
    neg_names = [
        "p046-appkit-owns-graphql-task.json", "p046-authorization-recheck-transient-open.json",
        "p046-disabled-schema-client-unguarded.json", "p046-imprecise-connection-schema.graphql",
        "p046-missing-parent-run-authorization.json", "p046-missing-run-filter-subscription.json",
        "p046-raw-sensitive-generation-fields.graphql", "p046-reset-mutation-present.graphql",
        "p046-resync-churn.json", "p046-reversible-derived-reference.json",
        "p046-revoked-subscription-principal.json", "p046-slow-consumer-no-disconnect.json",
        "p046-swiftdata-persistence-leak.json", "p046-unbounded-metric-labels.json",
        "p046-unbounded-session-events.graphql", "p046-unbounded-sqlite-retry.json",
        "p046-unknown-event-type-redaction.json", "p046-unredacted-event-details.json",
    ]
    for nf in neg_names:
        np = neg_dir / nf
        if not np.is_file() or np.stat().st_size == 0:
            fail("proposal-046", f"required negative fixture missing or empty: {nf}")
        content = np.read_text(encoding="utf-8").strip()
        if nf.endswith(".graphql"):
            if not re.search(r"^\s*(type|query|mutation|subscription|interface|schema|directive|#)", content, re.M):
                fail("proposal-046", f"graphql negative fixture appears to lack real schema/query content: {nf}")
        else:
            if content in ("{}", "[]", ""):
                fail("proposal-046", f"negative fixture appears to be placeholder-only: {nf}")
            d = json.loads(content)
            if isinstance(d, dict) and d.get("placeholder") is True:
                fail("proposal-046", f"negative fixture appears to be placeholder-only: {nf}")

    gql_src = "\n".join(p.read_text(errors="ignore") for p in (root / "control-plane/crates/graphql-server/src").rglob("*.rs"))
    db_src = "\n".join(p.read_text(errors="ignore") for p in (root / "control-plane/crates/db/src").rglob("*.rs"))
    for metric in (
        "session_graphql_query_total", "session_graphql_query_duration_seconds",
        "session_graphql_sqlite_retry_total", "session_graphql_sqlite_retry_exhausted_total",
        "session_status_subscription_event_total", "session_status_subscription_emit_lag_seconds",
        "session_status_subscription_lag_total", "session_status_subscription_slow_consumer_disconnect_total",
        "session_health_warning_total", "session_event_redaction_total",
        "session_graphql_disabled_schema_guard_total", "session_graphql_reset_mutation_guard_total",
        "session_graphql_observability_query_success_rate",
    ):
        if metric not in gql_src and metric not in db_src:
            fail("proposal-046", f"metric '{metric}' not found in graphql-server or db source")
    if re.search(r"\b(?:async\s+)?fn reset_session\b", gql_src):
        fail("proposal-046", "resetSession mutation resolver found in graphql-server")
    sess_rs = read_text("proposal-046", root / "control-plane/crates/graphql-server/src/types/session.rs")
    for raw_f in ("provider_session_id", "binding_fingerprint", "invocation_owner_key"):
        if f"pub {raw_f}:" in sess_rs:
            fail("proposal-046", f"raw sensitive field '{raw_f}' exposed as GraphQL field")


def check_p051_scaffold(root: Path, _args: list[str]) -> None:
    lines = read_text("p051-scaffold", root / "docs/reference/xcode-mcp-bridge-pool.md").splitlines()
    stale_checks = [
        ("no SwiftUI changes", ["no swiftui changes", "no swift app ui changes", "no ui changes"]),
        ("debug_assert-only capability enforcement", ["debug_assert"]),
        ("path+mtime+size-only binary fingerprinting", ["path+mtime+size", "path, mtime, and size", "path mtime size"]),
        ("drop-on-corrupt observation behavior", ["drop-on-corrupt", "drop on corrupt", "drop corrupt"]),
        ("direct pgrep newest-Xcode selection", ["pgrep", "newest xcode"]),
        ("unbound same-uid-only shim authorization", ["same-uid-only", "same uid only"]),
    ]
    strict_checks = [
        ("backend per provider HTTP lease", ["per provider http lease", "per-provider http lease", "per active provider http lease"]),
        ("independent same-target leases/backends", ["independent leases and backends", "across independent leases and backends", "isolated leases/backends"]),
        ("lease-owned stdio backend", ["each lease has one stdio backend"]),
        ("per-lease backend failure semantics", ["fail only that lease", "fail only that lease with per-lease backend failure"]),
    ]
    allowed_ctx = (
        "absent", "concern", "fail", "forbid", "not only", "prohibit", "reject", "replace",
        "required", "resolution", "resolved", "security review", "scope_change", "stale",
        "strengthened", "threshold", "tightened",
    )
    stale = []
    for label, needles in stale_checks:
        if [i for i, l in enumerate(lines, 1) if any(n in l.lower() for n in needles) and not any(m in l.lower() for m in allowed_ctx)]:
            stale.append(label)
    for label, needles in strict_checks:
        hits = [i for i, l in enumerate(lines, 1) if any(n in l.lower() for n in needles)]
        if hits:
            stale.append(f"{label} at lines {hits}")
    if stale:
        fail("p051-scaffold", "docs/reference/xcode-mcp-bridge-pool.md still contains stale contrary guidance: " + ", ".join(stale))


def check_p053(root: Path, _args: list[str]) -> None:
    ev = root / "docs/evidence/053-bounded-acp-artifact-discovery-and-startup-latency"
    for fname in ("cap-validation.json", "security-checklist.md", "manual-latency-spot-check.md", "operator-clarity-evidence.md", "phase-1-retrospective.md"):
        if not (ev / fname).exists():
            fail("proposal-053", f"missing docs/evidence/053-bounded-acp-artifact-discovery-and-startup-latency/{fname}")
    data = json.loads((ev / "cap-validation.json").read_text())
    req = {
        "schema_version", "proposal_revision_id", "sampled_execution_ids", "source_query_or_extraction_method",
        "sample_coverage_by_workflow_template", "sample_coverage_by_agent_provider",
        "dependency_readiness_recorded_within_two_working_days", "dependency_escalations",
        "narrow_adapter_owner_when_needed", "phase_1_exposure_mode", "production_data_availability_status",
        "production_data_fallback_decision", "excluded_outputs", "per_output_bytes_p50", "per_output_bytes_p90",
        "per_output_bytes_p99", "aggregate_bytes_p50", "aggregate_bytes_p90", "aggregate_bytes_p99",
        "expected_output_spec_count_p90", "dependency_readiness", "chosen_max_expected_output_specs",
        "chosen_pre_prompt_metadata_timeout_ms", "chosen_pre_prompt_digest_budget_bytes",
        "chosen_max_exact_output_bytes", "chosen_max_provider_envelope_bytes",
        "chosen_max_aggregate_declared_output_bytes", "chosen_provider_envelope_buffer_policy",
        "workflow_output_size_policy_required", "fresh_and_reused_session_metadata_semantics_frozen",
        "discovery_filesystem_owner", "chosen_aggregate_acceptance_cap_bytes", "interface_freeze",
        "reviewer_signoff", "generated_at",
    }
    missing = sorted(req.difference(data))
    if missing:
        fail("proposal-053", f"cap-validation missing fields: {missing}")
    if not isinstance(data["sampled_execution_ids"], list) or not data["sampled_execution_ids"]:
        fail("proposal-053", "sampled_execution_ids must be a non-empty list")
    if data["dependency_readiness_recorded_within_two_working_days"] is not True:
        fail("proposal-053", "dependency_readiness_recorded_within_two_working_days must be true")
    if data["phase_1_exposure_mode"] not in {"gate_only_internal", "production_exposed"}:
        fail("proposal-053", "phase_1_exposure_mode must be gate_only_internal or production_exposed")
    if data["phase_1_exposure_mode"] == "production_exposed":
        if data.get("phase_1_exposure_decision", {}).get("production_shippable") is not True:
            fail("proposal-053", "production_exposed mode requires production_shippable=true")
        if data.get("production_data_availability_status") != "approved_replacement_sample":
            fail("proposal-053", "production_exposed mode requires approved replacement sample evidence")
        for k in ("per_output_bytes_p50", "per_output_bytes_p90", "per_output_bytes_p99", "aggregate_bytes_p50", "aggregate_bytes_p90", "aggregate_bytes_p99", "expected_output_spec_count_p90"):
            if data.get(k) is None:
                fail("proposal-053", f"production_exposed mode requires {k}")
    try:
        datetime.fromisoformat(data["generated_at"].replace("Z", "+00:00"))
    except Exception as exc:
        fail("proposal-053", f"generated_at must be ISO-8601 ({exc})")
    for dep in ("P037", "P050", "P057", "P058"):
        if dep not in data["dependency_readiness"] or data["dependency_readiness"][dep].get("status") not in {"ready", "ready_with_adapter", "blocked"}:
            fail("proposal-053", f"dependency_readiness.{dep} missing or invalid")
    for k in ("expected_output_spec", "pre_prompt_expected_output_metadata", "output_discovery_decision", "discovery_filesystem_operation_recorder", "git_manifest_runner", "captured_output_builder", "settle_agent_outputs_from_discovery_decisions", "discovery_filesystem_trait", "discovery_filesystem_fake"):
        if data["interface_freeze"].get(k) is not True:
            fail("proposal-053", f"interface_freeze.{k} must be true")
    for fname, needles in (
        ("security-checklist.md", ["Production exposure | Approved for P053 control-plane/API/readback behavior", "proposal_053_gate_uses_discovery_filesystem_trait_fake", "StaleExpectedOutput"]),
        ("manual-latency-spot-check.md", ["# P053 Manual Latency Spot-Check", "Reference Workspace Measurement", "8.9 GB", "126,643", "acp_pre_initialize_local_latency_ms=0", "Result:", "pre-`initialize`"]),
        ("operator-clarity-evidence.md", ["# P053 Operator Clarity Evidence", "Result:", "provider latency"]),
        ("phase-1-retrospective.md", ["# P053 Phase 1 Retrospective", "Decision:", "P069"]),
    ):
        require_terms("proposal-053", (ev / fname).read_text(), needles, fname)


def check_p057(root: Path, _args: list[str]) -> None:
    require_terms("proposal-057", (root / "docs/reference/test-gates.md").read_text(), [
        "### `proposal-057|p057`", "canonical artifact contracts", "active-index SQLite owner",
        "degraded output policy", "typed operator overrides", "GraphQL/MCP readback parity",
        "P037 control-plane evidence bucket", "Same-tree composed gates: `proposal-043` and `proposal-050`",
        "P057 prerequisite waiver: P054", "P057 prerequisite waiver: P056",
    ], "docs/reference/test-gates.md")


def check_p058(root: Path, _args: list[str]) -> None:
    require_terms("proposal-058", (root / "docs/reference/test-gates.md").read_text(), [
        "### `proposal-058|p058`", "ACP provider failure classification", "runtime facts",
        "artifact source-generation claims", "superseded_pending_retry", "GraphQL/MCP runtime-facts parity",
        "escalation_policy_v1 schema", "redaction_version", "policy compile validation",
    ], "docs/reference/test-gates.md")


def check_p064(root: Path, _args: list[str]) -> None:
    for rel, schema in (
        ("docs/proposals/064-control-artifacts/dogfood-baseline-20260421.v1.json", "p064_dogfood_baseline_v1"),
        ("docs/proposals/064-control-artifacts/phase-0-kickoff.v1.json", "p064_phase_0_kickoff_v1"),
    ):
        d = load_json("proposal-064", root / rel, rel)
        if d.get("schema_version") != schema or d.get("status") != "recorded":
            fail("proposal-064", f"{rel} invalid schema_version/status")
    mig = read_text("proposal-064", root / "control-plane/crates/db/migrations/033_p064_main_sync_and_knowledge_capsules.sql")
    require_terms("proposal-064", mig, [
        "main_sync_attempts", "worktree_mutation_barriers", "run_knowledge_capsules",
        "run_knowledge_capsule_attachments", "ALTER TABLE work_items ADD COLUMN worktree_access_mode",
        "ALTER TABLE background_leases ADD COLUMN worktree_resource_key", "idx_background_leases_worktree_owner",
    ], "migration")


# ── P075–P096 + Codex / Agent-Context / P103 ─────────────────────────────────────────────

def check_p075(root: Path, args: list[str]) -> None:
    allowlist_path = Path(args[0]) if args else root / "control-plane/crates/db/write-bypass-allowlist.toml"
    registry_path = Path(args[1]) if len(args) > 1 else root / "control-plane/crates/db/write-operation-registry.toml"
    allowlist = tomllib.loads(read_text("P075", allowlist_path))
    registry = tomllib.loads(read_text("P075", registry_path))
    current_phase = 8
    req_bypass = {"id", "owner", "reason", "scope", "path_pattern", "allowed_context", "retirement_criteria", "expires_after_phase"}
    seen_ids: set[str] = set()
    for idx, row in enumerate(allowlist.get("bypasses", []), 1):
        missing = sorted(req_bypass - row.keys())
        if missing:
            raise SystemExit(f"P075 allowlist row {idx} missing fields: {missing}")
        if row["id"] in seen_ids:
            raise SystemExit(f"P075 duplicate bypass id: {row['id']}")
        seen_ids.add(row["id"])
        for f in req_bypass - {"expires_after_phase"}:
            if not str(row[f]).strip():
                raise SystemExit(f"P075 bypass {row['id']} has empty {f}")
        if row["scope"] == "temporary_rollout":
            raise SystemExit(f"P075 bypass {row['id']} is a temporary_rollout entry; Phase 8 requires retiring all temporary rollout bypasses")
        if row["scope"] not in {"migrations", "tests", "startup_repair"}:
            raise SystemExit(f"P075 bypass {row['id']} has invalid scope {row['scope']}")
        if int(row["expires_after_phase"]) < current_phase:
            raise SystemExit(f"P075 bypass {row['id']} expired after phase {row['expires_after_phase']} (current phase {current_phase})")

    req_op = {"operation_name", "class", "replay_policy", "idempotency_key_kind", "duplicate_application_test_path"}
    registered: set[str] = set()
    cls_map: dict[str, str] = {}
    rep_map: dict[str, str] = {}
    for idx, row in enumerate(registry.get("operations", []), 1):
        missing = sorted(req_op - row.keys())
        if missing:
            raise SystemExit(f"P075 operation row {idx} missing fields: {missing}")
        name = str(row["operation_name"]).strip()
        if not name or name in registered:
            raise SystemExit(f"P075 invalid/duplicate operation_name at row {idx}: {name}")
        registered.add(name)
        cls_map[name], rep_map[name] = row["class"], row["replay_policy"]
        if row["class"] not in {"A", "B", "C", "D"} or row["replay_policy"] not in {"natural_key", "last_writer_wins", "checksum_idempotent", "caller_guarded", "telemetry_merge"}:
            raise SystemExit(f"P075 operation {name} invalid class/replay_policy")
        if not str(row["idempotency_key_kind"]).strip():
            raise SystemExit(f"P075 operation {name} missing idempotency_key_kind")
        dup = str(row["duplicate_application_test_path"]).strip()
        if row["replay_policy"] == "caller_guarded":
            if not dup or dup == "scripts/test-gate.sh::proposal-075_operation_registry_enforcement" or ("operation-duplicate-application-matrix.md#" in dup and name.replace(".", "-").replace("_", "-") not in dup):
                raise SystemExit(f"P075 caller_guarded operation {name} invalid duplicate_application_test_path: {dup}")

    for name, (ec, er) in {
        "projections.rebuild_approval_inbox": ("B", "last_writer_wins"),
        "projections.rebuild_run_summary": ("B", "last_writer_wins"),
        "projections.rebuild_stage_summaries": ("B", "last_writer_wins"),
        "projections.upsert_artifact_index_entry": ("B", "last_writer_wins"),
        "scheduler.record_db_writer_wait_observation": ("D", "telemetry_merge"),
        "storage_health.insert_write_pressure_snapshot": ("D", "telemetry_merge"),
    }.items():
        if cls_map.get(name) != ec or rep_map.get(name) != er:
            raise SystemExit(f"P075 operation {name} must be Class {ec}/{er}; got {cls_map.get(name)}/{rep_map.get(name)}")

    observed: set[str] = set()
    op_re = re.compile(r'(?:operation_name:\s*"([^"]+)"|class_a_operation\(\s*"([^"]+)"|begin_repository_transaction\(\s*pool\s*,\s*"([^"]+)"|execute_repository_write!\(\s*pool\s*,\s*"([^"]+)")')
    for rel_root in ("control-plane/crates/db/src", "control-plane/crates/engine/src", "control-plane/crates/mcp-server/src"):
        for path in (root / rel_root).rglob("*.rs"):
            if "tests" in path.parts:
                continue
            text = path.read_text().split("\n#[cfg(test)]", 1)[0]
            for m in op_re.finditer(text):
                nm = next(g for g in m.groups() if g)
                if not nm.startswith("test_"):
                    observed.add(nm)
    if observed - registered:
        raise SystemExit(f"P075 unregistered WriteOperation.operation_name literals: {sorted(observed - registered)}")

    direct_write_re = re.compile(r'(?:\bpool\.begin\(\)\.await\b|pool\.begin_with\(\s*"BEGIN IMMEDIATE"\s*\)|begin_immediate_with_retry\(|\.execute\((?:pool|&pool|&self\.pool)\))')
    executor_dir = root / "control-plane/crates/engine/src"
    executor_src = (executor_dir / "executor.rs").read_text()
    exec_test_mods = {executor_dir / "executor/tests/mod.rs": "#[cfg(test)]\nmod tests;"}
    for mod, fname in (("p039_readback_tests", "p039_readback.rs"), ("direct_file_ref_tests", "direct_file_ref.rs"), ("run_state_output_tests", "run_state.rs")):
        exec_test_mods[executor_dir / f"executor/tests/{fname}"] = f'#[cfg(test)]\n#[path = "executor/tests/{fname}"]\nmod {mod};'
    direct_sites = []
    for rel_root in ("control-plane/crates/db/src/repos", "control-plane/crates/engine/src", "control-plane/crates/daemon/src", "control-plane/crates/graphql-server/src", "control-plane/crates/mcp-server/src"):
        for path in (root / rel_root).rglob("*.rs"):
            if (decl := exec_test_mods.get(path)) and decl in executor_src:
                continue
            text = path.read_text().split("\n#[cfg(test)]", 1)[0]
            for m in direct_write_re.finditer(text):
                direct_sites.append(f"{path.relative_to(root / 'control-plane').as_posix()}:{text.count(chr(10), 0, m.start()) + 1}")
    if direct_sites:
        raise SystemExit("P075 runtime direct SQL write sites must route through DbWriter: " + ", ".join(sorted(direct_sites)))

    daemon_main = (root / "control-plane/crates/daemon/src/main.rs").read_text()
    require_terms("P075", daemon_main, [
        "db::writer::register_shared_writer(&pool, db_writer.clone()).await?",
        "CommandHandler::new_with_acp_capacity_and_db_writer", "Orchestrator::new_with_db_writer",
        "BackgroundExecutor::new_with_steward_runtime_inputs_and_db_writer", "RecoveryService::new_with_db_writer",
        "HostInterruptionService::with_capacity_config_runtime_cleanup_and_db_writer",
        "spawn_storage_write_pressure_rollup(pool.clone(), db_writer.heartbeat.clone())",
    ], "daemon/src/main.rs")
    writer_text = (root / "control-plane/crates/db/src/writer.rs").read_text()
    require_terms("P075", writer_text, ["P075 shared DbWriter is not registered", "shared_writer_for(pool).await", "telemetry_dropped_total", "coalesced_merged_total"], "writer.rs")
    proj_text = (root / "control-plane/crates/db/src/repos/projections.rs").read_text().split("\n#[cfg(test)]", 1)[0]
    for op in ("projections.rebuild_approval_inbox", "projections.rebuild_run_summary", "projections.rebuild_stage_summaries", "projections.upsert_artifact_index_entry"):
        if f'execute_repository_write!(\n        pool,\n        "{op}"' in proj_text or f'execute_repository_write!(pool, "{op}"' in proj_text:
            raise SystemExit(f"P075 production Class B operation {op} still bypasses coalescing helper")
    if "execute_repository_transaction_operation(pool, op, operation_name, work)" not in proj_text:
        raise SystemExit("P075 production projection writes must enter the transaction coalescing helper")
    sh_text = (root / "control-plane/crates/db/src/repos/storage_health.rs").read_text().split("\n#[cfg(test)]", 1)[0]
    sched_text = (root / "control-plane/crates/db/src/repos/scheduler.rs").read_text().split("\n#[cfg(test)]", 1)[0]
    for label, txt, op in (("storage_health.rs", sh_text, "storage_health.insert_write_pressure_snapshot"), ("scheduler.rs", sched_text, "scheduler.record_db_writer_wait_observation")):
        if f'execute_repository_write!(\n        pool,\n        "{op}"' in txt or f'execute_repository_write!(pool, "{op}"' in txt or "execute_repository_transaction_operation(" not in txt:
            raise SystemExit(f"P075 production Class D operation {op} in {label} must use DbWriter transaction helper")
    if "droppedTelemetryTotal" not in sh_text or "telemetryDroppedTotal" not in sh_text:
        raise SystemExit("P075 storageHealth must report real Class D telemetry drop counters")
    for req in ("record_live_write_pressure_rollup", "merge_write_pressure_payload", "TELEMETRY_SNAPSHOT_RETAIN_LATEST", "latestWindowLimit", "DELETE FROM storage_write_pressure_snapshots"):
        if req not in sh_text and req not in writer_text:
            raise SystemExit(f"P075 Class D rollup lifecycle is not wired: missing {req}")
    require_terms("P075", (root / "control-plane/crates/db/migrations/049_p075_storage_write_pressure_window_key.sql").read_text(), ["idx_storage_write_pressure_window_unique", "window_start, window_end"], "migration 049")

    ev_refs_raw = (root / "control-plane/crates/db/src/repos/evidence_spool_refs.rs").read_text()
    if "insert_idempotent_via_dbwriter" in ev_refs_raw:
        ev_refs = ev_refs_raw.split("\n#[cfg(test)]", 1)[0]
        for fn in ("insert_via_dbwriter", "insert_idempotent_via_dbwriter", "update_status_via_dbwriter"):
            body = ev_refs.split(f"pub async fn {fn}", 1)[1].split("pub async fn", 1)[0]
            if "begin_registered_immediate_transaction" in body or "insert_idempotent(&" in body:
                raise SystemExit(f"P075 {fn} must not re-enter registered transactions inside DbWriter work")

    local_sites = []
    for rel_root in ("control-plane/crates/engine/src", "control-plane/crates/mcp-server/src"):
        for path in (root / rel_root).rglob("*.rs"):
            text = path.read_text().split("\n#[cfg(test)]", 1)[0]
            for pat in (r"let\s+local_writer\s*=", r"let\s+writer\s*=\s*db::writer::DbWriter::new\(pool\.clone\(\)\)"):
                for m in re.finditer(pat, text):
                    local_sites.append(f"{path.relative_to(root / 'control-plane').as_posix()}:{text.count(chr(10), 0, m.start()) + 1}")
    if local_sites:
        raise SystemExit("P075 production runtime must not create per-call local DbWriter instances: " + ", ".join(sorted(local_sites)))
    for path in (root / "control-plane/crates/engine/src").rglob("*.rs"):
        text = path.read_text()
        for pat in (r'update_evidence_packet_json\([^;]+&encoded', r'evidence_packet_json\s*=\s*\?\d+[^;]+encoded'):
            if re.search(pat, text, re.DOTALL):
                raise SystemExit(f"P075 raw high-volume evidence appears to be written directly to SQLite in {path.relative_to(root / 'control-plane').as_posix()}")

    baseline_text = read_text("P075", root / "docs/evidence/p075/phase1-baseline.md", "baseline evidence")
    if "pending_live_canary" in baseline_text:
        raise SystemExit("P075 baseline evidence still contains pending_live_canary")
    require_terms("P075", baseline_text, [
        "write_lock_wait_p50", "write_lock_wait_p95", "busy_retry_rate", "command_latency_p50",
        "command_latency_p95", "wal_size_bytes", "transactionDurationP50Ms", "transactionDurationP95Ms",
        "storage_health_file_backed_canary_reports_lock_wal_and_writer_metrics",
    ], "baseline evidence")
    for marker in (
        r"\|\s*write_lock_wait_p50\s*\|[^|]*\|[^|]*\|\s*0\s*\|", r"\|\s*write_lock_wait_p95\s*\|[^|]*\|[^|]*\|\s*1\s*\|",
        r"\|\s*busy_retry_rate\s*\|[^|]*\|[^|]*\|\s*0\.0\s*\|", r"\|\s*command_latency_p50\s*\|[^|]*\|[^|]*\|\s*0\s*\|",
        r"\|\s*command_latency_p95\s*\|[^|]*\|[^|]*\|\s*2\s*\|", r"\|\s*wal_size_bytes\s*\|[^|]*\|[^|]*\|\s*45352\s*\|",
    ):
        if not re.search(marker, baseline_text):
            raise SystemExit(f"P075 baseline evidence missing numeric baseline matching {marker}")
    require_terms("P075", read_text("P075", root / "docs/evidence/p075/producer-inventory.md"), [
        "Failed-stage diagnostic packet", "ACP transcript capture", "tool_trace", "stdout", "stderr", "runtime_event", "model_delta", "delivery_readback",
    ], "producer inventory")
    print(f"P075 fail-closed registry check passed: {len(seen_ids)} bypasses, {len(registered)} operations, {len(observed)} observed db/src operation literals, 0 temporary rollout bypasses, runtime direct SQL scan clean")


def check_p076(root: Path, _args: list[str]) -> None:
    pfx = "proposal-076"
    path_fields = ("ledger_path", "budget_state_path", "known_issue_catalog_path", "generated_markdown_catalog_path", "lock_path", "rollup_report_path")
    retry_action_enum = {"none", "recommend_retry"}
    retry_result_enum = {"not_attempted", "not_allowed", "unknown", "accepted", "rejected", "advanced", "reblocked", "failed", "timeout_ambiguous"}
    retry_result_p076 = {"not_attempted", "not_allowed"}
    blocker_enum = {"human_gate", "substantive_output_contract", "stale_execution_truth", "projection_divergence", "provider_or_session_failure", "retry_identifier_shape", "unknown"}
    decision_enum = {"observe_only", "collect_evidence", "human_gate", "cooldown_exhausted", "budget_unavailable", "needs_systemic_fix", "needs_human_triage", "retry_disabled_pending_idempotency_contract", "poll_timeout", "skipped_lock_held", "skipped_backpressure"}
    ki_enum = {"observed", "retrying_within_budget", "cooldown_exhausted", "needs_systemic_fix", "needs_human_triage", "resolved_or_quiet", "archived"}
    readback_status_enum = {"no_observation_history", "observed", "readback_degraded", "budget_unavailable", "cooldown_exhausted", "needs_human_triage", "needs_systemic_fix", "retry_disabled_pending_idempotency_contract"}
    budget_status_enum = {"available", "cooldown", "budget_unavailable", "needs_human_triage", "needs_systemic_fix", "disabled_pending_idempotency_contract"}
    obs_v1_req = ("schema_version", "observation_id", "canonical_record_hash", "observed_at", "source", "daemon_ready", "policy_version", "writer_lock", "summary", "blocked_runs")
    obs_sum_req = ("observation_id", "observed_at", "run_id", "stage_id", "blocker_signature_id", "blocker_class", "policy_decision", "retry_action", "retry_result", "known_issue_status", "observation_path")
    obs_sum_known = set(obs_sum_req) | {"stage_execution_id", "failure_summary", "next_systemic_action", "evidence_report_id"}
    run_sum_req = (
        "run_id", "auto_retry_policy_status", "auto_retry_policy_decision", "auto_retry_observation_record_id",
        "auto_retry_observation_path", "auto_retry_blocker_signature_id", "auto_retry_blocker_class",
        "auto_retry_retry_budget_state", "auto_retry_last_retry_result", "auto_retry_known_issue_status",
        "auto_retry_next_systemic_action", "auto_retry_rollup_report_path", "auto_retry_human_gate_retry_attempt_total",
        "auto_retry_budget_unavailable_reason", "auto_retry_backpressure_skip_count", "auto_retry_readback_version",
        "oldest_planned_attempt_at", "planned_attempt_age_seconds", "unknown_attempt_count", "required_operator_settlement",
    )
    budget_req = ("run_id", "blocker_signature_id", "status", "window_hours", "max_attempts", "attempt_count", "remaining_attempts", "cooldown_until", "budget_state_path")
    budget_known = set(budget_req) | {"last_observation_id", "oldest_planned_attempt_at", "planned_attempt_age_seconds", "unknown_attempt_count", "required_operator_settlement", "budget_unavailable_reason"}
    diag_req = ("code", "severity", "message")
    diag_known = set(diag_req) | {"path", "run_id", "blocker_signature_id", "observation_id"}
    arb_known = {"schema_version", "generated_at", "version_negotiation", *path_fields, "diagnostics", "observations", "latest_by_run"}

    def is_rfc3339(v): return isinstance(v, str) and bool(re.match(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}", v))
    def is_abs(v): return isinstance(v, str) and v.startswith("/")
    def is_obs_id(v): return isinstance(v, str) and bool(re.match(r"^ar_obs_\d{8}T\d{6}Z_[0-9a-f]{12}$", v))

    def validate_obs_summary(obs: dict, label: str, allow_meta: bool = False) -> None:
        check_closed_shape(pfx, f"{label} observation_summary_v1", obs, obs_sum_req, obs_sum_known | ({"fixture_note"} if allow_meta else set()))
        for f in ("run_id", "stage_id", "blocker_signature_id"):
            if not isinstance(obs.get(f), str):
                fail(pfx, f"{label} observation_summary_v1 {f} must be string")
        for f, dom in (("blocker_class", blocker_enum), ("policy_decision", decision_enum), ("retry_action", retry_action_enum), ("retry_result", retry_result_enum), ("known_issue_status", ki_enum)):
            if obs.get(f) not in dom:
                fail(pfx, f"{label} observation_summary_v1 invalid {f}: {obs.get(f)!r}")
        if not is_obs_id(obs.get("observation_id", "")):
            fail(pfx, f"{label} observation_summary_v1 invalid observation_id: {obs.get('observation_id')!r}")
        if not is_rfc3339(obs.get("observed_at")):
            fail(pfx, f"{label} observation_summary_v1 observed_at must be RFC3339")
        if not is_abs(obs.get("observation_path")):
            fail(pfx, f"{label} observation_summary_v1 observation_path must be absolute path")
        for nf in ("stage_execution_id", "failure_summary", "next_systemic_action", "evidence_report_id"):
            if obs.get(nf) is not None and not isinstance(obs.get(nf), str):
                fail(pfx, f"{label} observation_summary_v1 {nf} must be string|null")

    def validate_diag(d: dict, label: str) -> None:
        check_closed_shape(pfx, f"{label} common_diagnostic_v1", d, diag_req, diag_known)
        if d.get("severity") not in {"info", "warning", "error"}:
            fail(pfx, f"{label} common_diagnostic_v1 invalid severity: {d.get('severity')!r}")
        for nf in ("path", "run_id", "blocker_signature_id", "observation_id"):
            if d.get(nf) is not None and not isinstance(d.get(nf), str):
                fail(pfx, f"{label} common_diagnostic_v1 {nf} must be string|null")

    def validate_arb(payload: dict, label: str) -> dict:
        arb = payload.get("auto_retry_readback")
        if not isinstance(arb, dict) or arb.get("schema_version") != "auto_retry_readback.v1" or not is_rfc3339(arb.get("generated_at")):
            fail(pfx, f"{label} invalid auto_retry_readback")
        extra = set(arb.keys()) - arb_known
        if extra:
            fail(pfx, f"{label} auto_retry_readback unknown fields: {extra}")
        for pf in path_fields:
            if not is_abs(arb.get(pf)):
                fail(pfx, f"{label} auto_retry_readback path field {pf!r} must be absolute")
        vn = arb.get("version_negotiation")
        if not isinstance(vn, dict) or any(f not in vn for f in ("selected_version", "supported_versions", "unsupported_versions")) or not isinstance(vn.get("supported_versions"), list) or not isinstance(vn.get("unsupported_versions"), list):
            fail(pfx, f"{label} invalid version_negotiation")
        for key in ("diagnostics", "observations", "latest_by_run"):
            if not isinstance(arb.get(key), list):
                fail(pfx, f"{label} {key} must be an array")
        for diag in arb["diagnostics"]:
            validate_diag(diag, label)
        for obs in arb["observations"]:
            validate_obs_summary(obs, label)
            if obs.get("retry_result") not in retry_result_p076:
                fail(pfx, f"{label} non-P076 retry_result: {obs.get('retry_result')!r}")
        for rs in arb["latest_by_run"]:
            check_closed_shape(pfx, f"{label} run_summary", rs, run_sum_req, set(run_sum_req))
            for int_f in ("auto_retry_human_gate_retry_attempt_total", "auto_retry_backpressure_skip_count"):
                if not isinstance(rs.get(int_f), int) or rs[int_f] < 0:
                    fail(pfx, f"{label} {int_f} must be non-negative int")
            if rs.get("auto_retry_policy_status") not in readback_status_enum:
                fail(pfx, f"{label} invalid auto_retry_policy_status")
            for nf, dom in (("auto_retry_policy_decision", decision_enum), ("auto_retry_blocker_class", blocker_enum), ("auto_retry_retry_budget_state", budget_status_enum), ("auto_retry_last_retry_result", retry_result_enum), ("auto_retry_known_issue_status", ki_enum)):
                if rs.get(nf) is not None and rs.get(nf) not in dom:
                    fail(pfx, f"{label} invalid {nf}: {rs.get(nf)!r}")
            if rs.get("oldest_planned_attempt_at") is not None and not is_rfc3339(rs.get("oldest_planned_attempt_at")):
                fail(pfx, f"{label} invalid oldest_planned_attempt_at")
            for nni in ("planned_attempt_age_seconds", "unknown_attempt_count"):
                v = rs.get(nni)
                if v is not None and (not isinstance(v, int) or v < 0):
                    fail(pfx, f"{label} {nni} must be non-negative int|null")
        return arb

    fixture = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p076-full-surface.fixture.json", "P076 operator-readback fixture")
    if fixture.get("rollout_contract_decision") == "release":
        fail(pfx, "rollout_contract_decision must not be 'release' for Phase 1 scaffolding")
    main_arb = validate_arb(fixture, "run_report")
    lanes = fixture.get("parity_lanes") or {}
    if "graphql" in lanes:
        fail(pfx, "parity_lanes must not contain 'graphql'")
    validate_arb(lanes.get("mcp") or {}, "mcp")
    validate_arb(lanes.get("release_receipt") or {}, "release_receipt")
    if not any(o.get("blocker_class") == "human_gate" and o.get("retry_action") == "none" for o in main_arb.get("observations", [])):
        fail(pfx, "fixture must prove human_gate observation with retry_action=none")
    statuses = {rs.get("auto_retry_policy_status") for rs in main_arb.get("latest_by_run", [])}
    if not {"no_observation_history", "readback_degraded"}.issubset(statuses):
        fail(pfx, "fixture must prove no_observation_history and readback_degraded in latest_by_run")
    sigs: dict[str, int] = {}
    for o in main_arb.get("observations", []):
        if o.get("blocker_signature_id"):
            sigs[o["blocker_signature_id"]] = sigs.get(o["blocker_signature_id"], 0) + 1
    if not any(v >= 2 for v in sigs.values()):
        fail(pfx, "fixture must have >=2 observations with the same blocker_signature_id")
    if not any(o.get("policy_decision") == "observe_only" for o in main_arb.get("observations", [])):
        fail(pfx, "fixture must include at least one observe_only observation")
    uv = (fixture.get("unsupported_version_error_sample") or {}).get("error") or {}
    if uv.get("code") != -32076 or uv.get("message") != "unsupported_version" or any(k not in (uv.get("data") or {}) for k in ("code", "supported_versions", "unsupported_versions", "requested_versions")):
        fail(pfx, "invalid unsupported_version_error_sample")

    br = fixture.get("budget_ref_v1_sample")
    if not isinstance(br, dict):
        fail(pfx, "missing budget_ref_v1_sample")
    check_closed_shape(pfx, "budget_ref_v1_sample budget_ref_v1", br, budget_req, budget_known | {"fixture_note"})
    if not isinstance(br.get("run_id"), str) or not isinstance(br.get("blocker_signature_id"), str) or br.get("status") not in budget_status_enum or not is_abs(br.get("budget_state_path")):
        fail(pfx, "invalid budget_ref_v1_sample scalars")
    if not isinstance(br.get("window_hours"), int) or br["window_hours"] <= 0 or any(not isinstance(br.get(f), int) or br[f] < 0 for f in ("max_attempts", "attempt_count", "remaining_attempts")):
        fail(pfx, "invalid budget_ref_v1_sample integers")
    if (br.get("cooldown_until") is not None and not is_rfc3339(br["cooldown_until"])) or (br.get("last_observation_id") is not None and not is_obs_id(br["last_observation_id"])) or (br.get("oldest_planned_attempt_at") is not None and not is_rfc3339(br["oldest_planned_attempt_at"])):
        fail(pfx, "invalid budget_ref_v1_sample timestamps/ids")
    for f in ("planned_attempt_age_seconds", "unknown_attempt_count"):
        if br.get(f) is not None and (not isinstance(br[f], int) or br[f] < 0):
            fail(pfx, f"invalid budget_ref_v1_sample {f}")
    for f in ("required_operator_settlement", "budget_unavailable_reason"):
        if br.get(f) is not None and not isinstance(br[f], str):
            fail(pfx, f"invalid budget_ref_v1_sample {f}")

    os_sample = fixture.get("observation_summary_v1_sample")
    if not isinstance(os_sample, dict):
        fail(pfx, "missing observation_summary_v1_sample")
    validate_obs_summary(os_sample, "observation_summary_v1_sample", allow_meta=True)

    svp = fixture.get("strict_validation_proof") or {}
    if svp.get("expected_outcome") != "rejected" or not (set((svp.get("sample_input") or {}).keys()) - obs_sum_known):
        fail(pfx, "invalid strict_validation_proof")
    pvp = fixture.get("permissive_validation_proof") or {}
    pvp_in = pvp.get("sample_input") or {}
    if pvp.get("expected_outcome") != "accepted_with_diagnostic" or any(f not in pvp_in for f in obs_sum_req) or not (set(pvp_in.keys()) - obs_sum_known) or pvp_in.get("blocker_class") not in blocker_enum or pvp_in.get("policy_decision") not in decision_enum:
        fail(pfx, "invalid permissive_validation_proof")

    drs = fixture.get("degraded_readback_sample") or {}
    if drs.get("schema_version") != "auto_retry_readback.v1" or any(not drs.get(pf) for pf in path_fields) or not isinstance(drs.get("diagnostics"), list) or not isinstance(drs.get("observations"), list) or not isinstance(drs.get("latest_by_run"), list):
        fail(pfx, "invalid degraded_readback_sample")
    for d in drs["diagnostics"]:
        validate_diag(d, "degraded_readback_sample")

    neg_dir = root / "docs/evidence/rollout-contract/negative"
    neg_names = (
        "p076-side-effect-retry-present.jsonl", "p076-human-gate-retried.jsonl", "p076-missing-schema-field.jsonl",
        "p076-invalid-enum-strict.jsonl", "p076-ledger-append-missing-newline.jsonl", "p076-missing-budget-ref-schema.json",
        "p076-missing-observation-summary-schema.json", "p076-missing-readback-lock-path.json",
        "p076-missing-readback-rollup-report-path.json", "p076-budget-failure-retried.json",
        "p076-backpressure-exceeded.json", "p076-human-gate-starvation.json",
        "p076-orphaned-planned-attempt-not-escalated.json", "p076-pid-reuse-lock-liveness-gap.json",
        "p076-poll-timeout-without-observation.json", "p076-retry-timeout-duplicate-not-suppressed.json",
        "p076-ledger-append-not-fsynced.json", "p076-markdown-catalog-as-authority.json",
        "p076-unsafe-stale-lock-recovery.json", "p076-unknown-field-strict.json",
    )
    for nf in neg_names:
        if not (neg_dir / nf).exists():
            fail(pfx, f"missing negative fixture {nf}")

    def jsonl_records(name: str) -> list[dict]:
        recs = []
        for ln in (neg_dir / name).read_text().splitlines():
            if ln.strip():
                try:
                    recs.append(json.loads(ln))
                except Exception:
                    pass
        return recs

    if not any(br.get("retry_result") not in retry_result_p076 for r in jsonl_records("p076-side-effect-retry-present.jsonl") for br in r.get("blocked_runs", [])):
        fail(pfx, "p076-side-effect-retry-present.jsonl missing non-P076 retry_result")
    if not any(br.get("blocker_class") == "human_gate" and br.get("retry_result") not in {None, "not_attempted"} for r in jsonl_records("p076-human-gate-retried.jsonl") for br in r.get("blocked_runs", [])):
        fail(pfx, "p076-human-gate-retried.jsonl missing human_gate retry")
    if (neg_dir / "p076-ledger-append-missing-newline.jsonl").read_bytes().endswith(b"\n"):
        fail(pfx, "p076-ledger-append-missing-newline.jsonl must not end with newline")
    if "lock_path" in (json.loads((neg_dir / "p076-missing-readback-lock-path.json").read_text()).get("auto_retry_readback") or {}):
        fail(pfx, "p076-missing-readback-lock-path.json must omit lock_path")
    if "rollup_report_path" in (json.loads((neg_dir / "p076-missing-readback-rollup-report-path.json").read_text()).get("auto_retry_readback") or {}):
        fail(pfx, "p076-missing-readback-rollup-report-path.json must omit rollup_report_path")
    for fname, marker in (
        ("p076-budget-failure-retried.json", "proves_budget_unavailable_should_block_retry"),
        ("p076-backpressure-exceeded.json", "proves_missing_skipped_work_record"),
        ("p076-poll-timeout-without-observation.json", "proves_missing_timeout_observation"),
        ("p076-unsafe-stale-lock-recovery.json", "proves_unsafe_stale_lock_recovery"),
    ):
        if not json.loads((neg_dir / fname).read_text()).get(marker):
            fail(pfx, f"{fname} missing {marker}")
    pid = json.loads((neg_dir / "p076-pid-reuse-lock-liveness-gap.json").read_text())
    if not pid.get("proves_pid_reuse_risk") or not isinstance(pid.get("missing_liveness_fields"), list):
        fail(pfx, "p076-pid-reuse-lock-liveness-gap.json missing markers")
    uf = json.loads((neg_dir / "p076-unknown-field-strict.json").read_text())
    uf_sample = uf.get("sample_record") or {}
    if uf.get("unknown_field_rejection_mode") != "strict" or not (set(uf_sample.keys()) - obs_sum_known) or [f for f in obs_sum_req if f not in uf_sample]:
        fail(pfx, "invalid p076-unknown-field-strict.json")
    try:
        validate_obs_summary(uf_sample, "p076-unknown-field-strict-sample")
        fail(pfx, "strict_validate_obs_summary failed to reject p076-unknown-field-strict.json")
    except SystemExit as exc:
        if "unknown fields" not in str(exc) and "strict mode" not in str(exc):
            raise
    if not any(br.get("blocker_class") not in blocker_enum for r in jsonl_records("p076-invalid-enum-strict.jsonl") for br in r.get("blocked_runs", [])):
        fail(pfx, "p076-invalid-enum-strict.jsonl missing invalid blocker_class")
    if not any(any(req not in r for req in obs_v1_req) for r in jsonl_records("p076-missing-schema-field.jsonl")):
        fail(pfx, "p076-missing-schema-field.jsonl missing omitted field")
    for fname, check_extra in (("p076-missing-observation-summary-schema.json", False), ("p076-missing-budget-ref-schema.json", True)):
        obs_list = json.loads((neg_dir / fname).read_text()).get("observations") or []
        if not obs_list:
            fail(pfx, f"{fname} must have at least one observation")
        o0 = obs_list[0]
        if not [f for f in obs_sum_req if f not in o0] and not (check_extra and (set(o0.keys()) - obs_sum_known)):
            fail(pfx, f"{fname} does not prove schema violation")
    print("proposal-076 all gate checks passed")


def check_p076_runtime(_root: Path, args: list[str]) -> None:
    rollup_dir, obs_dir = Path(args[0]), Path(args[1])
    rp = load_json("proposal-076", rollup_dir / "automation/auto-retry-rollup.json")
    issues = rp.get("issues") or []
    if rp.get("schema_version") != "auto-retry-rollup.v1" or len(issues) != 1 or issues[0].get("observation_count") != 2:
        fail("proposal-076", "rollup script validation failed")
    ledger = obs_dir / "automation/auto-retry-observations.jsonl"
    budget = obs_dir / "automation/auto-retry-budget.json"
    catalog = obs_dir / "automation/auto-retry-known-issues.json"
    markdown = obs_dir / "automation/auto-retry-known-issues.md"
    rollup = obs_dir / "automation/auto-retry-rollup.json"
    for p in (ledger, budget, catalog, markdown, rollup):
        if not p.exists():
            fail("proposal-076", f"observe writer did not create {p.name}")
    if not ledger.read_bytes().endswith(b"\n"):
        fail("proposal-076", "observe writer did not append newline-terminated JSONL")
    recs = [json.loads(ln) for ln in ledger.read_text().splitlines() if ln.strip()]
    if len(recs) != 1 or recs[0].get("schema_version") != "auto-retry-observation.v1" or not str(recs[0].get("canonical_record_hash", "")).startswith("sha256:"):
        fail("proposal-076", "observe writer emitted invalid observation record")
    for row in recs[0].get("blocked_runs", []):
        if row.get("retry_result") not in {"not_attempted", "not_allowed"} or (row.get("blocker_class") == "human_gate" and row.get("retry_action") != "none"):
            fail("proposal-076", "observe writer violated retry/human_gate policy")
    if json.loads(budget.read_text()).get("schema_version") != "auto-retry-budget.v1" or json.loads(catalog.read_text()).get("schema_version") != "auto-retry-known-issues.v1" or json.loads(rollup.read_text()).get("issue_count") != 2:
        fail("proposal-076", "observe writer emitted wrong budget/catalog/rollup")


def check_p078(root: Path, _args: list[str]) -> None:
    pfx = "proposal-078"
    fixture = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p078-full-surface.fixture.json")
    negative = load_json(pfx, root / "docs/evidence/rollout-contract/negative/p078-missing-side-effect-readback.json")
    a11y = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p078-macos-accessibility.fixture.json")

    def req_readback(payload: dict, field: str, label: str) -> None:
        v = payload.get(field)
        if not isinstance(v, dict) or v.get("schema_version", v.get("schemaVersion")) != "p078_side_effect_readback_v1" or "blocked" not in v or "effects" not in v or not v.get("blocked") or v.get("unresolved_count", v.get("unresolvedCount")) != 1:
            fail(pfx, f"{label} invalid side-effect readback")
        eff = v.get("effects")
        if not isinstance(eff, list) or not eff or eff[0].get("operator_next_action", eff[0].get("operatorNextAction")) != "effects.reconcile":
            fail(pfx, f"{label} side-effect readback missing effects.reconcile")

    lanes = fixture.get("parity_lanes") or {}
    req_readback(fixture, "side_effect_readback", "run_report")
    req_readback(lanes.get("mcp") or {}, "side_effect_readback", "mcp")
    req_readback(lanes.get("release_receipt") or {}, "side_effect_readback", "release_receipt")
    req_readback(lanes.get("graphql") or {}, "sideEffectReadback", "graphql")
    if "side_effect_readback" in negative or "sideEffectReadback" in negative:
        fail(pfx, "negative fixture unexpectedly contains side-effect readback")
    metrics = fixture.get("metrics") or []
    req_metrics = (
        "p078_release_side_effects_with_durable_intent_percent", "side_effect_intent_total", "side_effect_transition_total",
        "side_effect_retry_block_total", "side_effect_unresolved", "side_effect_unresolved_age_seconds",
        "side_effect_recovery_transition_total", "side_effect_settlement_latency_seconds", "startup_side_effect_recovery_total",
        "startup_side_effect_recovery_duration_seconds", "side_effect_ledger_readback_error_total",
        "side_effect_ledger_readback_circuit_open_total", "side_effect_evidence_spooled_bytes_total",
        "side_effect_evidence_disk_bytes", "side_effect_prepare_denied_total",
    )
    mnames = {m.get("name") for m in metrics if isinstance(m, dict)}
    for rm in req_metrics:
        if rm not in mnames:
            fail(pfx, f"rollout fixture missing operational metric {rm}")
    if any(m.get("cardinality_bound") != "effect_kind_status" for m in metrics):
        fail(pfx, "metric fixture must document effect_kind/status cardinality bound")

    side_effects_rs = read_text(pfx, root / "control-plane/crates/engine/src/side_effects.rs")
    executor_rs = read_text(pfx, root / "control-plane/crates/engine/src/executor.rs")
    effects_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/effects.rs")
    tools_mod_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/mod.rs")
    require_terms(pfx, side_effects_rs + executor_rs, list(req_metrics) + [
        "watchdog_pass().await", "run_unresolved_effects_preflight", "p078_expected_side_effect_evidence_v1",
        "p078_side_effect_evidence_manifest_v1", "p078_observed_evidence_summary_v1", "manifest_write_order",
        "run_with_lease_renewal", "p075_write_spool_file", "verify_p078_observed_evidence_summary",
        "mark_settled_evidence_failed", "P078_LEDGER_READBACK_CIRCUIT_THRESHOLD", "ledger_readback_circuit_open_until",
        "release-receipt.json", "stdout.log", "stderr.log", "git-ls-remote.json", "upload-readback.json",
        "archive-summary.json", "reconciliation-report.json",
    ], "engine executor/side_effects")
    for req in ("effects.mark_conflict", "handle_effects_mark_conflict"):
        if req not in effects_rs or req not in tools_mod_rs + effects_rs:
            fail(pfx, f"missing MCP conflict disposition marker {req}")
    haystack = "\n".join(read_text(pfx, root / p) for p in (
        "control-plane/crates/graphql-server/src/schema.rs", "control-plane/crates/mcp-server/src/tools/runs.rs",
        "Chainworks Forge/Models/ExecutionTruth.swift", "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift",
        "Chainworks Forge/Views/RunsHomeView.swift",
    ))
    require_terms(pfx, haystack, [
        "GqlSideEffectSummary", "observed_evidence_summary_json", "operator_next_action",
        "side_effect_readback", "SideEffectReadbackSummary", "P078SideEffectReadbackPresenter", "P078SideEffectReadbackCard",
    ], "readback surfaces")
    swift_text = "\n".join(p.read_text(errors="ignore") for p in (root / "Chainworks Forge").rglob("*.swift"))
    forbid_terms(pfx, swift_text, ["effects.mark_conflict", "effects.mark_unrecoverable", "effects.clear_after_manual_verification"], "Swift app")
    if a11y.get("schema_version") != "p078_macos_accessibility_view_hierarchy_v1":
        fail(pfx, "invalid macOS accessibility proof schema")
    els = a11y.get("elements") or []
    ids = {i.get("accessibility_identifier") for i in els if isinstance(i, dict)}
    for rid in ("p078-side-effect-readback-card", "p078-side-effect-sidebar-signal", "p078-side-effect-next-action", "p078-side-effect-diagnostics"):
        if rid not in ids:
            fail(pfx, f"macOS accessibility proof missing {rid}")
    if any(i.get("mutation_control") for i in els):
        fail(pfx, "macOS accessibility proof contains mutation control")
    for forb in ("reconcile", "retry", "clear", "push", "upload", "publish", "mcp_launch"):
        if forb not in a11y.get("forbidden_controls_absent", []):
            fail(pfx, f"macOS accessibility proof missing forbidden control check {forb}")


def check_p079(root: Path, _args: list[str]) -> None:
    pfx = "proposal-079"
    if not (root / "control-plane/crates/db/migrations/095_p079_output_contract_repair.sql").exists():
        fail(pfx, "missing control-plane/crates/db/migrations/095_p079_output_contract_repair.sql")
    if (root / "control-plane/crates/db/migrations/079_p079_output_contract_repair.sql").exists():
        fail(pfx, "stale duplicate migration version 079_p079_output_contract_repair.sql must not exist")
    for rel, terms in {
        "docs/reference/p079-repair-prompt-template.md": ["p079_repair_v1", "<<<UNTRUSTED_VALIDATOR_ERROR>>>", "[redacted:injection_marker]", "Production providers remain fail-closed"],
        "docs/reference/p079-recovery-attribution.md": ["Transcript recovery is always enabled", "DiscoveredArtifactSourceKind::ProviderEnvelope", "oversized_payload", "attribution_not_verified"],
        "docs/reference/p079-adapter-idempotency.md": ["output_contract_repair_leases", "output_contract_repair_fallback_parent_links", "reserved -> prompt_sent", "advisory posture cannot"],
        "docs/reference/test-gates.md": ["proposal-079|p079", "p079-swift-readback", "Proposal079ContractRepairReadbackTests", "p079-repair-prompt-template.md", "p079-recovery-attribution.md", "p079-adapter-idempotency.md"],
        "docs/reference/output-contracts-failure-evidence-and-recovery.md": [
            "implemented for the current safe repair/recovery scope", "production same-session repair remains fail-closed for advisory-only providers",
            "controlled provider fallback dispatch from frozen YAML policy", "projection artifact rebuild/recovery sweep",
            "independent plan-evidence purge", "retained under the existing run-meta lifecycle", "Retained Gate Aliases",
        ],
        "control-plane/crates/domain/src/output_contract_repair.rs": ["OutputContractRepairEvidence", "output_contract_repair.v1", "output_contract_repair_fallback_packet.v1", "p079_repair_v1"],
        "control-plane/crates/engine/src/executor.rs": ["output_contract_repair_prompt(", "p079_attempt_transcript_recovery(", "p079_provider_supports_enforced_permissions", "ValidOutputsFromRepair"],
        "control-plane/crates/db/src/metrics.rs": ["P079_REQUIRED_METRICS", "p079_output_repair_attempt_total", "p079_repair_transport_outcome_total", "p079_transcript_recovery_total", "p079_provider_fallback_attempt_total", "p079_eligible_output_failures_recovered_percent", "proposal_079_required_metric_names_are_declared_and_recordable", "record_p079_output_repair_attempt(", "record_p079_repair_terminal(", "record_p079_transcript_recovery("],
        "control-plane/crates/db/src/repos/output_contract_repair.rs": ["record_p079_output_repair_attempt(", "record_p079_repair_terminal(", "record_p079_repair_lease(", "record_p079_transcript_recovery(", "proposal_079_repair_repo_emits_operational_metrics"],
        "Chainworks Forge/Views/RunInspectorView.swift": ['GroupBox("Status")', 'GroupBox("Evidence")', 'GroupBox("Authority")', 'Button("Copy Path")', 'Button("Reveal in Finder")', "activateFileViewerSelecting"],
    }.items():
        require_terms(pfx, read_text(pfx, root / rel, rel), terms, rel)
    if (root / "docs/proposals/079-contract-aware-output-repair-and-provider-fallback.md").exists():
        fail(pfx, "retired P079 proposal file must not be the gate's operational source of truth")
    if (root / "docs/evidence/rollout-contract/p079/migration" / ("p079_v1-feature-" + "disabled-rowset.fixture.json")).exists():
        fail(pfx, "P079 must not retain feature-disabled migration evidence for core output repair")
    if not (root / "docs/evidence/rollout-contract/p079/migration/p079_v1-policy-flags-absent-rowset.fixture.json").exists():
        fail(pfx, "missing P079 policy-flags-absent legacy migration fixture")
    legacy_flag = "CHAINWORKS_P079_" + "OUTPUT_REPAIR_ENABLED"
    for rel_root in ("Chainworks Forge", "Chainworks ForgeTests", "control-plane/crates", "docs/reference", "docs/runbooks", "examples"):
        sr = root / rel_root
        if not sr.exists():
            continue
        for p in sr.rglob("*"):
            if not p.is_file() or any(part in {".build", "target", "DerivedData"} for part in p.parts):
                continue
            try:
                if legacy_flag in p.read_text():
                    fail(pfx, f"legacy output repair feature flag must not be referenced: {p.relative_to(root)}")
            except UnicodeDecodeError:
                pass
    for rel in (
        "Chainworks Forge/Engine/Readback/OutputContractRepair/OutputContractRepairEvidence.swift",
        "Chainworks Forge/Engine/Readback/OutputContractRepair/OutputContractRepairPresenter.swift",
        "Chainworks ForgeTests/Proposal079ContractRepairReadbackTests.swift",
    ):
        if not (root / rel).exists():
            fail(pfx, f"missing Swift readback file {rel}")
    print("proposal-079 static checks passed")


def check_p080(root: Path, _args: list[str]) -> None:
    mig = read_text("proposal-080", root / "control-plane/crates/db/migrations/086_p080_stale_execution_reconciliation.sql")
    if "read_only_operator" not in mig or "'agent'" in mig:
        fail("proposal-080", "migration principal_class CHECK constraint mismatch")
    cr = root / "docs/evidence/rollout-contract"
    op_fix = cr / "operator-readback/p080-full-surface.fixture.json"
    negs = sorted((cr / "negative").glob("p080-*.json"))
    rollout = sorted((root / "docs/evidence/rollout/p080").glob("*.json"))
    req_reports = [root / f"docs/evidence/rollout/p080/phase-{i}-soak-report.json" for i in range(1, 6)]
    errors: list[str] = []
    if not op_fix.exists():
        errors.append(f"missing required operator readback fixture: {op_fix.relative_to(root)}")
    if not rollout:
        errors.append("missing P080 rollout evidence JSON under docs/evidence/rollout/p080")
    for pr in req_reports:
        if not pr.exists():
            errors.append(f"missing required P080 phase report: {pr.relative_to(root)}")
    neg_contract = []
    for path in [op_fix, *negs, *rollout]:
        if not path.exists():
            continue
        txt = path.read_text()
        try:
            data = json.loads(txt)
        except Exception as exc:
            errors.append(f"invalid JSON in {path.relative_to(root)}: {exc}")
            continue
        if any(m in txt for m in PLACEHOLDER_MARKERS):
            errors.append(f"fixture still contains placeholder evidence: {path.relative_to(root)}")
        if path == op_fix:
            lanes = data.get("parity_lanes")
            if not isinstance(lanes, dict):
                errors.append(f"operator readback fixture lacks parity_lanes object: {path.relative_to(root)}")
            else:
                for lane in ("graphql", "mcp", "release_receipt"):
                    if lane not in lanes:
                        errors.append(f"operator readback fixture lacks {lane} lane: {path.relative_to(root)}")
        elif path in negs and (data.get("schema_version") == "rollout_contract_v1" or "placeholder_fixture_kind" in data):
            neg_contract.append(path)
            if data.get("schema_version") != "rollout_contract_v1" or not {"proposal-080", "p080"}.issubset(set(data.get("gate_aliases", []))):
                errors.append(f"negative fixture invalid: {path.relative_to(root)}")
        elif path in set(req_reports):
            if data.get("schema_version") != "p080_phase_soak_report_v1" or data.get("proposal_id") != "080" or not {"proposal-080", "p080"}.issubset(set(data.get("gate_aliases", []))) or data.get("status") not in {"passed", "not_promoted_current_scope"} or data.get("promotion_decision") not in {"promoted_current_scope", "not_promoted_current_scope"}:
                errors.append(f"P080 phase report invalid: {path.relative_to(root)}")
            if path.name in {"phase-4-soak-report.json", "phase-5-soak-report.json"} and (data.get("promotion_decision") != "not_promoted_current_scope" or data.get("fail_closed") is not True):
                errors.append(f"P080 follow-up phase not held fail-closed: {path.relative_to(root)}")
            if path.name in {"phase-1-soak-report.json", "phase-2-soak-report.json", "phase-3-soak-report.json"} and data.get("promotion_decision") != "promoted_current_scope":
                errors.append(f"P080 implemented phase must be promoted_current_scope: {path.relative_to(root)}")
    if len(neg_contract) < 20:
        errors.append(f"missing required P080 negative rollout-contract fixture inventory (found {len(neg_contract)}, expected >= 20)")
    if errors:
        for e in errors:
            print(f"proposal-080: FAIL — {e}")
        raise SystemExit(1)
    print("proposal-080: rollout fixture and evidence inventory verified")


def check_p081(root: Path, args: list[str]) -> None:
    sub = args[0]
    pfx = "P081"
    if sub == "fixtures":
        if not (root / "docs/reference/boundary-first-api-auth-contract.md").is_file():
            fail(pfx, "missing docs/reference/boundary-first-api-auth-contract.md")
        fx = load_json(pfx, root / "docs/reference/boundary-first-api-auth-contract.json")
        if fx.get("schema_version") != 1 or "matrix_id" not in fx or not fx.get("rows"):
            fail(pfx, "boundary fixture invalid header/rows")
        req_ids = (
            "p081.ui_operator.graphql_query.read", "p081.ui_operator.graphql_subscription.subscribe",
            "p081.ui_operator.graphql_mutation.approval_action", "p081.agent_operator.mcp_initialize.capability",
            "p081.agent_operator.mcp_tools_list.discovery", "p081.agent_operator.mcp_tools_call.command",
            "p081.automation.mcp_tools_list.discovery", "p081.automation.mcp_tools_call.command",
            "p081.observer.mcp_tools_call.compact_read", "p081.observer.graphql_query.read_only_opt_in",
            "p081.developer_break_glass.debug_endpoint.disabled",
        )
        present = {r["row_id"] for r in fx["rows"]}
        for r in req_ids:
            if r not in present:
                fail(pfx, f"required row '{r}' missing from fixture")
        print(f"P081: fixture valid - {len(fx['rows'])} rows, all {len(req_ids)} required rows present")

        rb = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p081-full-surface.fixture.json")
        if rb.get("schema_version") != "operator_readback_v1" or rb.get("proposal_id") != "proposal-081" or rb.get("rollout_contract_status") != "pass" or "placeholder" in rb or "placeholder_pending_implementation_evidence" in json.dumps(rb):
            fail(pfx, "operator readback fixture invalid or placeholder")
        gql = (rb.get("parity_lanes") or {}).get("graphql") or {}
        mcp = (rb.get("parity_lanes") or {}).get("mcp") or {}
        if not gql.get("operatorAlerts") or (gql.get("websocketPolicyReload") or {}).get("closeCode") != 4408 or not (mcp.get("operator_alerts_list") or {}).get("alerts_include_safe_mode"):
            fail(pfx, "operator readback parity_lanes missing required proofs")
        canary_text = read_text(pfx, root / "docs/evidence/boundary-policy-shadow-coverage/boundary-policy-canaries.yaml")
        require_terms(pfx, canary_text, ["schema_version: boundary_policy_canaries_v1", "expected_decision: allow_redacted"] + [f"row_id: {r}" for r in present], "boundary-policy-canaries.yaml")
        cov = load_json(pfx, root / "docs/evidence/boundary-policy-shadow-coverage/report.json")
        if cov.get("schema_version") != "boundary_policy_shadow_coverage_report_v1" or cov.get("matrix_id") != fx.get("matrix_id"):
            fail(pfx, "shadow coverage header/matrix_id mismatch")
        rows = cov.get("rows") or []
        if present - {r.get("row_id") for r in rows}:
            fail(pfx, f"shadow coverage missing matrix rows: {sorted(present - {r.get('row_id') for r in rows})}")
        for r in rows:
            if r.get("shadow_disagreement_count") != 0 or (not r.get("canary_covered") and int(r.get("observation_count") or 0) < 10):
                fail(pfx, f"shadow coverage check failed for {r.get('row_id')}")
        print("P081: operator readback and shadow coverage fixtures valid")

        haystack = "\n".join(p.read_text(errors="ignore") for p in (
            root / "scripts/test-gate.sh", root / "control-plane/crates/graphql-server/src/schema.rs",
            root / "control-plane/crates/graphql-server/src/server.rs", root / "control-plane/crates/mcp-server/src/server.rs",
            root / "control-plane/crates/db/src/repos/audit_log.rs", root / "control-plane/crates/daemon/src/main.rs",
        ) if p.exists())
        require_terms(pfx, haystack, [
            "SQLITE_CONTENTION_RETRY_EXHAUSTED", "E_AUDIT_UNAVAILABLE",
            "proposal_081_websocket_policy_reload_close_contract_is_explicit",
            "proposal_081_boundary_runtime_graphql_readback_is_bounded",
            "shutdown_drain_completes_within_deadline_exits_zero",
            "audit_log.append",
            "p081_idempotency_pending_sentinel_recovers_committed_unack_without_reexecution",
        ], "reliability proof inventory")
        print("P081: reliability proof inventory valid")
    elif sub in ("post", "metrics", "migrations", "daemon", "a11y"):
        if sub in ("post", "metrics"):
            metrics = read_text(pfx, root / "control-plane/crates/db/src/metrics.rs")
            require_terms(pfx, metrics, [
                '"boundary_policy_decision_latency_ms"', '("transport", transport)', '("caller_class", caller_class)',
                '("mode", mode)', '"boundary_commit_transaction_latency_ms"', '("action_kind", action_kind)',
                '("decision", decision)', '"operator_alert_clear_latency_ms"', '("alert_id", alert_id)',
                '("severity", severity)', 'record_p081_audit_log_append_failure(event_type: &str, transport: &str, mode: &str)',
                'event_type={event_type},transport={transport},mode={mode}',
            ], "metrics.rs")
            for rel in ("control-plane/crates/graphql-server/src/schema.rs", "control-plane/crates/mcp-server/src/tools/runtime.rs", "control-plane/crates/mcp-server/src/server.rs"):
                c = read_text(pfx, root / rel)
                if 'increment_counter("audit_log_append_failure_total")' in c:
                    fail(pfx, f"{rel} still records bare audit_log_append_failure_total")
                if "operator_alert_native_delivery" in c and any(s in c for s in ("record_p081_operator_alert_native_delivery", "graphql_operator_alerts", "mcp_operator_alerts")):
                    fail(pfx, f"{rel} still records native-delivery as readback availability")
            require_terms(pfx, read_text(pfx, root / "Chainworks Forge/Engine/NotificationService.swift"), [
                'metricName = "operator_alert_native_delivery_total"', 'surface: "macos_notification_service"',
                'result: "delivered"', 'result: "deduped"', 'result: "silenced"',
            ], "NotificationService.swift")
            print("P081: rollout metric labels and native-delivery semantics valid")
        if sub in ("post", "migrations"):
            for m in ("068_p081_audit_log.sql", "069_p081_audit_log_checkpoints.sql", "070_p081_caller_class.sql", "071_p081_approval_idempotency.sql", "072_p081_fix_payload_length_check.sql", "073_p081_approval_idempotency_request_hash.sql", "074_p081_mcp_command_idempotency.sql", "075_p081_command_journal_idempotency.sql"):
                if not (root / "control-plane/crates/db/migrations" / m).is_file():
                    fail(pfx, f"missing migration {m}")
        if sub in ("post", "daemon"):
            main_rs = read_text(pfx, root / "control-plane/crates/daemon/src/main.rs")
            if "McpServer::new_with_storage_writer_and_boundary_policy" not in main_rs or ("graphql_server::schema::build_schema_with_storage_writer_and_boundary_policy" not in main_rs and "graphql_server::schema::build_schema_with_storage_writer_boundary_policy_and_handle" not in main_rs):
                fail(pfx, "daemon must construct MCP/GraphQL with explicit BoundaryPolicy constructors")
            if re.search(r"McpServer::new_with_storage_writer\s*\(", main_rs) or re.search(r"graphql_server::schema::build_schema\s*\(", main_rs):
                fail(pfx, "production daemon must not use fail-open MCP/GraphQL constructors")
            print("P081: production daemon uses explicit BoundaryPolicy constructors")
        if sub in ("post", "a11y"):
            require_terms(pfx, read_text(pfx, root / "docs/reference/swift-macos-boundary-contract.md"), [
                "full_keyboard_access_redacted_nil_vs_ordinary_nil", "increase_contrast_redaction_state",
                "reduce_motion_alert_state", "operator_alert_fires_and_clears_hidden_window",
            ], "swift-macos-boundary-contract.md")
            print("P081: macOS accessibility contract source coverage valid")


def check_p082(root: Path, args: list[str]) -> None:
    if (root / "CHAINWORKS_OUTPUT").exists():
        raise SystemExit("FAILED: root-level CHAINWORKS_OUTPUT artifact must not be present in the worktree")
    matrix_text = read_text("FAILED", root / "docs/reference/recovery-retry-state-machine-test-matrix.md")
    scenarios = [f"P082-R{i:02d}" for i in range(1, 18)]
    reasons = [
        "resume_claim_status", "startup_requeue_once", "startup_requeue_exhausted", "invalid_stage_for_retry",
        "ignored_late_outputs", "duplicate_owner_repaired", "startup_stalled", "stale_repaired",
        "needs_effect_reconciliation", "requires_effect_reconciliation", "valid_identifier_guidance",
        "approval_pending_operator_action_required", "duplicate_mediation_owner_rejected",
        "cancel_active_stage_requested", "cancel_pending_approval_preserved", "cancel_side_effect_reconciliation_required",
        "cancel_startup_repair_converged", "cancelled_provider_late_output_ignored", "repair_crash_resume_idempotent",
    ]
    require_terms("FAILED", matrix_text, scenarios + reasons + [
        "p082_recovery_matrix_readback_v1", "p082_rejected_command_error_v1", "p082_retry_identifier_guidance_v1",
        "p082_late_output_settlement_v1", "p082_startup_repair_summary_v1", "command_journal.payload_json",
        "p082_recovery_matrix_readback", "p082_recovery_matrix_readbacks", "runs.get", "reports.get",
        "reports.get`: non-operator principals are denied before report lanes are loaded",
        "report://{run_id}`: non-operator principals are denied before the report resource payload is materialized",
        "p082_recovery_matrix_readback: null", "p082_recovery_matrix_readbacks: []", "ignored", "source_command_journal_id",
    ], "canonical matrix")
    if "This applies to `runs.get`, `reports.get`, `report://{run_id}`" in matrix_text or any("source_command_journal_id" in l and "string or null" in l for l in matrix_text.splitlines()):
        raise SystemExit("FAILED: canonical matrix principal gating or source_command_journal_id wording invalid")

    pos = load_json("FAILED", root / "docs/evidence/rollout-contract/operator-readback/p082-full-surface.fixture.json")
    if pos.get("schema_version") != "p082_operator_readback_fixture_v1" or "rollout_contract_readback" not in pos:
        raise SystemExit("FAILED: p082-full-surface.fixture.json header invalid")
    lanes = pos.get("lanes", {})
    payloads = {}
    for ln in ("runs_get", "reports_get", "report_resource", "run_report", "release_receipt"):
        pl = (lanes.get(ln) or {}).get("payload")
        if not isinstance(pl, dict):
            raise SystemExit(f"FAILED: p082-full-surface.fixture.json lane {ln} missing payload object")
        payloads[ln] = pl
    cjson = lambda v: json.dumps(v, sort_keys=True, separators=(",", ":"))
    rg = payloads["runs_get"]
    applicable = [r for r in (rg.get("p082_recovery_matrix_readbacks") or []) if isinstance(r, dict) and r.get("scenario_status") != "not_applicable"]
    if "p082_recovery_matrix_readback" not in rg or not isinstance(rg.get("p082_recovery_matrix_readbacks"), list) or not applicable:
        raise SystemExit("FAILED: runs_get lane payload invalid")
    latest = sorted(applicable, key=lambda r: (r.get("updated_at", ""), r.get("scenario_id", "")))[-1]
    if cjson(rg["p082_recovery_matrix_readback"]) != cjson(latest):
        raise SystemExit("FAILED: runs_get singular readback != latest applicable plural row")
    for rep in payloads["reports_get"].get("reports", []):
        if "p082_recovery_matrix_readback" in rep or not isinstance(rep.get("p082_recovery_matrix_readbacks"), list):
            raise SystemExit("FAILED: reports_get report entry invalid")
    for ln in ("reports_get", "report_resource", "run_report", "release_receipt"):
        if "p082_recovery_matrix_readback" in payloads[ln] or not isinstance(payloads[ln].get("p082_recovery_matrix_readbacks"), list):
            raise SystemExit(f"FAILED: {ln} lane payload singular/plural contract violated")
    for ln in ("report_resource", "run_report"):
        if cjson(payloads[ln]["p082_recovery_matrix_readbacks"]) != cjson(payloads["reports_get"]["p082_recovery_matrix_readbacks"]):
            raise SystemExit(f"FAILED: {ln} readbacks mismatch reports_get")
    if "rollout_contract_readback" not in payloads["release_receipt"] or any(k in payloads["release_receipt"] for k in ("recovery_commands", "retry_stage", "cancel_stage")):
        raise SystemExit("FAILED: release_receipt lane payload invalid")
    fa = pos.get("fixture_assertions", {})
    if any(c not in fa.get("required_reason_codes", []) for c in reasons) or any(s not in fa.get("required_scenario_ids", []) for s in scenarios):
        raise SystemExit("FAILED: p082-full-surface.fixture.json fixture_assertions incomplete")

    def walk(v):
        if isinstance(v, dict):
            yield v
            for c in v.values():
                yield from walk(c)
        elif isinstance(v, list):
            for c in v:
                yield from walk(c)

    for obj in walk(pos):
        if obj.get("schema_version") == "p082_startup_repair_summary_v1" and (not isinstance(obj.get("source_command_journal_id"), str) or not obj["source_command_journal_id"]):
            raise SystemExit("FAILED: startup repair summaries must use non-empty string source_command_journal_id")
        if obj.get("schema_version") == "p082_retry_identifier_guidance_v1" and obj.get("provided_identifier_kind") == "stage_execution_id":
            raise SystemExit("FAILED: must use provided_identifier_kind=stage_execution_uuid")

    neg_codes = (
        "p082_missing_matrix_row", "p082_missing_db_engine_readback_assertion", "p082_release_side_effect_retry_not_fail_closed",
        "p082_blind_automatic_retry", "p082_missing_readback_reason", "p082_missing_rollout_contract_operator_fields",
        "p082_graphql_required_without_contract", "p082_duplicate_requeue_without_idempotency", "p082_missing_cancel_crash_rows",
        "p082_rejected_command_payload_mutation", "p082_lane_field_name_drift", "p082_missing_nested_subcontract",
        "p082_xcode_grace_missing_operator_message", "p082_malformed_command_error_envelope",
        "p082_missing_startup_requeue_exhausted_row", "p082_cancel_late_output_mutates_active_projection",
    )
    neg_dir = root / "docs/evidence/rollout-contract/negative"
    for code in neg_codes:
        fname = code.replace("_", "-") + ".json"
        neg = load_json("FAILED", neg_dir / fname, fname)
        if neg.get("schema_version") != "p082_negative_fixture_v1" or any(f not in neg for f in ("fixture_id", "expected_failure_code", "mutated_contract_or_matrix", "assertion")) or neg.get("expected_failure_code") not in set(neg_codes):
            raise SystemExit(f"FAILED: negative fixture {fname} invalid schema/code")
        ass = neg.get("assertion", "")
        if len(ass) < 20 or not any(kw in ass.lower() for kw in ("gate", "must fail", "must not", "must be rejected", "must be detected")):
            raise SystemExit(f"FAILED: negative fixture {fname} assertion invalid")

    db_test = read_text("FAILED", root / "control-plane/crates/db/tests/proposal_082_recovery_retry_matrix.rs")
    require_terms("FAILED", db_test, [
        "p082_sec_high1_nested_subcontract_injection_is_stripped", "p082_sec_medium1_tampered_startup_repair_readback_produces_tamper_detected_row",
        "p082_omitted_optional_subcontract_keys_do_not_reach_readback_lanes", "p082_r05_stale_xcode_startup_accessor_derives_operator_message",
        "p082_r01_startup_requeue_crash_replay_requeues_same_generation", "p082_r16_startup_requeue_exhausted_non_replay_holds_without_duplicating_work",
        "p082_required_matrix_metrics_are_emitted_from_readback_accessor", "p082_gate_harness_emits_gate_result_per_scenario_assertion",
        "p082_r15_crash_after_session_invalidation_before_idempotency_row_recovers", "p082_r15_crash_after_work_item_status_mutation_is_idempotent",
        "p082_r15_crash_after_command_journal_error_settlement_readback_derives_correctly", "p082_r15_crash_after_cancellation_settlement_log_update_readback_accessible",
        "p082_r15_crash_after_side_effect_hold_recording_blocks_retry", "p082_r15_crash_after_readback_projection_write_no_duplicate_rows",
        "p082_r05_pre_session_repair_uses_work_item_payload_owner",
    ], "db P082 test")
    dom_test = read_text("FAILED", root / "control-plane/crates/domain/tests/proposal_082_recovery_retry_matrix.rs")
    for fn in ("p082_neg_malformed_envelope_missing_reason_code_is_rejected", "p082_neg_non_canonical_scenario_id_rejected_by_parser", "p082_neg_empty_next_action_for_non_not_applicable_is_rejected", "p082_neg_validate_readback_v1_shape_rejects_tampered_field_values") + tuple(f"p082_r{n:02d}_contract" for n in range(1, 18)):
        if f"fn {fn}(" not in dom_test:
            raise SystemExit(f"FAILED: domain contract target missing fn {fn}(")
    if "fn p082_full_surface_fixture_all_readbacks_pass_schema_validation(" not in read_text("FAILED", root / "control-plane/crates/engine/tests/proposal_082_recovery_retry_matrix.rs"):
        raise SystemExit("FAILED: engine target missing direct Cargo fixture materialization/schema proof")
    rm_rs = read_text("FAILED", root / "control-plane/crates/domain/src/recovery_matrix.rs")
    require_terms("FAILED", rm_rs, [
        "REASON_STARTUP_REQUEUE_ONCE", "REASON_STARTUP_REQUEUE_EXHAUSTED", "REASON_INVALID_STAGE_FOR_RETRY",
        "ALL_REASON_CODES", "SCENARIO_IDS", "SCHEMA_READBACK_V1", "SCHEMA_REJECTED_COMMAND_ERROR_V1",
        "STANDARD_STARTUP_GRACE_SECONDS", "XCODE_STARTUP_GRACE_SECONDS", "XCODE_STARTUP_GRACE_WARN_SECONDS",
        "XCODE_STARTUP_GRACE_CRITICAL_SECONDS", "validate_readback_v1_shape",
        '"P082-R05" => Some(&[SOURCE_KEY_WORK_ITEMS_STARTUP_RECOVERY])',
    ], "recovery_matrix.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/mcp-server/src/tools/runs.rs"), ["p082_recovery_matrix_readback", "p082_recovery_matrix_readbacks"], "runs.rs")
    reports_rs = read_text("FAILED", root / "control-plane/crates/mcp-server/src/tools/reports.rs")
    require_terms("FAILED", reports_rs, [
        "p082_recovery_matrix_readbacks_json", "p082_recovery_matrix_readback_json",
        "pub async fn p082_recovery_matrix_readbacks_json", '"reports": reports',
        '"p082_recovery_matrix_readbacks": p082_readbacks', "principal_class: &auth::PrincipalClass",
        "p082_recovery_matrix_readbacks_json(pool, artifact.run_id, principal_class", '"run_report"', '"p082_recovery_matrix_readbacks".to_string()',
    ], "reports.rs")
    srv_rs = read_text("FAILED", root / "control-plane/crates/mcp-server/src/server.rs")
    if '"p082_recovery_matrix_readbacks": p082_recovery_matrix_readbacks' not in srv_rs and '"p082_recovery_matrix_readbacks".into()' not in srv_rs:
        raise SystemExit("FAILED: server.rs missing p082_recovery_matrix_readbacks wiring")
    require_terms("FAILED", srv_rs, ["p082_report_resource_includes_plural_readbacks_not_singular", "p082_report_resource_non_empty_readbacks_when_startup_repair_exists", "p082_report_resource_run_report_artifact_empty_for_non_operator"], "server.rs")
    met_rs = read_text("FAILED", root / "control-plane/crates/db/src/metrics.rs")
    require_terms("FAILED", met_rs, [
        "P082_REQUIRED_METRICS", "p082_recovery_matrix_rows_with_db_engine_readback_coverage_percent",
        "p082_recovery_matrix_gate_result_total", "p082_recovery_reason_readback_total", "p082_recovery_mutation_rejected_total",
        "p082_release_side_effect_retry_block_total", "p082_late_output_quarantine_total", "p082_recovery_idempotency_replay_total",
        "p082_recovery_state_age_seconds", "record_p082_recovery_matrix_coverage_percent",
        "record_p082_recovery_matrix_gate_result", "record_p082_recovery_state_age_seconds",
        "record_p082_recovery_matrix_gate_result(scenario_id: &str, status: &str)",
    ], "metrics.rs")
    if "record_p082_recovery_state_age_seconds(\n    scenario_id: &str," not in met_rs and "record_p082_recovery_state_age_seconds(scenario_id: &str, reason_code: &str, age_seconds: u64)" not in met_rs:
        raise SystemExit("FAILED: metrics.rs record_p082_recovery_state_age_seconds signature mismatch")
    p082_rm = read_text("FAILED", root / "control-plane/crates/db/src/repos/p082_recovery_matrix.rs")
    require_terms("FAILED", p082_rm, ["record_p082_recovery_matrix_coverage_percent", "record_p082_recovery_state_age_seconds", "work_items.payload_json.p061_startup_recovery"], "p082_recovery_matrix.rs")
    forbid_terms("FAILED", p082_rm, ["record_p082_recovery_matrix_gate_result", "p082_r16_held"], "p082_recovery_matrix.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/mcp-server/tests/proposal_082_recovery_readback.rs"), ["p082_reports_get_run_report_artifact_includes_plural_readbacks", "p082_reports_get_run_report_artifact_empty_for_agent_and_observer"], "mcp P082 test")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/engine/src/cancellation.rs"), ["set_readback_startup_repair", "P082-R14", "list_unresolved_for_run(pool", "update_cancellation_settlement_log"], "cancellation.rs")
    eng_text = engine_integration_text(root, args[0] if args else None)
    require_terms("FAILED", eng_text, [
        "p082_cancel_run_with_unresolved_side_effect_stays_cancelling_until_reconciled",
        "p082_r14_begin_settlement_persists_startup_repair_summary",
        "test_cancel_run_phase1_cancels_agent_executions_and_running_work_items",
        "test_cancel_run_finalize_closes_live_session_via_runtime_manager",
    ], "engine integration tests")
    wi_rs = read_text("FAILED", root / "control-plane/crates/db/src/repos/work_items.rs")
    if "p082_r16_held" in wi_rs or "work_items.payload_json.p061_startup_recovery" not in wi_rs:
        raise SystemExit("FAILED: work_items.rs R16/R05 storage owner check failed")
    require_terms("FAILED", read_text("FAILED", root / "scripts/test-gate.sh"), [
        "p082_emit_gate_result_metric", "p082_emit_gate_results_from_cargo_output", "p082_emit_interrupted_gate_results",
        'status="%s"', '"passed"', '"failed"', '"interrupted"',
    ], "scripts/test-gate.sh")
    print("P082 gate: all static checks passed")


def check_p083(root: Path, args: list[str]) -> None:
    pfx = "proposal-083"
    if args and args[0] == "corpus":
        sources = [
            "docs/reference/execution-truth-and-recovery.md", "docs/reference/rust-control-plane.md",
            "docs/reference/mcp-northbound-control-plane-server.md", "docs/reference/query-projections-and-client-consumption-contract.md",
            "docs/reference/p083/schema-version-evolution-policy.md", "docs/evidence/083/README.md", "docs/evidence/083/rollout-contract-v1.json",
        ]
        src_text = "\n".join((root / s).read_text() for s in sources if (root / s).exists())
        declared = {
            p.rstrip("`.,") for p in re.findall(r"docs/evidence/[^\"' )\],}]+", src_text)
        }
        declared = {p for p in declared if p.startswith("docs/evidence/083") or "p083" in Path(p).name}
        for d, pred in ((root / "docs/evidence/083", lambda p: True), (root / "docs/evidence/rollout-contract", lambda p: "p083" in p.name)):
            if d.exists():
                declared.update(p.relative_to(root).as_posix() for p in d.rglob("*") if p.is_file() and pred(p))
        if not declared:
            fail(pfx, "stable evidence corpus is empty")
        missing = [p for p in sorted(declared) if not (root / p).exists()]
        if missing:
            for p in missing:
                print(f"proposal-083: missing evidence path: {p}")
            fail(pfx, f"FAIL — stable evidence corpus is incomplete ({len(missing)} missing of {len(declared)})")
        print(f"proposal-083: stable evidence corpus verified ({len(declared)} paths)")
        return

    migs = [
        "087_p083_001_artifact_lineage_report_kind.sql", "088_p083_002_command_idempotency_generations.sql",
        "089_p083_003_shutdown_receipts_and_signals.sql", "090_p083_004_cancel_late_output_overflow.sql",
        "091_p083_005_enforcement_and_rollback.sql", "092_p083_006_durable_monotonic_clock.sql",
        "093_p083_007_provider_cancellation_intent_and_process_fate.sql", "094_p083_008_signal_dispatching_state.sql",
    ]
    mig_dir = root / "control-plane/crates/db/migrations"
    for f in migs:
        if not (mig_dir / f).exists():
            fail(pfx, f"missing migration {f}")
    require_terms(pfx, read_text(pfx, root / "control-plane/crates/db/src/repos/rollout_contract_checks.rs"), migs, "P083_MIGRATIONS")
    gql_types = read_text(pfx, root / "control-plane/crates/graphql-server/src/types/p083.rs")
    require_terms(pfx, gql_types, [
        "validate_rollback_disposition_v1", "to_value", 'Scalar(name = "CallerRequestId")',
        'graphql(name = "DenialReason", rename_items = "snake_case")', 'graphql(name = "DenialPayload")',
        'graphql(name = "ProviderSessionShutdownPayload")', 'graphql(name = "RunsCancelPayload")',
        'graphql(name = "StagesRetryPayload")', 'graphql(name = "SideEffectsForceReconcilePayload")',
        'graphql(name = "P083RollbackExecutionPayload")', 'graphql(name = "P083SetEnforcementModePayload")',
        'graphql(name = "RunsRetryPayload")', 'graphql(name = "P083RollbackTargetMode", rename_items = "snake_case")',
        'graphql(name = "P083EnforcementMode", rename_items = "snake_case")', "pub target_enforcement_mode: String",
    ], "types/p083.rs")
    if "pub rollback_mode: String" in gql_types:
        fail(pfx, "GraphQL rollback payload still exposes rollback_mode")
    handler = read_text(pfx, root / "control-plane/crates/engine/src/command_handler.rs")
    if handler.count("acquire_tx") < 3 or "baseline_sample_id" not in handler:
        fail(pfx, "command_handler.rs missing acquire_tx or baseline_sample_id")
    daemon_main = read_text(pfx, root / "control-plane/crates/daemon/src/main.rs")
    require_terms(pfx, daemon_main, ["monotonic_clock_ms()", "baseline_generation", "wall_clock_iso8601"], "daemon/src/main.rs")
    clk_mig = read_text(pfx, mig_dir / "092_p083_006_durable_monotonic_clock.sql")
    require_terms(pfx, clk_mig, ["baseline_generation INTEGER NOT NULL", "wall_clock_iso8601 TEXT NOT NULL", "clock_skew_ms INTEGER NOT NULL", "'periodic'", "'fallback_wall_only'", "durable_monotonic_clock_samples_baseline_generation_uniq"], "092 clock migration")
    forbid_terms(pfx, clk_mig, ["'checkpoint'", "'rollback_detected'", "'stale_fallback'"], "092 clock migration")
    for mn in ("089_p083_003_shutdown_receipts_and_signals.sql", "093_p083_007_provider_cancellation_intent_and_process_fate.sql", "094_p083_008_signal_dispatching_state.sql"):
        if "baseline_sample_id TEXT" not in read_text(pfx, mig_dir / mn):
            fail(pfx, f"{mn} missing baseline_sample_id")

    runs_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/runs.rs")
    stages_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/stages.rs")
    approvals_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/approvals.rs")
    for fn in (
        "runs.cancel.input", "runs.cancel.output", "runs.retry.input", "runs.retry.output",
        "stages.retry.input", "stages.retry.output", "approvals.resolve.input", "approvals.resolve.output",
        "side_effects.force_reconcile.input", "side_effects.force_reconcile.output",
        "provider_session.shutdown.input", "provider_session.shutdown.output",
        "provider_session.mark_process_absent.input", "provider_session.mark_process_absent.output",
        "p083.rollback_execution.input", "p083.rollback_execution.output",
        "p083.set_enforcement_mode.input", "p083.set_enforcement_mode.output",
    ):
        if not (root / f"docs/reference/mcp/p083/{fn}.schema.json").exists():
            fail(pfx, f"MCP lifecycle schema missing {fn}.schema.json")
    stable_txt = "\n".join((root / p).read_text() for p in ("docs/reference/execution-truth-and-recovery.md", "docs/reference/mcp-northbound-control-plane-server.md", "docs/reference/rust-control-plane.md", "docs/reference/query-projections-and-client-consumption-contract.md", "docs/evidence/083/README.md") if (root / p).exists())
    if "provider_session.mark_process_absent" not in stable_txt or 'name: "provider_session.mark_process_absent"' not in runs_rs:
        fail(pfx, "provider_session.mark_process_absent missing from docs or runs.rs")
    for sname, src, req_t, forb_t in (
        ("runs.rs", runs_rs, ['"required": ["run_id", "caller_request_id"]', '"required": ["provider_session_id", "caller_request_id"]', '"required": ["side_effect_id", "decision_json", "caller_request_id"]', '"required": ["provider_session_id", "cancellation_epoch", "caller_request_id"]', 'params["caller_request_id"]', 'params["side_effect_id"]', '"required": ["target_enforcement_mode", "caller_request_id"]', '"target_enforcement_mode"', 'params["target_enforcement_mode"]'], ['"required": ["run_id", "request_id"]', '"required": ["provider_session_id", "reason", "request_id"]', '"required": ["effect_id", "request_id", "decision_json"]', '"required": ["provider_session_id", "cancellation_epoch", "request_id"]', '"required": ["rollback_mode", "reason", "request_id"]', '"required": ["enforcement_mode", "reason", "request_id"]']),
        ("stages.rs", stages_rs, ['"required": ["stage_execution_id", "caller_request_id"]', 'params["stage_execution_id"]', 'params["caller_request_id"]'], ['"required": ["run_id", "stage_id", "request_id"]', 'params["request_id"]']),
        ("approvals.rs", approvals_rs, ['"required": ["approval_id", "resolution", "caller_request_id"]', '"enum": ["approve", "reject"]', 'params["caller_request_id"]'], ['"required": ["decision", "request_id"]', 'params["request_id"]']),
    ):
        require_terms(pfx, src, req_t + ["p083_lifecycle_output_schema()"], sname)
        forbid_terms(pfx, src, forb_t, sname)

    gql_schema = read_text(pfx, root / "control-plane/crates/graphql-server/src/schema.rs")
    require_terms(pfx, gql_schema, [
        "target_enforcement_mode: GqlP083RollbackTargetMode", "target_mode: GqlP083EnforcementMode",
        "caller_request_id: CallerRequestId", "async fn runs_cancel", "run_id: ID", "async fn approvals_resolve",
        "resolution: ApprovalResolution", "async fn side_effects_force_reconcile", "side_effect_id: ID",
        "decision_json: String", "async fn stages_retry", "stage_execution_id: ID",
    ], "graphql-server/src/schema.rs")
    def arg_lines(start_fn: str, end_fn: str) -> set[str]:
        body = gql_schema.split(start_fn, 1)[1].split(end_fn, 1)[0].split(") -> Result", 1)[0]
        return {l.strip().rstrip(",") for l in body.splitlines()}
    ps_args = arg_lines("async fn provider_session_shutdown", "async fn p083_rollback_execution")
    rr_args = arg_lines("async fn runs_retry", "async fn stages_retry")
    sr_args = arg_lines("async fn stages_retry", "async fn side_effects_force_reconcile")
    se_args = arg_lines("async fn side_effects_force_reconcile", "async fn p083_mark_provider_session_process_absent")
    ma_args = arg_lines("async fn p083_mark_provider_session_process_absent", ") -> Result")
    if "caller_request_id: CallerRequestId" not in ps_args or "reason: String" in ps_args or "request_id: String" in ps_args:
        fail(pfx, "providerSessionShutdown GraphQL args invalid")
    if "caller_request_id: CallerRequestId" not in rr_args or "request_id: String" in rr_args:
        fail(pfx, "runsRetry GraphQL args invalid")
    if not {"stage_execution_id: ID", "caller_request_id: CallerRequestId"}.issubset(sr_args):
        fail(pfx, "stagesRetry GraphQL args invalid")
    if not {"side_effect_id: ID", "caller_request_id: CallerRequestId", "decision_json: String"}.issubset(se_args):
        fail(pfx, "sideEffectsForceReconcile GraphQL args invalid")
    if "caller_request_id: CallerRequestId" not in ma_args:
        fail(pfx, "mark-process-absent GraphQL args invalid")

    rb_h = handler.split("async fn handle_p083_rollback_execution", 1)[1].split("async fn handle_p083_set_enforcement_mode", 1)[0]
    sm_h = handler.split("async fn handle_p083_set_enforcement_mode", 1)[1].split("async fn handle_retry_run", 1)[0]
    fr_h = handler.split("async fn handle_force_reconcile_side_effect", 1)[1].split("async fn handle_shutdown_provider_session", 1)[0]
    if '"target_enforcement_mode"' not in rb_h or "target_enforcement_mode, reason, principal_id, request_id" not in rb_h or '"target_mode"' not in sm_h:
        fail(pfx, "rollback/set-enforcement handler contract invalid")
    if '"decision_json_digest"' not in fr_h or '"side_effect_id"' not in fr_h or '("effect_id", serde_json::Value::String(c.effect_id.clone()))' in fr_h:
        fail(pfx, "side_effects.force_reconcile intent hash invalid")
    if any('("reason", serde_json::Value::String(c.reason.clone()))' in t for t in (rb_h, sm_h)):
        fail(pfx, "intent hash must exclude diagnostic reason")
    if "target_enforcement_mode TEXT NOT NULL" not in read_text(pfx, mig_dir / "091_p083_005_enforcement_and_rollback.sql"):
        fail(pfx, "091 migration missing target_enforcement_mode TEXT NOT NULL")

    require_terms(pfx, read_text(pfx, root / "docs/reference/p083/schema-version-evolution-policy.md"), [
        "append-only version semantics", "Same-version changes may add optional fields only",
        "A schema version must be bumped", "Readers must keep prior supported versions readable",
        "Unknown `schema_version` values are diagnostics",
    ], "H004 policy")
    sf = load_json(pfx, root / "docs/evidence/083/api/schema-version-evolution-policy.fixture.json")
    if not {"same_version_optional_additive_field", "same_version_required_field_change", "prior_version_readability", "unknown_schema_version"}.issubset({c.get("case_id") for c in sf.get("cases", [])}):
        fail(pfx, "H004 fixture missing cases")
    require_terms(pfx, read_text(pfx, root / "control-plane/crates/db/tests/proposal_083_migrations.rs"), [
        "p083_h003_artifact_lineage_migration_is_create_table_posture",
        "p083_h003_supported_store_has_no_preexisting_artifact_lineage_rows",
        "cancel_late_output_overflow_concurrent_writers_accumulate_one_latch_key", "projection_mutation_blocked",
    ], "proposal_083_migrations.rs")
    cmds_rs = read_text(pfx, root / "control-plane/crates/domain/src/commands.rs")
    require_terms(pfx, cmds_rs, [
        'command: "provider_session.mark_process_absent"', "p083_ttl_policy_covers_all_nine_commands",
        "p083_failed_terminal_retry_policy_covers_all_nine_commands", "p083_provider_session_mark_process_absent_has_cooldown_policy",
    ], "domain/src/commands.rs")

    sd = load_json(pfx, root / "docs/evidence/083/swift/pre-p083-copied-store-transition-signoff.fixture.json")
    req_classes = {"empty_first_launch_store", "active_run_with_stage_and_agent_rows_store", "historical_artifacts_and_reports_store", "approval_pending_store", "provider_session_history_store"}
    entries = sd.get("representative_store_matrix", [])
    if {e.get("store_class") for e in entries} != req_classes or sd.get("global_assertions", {}).get("lifecycle_bearing_roots_receive_mutable_lifecycle_modelcontext") is not False:
        fail(pfx, "copied pre-P083 SwiftData transition signoff mismatch")
    for e in entries:
        if not all(re.fullmatch(r"sha256:[0-9a-f]{64}", e.get(f, "")) for f in ("input_store_hash", "migrated_store_hash")) or e.get("launch_result") != "pass" or e.get("migration_result") != "pass" or e.get("lifecycle_modelcontext_leakage") is not False or e.get("store_origin") not in {"copied_pre_p083_store", "generated_representative_copy"}:
            fail(pfx, f"SwiftData signoff entry invalid: {e.get('store_class')}")

    h009 = load_json(pfx, root / "docs/evidence/083/reliability/h009-external-side-effect-composition.fixture.json")
    req_cmds = {"runs.cancel", "runs.retry", "stages.retry", "approvals.resolve", "side_effects.force_reconcile", "provider_session.shutdown", "provider_session.mark_process_absent", "p083.rollback_execution", "p083.set_enforcement_mode"}
    if {e.get("command") for e in h009.get("commands", [])} != req_cmds:
        fail(pfx, "H009 command coverage mismatch")
    for c in req_cmds:
        if f'command: "{c}"' not in cmds_rs:
            fail(pfx, f"H009 command missing from domain policy: {c}")
    for e in h009.get("commands", []):
        if any(not e.get(f) for f in ("external_effect_kind", "planned_rows", "receipt_rows", "replay_recovery_expectation", "idempotency_boundary")) or not isinstance(e.get("planned_rows"), list) or not all(e["planned_rows"]) or not isinstance(e.get("receipt_rows"), list) or not all(e["receipt_rows"]) or not (e.get("crash_between_commit_and_external_action_fixture") or {}).get("fixture_id") or not (e.get("crash_between_commit_and_external_action_fixture") or {}).get("crash_window"):
            fail(pfx, f"H009 entry invalid: {e.get('command')}")

    require_terms(pfx, read_text(pfx, root / "Chainworks Forge/Chainworks_ForgeApp.swift"), [
        "P083RunCommands", 'CommandMenu("Run")', 'Button("Cancel Run")', 'Button("Retry Run")',
        'Button("Retry Stage")', 'Button("Resolve Approval")', 'Button("Shutdown Provider Session")',
        'Button("Retry Identity Check")', "FocusedValueKey",
    ], "Chainworks_ForgeApp.swift")
    require_terms(pfx, read_text(pfx, root / "Chainworks Forge/Views/RunsHomeView.swift"), [
        'Label("Run Actions", systemImage: "play.circle")', "focusedSceneValue(\\.p083RunCommandState",
        "focusedSceneValue(\\.p083RunCommandActions", "p083CopyLifecycleCommandGuidance",
        "selectedRunDetailTab = .approvals", "Tool: provider_session.mark_process_absent",
        "cancellation_epoch:", "caller_request_id: <lowercase-uuidv4>",
    ], "RunsHomeView.swift")
    print("proposal-083: macOS Run menu and toolbar parity static proof verified")


def check_p084(root: Path, _args: list[str]) -> None:
    pfx = "proposal-084"
    check_unique_migrations(pfx, root)
    tpl_text = read_text(pfx, root / "docs/reference/executable-rollout-gate-template.md")
    for req in ("rollout_contract_v1", "rollout_contract_check_v1", "operator_readback_v1", "schema_version", "applicability", "gate_aliases", "hold_conditions", "rollback_disposition", "metrics", "cutover", "safe path"):
        if req.lower() not in tpl_text.lower():
            fail(pfx, f"template missing required section or term: {req!r}")
    status_line = next((l for l in tpl_text.splitlines() if l.startswith("| `status` | enum |")), "")
    for st in ("pass", "fail", "waived", "not_applicable", "timeout", "cancelled", "missing_contract", "tamper_detected", "stale"):
        if f"`{st}`" not in status_line:
            fail(pfx, f"rollout_contract_check_v1 status enum missing {st!r}")
    linter = root / "scripts/lint-rollout-contract"
    if not linter.exists():
        fail(pfx, "missing scripts/lint-rollout-contract")
    for rel in (
        "missing-hold-and-rollback.json", "missing-metrics-p017-style.json", "missing-operator-decision-fields.json",
        "invalid-cutover-applicable-to.json", "missing-required-surfaces.json", "unsafe-path-and-command.json", "windows-traversal-path.json",
    ):
        full = root / "docs/evidence/rollout-contract/negative" / rel
        if not full.exists():
            fail(pfx, f"missing negative fixture {rel}")
        res = subprocess.run([sys.executable, str(linter), str(full)], capture_output=True, text=True)
        if res.returncode == 0:
            fail(pfx, f"linter passed on negative fixture {rel}")
    for rel in ("missing-template.json", "run-start-missing-contract-enqueues-work.json", "p084-self-contract-missing-readback-field.json"):
        load_json(pfx, root / "docs/evidence/rollout-contract/negative" / rel, rel)
    fixture = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json")
    require_fields(pfx, "p084-full-surface.fixture.json", fixture, ROLLOUT_FIELDS_SNAKE)
    lanes = fixture.get("parity_lanes")
    if not isinstance(lanes, dict):
        fail(pfx, "p084-full-surface.fixture.json missing parity_lanes object")
    for lane in ("mcp", "release_receipt"):
        lp = lanes.get(lane)
        if not isinstance(lp, dict):
            fail(pfx, f"parity_lanes.{lane} must be an object")
        require_fields(pfx, f"parity_lanes.{lane}", lp, ROLLOUT_FIELDS_SNAKE)
    gql = lanes.get("graphql")
    if not isinstance(gql, dict):
        fail(pfx, "parity_lanes.graphql must be an object")
    require_fields(pfx, "parity_lanes.graphql", gql, ROLLOUT_FIELDS_CAMEL)
    orch = read_text(pfx, root / "control-plane/crates/engine/src/orchestrator.rs")
    require_terms(pfx, orch, [
        "implementation_run_start_rollout_contract_preflight", "block_implementation_run_start_if_rollout_contract_hold",
        "refine_implementation_from_findings", "refine_implementation", "RolloutContractPreflightAction::Hold",
        "rollout_contract_preflight_hold", "stages::update_status(&self.pool, stage.id, StageStatus::Blocked)",
        "runs::update_status(&self.pool, run_id, RunStatus::Blocked)",
        "Rollout contract preflight held code_writer before enqueue", "return Ok(true);",
    ], "orchestrator.rs")
    p_idx, w_idx = orch.find("block_implementation_run_start_if_rollout_contract_hold("), orch.find("WorktreeProvisioner::provision(")
    if p_idx == -1 or w_idx == -1 or p_idx > w_idx:
        fail(pfx, "implementation run-start preflight boundary check failed")
    if "redaction_state IN ('none', 'partial', 'full')" not in read_text(pfx, root / "control-plane/crates/db/migrations/044_p084_rollout_contract.sql"):
        fail(pfx, "044 migration missing redaction_state CHECK constraint")
    require_terms(pfx, read_text(pfx, root / "docs/reference/test-gates.md"), ["### `proposal-084|p084`", "rollout_contract_v1", "negative fixture", "lint-rollout-contract"], "test-gates.md")
    print("proposal-084 all gate checks passed")


def check_p085(root: Path, _args: list[str]) -> None:
    pfx = "proposal-085"
    ct = read_text(pfx, root / "docs/reference/thin-client-read-model-affordance-contract.md")
    req_rows = (
        "artifact.preview.listLabel", "artifact.preview.detail", "report.payload.metadata",
        "freshness.badge.run", "freshness.badge.stage", "freshness.badge.approval", "freshness.badge.artifact",
        "approval.resolve.approve", "approval.resolve.reject", "diagnostic.copy", "external.command.placeholder",
    )
    require_terms(pfx, ct, [
        "thin_client_affordance_contract_v1", *req_rows, "approveApproval", "rejectApproval",
        "payload_deferred", "metadata_only", "payloadAvailabilityState", "freshnessState",
        "disabledReasonCode", "writePathState", "diagnosticId", "P085AffordancePresenter",
        "canDrivePayloadAvailability", "canDriveApprovalActionability",
        "P081-UI-APPROVAL-APPROVE", "P081-UI-APPROVAL-REJECT", "P081-UI-READ-ONLY", "P081-UI-EXTERNAL-COMMANDS",
    ], "contract doc")
    row_fields = (
        "affordance_id", "source_graphql_fields", "local_presentation_state", "actionable_state",
        "disabled_reason_code", "fallback_text", "mutation_availability", "mutation_idempotency",
        "staleness_deadline", "cancellation_policy", "stale_list_detail_behavior", "unauthorized_behavior",
        "supported_interactions", "proof_tests",
    )
    for r in req_rows:
        st = ct.find(f"### `{r}`")
        if st < 0:
            fail(pfx, f"missing contract row {r!r}")
        end = ct.find("\n---", st)
        sec = ct[st:] if end < 0 else ct[st:end]
        for f in row_fields:
            if f"**{f}**" not in sec:
                fail(pfx, f"contract row {r!r} missing {f!r}")

    sem = {
        "p085-approval-actionability-mismatch": {"contract_violation": "approval_parity_mismatch", "p085_contract_row": "approval.resolve.approve", "expected_presenter_output.approveAvailability": "disabled", "expected_presenter_output.reasonCode": "WRITE_PATH_NOT_AVAILABLE"},
        "p085-approval-stale-double-submit-conflict": {"contract_violation": "approval_conflict_missing", "p085_contract_row": "approval.resolve.approve", "simulated_mutation_response.approveApproval.conflictResultCode": "already_resolved", "expected_presenter_output.approveAvailability": "disabled"},
        "p085-missing-affordance-row": {"contract_violation": "missing_affordance_row", "expected_contract_row_status": "missing"},
        "p085-missing-schema-symbol": {"contract_violation": "missing_schema_proof", "missing_symbol.graphql_type": "PayloadUnavailableReasonCode"},
        "p085-payload-deferred-marked-unavailable": {"contract_violation": "payload_state_mismatch", "p085_contract_row": "artifact.preview.listLabel", "expected_presenter_output.payloadPresentation": "deferred"},
        "p085-payload-deferred-no-deadline": {"contract_violation": "payload_deadline_missing", "p085_contract_row": "artifact.preview.listLabel", "simulated_read_model.artifact.payloadAvailabilityState": "generating", "expected_server_owned_evidence": "deadline_or_stalled_diagnostic"},
        "p085-unknown-enum-optimistic-action": {"contract_violation": "unknown_enum_unsafe", "p085_contract_rows": ["freshness.badge.approval", "freshness.badge.run"], "expected_swift_behavior.p085_freshnessState": "P085FreshnessState.unknown(rawValue: 'projection_rebuilding')"},
        "p085-unsafe-local-truth-fallback": {"contract_violation": "unauthorized_fallback_violation", "p085_contract_rows": ["artifact.preview.detail", "artifact.preview.listLabel"], "expected_swift_behavior.payloadPresentation": "unavailable(reasonCode: .notAuthorized)"},
    }
    for scen, exps in sem.items():
        data = load_json(pfx, root / f"docs/evidence/rollout-contract/negative/{scen}.json", scen)
        if "contract_violation" not in data or "hold_condition" not in data or "state_conflict" in json.dumps(data) or data.get("scenario") != scen:
            fail(pfx, f"negative fixture {scen} invalid")
        for dotted, exp in exps.items():
            cur = data
            for seg in dotted.split("."):
                if not isinstance(cur, dict) or seg not in cur:
                    fail(pfx, f"{scen} missing semantic field {dotted!r}")
                cur = cur[seg]
            if cur != exp:
                fail(pfx, f"{scen} expected {dotted}={exp!r}, got {cur!r}")

    require_terms(pfx, read_text(pfx, root / "docs/reference/test-gates.md"), ["### `proposal-085|p085`", "thin_client_affordance_contract_v1", "P085AffordancePresenter", "negative fixture"], "test-gates.md")
    require_terms(pfx, read_text(pfx, root / "Chainworks Forge/Support/P085AffordancePresenter.swift"), [
        "P085AffordancePresenter", "P085ArtifactAffordanceState", "P085ApprovalAffordanceState",
        "P085FreshnessAffordanceState", "P085DiagnosticAffordanceState", "P085MutationConflictResultCode",
        "canDrivePayloadAvailability", "canDriveApprovalActionability", "mergedAffordance",
        "payloadPresentation(fromRaw", "static func fromRaw", "case .unknown", 'd != "pending"',
        "Approval is already resolved", "alreadyResolved",
    ], "P085AffordancePresenter.swift")
    require_terms(pfx, read_text(pfx, root / "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift"), [
        "P031FreshnessState", "P031DisabledReasonCode", "P031WritePathState", "P031PayloadAvailabilityState",
        "P031PayloadUnavailableReasonCode", "P085AffordancePresenter.approvalAffordance",
        "P085AffordancePresenter.artifactListAffordance", "isActionableDecision", "conflictResultCode",
    ], "P031ThinGraphQLReadBoundary.swift")
    gql_schema = read_text(pfx, root / "control-plane/crates/graphql-server/src/schema.rs")
    cmd_handler = read_text(pfx, root / "control-plane/crates/engine/src/command_handler.rs")
    require_terms(pfx, gql_schema + cmd_handler, [
        "ApprovalResolutionConflict", "approval_resolution_conflict_code",
        "proposal_085_approval_conflict_result_code_uses_real_failed_journal_id",
        "proposal_085_reject_conflict_result_code_uses_real_failed_journal_id",
        "proposal_085_backend_artifact_projection_state_matrix",
        "proposal_085_conflict_enum_matches_backend_emitted_codes",
        "proposal_085_graphql_backend_projection_and_authorization_contract",
    ], "backend proofs")
    forbid_terms(pfx, gql_schema, ['msg.contains("not actionable")', 'msg.contains("already resolved")', 'ID::from("00000000-0000-0000-0000-000000000000")'], "graphql-server/src/schema.rs")
    print("proposal-085 all gate checks passed")


def check_p086(root: Path, args: list[str]) -> None:
    sub = args[0]
    if sub == "preflight":
        pfx = "proposal-086"
        sql = read_text(pfx, root / "control-plane/crates/db/migrations/065_p086_agent_work_continuations.sql")
        for t in ("agent_work_continuations", "agent_external_side_effect_ledger", "supervised_workers_continuation"):
            if f"CREATE TABLE IF NOT EXISTS {t}" not in sql:
                fail(pfx, f"migration missing CREATE TABLE IF NOT EXISTS {t}")
        require_terms(pfx, sql, [
            "idx_awc_agent_created_at", "idx_awc_run_status", "idx_awc_stage", "idx_awc_recon",
            "idx_awc_admission", "idx_awc_recovery", "idx_ledger_cont_seq", "idx_ledger_unresolved",
            "idx_swc_heartbeat", "idx_swc_generation", "uniq_swc_active_continuation",
            "NOT GLOB '*[^0-9a-f]*'", "attach_receipt_artifact_id", "evidence_bundle_artifact_id",
            "worktree_readback_artifact_id", "continuation_report_artifact_id",
        ], "065 migration")
        require_terms(pfx, read_text(pfx, root / "control-plane/crates/db/migrations/066_p086_supervised_worker_provider_process.sql"), ["provider_child_pid", "provider_process_group_id", "provider_process_uid"], "066 migration")
        require_terms(pfx, read_text(pfx, root / "control-plane/crates/db/migrations/067_p086_continuation_metric_events.sql"), ["p086_continuation_metric_events", "metric_name", "labels_json", "continuation_id", "idx_p086_metric_run_time"], "067 migration")

        mcp_dir = root / "docs/reference/p086/schemas/mcp"
        for name in (
            "agents.continue_work.request.schema.json", "agents.continue_work.response.schema.json",
            "agents.continuation_status.request.schema.json", "agents.continuation_status.response.schema.json",
            "agents.continuation_candidates.request.schema.json", "agents.continuation_candidates.response.schema.json",
        ):
            sc = load_json(pfx, mcp_dir / name, name)
            txt = (mcp_dir / name).read_text()
            if name == "agents.continue_work.request.schema.json":
                require_fields(pfx, name, sc.get("properties") or {}, ("run_id", "stage_execution_id", "session_generation_id", "provider_session_id", "continuation_mode", "operator_instruction", "max_turns", "max_wall_clock_seconds", "blockers"))
                if '"continuation_mode"' not in txt:
                    fail(pfx, f"{name} missing continuation_mode")
            elif name == "agents.continue_work.response.schema.json":
                require_terms(pfx, txt, ['"outcome"', "asynchronous admission response", '"failure_reason"', '"agent_execution_id"', '"queue_depth"', '"limit_scope"'], name)
                forbid_terms(pfx, txt, [f'"{f}"' for f in ("response_artifact_id", "attach_receipt_artifact_id", "evidence_bundle_artifact_id", "worktree_readback_artifact_id", "continuation_report_artifact_id", "result_or_no_progress_artifact_id")], name)

        ref_txt = read_text(pfx, root / "docs/reference/agent-work-continuation.md")
        require_terms(pfx, ref_txt, [
            "Output is an admission response, not a terminal execution response",
            "Terminal fields are readback, not command output",
            "agents.continue_work` returns a bounded admission response",
            "Output-only recovery always forbids source edits",
            "`cancelling` phase, used only after durable cancellation has been requested",
        ], "agent-work-continuation.md")
        ex_txt = read_text(pfx, root / "control-plane/crates/engine/src/executor.rs")
        wk_txt = ex_txt.partition("async fn run_continuation_worker(")[2].partition("async fn run_generated_state_housekeeping_loop(")[0]
        if not wk_txt or ".start_session(" in wk_txt:
            fail(pfx, "P086 continuation worker invalid")
        for mode, keep in (("LivePrompt", "true"), ("ResurrectedPrompt", "false")):
            if f'RequestMode::{mode} => ("continuation", {keep}, true)' not in wk_txt or not re.search(rf"\.execute\(build_request\(\s*RequestMode::{mode},", wk_txt):
                fail(pfx, f"P086 {mode} continuation mode mismatch")
        corr_fields = [
            "target_agent_execution_id", "target_stage_execution_id", "request_fingerprint_sha256",
            "prompt_turn_marker_id", "provider_request_id", "provider_turn_id",
            "session_store_transcript_path", "session_store_transcript_digest", "session_store_recovery_result",
            "session_store_read_at", "session_store_ownership_source", "session_store_latest_turn_id",
            "session_store_latest_tool_activity_at",
        ]
        require_terms(pfx, ex_txt, [
            "# P086 Continuation Mode Reset", "This is not a retry", "Do not commit, push, release, publish, upload",
            "provider_session_attach_receipt_v1", "provider_session_attach_receipt_v2",
            "attach_provider_session_for_resurrection", "attach_provider_session_for_resurrection_with_launch_observer",
            "P086ResurrectionLaunchObserver", "provider_process_launched", "attach_result.identity_proof_source",
            "provider_session_resurrection_attach_success_total", "provider_session_resurrection_prompt_sent_total",
            "p086_output_only_source_snapshot", "p086_output_only_changed_source_files_from_snapshots",
            "output_only_source_baseline.as_ref()", "&provider_session_id", "ResurrectionPhase::Launched",
            "ResurrectionPhase::Attaching", "worktree_continuation_readback_v1", "agent_continuation_evidence_bundle_v1",
            "agent_continuation_report_v1", "refresh_supervised_worker_heartbeat",
            "reconcile_p086_continuation_from_evidence", "p086_worktree_has_post_continuation_change",
            "has_side_effect_ledger_row", '"provider_send"', "reconciled_from_post_continuation_worktree_evidence",
            "post_continuation_change_without_provider_send_evidence", "settle_p086_cancelled_after_provider_return",
            "cancelled_after_provider_send", "maybe_admit_p086_lead_auto_continuation", "lead_continuation_decision_v1",
            "lead_auto_orchestration", "continuation_instruction", "p086_reconciliation_transcript_evidence",
            "continuation_reconciliation_transcript_evidence_total", "explicit_transcript_absence",
            "output_only_source_edit_violation", "source_snapshot_pre_post", "output_only_source_baseline",
            '"response_artifact_id": response_artifact_id', "serde_json::json!({", '"name": name', '"status": status',
            *corr_fields,
        ], "executor.rs")

        mcp_agents = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/agents.rs")
        if "provider_session_resurrection_supported_for_provider" in mcp_agents:
            fail(pfx, "P086 MCP admission must not use static provider-name resurrection support")
        require_terms(pfx, mcp_agents, [
            "provider_session_resurrection_capability(", "acp_runtime: Option<&acp::AcpRuntimeManager>",
            "provider_session_resurrection_adapter_supported(", "continuation_capability_rejection",
            "forbidden_stage_kind", "unresolved_side_effects", "live_session_required",
            'PrincipalClass::Agent) && trigger_kind == "lead_auto"', "validate_lead_auto_decision_payload",
            "lead_auto_artifact_target_mismatch", "lead_auto_safety_check_failed", "lead_auto_instruction_hash_mismatch",
            "continuation_mode", "LeadAutoLimitExceeded", "output_only_source_edit_allowance_not_supported",
        ], "mcp-server/src/tools/agents.rs")
        db_repo = read_text(pfx, root / "control-plane/crates/db/src/repos/agent_work_continuations.rs")
        require_terms(pfx, db_repo, [
            "has_unresolved_side_effects_for_stage", "FROM side_effects", "list_stale_supervised_workers",
            "mark_active_for_run_cancelling_tx", "set_evidence_artifact_ids", "list_needing_continuation_reconciliation",
            "update_continuation_status_unless_cancelling", "settle_with_artifacts_unless_cancelling",
            "record_p086_continuation_metric_event", "p086_continuation_metrics_summary_for_run",
            "useful_progress_rate", "average_time_saved_seconds", "followup_validation_success_rate",
            "provider_session_budget_input_tokens_total", "provider_session_resurrection_attach_failure_total",
            "provider_session_resurrection_prompt_sent_total", "rejected_lead_auto_agent_limit",
            "rejected_lead_auto_stage_limit", "phase: ResurrectionPhase", ".bind(&phase)",
        ], "agent_work_continuations.rs")
        for rel, terms in {
            "control-plane/crates/acp/src/manager.rs": ["attach_provider_session_for_resurrection", "provider_session_resurrection_identity_mismatch"],
            "examples/agents/agents.yaml": ["continuation_capability:", "allowed_triggers:", "live_handle_continuation:", "provider_session_resurrection:", "enabled: true", "require_no_unresolved_side_effects: true"],
            "control-plane/crates/mcp-server/src/server.rs": ["with_acp_runtime", "self.acp_runtime.as_deref()"],
            "control-plane/crates/workflow/src/catalog.rs": ["pub struct ContinuationCapabilityYaml"],
            "control-plane/crates/daemon/tests/proposal_086_mcp_continuation_live_reuse.rs": [
                "p086_mcp_continue_work_resurrects_provider_session_and_records_v2_receipt",
                "p086_mcp_continue_work_rejects_resurrection_identity_mismatch_before_prompt",
                "p086_resurrection_rejects_uncorrelated_terminal_response",
                "p086_resurrection_fail_closes_when_attach_receipt_persistence_fails",
                "p086_resurrection_records_claude_session_store_recovery_in_raw_receipt",
                "provider_session_resurrection", "p086_resurrection_raw_receipts",
            ],
            "control-plane/crates/engine/src/recovery.rs": [
                "close_session(&worker.session_generation_id)", "p086_reap_registered_provider_process_group",
                "provider_process_group_id", "provider_process_uid", "registered_provider_process_group_signal",
                "orphan_reap_attempted", "orphan_reap_verified", "stale_generation_reaped",
                "stale_generation_reap_unverified", "orphan_reap_signals_sent",
                "orphan_reap_term_deadline_ms", "orphan_reap_kill_deadline_ms",
            ],
            "control-plane/crates/graphql-server/src/schema.rs": ["continuations(", "continuation_metrics_summary", "continuation_status", "continuation_candidates"],
            "control-plane/crates/graphql-server/src/types/continuation.rs": [
                "GqlContinuationMetricsSummary", "pub enum GqlResurrectionPhase", "resurrection_phase: Option<GqlResurrectionPhase>",
                "useful_progress_rate", "average_time_saved_seconds", "followup_validation_success_rate",
                "provider_session_budget_input_tokens_total", "provider_session_resurrection_attach_failure_total",
                "provider_session_resurrection_prompt_sent_total",
            ],
            "control-plane/crates/domain/src/continuation.rs": ["pub enum ResurrectionPhase", "ResurrectionPhase::Cancelling", "ResurrectionPhase::FailedClosed", "resurrection_phase: Option<ResurrectionPhase>"],
            "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift": [
                "continuations(runId: $runId)", "continuationMetricsSummary(runId: $runId)",
                "P086ContinuationReadbackPresentation", "P086ContinuationReadbackPresenter",
                "usefulProgressRate", "averageTimeSavedSeconds", "followupValidationSuccessRate",
                "providerSessionBudgetInputTokensTotal", "providerSessionResurrectionAttachFailureTotal",
                "providerSessionResurrectionPromptSentTotal",
            ],
            "Chainworks Forge/Views/RunsHomeView.swift": ["P086ContinuationReadbackCard", "p086-continuation-readback-card"],
        }.items():
            require_terms(pfx, read_text(pfx, root / rel, rel), terms, rel)
        if not (root / "control-plane/crates/graphql-server/tests/proposal_086_continuation_readback.rs").exists():
            fail(pfx, "missing GraphQL P086 continuation readback test")

        art_dir = root / "docs/reference/p086/schemas/artifacts"
        for name in (
            "agent_continuation_evidence_bundle_v1.schema.json", "agent_continuation_report_v1.schema.json",
            "continuation_canonical_request_v1.schema.json", "continuation_no_progress_report_v1.schema.json",
            "continuation_response_snapshot_v1.schema.json", "continuation_result_v1.schema.json",
            "lead_continuation_decision_v1.schema.json", "provider_session_attach_receipt_v1.schema.json",
            "provider_session_attach_receipt_v2.schema.json", "worktree_continuation_readback_v1.schema.json",
        ):
            sc = load_json(pfx, art_dir / name, name)
            if sc.get("additionalProperties") is not False:
                fail(pfx, f"artifact schema {name} must have additionalProperties=false")
        av2 = load_json(pfx, art_dir / "provider_session_attach_receipt_v2.schema.json")
        av2_req = set(av2.get("required", []))
        if set(av2.get("properties", {}).get("resurrection_phase", {}).get("enum", [])) != {"admitted", "launching", "launched", "attaching", "attached_unprompted", "prompting", "settling", "cancelling", "completed", "failed_closed"}:
            fail(pfx, "provider_session_attach_receipt_v2 resurrection_phase enum drift")
        if not av2.get("allOf") or "session_new_result.sessionId" not in set(av2.get("properties", {}).get("identity_proof_source", {}).get("enum", [])) or "output_only_source_proof" not in av2_req or av2.get("properties", {}).get("adapter_capability_version", {}).get("type") != "string":
            fail(pfx, "provider_session_attach_receipt_v2 schema checks failed")
        for f in corr_fields:
            if f not in av2_req:
                fail(pfx, f"provider_session_attach_receipt_v2 missing required correlation field {f}")
        if "response_artifact_id" not in set(load_json(pfx, art_dir / "continuation_response_snapshot_v1.schema.json")["properties"]["payload"].get("required", [])):
            fail(pfx, "continuation_response_snapshot_v1 missing payload.response_artifact_id")
        tg = load_json(pfx, art_dir / "continuation_result_v1.schema.json")["properties"]["payload"]["properties"]["tests_or_gates"]["items"]
        if tg.get("type") != "object" or set(tg.get("required", [])) != {"name", "status"}:
            fail(pfx, "continuation_result_v1 tests_or_gates items invalid")
        np_props = load_json(pfx, art_dir / "continuation_no_progress_report_v1.schema.json")["properties"]["payload"]["properties"]
        if "response_fingerprint_sha256" not in np_props or "provider_transcript_artifact_ids" not in np_props:
            fail(pfx, "continuation_no_progress_report_v1 missing emitted fields")
        print("proposal-086 Phase 0 preflight checks passed (migration, schemas)")
    elif sub in ("readback", "operator-report"):
        pfx = f"p086-continuation-{sub}"
        fx = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p086-continuation-full-surface.fixture.json")
        if "placeholder" in fx:
            fail(pfx, "fixture contains 'placeholder' key")
        raw = json.dumps(fx, sort_keys=True)
        for forb in ("p086-fixture", "11111111-1111", "22222222-2222", "33333333-3333", "44444444-4444", "55555555-5555", "66666666-6666", "77777777-7777", "aaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbb"):
            if forb in raw:
                fail(pfx, f"fixture still contains synthetic placeholder token: {forb}")
        prov = fx.get("evidence_provenance")
        if not isinstance(prov, dict):
            fail(pfx, "fixture missing evidence_provenance object")
        if sub == "readback":
            for f in ("source_test", "source_gate", "generated_from", "generated_at"):
                if not prov.get(f):
                    fail(pfx, f"fixture evidence_provenance missing {f}")
            req_fields = (
                "evidence_provenance", *ROLLOUT_FIELDS_SNAKE, "continuation_id", "run_id", "stage_execution_id",
                "agent_execution_id", "mode", "mode_raw", "trigger_kind", "trigger_kind_raw", "lifecycle_status",
                "lifecycle_status_raw", "status_raw", "failure_reason", "failure_reason_raw",
                "runtime_disabled_reason_code", "request_fingerprint_sha256", "canonical_request_artifact_id",
                "response_fingerprint_sha256", "response_artifact_id", "conflict_count", "reconciliation_status",
                "projection_lag_ms", "projection_lag_budget_ms", "projection_degraded",
                "restart_recovery_stale_non_terminal_count", "cancel_termination_proof_state",
                "orphan_acp_reap_outcome", "provider_session_attach_receipt_id", "kill_switch_last_change",
            )
        else:
            req_fields = (
                "rollout_contract_status", "rollout_contract_decision", "rollout_contract_hold_conditions",
                "rollout_contract_enforcement_mode", "continuation_id", "run_id", "stage_execution_id",
                "agent_execution_id", "mode", "trigger_kind", "lifecycle_status", "request_fingerprint_sha256",
                "eligible", "lead_decision", "confirmation_required",
            )
        require_fields(pfx, "fixture", fx, req_fields)
        if fx.get("rollout_contract_status") != "pass":
            fail(pfx, f"rollout_contract_status={fx.get('rollout_contract_status')!r}; requires 'pass'")
        print(f"{pfx} passed")
    elif sub == "negative":
        pfx = "p086-continuation-negative-fixtures"
        neg_dir = root / "docs/evidence/rollout-contract/p086/negative"
        files = sorted(p.name for p in neg_dir.glob("*") if p.suffix == ".json")
        if len(files) < 30:
            fail(pfx, f"expected full P086 negative fixture corpus, found {len(files)}")
        for name in files:
            p = neg_dir / name
            txt = p.read_text()
            fx = load_json(pfx, p, name)
            if any(m in txt for m in ("placeholder", "pending_implementation", "must_be_replaced", "placeholder_fixture_kind")):
                fail(pfx, f"{name} still contains placeholder evidence")
            st = fx.get("status")
            if st == "placeholder" or st is None:
                fail(pfx, f"{name} invalid status: {st!r}")
        print(f"{pfx}: all {len(files)} fixtures present and valid")


def check_p087(root: Path, args: list[str]) -> None:
    if args and args[0] == "migrations":
        check_unique_migrations("FAILED", root)
        print("P087 DB migration versions verified")
        return
    test_gate = read_text("FAILED", root / "scripts/test-gate.sh")
    env_fwd = test_gate[test_gate.index("emit_forwarded_chainworks_env()"):test_gate.index("run_gate_in_terminal_gui_session()")]
    if "CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD" in env_fwd:
        raise SystemExit("FAILED: GUI gate env forwarder must not write keychain passwords into .command files")
    require_terms("FAILED", read_text("FAILED", root / "Chainworks Forge/Views/RunsHomeView.swift"), ["case .projectionLag:", "Projection lag"], "RunsHomeView.swift")
    require_terms("FAILED", read_text("FAILED", root / "Chainworks Forge/Support/DaemonLifecycleClient.swift"), ["projectionFreshness", "hotReadGuards", "maintenanceOperations", "wouldOpen", "backlogRows", "throttledUntilMs"], "DaemonLifecycleClient.swift")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/db/write-operation-registry.toml"), [f'operation_name = "{op}"' for op in ("maintenance.reaper", "maintenance.repair_slot_poisoned", "projection.invalidation.mark_consumed", "projection.invalidation.reap")], "write-operation-registry.toml")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/graphql-server/src/types/storage.rs"), ["#[graphql(default)] projection_name: Option<String>", "pub would_open: bool", "pub rollout: serde_json::Value", "pub throttled_until_ms: Option<i64>"], "types/storage.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/graphql-server/src/types/artifact.rs"), ["artifact_metadata_pointer", "artifact_metadata_pointer.v1"], "types/artifact.rs")
    mcp_srv = read_text("FAILED", root / "control-plane/crates/mcp-server/src/server.rs")
    if '"artifact_metadata_pointer"' not in mcp_srv or '"file_path": art.file_path' in mcp_srv:
        raise SystemExit("FAILED: MCP artifact resource metadata leaks file_path or misses pointer contract")

    ev = root / "docs/evidence/p087/api"
    fx = {name: load_json("FAILED", ev / name, name) for name in (
        "graphql-storage-health-existing-projections-unchanged.fixture.json",
        "graphql-storage-health-projection-freshness-additive.fixture.json",
        "graphql-storage-health-projections-type-negative.fixture.json",
        "artifact-metadata-pointer-v1.fixture.json",
        "mcp-storage-health-compatibility.fixture.json",
        "mcp-storage-health-typed-error.fixture.json",
    )}
    pf0 = fx["graphql-storage-health-projection-freshness-additive.fixture.json"]["data"]["storageHealth"]["projectionFreshness"][0]
    require_fields("FAILED", "projectionFreshness", pf0, ("projectionName", "sourceName", "watermarkMs", "isPoisoned", "updatedAtMs", "throttledUntilMs", "backlogRows", "backlogBytes"))
    lp = fx["graphql-storage-health-existing-projections-unchanged.fixture.json"]["data"]["storageHealth"]["projections"]
    require_fields("FAILED", "legacy projections", lp, ("pendingInvalidations", "projectionLagMs", "latencyMs", "rebuildDurationP95Ms", "coalescedKeysPending", "coalescedMergedTotal", "coalescedFlushAgeP95Ms"))
    mc = fx["mcp-storage-health-compatibility.fixture.json"]["response"]
    if mc.get("isError") is not False or "hotRead" not in mc.get("result", {}):
        raise SystemExit("FAILED: P087 MCP storage.health compatibility fixture invalid")
    for pf in mc["result"].get("projectionFreshness", []):
        if any(s in pf for s in ("freshnessMs", "backlogCount")) or any(r not in pf for r in ("updatedAtMs", "backlogRows", "backlogBytes")):
            raise SystemExit("FAILED: P087 MCP compat fixture projectionFreshness fields invalid")
    me = fx["mcp-storage-health-typed-error.fixture.json"]["response"]
    if me.get("isError") is not False or "error" in me:
        raise SystemExit("FAILED: P087 MCP typed error fixture must be typed tool-result body")
    content = me.get("result", {}).get("content", [])
    if not content or content[0].get("type") != "text":
        raise SystemExit("FAILED: P087 MCP typed error fixture missing content[0].text")
    tb = json.loads(content[0]["text"])
    require_fields("FAILED", "typed error body", tb, ("error", "errorCode", "tool", "requestId", "retryAfterMs", "hotRead"))
    if tb.get("error") is not True or tb.get("errorCode") != "hot_read_circuit_open":
        raise SystemExit("FAILED: P087 MCP typed error body wrong error/errorCode")
    ptr = fx["artifact-metadata-pointer-v1.fixture.json"]
    if ptr.get("schemaVersion") != "artifact_metadata_pointer.v1" or ptr.get("payloadPathRedacted") is not True or any(x not in ptr.get("forbiddenFields", []) for x in ("absolutePath", "filesystemPath", "rawPayload")):
        raise SystemExit("FAILED: P087 artifact metadata pointer fixture invalid")

    rollout = load_json("FAILED", root / "docs/evidence/rollout-contract/operator-readback/p087-storage-tiering-full-surface.fixture.json")
    if rollout.get("rollout_contract_status") != "pass" or not rollout.get("p087_promotion_budget_met"):
        raise SystemExit("FAILED: P087 rollout contract fixture incomplete or budget not met")
    require_fields("FAILED", "P087 rollout", rollout, ROLLOUT_FIELDS_SNAKE)
    pl = rollout["parity_lanes"]
    for lane in ("graphql", "mcp", "run_report", "release_receipt"):
        if lane not in pl:
            raise SystemExit(f"FAILED: P087 rollout fixture missing parity lane {lane}")
        require_fields("FAILED", f"P087 {lane}", pl[lane], ROLLOUT_FIELDS_CAMEL if lane == "graphql" else ROLLOUT_FIELDS_SNAKE)
    gql_l, mcp_l = pl["graphql"], pl["mcp"]
    require_fields("FAILED", "P087 GraphQL lane", gql_l, (
        "p087_storage_tiering_status", "p087_mcp_liveness_status", "p087_runs_list_projection_only_status",
        "p087_projection_rebuild_status", "p087_hot_read_enforcement_status", "p087_storage_exit_threshold_status",
        "p087_graphql_storage_health_compatibility_status", "p087_per_tool_circuit_state", "p087_per_projection_freshness",
        "p087_projection_invalidation_backlog_status", "p087_restart_reaper_last_run", "p087_maintenance_active_count",
        "p087_would_open_rate", "p087_total_requests_min", "p087_flap_free_hours_min", "p087_promotion_budget_met",
        "p087_per_surface_promotion_budget",
    ))
    require_fields("FAILED", "P087 MCP lane", mcp_l, (
        "p087_mcp_wire_compatibility_status", "p087_mcp_liveness_status", "p087_hot_read_enforcement_status",
        "p087_maintenance_active_count", "p087_would_open_rate", "p087_total_requests_min",
        "p087_flap_free_hours_min", "p087_promotion_budget_met",
    ))
    if (gql_l.get("rolloutContractStatus") == "pass" and not gql_l.get("p087_promotion_budget_met")) or (mcp_l.get("rollout_contract_status") == "pass" and not mcp_l.get("p087_promotion_budget_met")):
        raise SystemExit("FAILED: P087 rollout lane claims pass without promotion budget")
    surfaces = {"initialize", "runs.list", "tools.list", "runtime.health", "storage.health", "artifacts.metadata.get"}
    if surfaces - {s["governed_surface"] for s in gql_l.get("p087_per_surface_promotion_budget", []) if isinstance(s, dict)}:
        raise SystemExit("FAILED: P087 GraphQL p087_per_surface_promotion_budget missing canonical surfaces")

    req_metrics = {
        "db_writer_alive", "db_writer_queue_depth_by_lane", "db_writer_write_rejection_total_by_lane",
        "db_writer_write_wait_ms_p50", "db_writer_write_wait_ms_p95", "db_writer_write_wait_ms_p99",
        "db_writer_transaction_duration_ms_p50", "db_writer_transaction_duration_ms_p95", "db_writer_transaction_duration_ms_p99",
        "sqlite_wal_size_bytes", "sqlite_checkpoint_duration_ms", "sqlite_checkpoint_failed_total",
        "evidence_spool_bytes_written_total", "evidence_spool_orphan_count", "projection_lag_count",
        "projection_rebuild_duration_ms", "runs_list_read_latency_ms", "mcp_liveness_gate_duration_ms",
    }
    roll_metrics = set(rollout.get("required_metrics", []))
    if req_metrics - roll_metrics:
        raise SystemExit(f"FAILED: P087 rollout fixture missing required metrics: {sorted(req_metrics - roll_metrics)}")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/db/src/metrics.rs"), sorted(roll_metrics), "metrics.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/mcp-server/src/tools/mod.rs"), ["CapabilityToolId::StorageProjectionsClearBacklog", "CapabilityToolId::StorageProjectionsClearPoison"], "tools/mod.rs")
    for neg in (root / "docs/evidence/rollout-contract/negative").glob("p087-*.json"):
        txt = neg.read_text()
        if "placeholder" in txt.lower():
            raise SystemExit(f"FAILED: P087 negative fixture contains placeholder: {neg.name}")
        require_fields("FAILED", neg.name, json.loads(txt), ("proposal_id", "negative_case", "input", "expected_decision", "expected_failure_code"))
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/db/src/repos/runs.rs"), ["invalidate_projections_terminal"], "runs.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/db/src/repos/projections.rs"), ["mark_consumed_entity_tx", "mark_consumed_tx"], "projections.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/mcp-server/src/tools/reports.rs"), ["p087_rollout_readback_fields"], "reports.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/engine/src/executor.rs"), ["p087_rollout_readback_fields"], "executor.rs")
    require_terms("FAILED", read_text("FAILED", root / "control-plane/crates/db/src/repos/storage_health.rs"), ["CANONICAL_HOT_READ_SURFACES"], "storage_health.rs")
    print("P087 UI, schema, and evidence verified")


def check_p088(root: Path, args: list[str]) -> None:
    pfx = "proposal-088"
    ev = root / "docs/evidence/088-code-writer-completion"
    expected = {
        "p087-terminal-completed-missing-outputs.fixture.json": {"scenario": "p087_terminal_completed_missing_outputs", "expected_failure_class": "terminal_response_completed_missing_required_outputs"},
        "p087-70c9-dirty-worktree-timeout.fixture.json": {"scenario": "p087_70c9_preexisting_dirty_timeout", "work_change_kind": "preexisting_dirty_work", "expected_next_operator_action": "do_not_retry_preexisting_dirty_timeout"},
        "large-streamed-prelude-tail-capture.fixture.json": {"scenario": "large_streamed_prelude_tail_capture", "completion_text_capture_source": "streamed_update_tail", "extraction_input_truncated": False},
        "public-enum-roundtrip.fixture.json": {"scenario": "public_enum_roundtrip"},
        "worktree-fingerprint-v1.fixture.json": {"schema_version": "worktree_fingerprint_v1"},
        "prompt-side-evidence.fixture.json": {"scenario": "prompt_side_evidence", "prompt_template_id": "code_writer_completion_repair_v1"},
        "normal-materialization-no-repair.fixture.json": {"scenario": "normal_materialization_no_repair", "expected_completion_turn_attempted": False},
        "completion-repair-mutation-negative.fixture.json": {"scenario": "completion_repair_mutation_negative", "expected_completion_turn_result": "failed_unexpected_worktree_mutation"},
        "docs-only-implementation-change.fixture.json": {"scenario": "docs_only_implementation_change", "work_change_kind": "current_attempt_diff"},
        "generated-evidence-only-ineligible.fixture.json": {"scenario": "generated_evidence_only_ineligible", "expected_eligible_for_completion_repair": False},
        "ingestion-boundary-failures.fixture.json": {"scenario": "ingestion_boundary_failures"},
        "partial-write-recovery.fixture.json": {"scenario": "completion_receipt_partial_write", "expected_failure_class": "completion_receipt_partial_write"},
        "provider-independence.fixture.json": {"scenario": "provider_independence_completion_contract", "expected_failure_class": "work_completed_missing_current_attempt_outputs", "provider_specific_truth_branch_allowed": False},
    }
    loaded = {}
    for name, exps in expected.items():
        data = load_json(pfx, ev / name, name)
        for k, v in exps.items():
            if data.get(k) != v:
                fail(pfx, f"fixture {name} expected {k}={v!r}, got {data.get(k)!r}")
        loaded[name] = data
    fp = loaded["worktree-fingerprint-v1.fixture.json"]
    paths, summary = fp.get("paths"), fp.get("summary", {})
    if not isinstance(paths, list) or not paths or paths != sorted(paths, key=lambda i: i.get("normalized_path", "")) or summary.get("preexisting_dirty_path_count") != sum(1 for p in paths if p.get("path_status") == "preexisting_dirty") or summary.get("work_change_kind") != "preexisting_dirty_work":
        fail(pfx, "worktree-fingerprint-v1.fixture.json invalid")
    if sorted(i.get("provider") for i in loaded["provider-independence.fixture.json"].get("providers", [])) != ["claude", "codex", "junie"]:
        fail(pfx, "provider independence fixture must cover claude/codex/junie")

    sess_terms = ["CodeWriterCompletionStarted", "CodeWriterCompletionSucceeded", "CodeWriterCompletionFailed", "code_writer_completion_started", "code_writer_completion_succeeded", "code_writer_completion_failed"]
    for rel, terms in {
        "docs/reference/output-contracts-failure-evidence-and-recovery.md": ["code_writer_completion_repair_v1", "worktree_fingerprint_v1", "terminal_response_capture_truncated_before_output", "extraction_input_truncated", "current_attempt_diff", "preexisting_dirty_work"],
        "docs/reference/test-gates.md": ["### `proposal-088|p088`", "worktree_fingerprint_v1", "70c9", "implementationCompletion", "closed vocabularies", "prompt-level runtime receipt persistence"],
        "control-plane/crates/db/src/repos/code_writer_completion_receipts.rs": ["upsert_with_runtime_receipts", "list_canonical_by_run", "completion_receipt_conflict", "code_writer_completion_receipt_links"],
        "control-plane/crates/engine/src/executor.rs": ["mod output_repair;", "p037_idle_terminalization", "upsert_with_runtime_receipts", "completion_receipt_partial_write", "storage_write_failed"],
        "control-plane/crates/engine/src/executor/output_repair.rs": ["skipped_no_live_session", "CodeWriterCompletionStarted", "CodeWriterCompletionSucceeded", "CodeWriterCompletionFailed"],
        "control-plane/crates/domain/src/session.rs": sess_terms,
        "control-plane/crates/db/src/repos/sessions.rs": sess_terms,
    }.items():
        require_terms(pfx, read_text(pfx, root / rel, rel), terms, rel)
    require_terms(pfx, engine_integration_text(root, args[0] if args else None), [
        "proposal_088_code_writer_stale_implementation_active_enters_receipt_path_not_auto_requeue",
        "p088_stale_implementation_active", "acp_active_prompt_recovery",
    ], "engine integration tests")
    print("proposal-088 static fixture checks passed")


def check_p089_temp_inventory(root: Path, _args: list[str]) -> None:
    pfx = "proposal-089-temp-inventory"
    gate_text = read_text(pfx, root / "scripts/test-gate.sh")
    require_terms(pfx, gate_text, ["proposal-089-temp-inventory", "p089-temp-inventory", "proposal-089-temp-inventory|p089-temp-inventory", "Managed Temporary Artifact Inventory", "  proposal-089|p089)\n"], "scripts/test-gate.sh")

    neg_dir = root / "docs/evidence/rollout-contract/negative"
    for fname in (
        "p089-temp-inventory-alias-collision.json", "p089-temp-inventory-dry-run-mutation.json",
        "p089-temp-inventory-incomplete-mcp-result-schema.json", "p089-temp-inventory-invalid-test-root-override.json",
        "p089-temp-inventory-readback-parity-missing.json", "p089-temp-inventory-shutdown-persistence.json",
        "p089-temp-inventory-test-root-symlink-escape.json", "p089-temp-inventory-traversal-cycle-or-escape.json",
        "p089-temp-inventory-unknown-enum-decoding.json", "p089-temp-inventory-unsafe-path-redaction.json",
    ):
        doc = load_json(pfx, neg_dir / fname, fname)
        if doc.get("expected_status") != "fail":
            fail(pfx, f"{fname} must have expected_status=fail")
        if fname == "p089-temp-inventory-alias-collision.json":
            aliases = (doc.get("mutated_contract") or {}).get("gate_aliases", [])
            if "proposal-089" not in aliases and "p089" not in aliases:
                fail(pfx, f"alias-collision fixture must reference proposal-089/p089: {fname}")
        if fname == "p089-temp-inventory-unsafe-path-redaction.json" and "path_display" not in (doc.get("unsafe_sample") or {}):
            fail(pfx, f"unsafe path redaction fixture missing unsafe_sample.path_display: {fname}")

    readback = load_json(pfx, root / "docs/evidence/rollout-contract/operator-readback/p089-temp-inventory-full-surface.fixture.json")
    if readback.get("schema_version") != "p089_temp_inventory_operator_readback_fixture_v1" or readback.get("proposal_id") != "p089-temp-inventory" or readback.get("gate") != "./scripts/test-gate.sh proposal-089-temp-inventory":
        fail(pfx, "operator-readback fixture metadata invalid")

    contracts_dir = root / "docs/evidence/089/temp-inventory/contracts"
    if not contracts_dir.is_dir():
        fail(pfx, f"Missing contracts evidence directory: {contracts_dir}")
    for fname in (
        "graphql-sdl.fixture.graphql", "mcp-tool-request-schema.fixture.json", "mcp-result-schema.fixture.json",
        "run-report-inventory-schema.fixture.json", "release-receipt-inventory-schema.fixture.json",
        "enum-value-projection-matrix.fixture.json", "status-by-field-matrix.fixture.json",
        "datetime-nullability-parity.fixture.json", "byte-count-string-over-2gb.fixture.json",
    ):
        if not (contracts_dir / fname).exists():
            fail(pfx, f"Missing contract fixture: {fname}")

    for rel, terms in {
        "control-plane/crates/domain/src/lib.rs": ["pub mod temp_artifact_inventory"],
        "control-plane/crates/domain/src/temp_artifact_inventory.rs": ["InventoryMode", "InventoryStatus", "ByteCountString", "validate_inventory_limit", "CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE"],
        "control-plane/crates/domain/src/capabilities.rs": ["TempArtifactsInventoryPreview"],
        "control-plane/crates/mcp-server/src/tools/temp_artifacts.rs": ["temp_artifacts.inventory.preview"],
        "control-plane/crates/graphql-server/src/schema.rs": ["require_operator_read(ctx).await?", "backend.inventory_preview(params, principal).await"],
        "control-plane/crates/graphql-server/src/types/temp_artifact_inventory.rs": ["ByteCountString", "GqlTempArtifactInventory", "GqlInventoryStatus", "UNKNOWN", "pub struct GqlTempArtifactRow", "pub struct GqlTempArtifactError", "pub rows: Vec<GqlTempArtifactRow>"],
        "control-plane/crates/mcp-server/src/tools/reports.rs": ["p089_temp_artifact_inventory_run_report_section", "p089_temp_artifact_inventory_release_receipt_section", "record_and_enforce_lane_parity"],
        "control-plane/crates/db/src/metrics.rs": ["P089_REQUIRED_METRICS", "record_p089_inventory_scan", "record_p089_metric_health", "record_p089_gate_pass", "p089_temp_inventory_smoke_gate_pass_total"],
        "Chainworks Forge/Models/TempArtifactInventoryViewModel.swift": ["TempArtifactInventoryGraphQLFetcher()", "temp_artifact_inventory: tempArtifactInventory"],
        "Chainworks Forge/Views/TempArtifactInventoryView.swift": ["temp-artifact-summary-counters", "temp-artifact-selected-row-inspector", "TempArtifactContextMenuTargeting"],
        "Chainworks Forge/Views/RunsHomeView.swift": ["TempArtifactInventoryView(runID: runID)"],
        "Chainworks Forge/Chainworks_ForgeApp.swift": ["TempArtifactInventoryCommands()"],
        "Chainworks Forge/Support/TempArtifactRowPasteboardWriter.swift": ["NSPasteboard.general.clearContents()", "NSPasteboard.general.setString(payload, forType: .string)"],
    }.items():
        require_terms(pfx, read_text(pfx, root / rel, rel), terms, rel)

    parity_lanes = readback.get("parity_lanes", {})
    if not parity_lanes:
        fail(pfx, "Operator-readback fixture missing parity_lanes")
    for lane, lp in parity_lanes.items():
        st = lp.get("status")
        if st not in {"pass", "implemented", "implemented_smoke_slice"}:
            fail(pfx, f"promotion evidence lane {lane} is not passing: {st!r}")
        pkg = lp.get("temp_artifact_inventory_packaged_smoke_status") or lp.get("tempArtifactInventoryPackagedSmokeStatus")
        if pkg != "pass":
            fail(pfx, f"promotion evidence lane {lane} packaged smoke is not passing: {pkg!r}")
    print("proposal-089-temp-inventory gate passed: Rust unit/regression lanes, Swift unit surface, contract fixtures, and mandatory promotion evidence passed.")


def check_p090(root: Path, _args: list[str]) -> None:
    pfx = "proposal-090"
    idx = load_json(pfx, root / "docs/evidence/090/junie-runtime-hardening/evidence-index.json")
    if idx.get("schema_version") != "p090_completion_fixture_index_v1" or idx.get("proposal_id") != "090" or idx.get("gate") != "./scripts/test-gate.sh proposal-090":
        fail(pfx, "invalid evidence-index metadata")
    sp = idx.get("staged_repair_proof") or {}
    if sp.get("proof_type") != "admission_disjointness_and_startup_recovery_tests" or not {"executor::tests::proposal_090_staged_producer_is_disjoint_from_repair_admission", "integration::proposal_090_startup_repair_publishes_recovered_committed_active_pointer"}.issubset(set(sp.get("tests") or [])):
        fail(pfx, "invalid staged_repair_proof")
    rp = idx.get("retired_junie_producer_proof") or {}
    if rp.get("scope") != "retired_provider_rejected_before_provider_io" or not {
        "manager::tests::retired_providers_cannot_start_even_when_adapters_are_registered",
        "manager::tests::retired_reuse_request_preserves_identity_errors_and_live_claude_session",
        "integration::legacy_queued_junie_preserves_startup_error_receipt_in_db_and_file",
        "proposal_088_persistence::proposal_090_historical_failure_envelopes_remain_readable",
    }.issubset(set(rp.get("tests") or [])):
        fail(pfx, "invalid retired_junie_producer_proof")
    ct = idx.get("public_subtype_contract") or {}
    if ct.get("scope") != "provider_neutral_wrapper" or ct.get("unknown_values_round_trip_raw") is not True:
        fail(pfx, "invalid public_subtype_contract")

    req_subtypes = {"junie_final_response_missing", "junie_final_response_truncated", "junie_progress_without_terminal_handoff", "junie_repair_returned_narrative", "junie_repair_returned_malformed_json", "junie_repair_outputs_partially_materialized", "junie_runtime_tool_path_failure_before_publication"}
    cov = idx.get("subtype_coverage") or []
    if {r.get("subtype") for r in cov} != req_subtypes:
        fail(pfx, "subtype coverage mismatch")
    for r in cov:
        st, fp = r.get("subtype"), root / (r.get("fixture_path") or "")
        fx = load_json(pfx, fp)
        if r.get("evidence_source") not in {"historical", "synthetic"} or r.get("fixture_sha256") != sha256_file(fp) or fx.get("schema_version") != "p090_subtype_fixture_v1" or fx.get("subtype") != st or fx.get("status") != "accepted_for_proposal_readiness" or "subtype_coverage" not in set(fx.get("proves") or []):
            fail(pfx, f"{st}: subtype fixture validation failed")

    req_neg = {"provider_authored_engine_failure_spoof_rejected", "provider_envelope_identity_mismatch_rejected", "unknown_provider_envelope_schema_rejected", "malformed_repair_sibling_does_not_overwrite_canonical_truth", "permission_denied_preflight_does_not_launch_provider"}
    negs = idx.get("negative_fixtures") or []
    if not req_neg.issubset(set(idx.get("required_negative_fixture_classes") or [])) or {r.get("fixture_class") for r in negs} != req_neg:
        fail(pfx, "negative fixture coverage mismatch")
    for r in negs:
        fc, fp = r.get("fixture_class"), root / (r.get("path") or "")
        fx = load_json(pfx, fp)
        if r.get("sha256") != sha256_file(fp) or fx.get("schema_version") != "p090_negative_fixture_v1" or fx.get("fixture_class") != fc or fx.get("status") != "accepted_for_proposal_readiness":
            fail(pfx, f"{fc}: negative fixture validation failed")
        exp = fx.get("expected") or {}
        if fc == "malformed_repair_sibling_does_not_overwrite_canonical_truth":
            if exp.get("malformed_sibling_materializes") is not False or exp.get("active_pointer_from_accepted_rows_only") is not True:
                fail(pfx, f"{fc}: malformed sibling expectation invalid")
        elif exp.get("materializes_outputs") is not False:
            fail(pfx, f"{fc}: negative fixture must prove outputs are not materialized")

    envs = idx.get("valid_failure_envelope_fixtures") or []
    if {r.get("fixture_class") for r in envs} != {"valid_code_writer_engine_failure_v1", "valid_code_writer_repair_failure_v1"}:
        fail(pfx, "valid failure envelope fixture coverage mismatch")
    for r in envs:
        fc, fp = r.get("fixture_class"), root / (r.get("path") or "")
        fx = load_json(pfx, fp)
        env = fx.get("envelope") or {}
        exp_schema = "code_writer_repair_failure.v1" if fc == "valid_code_writer_repair_failure_v1" else "code_writer_engine_failure.v1"
        exp_test = "proposal_088_persistence::proposal_090_historical_failure_envelopes_remain_readable" if fc == "valid_code_writer_repair_failure_v1" else "executor::tests::proposal_090_engine_owned_failure_envelope_sections_are_versioned_json"
        if r.get("sha256") != sha256_file(fp) or fx.get("schema_version") != "p090_valid_failure_envelope_fixture_v1" or fx.get("fixture_class") != fc or env.get("schema_version") != exp_schema or env.get("source") != "engine_synthesized" or r.get("executable_test") != exp_test or (fc == "valid_code_writer_repair_failure_v1" and env.get("repair_attempt") != 1):
            fail(pfx, f"{fc}: valid failure envelope validation failed")

    stable = "\n".join(read_text(pfx, root / p, p) for p in ("docs/reference/output-contracts-failure-evidence-and-recovery.md", "docs/reference/acp-runtime-transport.md", "docs/reference/rust-control-plane.md", "docs/reference/test-gates.md"))
    require_terms(pfx, stable, ["engine-synthesized", "provider_claim_rejected", "provider-neutral subtype wrapper", "code_writer_output_settlement_rows", "runtime_preflight_phase", "code_writer_engine_failure.v1", "code_writer_repair_failure.v1", "receipt_id TEXT NOT NULL REFERENCES code_writer_completion_receipts", "./scripts/test-gate.sh proposal-090"], "stable reference docs")
    require_terms(pfx, read_text(pfx, root / "docs/reference/test-gates.md"), ["proposal-090", "p090", "Completion-contract fixture and Rust regression gate"], "test-gates.md")
    print("proposal-090 completion fixture validation passed")


def check_p091(root: Path, _args: list[str]) -> None:
    pfx = "proposal-091"
    idx = load_json(pfx, root / "docs/evidence/091/targeted-retry-authority/evidence-index.json")
    if idx.get("schema_version") != "p091_targeted_retry_authority_evidence_index_v1" or idx.get("proposal_id") != "091" or idx.get("gate") != "./scripts/test-gate.sh proposal-091":
        fail(pfx, "invalid evidence-index")
    fixtures = idx.get("fixtures") or []
    if {f.get("fixture_id") for f in fixtures} != {"p086_orphaned_retry_readback"}:
        fail(pfx, "expected exactly p086_orphaned_retry_readback")
    for fr in fixtures:
        fp = root / fr.get("path", "")
        fx = load_json(pfx, fp)
        if fr.get("sha256") != sha256_file(fp) or fx.get("schema_version") != "p091_orphaned_retry_readback_fixture.v1":
            fail(pfx, "fixture sha256 or schema mismatch")
        facts = fx.get("facts") or {}
        if facts.get("retry_status") != "pending" or facts.get("live_work_items_for_retry") != 0 or facts.get("active_agent_executions_for_retry") != 0 or facts.get("durable_retry_authority_active_for_retry") is not False or facts.get("qualifying_predicate") != "settled_sibling_without_live_retry_driver" or facts.get("historical_timestamp_evidence") != "unavailable":
            fail(pfx, "fixture facts mismatch")
        pi = facts.get("predicate_inputs") or {}
        for k, v in {"live_work_items_for_retry": 0, "active_agent_executions_for_retry": 0, "durable_retry_authority_active_for_retry": False, "settled_sibling_status": "completed", "stage_summaries_surface_retry_as_pending": True, "blocked_truth_preserved_orphan": True}.items():
            if pi.get(k) != v:
                fail(pfx, f"predicate_inputs missing {k}={v!r}")
    req_terms = {
        "entry_kind = targeted_agent_retry", "historical_orphan_recovery", "terminal_reason = stale_retry_recovered",
        "retry_stage_execution_authorities_one_active", "Target-aware work-item repository semantics",
        "retryAuthorityHistory", "startup orphan repair must run before projection rebuild",
        "stage terminal metadata and authority history must agree", "advance_run_payload_missing_target_for_authority",
        "settled_sibling_without_live_retry_driver", "CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE",
        "CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "p091_orphan_repair_candidates_total", "./scripts/test-gate.sh proposal-091",
    }
    stable = read_text(pfx, root / "docs/reference/rust-control-plane.md") + "\n" + read_text(pfx, root / "docs/reference/test-gates.md")
    require_terms(pfx, stable, sorted(req_terms), "stable reference docs")
    if req_terms - set(idx.get("required_contract_terms") or []):
        fail(pfx, f"evidence index missing required contract terms: {sorted(req_terms - set(idx.get('required_contract_terms') or []))}")
    require_terms(pfx, read_text(pfx, root / "docs/reference/test-gates.md"), ["proposal-091", "p091", "targeted retry authority evidence inventory"], "test-gates.md")
    print("proposal-091 evidence inventory validation passed")


def check_p092(root: Path, _args: list[str]) -> None:
    pfx = "proposal-092"
    ref = read_text(pfx, root / "docs/reference/rust-control-plane.md")
    require_terms(pfx, ref, [
        "Retry payload target invariants and recovery",
        "Top-level routing fields describe the current run, stage, stage execution, target stage execution, and retry authority only.",
        "targeted_retry.source_stage_execution_id", "sanitize_targeted_retry_invoke_payload",
        "auto-contract output retry and operator targeted retry", "Post-invoke completion is authority/current-truth driven",
        "retry_authority_target_agent_stage_mismatch", "retry_authority_missing_for_targeted_invoke",
        "Startup recovery runs this check before generic abandoned-invoke requeue",
        "The daemon watchdog runs the same reconciliation after stale `AdvanceRun` inspection",
        "CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED",
        "CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_BATCH_LIMIT", "retry_payload_recovery_events",
        "`candidates_total`, `repaired_total`, `excluded_total`",
        "GraphQL attaches the latest durable event to `Run.retryAuthorityJson.retry_payload_recovery`",
        "MCP `runs.get` exposes `retry_authority.retry_payload_recovery`",
        "Missing-authority hard mismatch rows are represented as history entries with `authority_state = missing_authority`",
        "retryPayloadRecovery", "retry_payload_recovery", "unknown_reason_code = true",
        "valid_retry_invoke_completion_recovered", "retry_payload_stale_target_stage_repaired",
        "retry_payload_source_provenance_ignored_for_target", "`./scripts/test-gate.sh proposal-092` / `p092`",
        "retired proposal document is not the operational source of truth",
    ], "rust-control-plane.md")
    if "Proposal 092: Retry Authority Payload Target Invariants and Recovery" in ref:
        fail(pfx, "stable reference still reads like the retired proposal")
    require_terms(pfx, read_text(pfx, root / "docs/reference/test-gates.md"), [
        "### `proposal-092|p092`", "Retained historical alias", "retry payload target invariants runtime proof",
        "rust-control-plane.md#retry-payload-target-invariants-and-recovery", "targeted retry sanitizer",
        "post-invoke fail-closed behavior", "bounded startup and live recovery entry points",
        "durable `retry_payload_recovery_events` storage", "configurable live batch limiting",
        "explicit `excluded_total` diagnostics", "GraphQL/MCP nullable missing-authority readback",
        "GraphQL, MCP, and report readback schema placement", "retired proposal document is not the source of operational truth",
        "proposal-090|p090", "retained completion-contract",
    ], "test-gates.md")
    require_terms(pfx, read_text(pfx, root / "scripts/test-gate.sh"), [
        "proposal-092|p092  Retained historical alias for P092 retry payload target invariants runtime proof gate",
        "proposal-092|p092)",
    ], "scripts/test-gate.sh")
    print("proposal-092 readiness validation passed")


def check_p094(root: Path, args: list[str]) -> None:
    pfx = "FAILED"
    script = read_text(pfx, root / "scripts/test-gate.sh")
    require_terms(pfx, script, ["proposal-094|p094", "workflow-owned blocker-boundary"], "scripts/test-gate.sh")
    workflow_yaml = read_text(pfx, root / "examples/workflows/full-mvp-live.yaml")
    stable = "\n".join([
        read_text(pfx, root / "docs/reference/workflow-execution-engine.md"),
        read_text(pfx, root / "docs/reference/output-contracts-failure-evidence-and-recovery.md"),
        read_text(pfx, root / "docs/reference/test-gates.md"),
        workflow_yaml,
        read_text(pfx, root / "examples/agents/agents.yaml"),
    ])
    require_terms(pfx, stable, ["Quality-gate blocker boundary transitions", "Workflow-owned quality-gate boundary contracts", "Retained historical alias proof gate"], "stable P094 docs")
    if "${CHAINWORKS_RUN_ROOT}" in stable or re.search(r"\$\{CHAINWORKS_META_ROOT:-\.chainworks\}/runs/\$\{run_id\}", stable):
        fail(pfx, "quality-gate boundary docs/examples contain forbidden ${CHAINWORKS_RUN_ROOT} or double-nested run_id")
    if re.search(r"approval:\s*\{", workflow_yaml) or "approval: required" not in workflow_yaml or "state_9_blocker_boundary_approval" not in workflow_yaml:
        fail(pfx, "quality-gate boundary workflow approval YAML invalid")

    dom_c = read_text(pfx, root / "control-plane/crates/domain/src/artifact_contracts.rs")
    db_c = read_text(pfx, root / "control-plane/crates/db/src/repos/artifact_contracts.rs")
    cids = ["proposal_decomposition_plan_v1", "quality_gate_blocker_assessment_v1", "blocker_boundary_status_v1", "blocker_boundary_approval_request_v1", "blocker_boundary_human_decision_v1", "followup_proposal_seed_v1"]
    require_terms(pfx, dom_c, cids, "domain/src/artifact_contracts.rs")
    require_terms(pfx, db_c, cids + [
        "proposal_decomposition_plan", "requires_split", "split_candidates", "blocking_split_candidate_count",
        "requires_split_without_blocking_split_candidate", "implementation_start_decision", "blocker_boundary_status",
        "followup_proposal_required", "has_release_blocking_external_blockers", "has_no_release_blocking_external_blockers",
        "projection_integrity", "canonical_dimensions", "p094_readback_json",
    ], "db/src/repos/artifact_contracts.rs")

    db_t = read_text(pfx, root / "control-plane/crates/db/tests/proposal_057_contracts.rs")
    dom_t = read_text(pfx, root / "control-plane/crates/domain/tests/proposal_057_contracts.rs")
    eng_u = read_text(pfx, root / "control-plane/crates/engine/src/quality_gate_boundary.rs")
    eng_o = read_text(pfx, root / "control-plane/crates/engine/src/orchestrator.rs")
    eng_t = engine_integration_text(root, args[0] if args else None)
    wf_t = read_text(pfx, root / "control-plane/crates/workflow/tests/integration.rs")
    mcp_t = read_text(pfx, root / "control-plane/crates/mcp-server/tests/proposal_057_contracts.rs")
    gql_t = read_text(pfx, root / "control-plane/crates/graphql-server/tests/proposal_057_contracts.rs")
    for label, txt, tests in (
        ("domain_tests", dom_t, ["proposal_094_normalizes_boundary_contract_statuses"]),
        ("db_tests", db_t, ["proposal_094_exposes_decomposition_plan_fields_as_canonical_truth", "proposal_094_decomposition_split_required_requires_blocking_split_candidate", "proposal_094_exposes_blocker_boundary_fields_as_canonical_truth", "proposal_094_normalizes_human_decision_labels_to_durable_approval_state", "proposal_094_readback_includes_boundary_approval_request_lane", "proposal_094_followup_seed_generation_records_metric"]),
        ("quality_gate_boundary.rs", eng_u, ["p094_external_release_blocker_requires_human_boundary_approval", "p094_lower_layer_output_settlement_wins_before_boundary", "p094_local_code_tail_does_not_route_to_boundary_approval", "p094_unknown_freshness_requires_review_refresh_before_code_tail", "p094_incomplete_blocker_claim_fails_closed_before_boundary_approval", "p094_external_environment_counts_as_release_blocking_external", "p094_review_owner_classes_route_to_review_refresh_not_code_writer", "p094_blocked_no_progress_requires_server_verified_marker", "p094_unknown_enum_or_missing_required_route_fields_fail_closed", "security_reviewer", "prepush_reviewer", "implementation_auditor", "unknown"]),
        ("orchestrator.rs", eng_o, ["proposal_094_links_boundary_approval_request_to_created_approval", "proposal_094_no_progress_verification_is_server_owned_from_prior_boundary_truth"]),
        ("workflow_tests", wf_t, ["proposal_094_full_mvp_compiles_boundary_flow_with_string_approval", "proposal_094_boundary_accepted_transitions_are_mutually_exclusive"]),
        ("engine_tests", eng_t, ["proposal_094_path_templates_do_not_double_nest_run_meta_root"]),
        ("mcp_tests", mcp_t, ["proposal_094_mcp_surfaces_expose_boundary_readback_to_operator", "proposal_094_runtime_health_exposes_quality_gate_boundary_mode", "rollout_contract_checks", "rolloutContractEntryId", "enforcingAllowed"]),
        ("graphql_tests", gql_t, ["proposal_094_graphql_run_detail_exposes_boundary_readback"]),
    ):
        require_terms(pfx, txt, tests, label)

    db_m = read_text(pfx, root / "control-plane/crates/db/src/metrics.rs")
    require_terms(pfx, db_m, [
        "quality_gate_blocker_assessments_total", "quality_gate_blocker_validation_rejections_total",
        "quality_gate_blocker_freshness_total", "implementation_refine_loops_avoided_total",
        "followup_proposal_seeds_created_total", "external_blockers_accepted_total", "invalid_blocker_claims_total",
        "review_refresh_required_total", "output_settlement_required_before_boundary_total",
        "human_boundary_approval_latency_seconds", "post_boundary_reopen_total", "false_external_blocker_rate",
        "repeated_blocker_no_progress_total", "accepted_boundary_later_rejected_percent",
        "blocker_boundary_approvals_total", "quality_gate_blocker_boundary_route_total",
    ], "metrics.rs")
    for frag in ("proposal_id={proposal_id}", "false_external_blocker_events_total", "accepted_boundary_later_rejected_total", "p094_rollout_metric_values_json", 'gauge("false_external_blocker_rate", "percent")', 'gauge("accepted_boundary_later_rejected_percent", "percent")'):
        if frag not in db_m and frag not in db_t:
            fail(pfx, f"P094 metric rollout/readback proof missing {frag}")
    rt_rs = read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/runtime.rs")
    for frag in ("quality_gate_boundary_runtime_v1", "p094_rollout_decision_readback_v1", "command_journal_or_rollout_contract_entry", "metricValues", "promotionReadiness"):
        if frag not in mcp_t and frag not in rt_rs:
            fail(pfx, f"P094 runtime/readback missing {frag}")
    if "p094_rollout_decision_json" not in read_text(pfx, root / "control-plane/crates/mcp-server/src/tools/reports.rs"):
        fail(pfx, "reports.rs missing p094_rollout_decision_json")
    print("P094 static contract checks passed")


def check_p096(root: Path, _args: list[str]) -> None:
    require_terms("proposal-096", read_text("proposal-096", root / "scripts/test-gate.sh"), ["proposal-096|p096", "bounded tool output", "safe-search guard", "Proposal 082"], "test-gate.sh")
    require_terms("proposal-096", read_text("proposal-096", root / "docs/reference/test-gates.md"), ["proposal-096|p096", "bounded tool output", "safe-search guard"], "docs/reference/test-gates.md")
    print("proposal-096 retained alias static checks passed")


def check_p103(root: Path, _args: list[str]) -> None:
    mut_re = re.compile(r"mutation\s*(\w+)?\s*[\(\{]|performMutation|executeMutation|mutate\(", re.I)
    m_txt = read_text("proposal-103", root / "Chainworks Forge/Models/P103TimelinePresentationModel.swift")
    if m := mut_re.search(m_txt):
        raise SystemExit(f"Forbidden mutation term {m.group(0)} found in P103TimelinePresentationModel.swift")
    v_txt = read_text("proposal-103", root / "Chainworks Forge/Views/RunsHomeView.swift")
    for comp in ("P036RuntimeTimelineBuffer", "TimelineEntryRow", "P103TimelineProofSurface", "P036TimelineWorkbenchCard", "P103StageGroupView", "P103AgentLaneView"):
        pos = v_txt.find(f"struct {comp}")
        if pos == -1:
            raise SystemExit(f"Error: required timeline component struct {comp} not found in RunsHomeView.swift (failing closed)")
        nxt = len(v_txt)
        for tok in ("\nstruct ", "\nprivate struct ", "\nfinal class ", "\nenum "):
            f = v_txt.find(tok, pos + len(comp))
            if f != -1 and f < nxt:
                nxt = f
        if m := mut_re.search(v_txt[pos:nxt]):
            raise SystemExit(f"Forbidden mutation term {m.group(0)} found in {comp}")


def check_codex_variant(root: Path, _args: list[str]) -> None:
    pfx = "codex-planned-variant-slice"
    app = root / "Chainworks Forge"
    src = "\n".join(p.read_text(encoding="utf-8") for p in app.rglob("*.swift"))
    forbid_terms(pfx, src, ['"Sol"', '"Terra"', '"Luna"', '"Astra"', "CODEX_MODEL_VARIANT_ENABLED", "codexModelVariantEnabled", "disableCodexModelVariant"], "app Swift sources")
    pres = read_text(pfx, app / "Support/CodexPlannedVariantPresentation.swift")
    view = read_text(pfx, app / "Views/RunsHomeView.swift")
    proj = read_text(pfx, root / "Chainworks Forge.xcodeproj/project.pbxproj")
    for name, ok in {
        "single shared formatter": pres.count("enum CodexPlannedAssignmentFormatter") == 1,
        "separate fixed variant token": "Text(token)" in view and ".fixedSize(horizontal: true" in view,
        "tail-truncating suffix": ".truncationMode(.tail)" in view,
        "Overview and Stages shared row": view.count("P036PlannedAssignmentLine(") == 2,
        "fail-closed current-stage wiring": "stageID: markedCurrentStage?.id" in view,
        "Stage accessibility containment": ".accessibilityElement(children: .contain)" in view,
        "pinned resource membership": "codex-model-variant-matrix.v1.json" in proj,
    }.items():
        if not ok:
            fail(pfx, f"missing {name}")


def check_agent_context_skills(root: Path, _args: list[str]) -> None:
    pfx = "agent-context-skills"
    pm = load_json(pfx, root / "control-plane/crates/engine/tests/fixtures/agent_context/proof_manifest.json")
    if pm.get("schema_version") != "agent_context_skills_proof_manifest_v1":
        fail(pfx, "unsupported proof manifest schema")
    clauses = pm.get("clauses")
    if not isinstance(clauses, list) or [e.get("clause") for e in clauses if isinstance(e, dict)] != list(range(1, 13)):
        fail(pfx, "proof manifest must cover clauses 1..12 in order")
    for c in clauses:
        proofs = c.get("proofs")
        if not isinstance(proofs, list) or not proofs:
            fail(pfx, f"clause {c['clause']} has no executable proof")
        for pr in proofs:
            if set(pr) != {"source", "test"} or not (root / pr["source"]).is_file():
                fail(pfx, f"clause {c['clause']} malformed or missing proof source")
            stxt = (root / pr["source"]).read_text()
            if c["clause"] == 12:
                marker = "agent_context_skills_provider_free_command_allowlist"
                if pr["test"] != marker or marker not in stxt:
                    fail(pfx, "provider-free command allowlist marker is missing")
            elif f"fn {pr['test']}" not in stxt:
                fail(pfx, f"clause {c['clause']} test is missing: {pr['test']} in {pr['source']}")
    ctx_dir = root / "control-plane/crates/engine/tests/fixtures/agent_context"
    if sorted(p.name for p in ctx_dir.glob("CTX-*.json")) != [f"CTX-{i:03}.json" for i in range(1, 9)]:
        fail(pfx, "CTX corpus must contain CTX-001..008 exactly")
    cat = read_text(pfx, root / "examples/agents/agents.yaml")
    for binding, rel in {
        "proposal_review_router_skill": "skills/proposal-review-router",
        "code_writer_core": "skills/code-implementation",
        "proposal_implementation_audit": "skills/implementation-audit",
        "security_checker_core": "skills/security-review",
        "prepush_review_core": "skills/prepush-review",
    }.items():
        if f"  {binding}:\n    type: external_skill\n    path: {rel}" not in cat:
            fail(pfx, f"active binding {binding} is not external")
        bdir = root / "examples/agents" / rel
        if sorted(p.name for p in bdir.iterdir()) != ["SKILL.md"] or "allowed-tools:" in (bdir / "SKILL.md").read_text():
            fail(pfx, f"bundle {rel} must contain only SKILL.md without allowed-tools")
    print("agent-context-skills closed proof manifest, CTX corpus, and active bundle checks passed")


CHECKS = {
    "guard-portability-paths": check_guard_portability_paths,
    "guard-xcode-cargo-cache-policy": check_guard_xcode_cargo_cache_policy,
    "guard-plan-tag-sync": check_guard_plan_tag_sync,
    "guard-proposal-number-hygiene": check_guard_proposal_number_hygiene,
    "app-proof": check_app_proof,
    "p017": check_p017,
    "p041-post-publish": check_p041_post_publish,
    "p043": check_p043,
    "p031": check_p031,
    "p072": check_p072,
    "p031-readiness": check_p031_readiness,
    "p046": check_p046,
    "p051-scaffold": check_p051_scaffold,
    "p053": check_p053,
    "p057": check_p057,
    "p058": check_p058,
    "p064": check_p064,
    "p075": check_p075,
    "p076": check_p076,
    "p076-runtime": check_p076_runtime,
    "p078": check_p078,
    "p079": check_p079,
    "p080": check_p080,
    "p081": check_p081,
    "p082": check_p082,
    "p083": check_p083,
    "p084": check_p084,
    "p085": check_p085,
    "p086": check_p086,
    "p087": check_p087,
    "p088": check_p088,
    "p089-temp-inventory": check_p089_temp_inventory,
    "p090": check_p090,
    "p091": check_p091,
    "p092": check_p092,
    "p094": check_p094,
    "p096": check_p096,
    "p103": check_p103,
    "codex-variant": check_codex_variant,
    "agent-context-skills": check_agent_context_skills,
}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("check", choices=sorted(CHECKS))
    parser.add_argument("args", nargs="*")
    ns = parser.parse_args()
    CHECKS[ns.check](Path(ns.root).resolve(), ns.args)


if __name__ == "__main__":
    main()
