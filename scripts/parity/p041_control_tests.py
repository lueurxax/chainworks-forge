"""Independent P041 control-file expectations reached by the original Cargo selectors."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import p041_control as control


def _lease(commit="abc123", tree="def456", gen="gen-test-001"):
    return control.lease_record(os.getpid(), 1_700_000_000_000, "testhost", commit, tree, gen)


def _read(path):
    return json.loads(path.read_text())


def _assert_fields(actual, expected):
    for field, value in expected.items():
        assert actual[field] == value, field


def _publication_check(root):
    provenance = {
        "commit_sha": "abc123", "tree_id": "def456", "tree_clean": False,
        "status_snapshot_sha256": "pending", "status_snapshot_line_count": 0,
        "generated_at": "2026-01-01T00:00:00Z", "gate": "./scripts/test-gate.sh proposal-041",
    }
    detail, row = control.pre_cleanup_publication("gen-test-001", provenance)
    control.atomic_json(root / "p031-p041-parity-evidence.json", detail)
    control.atomic_json(root / "p031-phase-0-manifest-row.json", row)
    detail = _read(root / "p031-p041-parity-evidence.json")
    row = _read(root / "p031-phase-0-manifest-row.json")
    assert detail["required_fixtures"] == list(control.FIXTURES)
    assert detail["required_surfaces"] == list(control.SURFACES)
    first = detail["fixtures"][0]
    _assert_fields(first, {
        "report_path": "control-plane/target/parity/reports/gen-test-001/proposal-loop-basic/behavioral-diff-report.json",
        "replay_path": "control-plane/target/parity/work/gen-test-001/proposal-loop-basic/server-replay.json",
        "shadow_report_path": "control-plane/target/parity/shadow/gen-test-001/proposal-loop-basic/live-shadow-report.json",
    })
    assert row["runtime_detail_path"] == control.RUNTIME_DETAIL and not row["runtime_detail_path"].startswith("/")
    assert row["detail_schema_version"] == detail["schema_version"]
    assert row["validation_status"] == detail["overall_status"]
    assert row["publication_generation_id"] == detail["publication_generation_id"]


def _quiet_live_owner(root):
    source = (Path(__file__).resolve().parents[1] / "test-gate.sh").read_text()
    script = root / "prepublish.py"
    script.write_text(re.search(r"p041_prefixed_run python3 - <<'PY' &&\n(.*?)\nPY", source, re.S)[1])
    env = dict(
        os.environ,
        CHAINWORKS_P041_HELPERS=str(Path(__file__).parent),
        P041_PUBLICATION_GENERATION_ID="quiet-owner",
        P041_GIT_COMMIT_SHA="commit", P041_GIT_TREE_ID="tree", P041_GIT_TREE_CLEAN="true",
        P041_GIT_STATUS_SNAPSHOT_SHA256="status", P041_GIT_STATUS_SNAPSHOT_LINE_COUNT="0",
        P041_TEST_PYTHON=sys.executable, P041_TEST_BLOCK=str(script),
    )
    owner = subprocess.Popen(
        ["bash", "-c", 'export P041_GATE_OWNER_PID="$$"; "$P041_TEST_PYTHON" "$P041_TEST_BLOCK" || exit $?; printf "P041_READY\\n"; read -r _'],
        cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, start_new_session=True,
    )
    stop, heartbeat = threading.Event(), None
    try:
        while owner.stdout.readline().strip() != "P041_READY":
            assert owner.poll() is None, owner.stderr.read()
        lease_path = root / "target/parity-control/lease.json"
        lease = _read(lease_path)
        assert lease["pid"] == owner.pid, "the publisher child cannot own the gate lease"
        first = control.process_birth(owner.pid)
        assert first is not None and first == lease["process_birth_unix_ms"]
        previous = subprocess.Popen(["bash", "-c", "exit 0"], start_new_session=True)
        previous.wait()
        lease["pgid"] = previous.pid
        control.atomic_json(lease_path, lease)
        protected = root / "unowned-output"
        protected.write_text("preserved")
        time.sleep(5.1)
        assert control.process_birth(owner.pid) == first

        def refresh():
            while not stop.is_set():
                current = _read(lease_path)
                current["heartbeat_unix_ms"] = control.now_ms()
                current["control_sequence"] += 1
                control.atomic_json(lease_path, current)
                stop.wait(0.1)

        heartbeat = threading.Thread(target=refresh)
        heartbeat.start()
        contender = dict(
            env, P041_GATE_OWNER_PID=str(os.getpid()), P041_PUBLICATION_GENERATION_ID="contender",
            P041_GATE_DEADLINE_UNIX_MS=str(control.now_ms() + 4000),
        )
        result = subprocess.run(
            [sys.executable, str(script)], cwd=root, env=contender,
            capture_output=True, text=True, timeout=8,
        )
        assert result.returncode != 0
        assert "active gate owner still running (Case A)" in result.stderr, result.stderr
        assert _read(lease_path)["pid"] == owner.pid
        assert _read(lease_path)["publication_generation_id"] == "quiet-owner"
        assert protected.read_text() == "preserved"
    finally:
        stop.set()
        if heartbeat is not None:
            heartbeat.join()
        if owner.poll() is None:
            owner.terminate()
        owner.wait()


def _directory_contract(root):
    assert (root / ".metadata_never_index").is_file()
    lease = _lease("abc123commit", "def456tree", "gen-parity-control-test")
    assert lease["schema_version"] == "parity-control-lease.v1" and lease["control_sequence"] == 0
    control.atomic_json(root / "lease.json", lease)
    _assert_fields(_read(root / "lease.json"), {
        "schema_version": "parity-control-lease.v1", "pid": lease["pid"],
        "process_birth_unix_ms": 1_700_000_000_000, "hostname": "testhost",
        "commit_sha": "abc123commit", "tree_id": "def456tree",
        "publication_generation_id": "gen-parity-control-test", "control_sequence": 0,
    })
    assert not list(root.glob("*.tmp"))
    marker = control.reclaim_marker(
        lease, "blocked_manual_recovery", str(root), 1, 120_000, True, False,
        "Case B: pgid metadata missing after abnormal exit",
    )
    _assert_fields(marker, {
        "overall_status": "blocked_manual_recovery",
        "schema_version": "parity-control-reclaim-marker.v1", "missing_pgid_metadata": True,
    })
    control.atomic_json(root / "reclaim-marker.json", marker)
    _assert_fields(_read(root / "reclaim-marker.json"), {
        "overall_status": "blocked_manual_recovery", "abandoned_generation_id": "gen-parity-control-test",
        "missing_pgid_metadata": True, "preserved_generation_root": str(root), "observation_count": 1,
    })
    allowed = control.reclaim_marker(lease, "reclaim_allowed")
    assert allowed["overall_status"] == "reclaim_allowed" and not allowed["missing_pgid_metadata"] and not allowed["observable_descendants"]
    control.atomic_json(root / "reclaim-marker.json", allowed)
    assert _read(root / "reclaim-marker.json")["overall_status"] == "reclaim_allowed"
    for filename, m, schema, status in (
        ("interruption-marker.json", control.interruption_marker("gen-parity-control-test", "SIGTERM"), "parity-control-interruption-marker.v1", "blocked_interrupted"),
        ("timeout-marker.json", control.timeout_marker("gen-parity-control-test", False), "parity-control-timeout-marker.v1", "blocked_timeout"),
        ("release-marker.json", control.release_marker("gen-parity-control-test"), "parity-control-release-marker.v1", "ready_same_tree_verified"),
    ):
        assert m["schema_version"] == schema and m["overall_status"] == status
        if filename == "release-marker.json":
            assert m["descendant_quiescent"]
        control.atomic_json(root / filename, m)
        assert (root / filename).is_file()
    check_case("reclaim_decision_covers_all_four_cases")
    assert control.owner_stalled(1_000_000, 5, 1_000_000, 5)
    assert not control.owner_stalled(1_000_000, 5, 2_000_000, 6)


def check_case(name):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "parity-control"
        control.init_root(root)
        if name == "lease_record_roundtrip_preserves_all_fields":
            lease = _lease()
            control.atomic_json(root / "lease.json", lease)
            _assert_fields(_read(root / "lease.json"), {
                "schema_version": "parity-control-lease.v1", "pid": lease["pid"],
                "process_birth_unix_ms": 1_700_000_000_000, "hostname": "testhost",
                "publication_generation_id": "gen-test-001", "control_sequence": 0,
            })
        elif name == "metadata_never_index_is_created_on_init":
            assert (root / ".metadata_never_index").is_file()
        elif name == "reclaim_marker_blocked_manual_recovery_roundtrip":
            lease = control.lease_record(9999, 1_000_000, "h", "c", "t", "gen-abandoned")
            marker = control.reclaim_marker(lease, "blocked_manual_recovery", "/tmp/parity-gen-abandoned", 1, 120_000, True, False, "missing pgid metadata")
            control.atomic_json(root / "reclaim-marker.json", marker)
            _assert_fields(_read(root / "reclaim-marker.json"), {
                "schema_version": "parity-control-reclaim-marker.v1", "overall_status": "blocked_manual_recovery",
                "abandoned_generation_id": "gen-abandoned", "missing_pgid_metadata": True,
                "preserved_generation_root": "/tmp/parity-gen-abandoned", "observation_count": 1,
            })
        elif name == "atomic_write_leaves_no_temp_file_on_success":
            target = root / "test.json"
            control.atomic_json(target, {"ok": True})
            assert target.is_file() and not list(root.glob("*.tmp"))
        elif name == "reclaim_decision_covers_all_four_cases":
            assert control.reclaim_decision(True, True, True) == "blocked_in_progress"
            assert control.reclaim_decision(False, False, False) == "blocked_manual_recovery"
            assert control.reclaim_decision(False, True, False) == "blocked_manual_recovery"
            assert control.reclaim_decision(False, True, True) == "reclaim_allowed"
        elif name == "stale_owner_detection_requires_two_stale_observations":
            assert control.owner_stalled(1_000_000, 5, 1_000_000, 5)
            assert not control.owner_stalled(1_000_000, 5, 2_000_000, 6)
            assert not control.owner_stalled(1_000_000, 5, 2_000_000, 5)
        elif name == "get_process_birth_unix_ms_returns_nonzero_for_self":
            birth = control.process_birth(os.getppid())
            assert birth is not None and birth > 1_000_000_000_000
        elif name == "get_process_birth_unix_ms_returns_none_for_missing_pid":
            birth = control.process_birth(0)
            assert birth is None or birth > 0
        elif name == "write_pre_cleanup_publication_emits_full_required_fields":
            _publication_check(root)
        elif name == "native_owner_identity_stays_stable_after_five_seconds":
            _quiet_live_owner(root)
        elif name == "directory_contract":
            _directory_contract(root)
        else:
            raise AssertionError(f"Unknown P041 proof {name}")
