"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
import socket
from types import ModuleType
from . import approval, proof, require, session

def _stop_store(gate: ModuleType, container: str, owner: str, port: int) -> None:
    """Verify ownership before a physical stop, then independently check the endpoint."""
    session._inspect(gate, container, owner, running=True)
    gate.docker("stop", "--time", str(session.GRACE_SECONDS), container)
    session._inspect(gate, container, owner, running=False)
    with socket.socket() as check:
        check.settimeout(session.GRACE_SECONDS)
        require(check.connect_ex((session.LOOPBACK, port)) != 0, "PostgreSQL port still open")

def _effect(lab: object, container: str, state: dict, snapshot: dict, run: str, request: dict) -> dict:
    """Verify a completed grant and the unique provider receipt using local, PostgreSQL and peer observations."""
    proof._prove_live(snapshot, run)
    require([row["run_status"] for row in snapshot["run_progress"] if row["run_id"] == run] == ["completed"],
            "retried run did not finish")
    local = approval.local_control(lab, run, request)
    journal = proof._journal(lab, run, request)
    stage, = local["stage"]
    versions = approval.versions(container, state["binding"]["store_id"], request, stage["id"])
    command = approval.committed(snapshot, local, journal, request, versions)
    approval.check_release(lab, snapshot, state, command)
    command["reviewer_admissions"] = approval.source_release(snapshot, run, local["admissions"])
    return command
