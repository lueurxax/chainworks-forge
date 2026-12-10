"""Counterbalanced approval calibration on private P061 runs with the original frozen plans."""

import argparse
import contextlib
import hashlib
import http.client
import json
import multiprocessing
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "native-cutover"))
from common import Client, Lab, digest_file, write


ARMS = (("api", False), ("files", False), ("api", True), ("files", True))
# A balanced Latin square. Each treatment also occurs first on two fresh daemons.
ORDERS = ((0, 1, 3, 2), (1, 2, 0, 3), (2, 3, 1, 0), (3, 0, 2, 1))
FIELDS = ("workflow_id", "workflow_family", "workflow_snapshot_json", "workflow_snapshot_hash",
          "catalog_snapshot_json", "catalog_snapshot_hash", "project_key", "risk_class", "stack")


def snooze_until(deadline):
    time.sleep(max(0, (deadline - time.monotonic_ns()) / 1e9))


def peer(channel, port, token):
    """Two separate Python processes, like native-cutover/peer.py. No operator credentials."""
    events = []

    class ObservedClient(Client):
        def rpc(self, method, params):
            started = time.monotonic_ns()
            value = super().rpc(method, params)
            events.append((method, started, time.monotonic_ns()))
            return value

    channel.send("ready")
    while True:
        message = channel.recv()
        if message is None:
            break
        deadline, discover = message
        snooze_until(deadline)
        events.clear()
        if discover:
            ObservedClient(port, token)
        channel.send(list(events))
    channel.close()


def seed(lab, case, plan):
    """Match native-cutover/load.py:operator_plans, using the registered mode-specific bytes."""
    rid = case["run"]
    with sqlite3.connect(lab.database, timeout=10) as conn:
        ws = Path(conn.execute("SELECT workspace_root FROM runs WHERE id=?", (rid,)).fetchone()[0])
        wf = ws / "examples/workflows/trial.yaml"
        cat = ws / "examples/agents/agents.yaml"
        wf.parent.mkdir(parents=True)
        cat.parent.mkdir(parents=True)
        wf.write_text(plan["workflow_yaml"])
        cat.write_text(plan["catalog_yaml"])
        shutil.copyfile(lab.matrix, cat.parent / "codex-model-variant-matrix.v1.json")
        meta = ws / ".chainworks/runs" / rid
        meta.mkdir(parents=True)
        conn.execute("UPDATE runs SET " + ",".join(n + "=?" for n in FIELDS) +
                     ",workflow_yaml_path=?,agent_catalog_yaml_path=?,artifact_root=?,chainworks_meta_root=? WHERE id=?",
                     [*(plan[n] for n in FIELDS), str(wf), str(cat), str(ws / ".chainworks"), str(meta), rid])
        conn.execute("UPDATE stage_executions SET stage_type='manual_gate',owner_agent='alpha',provider='codex' WHERE id=?",
                     (case["stage"],))


def measured_call(client, case):
    marks = {}
    headers = {}

    class Response(http.client.HTTPResponse):
        def read(self, *args, **kwargs):
            data = super().read(*args, **kwargs)
            marks["body_read"] = time.monotonic_ns()
            return data

    class Connection(http.client.HTTPConnection):
        response_class = Response

        def connect(self):
            marks["connect_start"] = time.monotonic_ns()
            super().connect()
            marks["connect_end"] = time.monotonic_ns()

        def request(self, *args, **kwargs):
            super().request(*args, **kwargs)
            marks["request_sent"] = time.monotonic_ns()

        def getresponse(self):
            response = super().getresponse()
            marks["headers_read"] = time.monotonic_ns()
            headers["http_request_id"] = response.getheader("x-request-id")
            return response

    # Keep the canonical client, serialization, TCP connection, reads and JSON decode.
    # Only the timing hooks are in this Python process. Peer processes run the real client.
    with patch.object(http.client, "HTTPConnection", Connection):
        before = time.monotonic_ns()
        wall = time.time_ns()
        after = time.monotonic_ns()
        marks["call_start"] = time.monotonic_ns()
        value = client.call(case["tool"], case["args"])
        marks["call_end"] = time.monotonic_ns()
    request_id = case["args"]["caller_request_id"]
    assert value["status"] == "accepted" and value["request_id"] == request_id
    return {"request_id": request_id, "run_id": case["run"], **headers, "mono_ns": marks,
            "wall_minus_mono_ns": wall - (before + after) // 2, "calibration_bracket_ns": after - before}


def run_instance(binary, plans, index, blocks, sql_trace):
    lab = Lab(binary)
    peers = []
    try:
        child_popen = subprocess.Popen

        def traced_popen(*args, **kwargs):
            kwargs["env"] = {**kwargs["env"], "RUST_LOG": kwargs["env"]["RUST_LOG"] + ",sqlx::query=debug"}
            return child_popen(*args, **kwargs)

        context = patch.object(subprocess, "Popen", traced_popen) if sql_trace else contextlib.nullcontext()
        with context:
            lab.start()
        schedule = [arm for block in range(blocks) for arm in ORDERS[(index + block) % 4]]
        pairs = lab.command_targets(len(schedule), "p99-calibration")
        cases = [pair["approve"] for pair in pairs]
        for case, arm in zip(cases, schedule):
            mode = ARMS[arm][0]
            seed(lab, case, plans[mode])
            assert lab.check_transport(case["run"], mode)["workflow_snapshot_hash"] == plans[mode]["workflow_snapshot_hash"]
        clients = [Client(lab.port, lab.token) for _ in cases]
        mp = multiprocessing.get_context("spawn")
        for _ in range(2):
            parent, child = mp.Pipe()
            process = mp.Process(target=peer, args=(child, lab.port, lab.token))
            process.start()
            child.close()
            peers.append((parent, process))
        for pipe, _ in peers:
            assert pipe.recv() == "ready"
        rows = []
        for ordinal, (case, client, arm) in enumerate(zip(cases, clients, schedule)):
            mode, discover = ARMS[arm]
            deadline = time.monotonic_ns() + 120_000_000
            for pipe, _ in peers:
                pipe.send((deadline, discover))
            snooze_until(deadline)
            row = measured_call(client, case)
            row.update(ordinal=ordinal, block=ordinal // 4, mode=mode, discover=discover,
                       scheduled_ns=deadline, peer_rpc_mono_ns=[pipe.recv() for pipe, _ in peers])
            rows.append(row)
        return {"index": index, "sql_trace": sql_trace, "private_fixture": lab.root.name, "rows": rows}
    finally:
        for pipe, process in peers:
            pipe.send(None)
            process.join(timeout=3)
            if process.is_alive():
                process.terminate()
                process.join()
            pipe.close()
        lab.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--instances", type=int, default=8)
    parser.add_argument("--blocks", type=int, default=4)
    args = parser.parse_args()
    plan_path = HERE / "p99-profile-seeds.json"
    result = {"binary_sha256": digest_file(args.binary), "seeds_sha256": hashlib.sha256(plan_path.read_bytes()).hexdigest(),
              "arms": ARMS, "orders": ORDERS, "instances": []}
    plans = json.loads(plan_path.read_text())
    for i in range(args.instances):
        trace = i % 4 in (1, 2)
        print(f"private instance {i + 1}/{args.instances}, SQL statement logging {trace}", flush=True)
        instance = run_instance(args.binary, plans, i, args.blocks, trace)
        result["instances"].append(instance)
        write(args.output, result)
    print("completed", sum(len(i["rows"]) for i in result["instances"]), "approval calibrations", flush=True)
