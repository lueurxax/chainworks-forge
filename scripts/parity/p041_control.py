"""P041 durable control files and native process identity, shared by gate and proofs."""

import ctypes
import ctypes.util
import datetime
import json
import os
from pathlib import Path
import sys
import tempfile
import time

FIXTURES = (
    "proposal-loop-basic",
    "implementation-refine-review",
    "approval-pause-resume",
    "retry-recovery-flow",
    "cancelled-or-blocked-run",
    "terminal-report-evidence",
    "projection-readback-surface",
)
SURFACES = (
    "canonical_domain_state",
    "projections",
    "graphql_readback",
    "mcp_report_readback",
    "artifact_identity",
    "operator_summary",
)
RUNTIME_DETAIL = "control-plane/target/parity/publication/current/p031-p041-parity-evidence.json"
REFERENCE_DETAIL = "docs/reference/p031-p041-parity-evidence.json"


def now_ms():
    return time.time_ns() // 1_000_000


def init_root(path):
    path = Path(path)
    path.mkdir(parents=True, exist_ok=True)
    (path / ".metadata_never_index").touch(exist_ok=True)


def atomic_bytes(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            if sys.platform != "darwin" or not _fullfsync(handle.fileno()):
                os.fsync(handle.fileno())
        os.replace(temporary, path)
        try:
            directory = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        except OSError:
            pass
    finally:
        try:
            os.unlink(temporary)
        except OSError:
            pass


def _fullfsync(fd):
    try:
        libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
        return libc.fcntl(fd, 51) == 0
    except Exception:
        return False


def atomic_json(path, value):
    atomic_bytes(path, (json.dumps(value, indent=2) + "\n").encode())


class _ProcBsdInfo(ctypes.Structure):
    # Darwin's struct proc_bsdinfo, matching libc::proc_bsdinfo and libproc.h.
    _fields_ = (
        [
            (name, ctypes.c_uint32)
            for name in (
                "flags",
                "status",
                "xstatus",
                "pid",
                "ppid",
                "uid",
                "gid",
                "ruid",
                "rgid",
                "svuid",
                "svgid",
                "rfu_1",
            )
        ]
        + [("comm", ctypes.c_char * 16), ("name", ctypes.c_char * 32)]
        + [(name, ctypes.c_uint32) for name in ("nfiles", "pgid", "pjobc", "dev", "tpgid")]
        + [
            ("nice", ctypes.c_int32),
            ("start_sec", ctypes.c_uint64),
            ("start_usec", ctypes.c_uint64),
        ]
    )


def process_birth(pid):
    if sys.platform != "darwin":
        return None
    try:
        libc = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
        info = _ProcBsdInfo()
        size = ctypes.sizeof(info)
        if libc.proc_pidinfo(pid, 3, 0, ctypes.byref(info), size) < size:
            return None
        birth = min(info.start_sec * 1000 + info.start_usec // 1000, (1 << 64) - 1)
        return birth or None
    except Exception:
        return None


def reclaim_decision(alive, pgid_available, absent):
    if alive:
        return "blocked_in_progress"
    return "reclaim_allowed" if pgid_available and absent else "blocked_manual_recovery"


def owner_stalled(first_heartbeat, first_sequence, second_heartbeat, second_sequence):
    return first_heartbeat == second_heartbeat and first_sequence == second_sequence


def lease_record(pid, birth, hostname, commit, tree, generation):
    return {
        "schema_version": "parity-control-lease.v1",
        "pid": pid,
        "process_birth_unix_ms": birth,
        "pgid": 0,
        "hostname": hostname,
        "commit_sha": commit,
        "tree_id": tree,
        "heartbeat_unix_ms": now_ms(),
        "publication_generation_id": generation,
        "control_sequence": 0,
    }


def reclaim_marker(
    lease,
    status,
    preserved=None,
    observations=1,
    window=120_000,
    missing=False,
    descendants=False,
    diagnostic="PID gone, pgid metadata present, descendant absence proven.",
):
    return {
        "schema_version": "parity-control-reclaim-marker.v1",
        "overall_status": status,
        "abandoned_generation_id": lease["publication_generation_id"],
        "preserved_generation_root": preserved,
        "owner_pid": lease["pid"],
        "owner_process_birth_unix_ms": lease["process_birth_unix_ms"],
        "owner_pgid": lease["pgid"] if lease["pgid"] > 0 else None,
        "owner_hostname": lease["hostname"],
        "owner_last_heartbeat_unix_ms": lease["heartbeat_unix_ms"],
        "owner_last_control_sequence": lease["control_sequence"],
        "observation_count": observations,
        "freshness_window_ms": window,
        "missing_pgid_metadata": missing,
        "observable_descendants": descendants,
        "written_at_unix_ms": now_ms(),
        "diagnostic_message": diagnostic,
    }


def interruption_marker(generation, signal, pgid=None, absent=False):
    return {
        "schema_version": "parity-control-interruption-marker.v1",
        "overall_status": "blocked_interrupted",
        "generation_id": generation,
        "signal": signal,
        "descendant_pgid": pgid,
        "descendant_absent": absent,
        "written_at_unix_ms": now_ms(),
    }


def timeout_marker(generation, absent, fixture=None, surface=None, pgid=None):
    return {
        "schema_version": "parity-control-timeout-marker.v1",
        "overall_status": "blocked_timeout",
        "generation_id": generation,
        "active_fixture": fixture,
        "active_surface": surface,
        "descendant_pgid": pgid,
        "descendant_absent": absent,
        "written_at_unix_ms": now_ms(),
    }


def release_marker(generation):
    return {
        "schema_version": "parity-control-release-marker.v1",
        "overall_status": "ready_same_tree_verified",
        "generation_id": generation,
        "descendant_quiescent": True,
        "written_at_unix_ms": now_ms(),
    }


def pre_cleanup_publication(generation, provenance):
    detail = {
        "schema_version": "p031-p041-parity-evidence.v1",
        "overall_status": "blocked_in_progress",
        "publication_generation_id": generation,
        "publication_state": "revoked_for_rerun",
        "required_fixtures": list(FIXTURES),
        "required_surfaces": list(SURFACES),
        "fixtures": [
            dict(
                fixture_id=fid,
                report_path=f"control-plane/target/parity/reports/{generation}/{fid}/behavioral-diff-report.json",
                replay_path=f"control-plane/target/parity/work/{generation}/{fid}/server-replay.json",
                shadow_report_path=f"control-plane/target/parity/shadow/{generation}/{fid}/live-shadow-report.json",
                verdict="blocked_in_progress",
            )
            for fid in FIXTURES
        ],
        "blocking_reasons": ["rerun_in_progress"],
        "missing_evidence": [],
        "provenance": provenance,
    }
    row = {
        "schema_version": "p031-phase-0-runtime-manifest-row.v1",
        "id": "p041_parity_evidence",
        "runtime_detail_path": RUNTIME_DETAIL,
        "reference_detail_path": REFERENCE_DETAIL,
        "validation_status": "blocked_in_progress",
        "publication_state": "revoked_for_rerun",
        "publication_generation_id": generation,
        "detail_schema_version": "p031-p041-parity-evidence.v1",
        "provenance": provenance,
    }
    return detail, row


def _main():
    operation = sys.argv[1]
    arguments = json.load(sys.stdin)
    if operation == "atomic":
        atomic_bytes(os.fsdecode(bytes(arguments["path"])), bytes(arguments["bytes"]))
        value = None
    elif operation == "birth":
        value = process_birth(arguments)
    elif operation == "decision":
        value = reclaim_decision(*arguments)
    elif operation == "stalled":
        value = owner_stalled(*arguments)
    elif operation == "publication":
        path = Path(os.fsdecode(bytes(arguments.pop("path"))))
        generation = arguments.pop("generation")
        arguments["generated_at"] = datetime.datetime.now(datetime.timezone.utc).isoformat()
        arguments["gate"] = "./scripts/test-gate.sh proposal-041"
        detail, row = pre_cleanup_publication(generation, arguments)
        atomic_json(path / "p031-p041-parity-evidence.json", detail)
        atomic_json(path / "p031-phase-0-manifest-row.json", row)
        value = None
    elif operation == "test":
        from p041_control_tests import check_case

        check_case(arguments)
        value = None
    else:
        raise ValueError(f"Unknown control operation {operation!r}")
    print(json.dumps(value))


if __name__ == "__main__":
    _main()
