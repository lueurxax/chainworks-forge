"""Replay operator and complete candidate recordings independently of claimed verdicts."""
from collections import Counter
import hashlib
import math
import json
from pathlib import Path
import re
import runpy
import subprocess
import zlib
import uuid


SQLITE = "sqlite_execution_dependency"
INCOMPLETE = "execution_trace_incomplete"
MISSING = "native_behavioral_proof_missing"
# Only loss of SQLite observation coverage is advisory. Keep this list narrow:
# an unknown error, changed bytes, a different image, or a missing independent
# launch/peer witness must never be treated as a dropped kernel event.
COVERAGE_GAPS = frozenset(json.loads(Path(__file__).with_name("review-storage-coverage-gaps.json").read_text()))
audit = runpy.run_path(str(Path(__file__).with_name("review-storage-execution-trace-audit.py")))
collect_audit = audit["collect_audit"]
observer = audit["observer"]
V6 = "review_storage_gate_receipt_v6"
ACCEPTED_ITEMS = 12
EXACT_SOURCES = 15
ANSI = re.compile(rb"\x1b\[[0-9;]*m")
LOCK = re.compile(
    rb'^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z +DEBUG +db::pool: sqlite physical write lock '
    rb'db_operation="([a-zA-Z0-9_.:-]+)" physical_wait_ms=\d+ busy_retries=\d+$'
)


def assess(directory: Path, receipt: dict) -> dict:
    """Assess only the bound operator run. Missing or inconsistent evidence remains a hold."""
    root = Path(directory)
    native = False
    result = {
        "schema_version": "review_storage_execution_boundary_v6",
        "passed": False,
        "hold_reasons": [],
        "evidence_errors": [],
        "trace_complete": False,
        "trace_gaps": ["library_calls_including_memory", "filesystem_access", "startup_through_shutdown",
                       "negative_probe_coverage"],
        "operator_verified": False,
        "evidence_sha256": {},
    }
    try:
        _require(root.is_dir() and not root.is_symlink() and not (root / "operator").is_symlink(),
                 "invalid_gate_directory")
        hashes = result["evidence_sha256"]
        build = _read(root, "build-receipt.json", hashes)
        candidate = root / "control-plane"
        _require(candidate.is_file() and not candidate.is_symlink() and candidate.stat().st_size > 0,
                 "invalid_candidate")
        digest = hashlib.sha256()
        with candidate.open("rb") as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        hashes["control-plane"] = digest.hexdigest()
        _require(receipt["schema_version"] == V6
                 and build["schema_version"] == "review_storage_build_identity_v1"
                 and Path(receipt["evidence_directory"]).resolve() == root.resolve()
                 and Path(build["binary"]).resolve() == candidate.resolve()
                 and _sha(receipt["source_sha256"]) and build["source_sha256"] == receipt["source_sha256"]
                 and digest.hexdigest() == build["binary_sha256"] == receipt["binary_sha256"],
                 "gate_identity_mismatch")
        result.update(source_sha256=receipt["source_sha256"], binary_sha256=digest.hexdigest())
        operator = _read(root, "operator/operator-check.json", hashes)
        native = operator["schema_version"] == "review_storage_operator_check_v2"
        _require(native
                 and operator["binary_sha256"] == digest.hexdigest(), "operator_identity_mismatch")
        try:
            report = _paired_restore(operator)
            result.update(operator_verified=True, operator=report)
        finally:
            operations = _locks(root, hashes)
            result["sqlite_physical_locks"] = dict(sorted(operations.items()))
            result["sqlite_physical_lock_count"] = sum(operations.values())
    except (OSError, KeyError, TypeError, ValueError, RecursionError, RuntimeError) as error:
        result["evidence_error"] = str(error) if isinstance(error, _InvalidEvidence) else "invalid_or_missing_input"
    if "evidence_error" in result:
        result["evidence_errors"].append(result["evidence_error"])
    if result.get("sqlite_physical_lock_count", 0) > 0:
        result["hold_reasons"].insert(0, SQLITE)
    if receipt.get("schema_version") == V6 and result.get("binary_sha256") == receipt.get("binary_sha256"):
        result["trace_gaps"] = []
        if not native or not result["operator_verified"] or "evidence_error" in result:
            result["evidence_errors"].append("operator_route_incomplete")
        try:
            rules = runpy.run_path(str(Path(__file__).with_name("review-storage-v6.py")))
            _require(receipt["declaration_sha256"] == observer["digest"](observer["DECLARATION"]) == rules["DECLARATION"]
                     and receipt["revision"] == rules["REVISION"], "declaration_mismatch")
            linkage = _read(root, "execution-audit.json", hashes).get("candidate", {})
            if any(row["sqlite_dylib"] or row["sqlite_api_names"] for row in linkage.get("slices", [])):
                if SQLITE not in result["hold_reasons"]:
                    result["hold_reasons"].append(SQLITE)
            for gap in _audit_gaps(root, receipt, hashes):
                _record_issue(result, gap)
            control = _read(root, "execution-audit.json", hashes)["negative_control"]
            _replay(root, result, receipt, "denial-control", control)
        except (OSError, KeyError, TypeError, ValueError, AttributeError) as error:
            result["evidence_errors"].append(str(error) if isinstance(error, _InvalidEvidence)
                                              else "unverified_denial_control")
        _replay(root, result, receipt, "operator")
    return _verdict(result)


def _record_issue(result, gap, prefix=""):
    key = "trace_gaps" if gap in COVERAGE_GAPS else "evidence_errors"
    result[key].append(prefix + gap)


def _replay(root, result, receipt, label, control=None):
    records = result.setdefault("observations", {})
    try:
        row = observer["inspect"](root, receipt, label, result["evidence_sha256"], control=control)
        if any(record["launch"] == row["launch"] for record in records.values()):
            result["evidence_errors"].append(label + ":reused_launch")
        records[label] = row
        if row["attempts"] and SQLITE not in result["hold_reasons"]:
            result["hold_reasons"].append(SQLITE)
        for gap in row["gaps"]:
            _record_issue(result, gap, label + ":")
    except (OSError, KeyError, TypeError, ValueError, AttributeError, EOFError, IndexError,
            RecursionError, RuntimeError, subprocess.SubprocessError, zlib.error):
        result["evidence_errors"].append(label + ":unverified_stream")


def _verdict(result):
    holds = [SQLITE] if SQLITE in result["hold_reasons"] else []
    if result["evidence_errors"] or not result["operator_verified"]:
        holds.append(MISSING)
    complete = not result["trace_gaps"] and MISSING not in holds
    result.update(trace_complete=complete, passed=not holds, hold_reasons=holds,
                  diagnostics=[] if complete else [INCOMPLETE])
    return result


def verified_boundary(proof, *, final):
    """Check a freshly replayed v6 verdict. Never infer absence of calls from missing coverage."""
    schema = "review_storage_execution_boundary_" + ("final_" if final else "") + "v6"
    gaps = proof.get("trace_gaps")
    records = proof.get("observations")
    if not isinstance(gaps, list) or not isinstance(records, dict):
        return False
    expected = {"operator", "denial-control"}
    if final:
        expected.update(("installation", "identity-initial", "identity-final", "outage", "packaged-initial"))
        if "packaged-final" in records:
            expected.add("packaged-final")
        else:
            expected.update(("packaged-negative", "packaged-credential"))
        expected.update(f"{tier}-{window}-p" for tier in (10, 1) for window in range(1, 11))
    return (proof.get("schema_version") == schema and proof.get("passed") is True
            and proof.get("operator_verified") is True and "evidence_error" not in proof
            and proof.get("hold_reasons") == [] and proof.get("evidence_errors") == []
            and proof.get("sqlite_physical_lock_count") == 0
            and set(records) == expected
            and all(isinstance(row, dict) and row.get("attempts") == 0 for row in records.values())
            and all(isinstance(g, str) and g.rsplit(":", 1)[-1] in COVERAGE_GAPS for g in gaps)
            and proof.get("trace_complete") is (not gaps)
            and proof.get("diagnostics") == ([INCOMPLETE] if gaps else []))


class _InvalidEvidence(ValueError):
    """Stable reason codes avoid copying raw evidence into diagnostics."""


def _require(condition, code: str) -> None:
    if not condition:
        raise _InvalidEvidence(code)


def _sha(value) -> bool:
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value) is not None


def _count(value) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def _read(root: Path, name: str, hashes: dict) -> dict:
    path = root / name
    _require(path.is_file() and not path.is_symlink(), "missing_receipt")
    raw = path.read_bytes()
    hashes[name] = hashlib.sha256(raw).hexdigest()
    return json.loads(raw)


def _point(value, owner):
    _require(set(value) == {"owner","seal","current"} and value["owner"] == owner
             and set(value["seal"]) == {"sha256","length","position"}
             and _count(value["seal"]["length"]) and _count(value["seal"]["position"])
             and _sha(value["seal"]["sha256"])
             and set(value["current"]) == {"execution_sha256"}
             and _sha(value["current"]["execution_sha256"]), "invalid_archive_receipt")
    return value["seal"]


def _cold_restore(data):
    instance = data["setup"]["store_instance"]
    owner = str(uuid.UUID(data["store_id"]))
    source = uuid.UUID(instance["original_database_id"])
    target = uuid.UUID(instance["database_id"])
    _require(source.int and target.int and source != target and uuid.UUID(owner).int
             and data["cold_target_empty"] is True, "cold_target_reused")
    for key in ("cold_recovery_seconds", "repair_seconds"):
        value = data[key]
        _require(type(value) in (float,int) and 0 < value <= 120 and math.isfinite(value), "recovery_rto")
    seed = _point(data["cold_point"],owner)
    recovered = _point(data["archive_verified_frontier"],owner)
    confirmed = _point(data["confirmed_frontier"],owner)
    _require(seed["sha256"] == instance["accepted_snapshot_sha256"]
             and (confirmed["position"] > recovered["position"]
                  or data["archive_verified_frontier"] == data["confirmed_frontier"]),
             "archive_receipt_changed")
    return {"store_id":owner,"origin":str(source),"target":str(target),
            "restored_seal":seed["sha256"],"verified_seal":confirmed["sha256"],
            "cold_recovery_seconds":data["cold_recovery_seconds"],"repair_seconds":data["repair_seconds"]}


def _paired_restore(data: dict) -> dict:
    """Link the operator's measured local rows to its public list and recovered source identities."""
    _require(all(data[key] is True for key in ("passed", "auto_archive_verified", "process_restart_verified",
                                              "public_restore_verified")), "unverified_recovery")
    setup, backup = data["setup"], data["backup"]
    before = data["sources_before"]
    _require(setup["origin"] == "completed_native_review_context_fixture_v1"
             and setup["accepted_item_count"] == data["graphql_item_count"] == ACCEPTED_ITEMS
             and _sha(setup["accepted_identity_sha256"]) and _sha(setup["manifest_sha256"])
             and before == data["sources_after"] and before["count"] == EXACT_SOURCES
             and _sha(before["observed_sha256"]) and before["observed_sha256"] == before["expected_sha256"],
             "mandatory_readback_mismatch")
    # Count committed acceptances joined to locations or decisions
    # for the live run before removing the corresponding PostgreSQL candidates.
    rows = data["archive_target_count"]
    removed = data["physical_loss_candidate_count"]
    _require(_count(rows) and _count(removed) and _count(backup["frontier"])
             and removed <= rows <= backup["frontier"] and _sha(backup["manifest_hash"]),
             "invalid_archive_measurements")
    result = {"run_id": str(uuid.UUID(str(setup["run_id"]))), "backup_id": str(uuid.UUID(str(backup["backup_id"]))),
            "manifest_hash": backup["manifest_hash"], "postgres_archive_target_rows": rows,
            "removed_candidates": removed, "accepted_items": setup["accepted_item_count"],
            "verified_sources": before["count"], "source_digest": before["observed_sha256"]}
    result["cold_restore"] = _cold_restore(data)
    _require("postgres_archive_event_ids" in data,"missing_postgres_archive_events")
    events = data["postgres_archive_event_ids"]
    _require(isinstance(events, list) and len(events) == rows
             and all(_count(event) and event <= backup["frontier"] for event in events)
             and all(a < b for a, b in zip(events, events[1:])), "invalid_postgres_archive_events")
    result["postgres_archive_event_count"] = len(events)
    return result


def _locks(root: Path, hashes: dict) -> Counter:
    """Count only complete pool events, without retaining any other part of the daemon log."""
    name = "operator/daemon.log"
    path = root / name
    _require(path.is_file() and not path.is_symlink(), "missing_daemon_log")
    digest, counts = hashlib.sha256(), Counter()
    with path.open("rb") as stream:
        for line in stream:
            digest.update(line)
            match = LOCK.fullmatch(ANSI.sub(b"", line.rstrip(b"\r\n")))
            if match:
                counts[match[1].decode("ascii")] += 1
    hashes[name] = digest.hexdigest()
    return counts


def _audit_gaps(root, receipt, hashes):
    report = _read(root, "execution-audit.json", hashes)
    _require(report["schema_version"] == audit["SCHEMA"]
             and report["source_sha256"] == receipt["source_sha256"]
             and report["binary_sha256"] == receipt["binary_sha256"], "audit_identity_mismatch")
    gaps = []
    if report.get("product_signature") is not True:
        gaps.append("unverified_product_signature")
    if "error" in report:
        gaps.append("native_artifact_or_probe_unavailable")
    slices = report.get("candidate", {}).get("slices")
    if not isinstance(slices, list) or not slices:
        gaps.append("missing_macho_slices")
    else:
        if any(row.get("has_symbols") is not True for row in slices):
            gaps.append("unavailable_symbol_table")
        if any(row["sqlite_dylib"] or row["sqlite_api_names"] for row in slices):
            gaps.append("sqlite_linkage_requires_call_coverage")
    probe = report.get("negative_control", {})
    expected_probe = audit["digest"](audit["PROBE"])
    if not (probe.get("source_sha256") == expected_probe
            and _sha(probe.get("binary_sha256")) and probe["binary_sha256"] != receipt["binary_sha256"]
            and probe.get("exercised") == list(audit["CONTROL"])
            and probe.get("witness_gap_rejected") is True
            and probe.get("kind") == "denial_only_no_engine_v1"
            and probe.get("linkage", {}).get("slices")
            and all(not row["sqlite_dylib"] and set(row["sqlite_api_names"]) == {"open","open_v2","exec"}
                    for row in probe["linkage"]["slices"])):
        gaps.append("missing_native_negative_control")
    external = probe.get("external_observer", {})
    if ("external_error" in probe or external.get("injected_gap_rejected") is not True
            or external.get("file_observations") != ["direct_lookup", "failed_connection_lookup",
                                                      "post_crash_open", "worker_open", "worker_write"]):
        gaps.append("unverified_external_file_and_process_control")
    return gaps


def _check_matrix(root, lane, receipt, hashes):
    """Check scheduled windows against the gate's owner readback. This is not a trace."""
    folder = root / lane
    _require(folder.is_dir() and not folder.is_symlink(), "missing_matrix")
    registration = _read(root, f"{lane}/registration.json", hashes)
    comparison = _read(root, f"{lane}/comparison.json", hashes)
    owners = _read(root, f"{lane}-owners.json", hashes)
    rules = runpy.run_path(str(Path(__file__).with_name("review-storage-v6.py")))
    expected = rules["schedule"](lane)
    _require(receipt["schema_version"] == V6 and registration == rules["registration"](root,lane)
             and comparison["registration_sha256"] == hashes[f"{lane}/registration.json"]
             and comparison["reference_sha256"] == receipt["reference_sha256"] == rules["REFERENCE_SHA256"]
             and registration["binary_sha256"] == receipt["binary_sha256"], "native_registration_mismatch")
    rules["READER"]["verify"](folder, owners)
    _require([r["directory"] for r in comparison["windows"]] == expected and set(owners["windows"]) == set(expected)
             and owners["verified_publications"] == owners["verified_direct_settlements"] == 4400,
             "incomplete_matrix")
    for name, saved in zip(expected,comparison["windows"]):
        _require(not (folder / name).is_symlink(), "invalid_matrix_directory")
        path = f"{lane}/{name}/window.json"
        window = _read(root,path,hashes)
        _require(window["backend"] == saved["backend"] == "postgresql_v1"
                 and saved["window_sha256"] == hashes[path] == owners["windows"][name]["window_sha256"],
                 "native_window_mismatch")
    return {"windows":len(expected), "verified_publications":owners["verified_publications"]}


def verify_outage(root, receipt, cold, hashes):
    report = _read(root, "outage/recovery.json", hashes)
    _require(report["schema_version"] == "postgresql_execution_outage_v1"
             and report["passed"] is True and report["cleanup_verified"] is True
             and report["source_sha256"] == receipt["source_sha256"]
             and report["binary_sha256"] == receipt["binary_sha256"]
             and _sha(report["manifest_sha256"])
             and report["manifest_sha256"] == receipt["accepted_manifest_sha256"]
             and report["store_id"] == cold["store_id"] and report["seed_seal"] == cold["restored_seal"]
             and report["budget_ms"] == 120000, "outage_binding_mismatch")
    _point(report["confirmed_frontier"], cold["store_id"])
    offline, pending = report["offline"], report["pending"]
    timings = {}
    seen = set()
    for name, lane in (("offline", offline), ("pending", pending)):
        rows, command = lane["before"], lane["command"]
        _require(rows == lane["restored"] and {"session_stores","execution_frontiers","run_progress",
                 "work_items","work_item_completions","publication_guards","publication_settlements",
                 "review_storage_search_snapshots","review_storage_search_continuations",
                 "principal_release_admissions"} <= rows.keys()
                 and rows["session_stores"]["count"] == rows["execution_frontiers"]["count"] == 1
                 and all(_sha(item["sha256"]) and type(item["count"]) is int and item["count"] >= 0
                         for item in rows.values()), "restored_authority_changed")
        _require(_count(lane["original_pid"]) and _count(lane["restarted_pid"])
                 and lane["original_pid"] != lane["restarted_pid"]
                 and _sha(lane["acknowledgement_sha256"]) and lane["replayed"] is True
                 and lane["observed"] == {"observed_scope_count": 1, "peer_events": 3, "staged_outputs": 1}
                 and _sha(command["control_sha256"]) and command["reviewer_admissions"],
                 "outage_dispatch_mismatch")
        for key in ("run_id", "request_id", "journal_id", "approval_id", "advance_work_item_id", "receipt_id"):
            value = command[key]
            _require(isinstance(value, str) and value and (key, value) not in seen, "reused_recovery_identity")
            seen.add((key, value))
        elapsed = lane["recovery_ms"]
        _require(type(elapsed) in (float, int) and math.isfinite(elapsed)
                 and 0 < elapsed <= report["budget_ms"], "outage_rto")
        timings[name] = elapsed
    refusals = offline["startup_denials"]
    _require(offline["challenge"]["error"] == "storage_unavailable"
             and _sha(offline["challenge"]["reply_sha256"]) and _sha(offline["search_refusal_sha256"])
             and _sha(offline["search"]["cursor_sha256"]) and _sha(offline["search"]["pages_sha256"])
             and uuid.UUID(offline["fresh_run"]).int and ("run_id", offline["fresh_run"]) not in seen
             and [(r["case"],r["tag"]) for r in refusals] == [
                     ("offline","session_store_unavailable"), ("missing","session_store_configuration_required"),
                     ("malformed","session_store_configuration_invalid")]
             and all(r["exit_code"] == 1 and _sha(r["log_sha256"]) and _count(r["log_bytes"])
                     for r in refusals), "offline_denial_incomplete")
    work, command = pending["work"], pending["command"]
    _require(pending["trigger_removed_before_restart"] is True and _sha(work["command_sha256"])
             and _sha(work["row_sha256"]) and _count(work["queue_rowid"])
             and work["id"] == command["advance_work_item_id"]
             and all(work[k] == command[k] for k in ("run_id","request_id","journal_id")),
             "pending_identity_changed")
    return timings


def assess_final(directory: Path, receipt: dict) -> dict:
    """Recheck the retained candidate after collection, including interrupted matrices.

    Preserve the earlier operator-only receipt for offline replay. These extra
    checks can add gaps, but a control or registration cannot prove observation
    of a production launch, a clean restore or an uninstrumented descendant.
    """
    root = Path(directory)
    result = assess(root, receipt)
    result["schema_version"] = "review_storage_execution_boundary_final_v6"
    hashes, gaps = result["evidence_sha256"], result["evidence_errors"]
    result["matrices"] = {}
    if "postgres_archive_event_count" not in result.get("operator", {}):
        gaps.append("unverified_postgres_archive_targets")
    native = "cold_restore" in result.get("operator", {})
    if not native:
        gaps.append("incomplete_operator_recording")
    if result.get("binary_sha256") != receipt.get("binary_sha256") or not _sha(result.get("binary_sha256")):
        gaps.append("unverified_artifact_identity")
        return _verdict(result)
    try:
        result["matrices"]["load"] = _check_matrix(root, "load", receipt, hashes)
    except (OSError, KeyError, TypeError, ValueError, RecursionError, RuntimeError, AttributeError) as error:
        reason = str(error) if isinstance(error, _InvalidEvidence) else "invalid_or_missing_input"
        gaps.append(f"load:{reason}")
    if not native:
        gaps.append("cold_restore_without_sqlite")
    if native:
        try:
            result["outage_ms"] = verify_outage(root, receipt, result["operator"]["cold_restore"], hashes)
        except (OSError, KeyError, TypeError, ValueError, RecursionError, RuntimeError, AttributeError) as error:
            reason = str(error) if isinstance(error, _InvalidEvidence) else "invalid_or_missing_input"
            gaps.append("outage:" + reason)
    if "outage_ms" not in result:
        gaps.append("postgres_outage_and_restart")
    if receipt.get("schema_version") == V6:
        try:
            rules = runpy.run_path(str(Path(__file__).with_name("review-storage-v6.py")))
            replayed = _read(root,"matrix-replay.json",hashes)
            _require(hashes["matrix-replay.json"] == receipt["matrices_sha256"]
                     and rules["verify_matrices"](root,receipt) == replayed, "matrix_replay_mismatch")
        except (OSError, KeyError, TypeError, ValueError, RuntimeError, IndexError, AssertionError, AttributeError):
            gaps.append("matrix_replay_unverified")
        try:
            operator = _read(root, "execution-boundary.json", {})
            if operator != assess(root, receipt):
                gaps.append("operator_capture_changed")
        except (OSError, ValueError, TypeError):
            gaps.append("missing_operator_assessment")
        if receipt.get("credential_mode") == "isolated-fixture":
            package = ["packaged-negative", "packaged-initial", "packaged-credential"]
        elif receipt.get("credential_mode") == "provisioned-read-only":
            package = ["packaged-initial", "packaged-final"]
        else:
            package = []
            gaps.append("unknown_packaged_launch")
        for label in ["identity-initial","installation", "outage", *package, "identity-final"]:
            _replay(root, result, receipt, label)
        for tier in (10, 1):
            for pair in range(1, 11):
                _replay(root, result, receipt, f"{tier}-{pair}-p")
    else:
        gaps.extend(["packaged_startup_and_descendants", "placement_workload_execution"])
    return _verdict(result)
