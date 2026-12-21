"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
from collections import Counter
import hashlib
import http.client
import json
from pathlib import Path
import subprocess
from types import ModuleType

LOOPBACK = "127.0.0.1"

CONFIG = "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG"

STARTUP_SECONDS = 30

GATE_SECONDS = 40

HTTP_TIMEOUT = 15

GRACE_SECONDS = 3

ATTEMPT_SECONDS = 20

POLL_SECONDS = 0.02

STARTUP_ERRORS = {
    "offline": "session_store_unavailable",
    "missing": "session_store_configuration_required",
    "malformed": "session_store_configuration_invalid",
}

def _require(condition: bool, reason: str) -> None:
    if not condition:
        raise RuntimeError(reason)

def _hash(value: object) -> str:
    """Keep row bodies, provider identifiers and session details out of receipts."""
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()

def _inspect(gate: ModuleType, container: str, owner: str, running: bool) -> dict:
    """Address only the exact container bound to this invocation's fresh ownership label."""
    data = json.loads(gate.docker("inspect", "--type", "container", container))[0]
    _require(data["Id"] == container and data["Config"]["Image"] == gate.IMAGE
             and data["Config"]["Labels"][gate.ATTESTATION["LABEL"]] == owner
             and data["State"]["Running"] is running, "unexpected container state or owner")
    return data

def _ready(gate: ModuleType, container: str, owner: str, load: ModuleType) -> int:
    """Check TCP readiness, including after Docker republishes an ephemeral host port."""
    _inspect(gate, container, owner, running=True)
    address, port = gate.docker("port", container, "5432/tcp").rsplit(":", 1)
    _require(address == LOOPBACK and 0 < int(port) < 65536, "nonlocal PostgreSQL endpoint")
    load.wait_for(lambda: subprocess.run(
        ["docker", "exec", container, "pg_isready", "-h", LOOPBACK, "-U", "postgres", "-d", "review_storage"],
        capture_output=True, timeout=GRACE_SECONDS).returncode == 0,
        timeout=STARTUP_SECONDS, description="private PostgreSQL TCP readiness")
    return int(port)

def _drain(gate: ModuleType, owner: str, output: Path, volumes: set[str]) -> None:
    """The restartable fixture omits --rm. Remove its anonymous image volumes on the verified drain."""
    def _docker(command: list, **kwargs: object) -> str:
        if command[:3] == ["docker", "rm", "--force"]:
            command = [*command[:3], "--volumes", *command[3:]]
        return subprocess.check_output(command, **kwargs)

    gate.ATTESTATION["drain_containers"](output, owner, docker=_docker)
    if volumes:
        current = gate.docker("volume", "ls", "-q").splitlines()
        _require(volumes.isdisjoint(current), "owned PostgreSQL volume remains")

def _digests(snapshot: dict) -> dict:
    """Hash sorted row digests so physical row order and duplicate cardinality are unambiguous."""
    return {key: {"count": len(rows), "sha256": _hash(sorted(map(_hash, rows)))} for key, rows in snapshot.items()}

def _graphql(lab: object, field: str, argument: str, value: str, columns: str) -> list:
    """Query the normal operator API and reject partial pages or redacted errors."""
    query = f"query($id:ID!) {{ {field}({argument}:$id) {{ nodes {{ {columns} }} pageInfo {{ hasNextPage }} }} }}"
    connection = http.client.HTTPConnection(LOOPBACK, lab.port, timeout=HTTP_TIMEOUT)
    try:
        connection.request("POST", "/graphql", json.dumps({"query": query, "variables": {"id": value}}),
                           {"Content-Type": "application/json", "Authorization": "Bearer " + lab.token})
        response = connection.getresponse()
        payload = json.loads(response.read())
        _require(response.status == 200 and not payload.get("errors"), f"{field} unavailable")
        page = payload["data"][field]
        _require(page["pageInfo"]["hasNextPage"] is False, f"incomplete {field} page")
        return page["nodes"]
    finally:
        connection.close()

def _public(lab: object, run: str, snapshot: dict) -> dict:
    """Compare every public identity and selected runtime facts for the completed live run against PostgreSQL."""
    lineages = _graphql(lab, "sessionLineages", "runId", run, "id runId agentId activeGenerationId generationCount")
    ids = {row["id"] for row in lineages}
    generations, events = [], []
    for lineage in sorted(ids):
        generations.extend(_graphql(lab, "sessionGenerations", "lineageId", lineage,
                                    "id lineageId generation hasProviderSession turnCount runtimeProvider"))
        events.extend(_graphql(lab, "sessionEvents", "lineageId", lineage, "id lineageId generationId"))
    counts = Counter(row["lineage_id"] for row in snapshot["session_generations"])
    expected = {
        "lineages": [{"id": row["id"], "runId": run, "agentId": row["agent_id"],
                      "activeGenerationId": row["active_generation_id"], "generationCount": counts[row["id"]]}
                     for row in snapshot["session_lineages"] if row["run_id"] == run],
        "generations": [{"id": row["id"], "lineageId": row["lineage_id"], "generation": row["generation"],
                         "hasProviderSession": row["provider_session_id"] is not None, "turnCount": row["turn_count"],
                         "runtimeProvider": row["runtime_provider"]}
                        for row in snapshot["session_generations"] if row["lineage_id"] in ids],
        "events": [{"id": row["id"], "lineageId": row["lineage_id"], "generationId": row["generation_id"]}
                   for row in snapshot["session_events"] if row["lineage_id"] in ids],
    }
    observed = {"lineages": lineages, "generations": generations, "events": events}
    providers = {row["provider_session_id"] for row in snapshot["provider_sessions"] if row["run_id"] == run}
    _require(all(observed.values()) and any(row["lineage_id"] in ids and row["turn_count"] > 0
             and row["provider_session_id"] in providers for row in snapshot["session_generations"]),
             "no completed provider session")
    _require(_digests(observed) == _digests(expected), "operator session readback differs from PostgreSQL")
    return _digests(observed)

def _release_counts(lab: object, run: str) -> dict:
    """Check durable observations and the independent private relay after stopping the original process."""
    scopes = lab.read("SELECT 1 FROM execution_source_scopes WHERE run_id=? AND observed_at IS NOT NULL", (run,))
    outputs = lab.read("SELECT 1 FROM workflow_output_submissions WHERE run_id=?", (run,))
    events = sum(event["run_id"] == run for event in lab.log_events())
    return {"observed_scope_count": len(scopes), "peer_events": events, "staged_outputs": len(outputs)}

def _review(lab: object, load: ModuleType, setup: dict) -> dict:
    """Recheck the original mandatory list and all fifteen authorized source versions through MCP."""
    samples = []
    load.observe_mandatory_list(lab, setup, samples)
    return {"items": samples[0]["item_count"], "list_sha256": samples[0]["identity_sha256"],
            "sources": load.verify_seed_sources(lab, setup)}
