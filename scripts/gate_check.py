#!/usr/bin/env python3
"""Shared contract, fixture, and source-surface validators for scripts/test-gate.sh."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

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


def require_files(
    prefix: str,
    root: Path,
    rel_paths: list[str] | tuple[str, ...],
    label: str = "required artifact",
) -> None:
    for rel in rel_paths:
        if not (root / rel).is_file():
            fail(prefix, f"missing {label} {rel}")


def require_eq(prefix: str, actual: object, expected: object, msg: str) -> None:
    if actual != expected:
        fail(prefix, msg)


def require_file_terms(prefix: str, root: Path, mapping: dict[str, list[str] | tuple[str, ...]]) -> None:
    for rel, terms in mapping.items():
        require_terms(prefix, read_text(prefix, root / rel, rel), terms, rel)


def require_migrations(prefix: str, root: Path, names: list[str] | tuple[str, ...]) -> Path:
    mig_dir = root / "control-plane/crates/db/migrations"
    for name in names:
        if not (mig_dir / name).is_file():
            fail(prefix, f"missing migration {name}")
    return mig_dir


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
    test_gate_path = root / "scripts/test-gate.sh"
    if test_gate_path.is_file():
        test_gate = test_gate_path.read_text(encoding="utf-8")
        if "emit_forwarded_chainworks_env()" in test_gate and "run_gate_in_terminal_gui_session()" in test_gate:
            env_fwd = test_gate[test_gate.index("emit_forwarded_chainworks_env()"):test_gate.index("run_gate_in_terminal_gui_session()")]
            if "CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD" in env_fwd:
                violations.append("scripts/test-gate.sh: GUI gate env forwarder must not write CHAINWORKS_CODESIGN_KEYCHAIN_PASSWORD into .command files")
    if violations:
        print("Portability violations:", file=sys.stderr)
        for v in violations:
            print(f"  {v}", file=sys.stderr)
        raise SystemExit(1)


def check_guard_xcode_cargo_cache_policy(root: Path, _args: list[str]) -> None:
    violations: list[str] = []
    file_term_specs = (
        ("scripts/cargo-cache-env.sh", "cargo-cache-env.sh", (
            "Library/Caches/Chainworks Forge/cargo-target", "CHAINWORKS_XCODE_CARGO_TARGET_DIR",
            "CHAINWORKS_SHARED_CARGO_TARGET_DIR", "SCCACHE_DIR", "SCCACHE_CACHE_SIZE",
            "RUSTC_WRAPPER", "sccache", "chainworks_gate_cargo_target_dir",
            "CHAINWORKS_GATE_CARGO_TARGET_ROOT", "CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR",
            "CHAINWORKS_CARGO_WRAPPER_DIR", "CHAINWORKS_REAL_CARGO", "CARGO_INCREMENTAL",
            "maybe-clean-build-caches.sh",
        ), ()),
        ("scripts/maybe-clean-build-caches.sh", "maybe-clean-build-caches.sh", (
            "CHAINWORKS_AUTO_CACHE_CLEANUP_INTERVAL_SECONDS", "CHAINWORKS_CACHE_MAINTENANCE_DIR",
            "cleanup.lock", "last-success", "clean-build-caches.sh",
        ), ()),
        ("scripts/cargo-managed", "cargo-managed", ("maybe-clean-build-caches.sh",), ()),
        ("scripts/embed-control-plane-daemon.sh", "embed-control-plane-daemon.sh", (
            'source "${SRCROOT}/scripts/cargo-cache-env.sh"',
            "${CARGO_TARGET_DIR}/${PROFILE_DIR}/control-plane",
        ), ("${TARGET_TEMP_DIR}/cargo-target",)),
        ("scripts/clean-build-caches.sh", "clean-build-caches.sh", (
            ".chainworks/worktrees", "control-plane/target", "CHAINWORKS_CLEAN_PROTECTED_WORKTREES",
            "CHAINWORKS_SHARED_CARGO_TARGET_MAX_GB", "CHAINWORKS_WORKTREE_CARGO_TARGET_MAX_GB",
            "clean_target_pressure", "debug/incremental", "--protect-worktree",
            "ps -axo pid=,command=", "clean_worktree_adhoc_target_dirs", "prune_child_dirs_until_budget",
        ), ()),
    )
    for rel, label, required, forbidden in file_term_specs:
        path = root / rel
        if not path.exists():
            violations.append(f"missing {rel}")
            continue
        text = path.read_text(encoding="utf-8")
        violations.extend(f"{label} missing {frag!r}" for frag in required if frag not in text)
        violations.extend(f"{label} still contains forbidden policy fragment {frag!r}" for frag in forbidden if frag in text)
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
    for msg, frags in (
        ("test-gate.sh missing Cargo target remap guard", (
            "chainworks_test_gate_cargo_target_dir", "CHAINWORKS_TEST_GATE_REMAP_CARGO_TARGET_DIR",
            'CARGO_TARGET_DIR="$remapped_target" command cargo',
        )),
        ("test-gate.sh missing cache lifecycle integration", ("maybe-clean-build-caches.sh", "scripts/tests/cache-lifecycle-test.sh")),
    ):
        violations.extend(f"{msg} {frag!r}" for frag in frags if frag not in gate_text)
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

    def rmtree_quiet(path: Path, label: str) -> None:
        if path.is_dir():
            try:
                shutil.rmtree(path)
            except OSError as exc:
                print(f"[WARN] proposal-041: unable to prune {label}{path}: {exc}")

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
                    rmtree_quiet(gdir, "")
            rmtree_quiet(generations_root / gid, "publication dir ")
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
        for actual, expected, msg in (
            (report.get("schema_version"), "behavioral-diff-report.v1", f"bad schema_version in {report_path}"),
            (replay.get("schema_version"), "server-replay.v1", f"bad schema_version in {replay_path}"),
            (report.get("run_fixture_id"), fid, f"fixture mismatch in {report_path}"),
            (replay.get("fixture_id"), fid, f"fixture mismatch in {replay_path}"),
            (report.get("server_replay_ref"), f"control-plane/target/parity/work/{generation_id}/{fid}/server-replay.json", f"bad server_replay_ref in {report_path}"),
            (report.get("verdict"), "ready", f"non-ready verdict in {report_path}"),
            (report.get("summary", {}).get("blocking_count"), 0, f"blocking divergences in {report_path}"),
        ):
            require_eq("proposal-041", actual, expected, msg)
        compared = {item.get("surface") for item in report.get("surface_comparisons", []) if item.get("status") == "matched"}
        require_eq("proposal-041", compared, set(surfaces), f"fixture-bound surface comparisons incomplete in {report_path}: {sorted(compared)}")
        by_surf = {item.get("surface"): item for item in report.get("surface_comparisons", [])}
        for surf, marker, msg in (
            ("graphql_readback", "graphql-server::schema::build_schema", "graphql_readback was not collected through GraphQL owner"),
            ("mcp_report_readback", "mcp-server::tools::reports::execute", "mcp_report_readback was not collected through MCP owner"),
        ):
            if marker not in json.dumps(by_surf[surf].get("actual", {})):
                fail("proposal-041", f"{msg} in {report_path}")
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
        require_eq("proposal-041", sc.get("fixture_or_capture_id"), fid, f"shadow report fixture correlation mismatch in {shadow_path}")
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
    for actual, expected, msg in (
        (row.get("schema_version"), "p031-phase-0-runtime-manifest-row.v1", f"bad row schema_version: {row.get('schema_version')}"),
        (detail.get("schema_version"), "p031-p041-parity-evidence.v1", f"bad detail schema_version: {detail.get('schema_version')}"),
        (row.get("id"), "p041_parity_evidence", f"row.id must be p041_parity_evidence, got {row.get('id')}"),
        (row.get("detail_schema_version"), detail.get("schema_version"), f"row.detail_schema_version {row.get('detail_schema_version')} != detail.schema_version {detail.get('schema_version')}"),
        (row.get("validation_status"), detail.get("overall_status"), f"row.validation_status {row.get('validation_status')} != detail.overall_status {detail.get('overall_status')}"),
        (row.get("publication_state"), detail.get("publication_state"), "row.publication_state != detail.publication_state"),
        (row.get("publication_generation_id"), detail.get("publication_generation_id"), "row.publication_generation_id != detail.publication_generation_id"),
    ):
        require_eq("proposal-041", actual, expected, msg)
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
    manifest_rel = "docs/reference/p031-phase-0-artifact-manifest.json"
    require_files("proposal-031", root, (
        "docs/reference/p031-thin-ui-inventory.json",
        "docs/reference/p031-operator-write-path-guide.json",
        manifest_rel,
    ))
    manifest = load_json("proposal-031", root / manifest_rel)
    require_files("proposal-031", root, [entry["path"] for entry in manifest.get("entries", [])])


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
    for aid, entry in entries.items():
        st = str(entry.get("validation_status", ""))
        if re.search(r"(pending|template|limitation)", st, re.I):
            failures.append(f"{aid} validation_status is not closeout-ready: {st}")
    if failures:
        raise SystemExit("proposal-031-readiness failed:\n- " + "\n- ".join(failures))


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


# ── P076–P096 + Codex / Agent-Context / P103 ─────────────────────────────────────────────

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


def check_p080(root: Path, _args: list[str]) -> None:
    mig = read_text("proposal-080", root / "control-plane/crates/db/migrations/086_p080_stale_execution_reconciliation.sql")
    if "read_only_operator" not in mig or "'agent'" in mig:
        fail("proposal-080", "migration principal_class CHECK constraint mismatch")
    print("proposal-080: migration verified; retired negative fixture generator removed")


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

        rb = load_json(pfx, root / "control-plane/contracts/rollout/operator-readback/p081-full-surface.fixture.json")
        if rb.get("schema_version") != "operator_readback_v1" or rb.get("proposal_id") != "proposal-081" or rb.get("rollout_contract_status") != "pass" or "placeholder" in rb or "placeholder_pending_implementation_evidence" in json.dumps(rb):
            fail(pfx, "operator readback fixture invalid or placeholder")
        gql = (rb.get("parity_lanes") or {}).get("graphql") or {}
        mcp = (rb.get("parity_lanes") or {}).get("mcp") or {}
        if not gql.get("operatorAlerts") or (gql.get("websocketPolicyReload") or {}).get("closeCode") != 4408 or not (mcp.get("operator_alerts_list") or {}).get("alerts_include_safe_mode"):
            fail(pfx, "operator readback parity_lanes missing required proofs")
        canary_text = read_text(pfx, root / "control-plane/contracts/boundary-policy/boundary-policy-canaries.yaml")
        require_terms(pfx, canary_text, ["schema_version: boundary_policy_canaries_v1", "expected_decision: allow_redacted"] + [f"row_id: {r}" for r in present], "boundary-policy-canaries.yaml")
        cov = load_json(pfx, root / "control-plane/contracts/boundary-policy/report.json")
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
            require_migrations(pfx, root, (
                "068_p081_audit_log.sql", "069_p081_audit_log_checkpoints.sql", "070_p081_caller_class.sql",
                "071_p081_approval_idempotency.sql", "072_p081_fix_payload_length_check.sql",
                "073_p081_approval_idempotency_request_hash.sql", "074_p081_mcp_command_idempotency.sql",
                "075_p081_command_journal_idempotency.sql",
            ))
        if sub in ("post", "daemon"):
            main_rs = read_text(pfx, root / "control-plane/crates/daemon/src/main.rs")
            if "McpServer::new_with_storage_writer_and_boundary_policy" not in main_rs or (
                "graphql_server::schema::build_schema_with_storage_writer_and_boundary_policy" not in main_rs
                and "graphql_server::schema::build_schema_with_storage_writer_boundary_policy_and_handle" not in main_rs
                and "graphql_server::schema::build_schema_with_continuation_readback" not in main_rs
            ):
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

    pos = load_json("FAILED", root / "control-plane/contracts/rollout/operator-readback/p082-full-surface.fixture.json")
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
    neg_dir = root / "control-plane/contracts/rollout/negative"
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
        full = root / "control-plane/contracts/rollout/negative" / rel
        if not full.exists():
            fail(pfx, f"missing negative fixture {rel}")
        res = subprocess.run([sys.executable, str(linter), str(full)], capture_output=True, text=True)
        if res.returncode == 0:
            fail(pfx, f"linter passed on negative fixture {rel}")
    for rel in ("missing-template.json", "run-start-missing-contract-enqueues-work.json", "p084-self-contract-missing-readback-field.json"):
        load_json(pfx, root / "control-plane/contracts/rollout/negative" / rel, rel)
    fixture = load_json(pfx, root / "control-plane/contracts/rollout/operator-readback/p084-full-surface.fixture.json")
    require_fields(pfx, "p084-full-surface.fixture.json", fixture, ROLLOUT_FIELDS_SNAKE)
    lanes = fixture.get("parity_lanes")
    if not isinstance(lanes, dict):
        fail(pfx, "p084-full-surface.fixture.json missing parity_lanes object")
    for lane, fields in (("mcp", ROLLOUT_FIELDS_SNAKE), ("release_receipt", ROLLOUT_FIELDS_SNAKE), ("graphql", ROLLOUT_FIELDS_CAMEL)):
        lp = lanes.get(lane)
        if not isinstance(lp, dict):
            fail(pfx, f"parity_lanes.{lane} must be an object")
        require_fields(pfx, f"parity_lanes.{lane}", lp, fields)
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
        data = load_json(pfx, root / f"control-plane/contracts/rollout/negative/{scen}.json", scen)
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


def check_p087(root: Path, _args: list[str]) -> None:
    check_unique_migrations("FAILED", root)
    print("P087 DB migration versions verified")


def check_p088(root: Path, args: list[str]) -> None:
    pfx = "proposal-088"
    sess_terms = ["CodeWriterCompletionStarted", "CodeWriterCompletionSucceeded", "CodeWriterCompletionFailed", "code_writer_completion_started", "code_writer_completion_succeeded", "code_writer_completion_failed"]
    require_file_terms(pfx, root, {
        "docs/reference/output-contracts-failure-evidence-and-recovery.md": ["code_writer_completion_repair_v1", "worktree_fingerprint_v1", "terminal_response_capture_truncated_before_output", "extraction_input_truncated", "current_attempt_diff", "preexisting_dirty_work"],
        "docs/reference/test-gates.md": ["### `proposal-088|p088`", "worktree_fingerprint_v1", "70c9", "implementationCompletion", "closed vocabularies", "prompt-level runtime receipt persistence"],
        "control-plane/crates/db/src/repos/code_writer_completion_receipts.rs": ["upsert_with_runtime_receipts", "list_canonical_by_run", "completion_receipt_conflict", "code_writer_completion_receipt_links"],
        "control-plane/crates/engine/src/executor.rs": ["mod output_repair;", "p037_idle_terminalization", "upsert_with_runtime_receipts", "completion_receipt_partial_write", "storage_write_failed"],
        "control-plane/crates/engine/src/executor/output_repair.rs": ["skipped_no_live_session", "CodeWriterCompletionStarted", "CodeWriterCompletionSucceeded", "CodeWriterCompletionFailed"],
        "control-plane/crates/domain/src/session.rs": sess_terms,
        "control-plane/crates/db/src/repos/sessions.rs": sess_terms,
    })
    require_terms(pfx, engine_integration_text(root, args[0] if args else None), [
        "proposal_088_code_writer_stale_implementation_active_enters_receipt_path_not_auto_requeue",
        "p088_stale_implementation_active", "acp_active_prompt_recovery",
    ], "engine integration tests")
    print("proposal-088 static fixture checks passed")


def check_p089_temp_inventory(root: Path, _args: list[str]) -> None:
    pfx = "proposal-089-temp-inventory"
    gate_text = read_text(pfx, root / "scripts/test-gate.sh")
    require_terms(pfx, gate_text, ["proposal-089-temp-inventory", "p089-temp-inventory", "proposal-089-temp-inventory|p089-temp-inventory", "Managed Temporary Artifact Inventory", "  proposal-089|p089)\n"], "scripts/test-gate.sh")

    readback = load_json(pfx, root / "control-plane/contracts/rollout/operator-readback/p089-temp-inventory-full-surface.fixture.json")
    if readback.get("schema_version") != "p089_temp_inventory_operator_readback_fixture_v1" or readback.get("proposal_id") != "p089-temp-inventory" or readback.get("gate") != "./scripts/test-gate.sh proposal-089-temp-inventory":
        fail(pfx, "operator-readback fixture metadata invalid")

    contracts_dir = root / "control-plane/contracts/temp-inventory"
    if not contracts_dir.is_dir():
        fail(pfx, f"Missing contracts evidence directory: {contracts_dir}")
    require_files(pfx, contracts_dir, (
        "graphql-sdl.fixture.graphql", "mcp-tool-request-schema.fixture.json", "mcp-result-schema.fixture.json",
        "run-report-inventory-schema.fixture.json", "release-receipt-inventory-schema.fixture.json",
        "enum-value-projection-matrix.fixture.json", "status-by-field-matrix.fixture.json",
        "datetime-nullability-parity.fixture.json", "byte-count-string-over-2gb.fixture.json",
    ), "contract fixture")

    require_file_terms(pfx, root, {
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
    })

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
    "p041-post-publish": check_p041_post_publish,
    "p043": check_p043,
    "p031": check_p031,
    "p072": check_p072,
    "p031-readiness": check_p031_readiness,
    "p051-scaffold": check_p051_scaffold,
    "p064": check_p064,
    "p076-runtime": check_p076_runtime,
    "p080": check_p080,
    "p081": check_p081,
    "p082": check_p082,
    "p084": check_p084,
    "p085": check_p085,
    "p087": check_p087,
    "p088": check_p088,
    "p089-temp-inventory": check_p089_temp_inventory,
    "p094": check_p094,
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
