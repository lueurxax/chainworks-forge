"""ACP replay peer for a single stock workflow. Only the test supervisor reads its observations."""
import hashlib
import json
import os
import re
import sys
import time
import uuid
from pathlib import Path

ROOT = Path(os.environ["P117_ROUTE_ROOT"])
PLAN = json.loads((ROOT / "source-plan.json").read_bytes())


def send(packet):
    print(json.dumps({"jsonrpc": "2.0", **packet}), flush=True)


def prompt(req):
    blocks = req["params"]["prompt"]
    text = blocks[0]["text"]
    match = re.search(r"^Forge record binding: (.+)$", text, re.M)
    if not match:
        raise ValueError("stock invocation did not receive a Forge record binding")
    binding = json.loads(match[1])
    inputs = {}
    for block in blocks[1:]:
        try:
            record = json.loads(block.get("text", ""))["forge_workflow_input"]
        except (ValueError, KeyError):
            continue
        calculated = hashlib.sha256(record["content"].encode()).hexdigest()
        if calculated != record["sha256"]:
            raise ValueError("input bytes differ from the digest in the prompt")
        inputs[record["name"]] = {"generation": record["generation"], "sha256": calculated}
    stage, task = binding["stage_id"], binding["task_name"]
    replay = PLAN["stages"].get(stage, {})
    if stage == "state_4_proposal_reviewed":
        initial = inputs.get("proposal_current", {}).get("sha256") == PLAN["original_proposal"]
        replay = replay["initial" if initial else "later"]
    if stage == "state_5_proposal_refined" and (ROOT / "operator-retried").exists():
        replay = PLAN["after_retry"]
    outputs = {name: digest for name, digest in replay.items() if name in binding["outputs"]}
    payload = {}
    for name, digest in outputs.items():
        data = (ROOT / "payloads" / digest).read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError("source fixture changed")
        payload[name] = data.decode()
    paths = re.findall(r"^- `[^`]+`(?: companion)? -> `([^`]+)`", text, re.M)
    event = {"run_id": binding["run_id"], "stage": stage, "task": task, "execution": binding["agent_execution_id"],
             "stage_execution": binding["stage_execution_id"], "inputs": inputs,
             "outputs": outputs, "declared": binding["outputs"],
             "file_destinations": [p for p in paths if not p.startswith("chainworks:")]}
    if payload and stage != "state_1_idea_received":
        sys.path.insert(0, str(ROOT))
        from forge_fixture import Client
        token = json.loads((ROOT / "auth/principals.json").read_bytes())["principals"][0]["token"]
        connection = Client(json.loads((ROOT / "client-port.json").read_bytes()), token)
        try:
            event["staged"] = connection.call("workflow_outputs.submit", {
                "run_id": binding["run_id"], "stage_execution_id": binding["stage_execution_id"],
                "agent_execution_id": binding["agent_execution_id"], "expected_generation": binding["expected_generation"],
                "idempotency_key": "p117-stock-" + binding["agent_execution_id"], "outputs": payload})
        except RuntimeError as err:
            event["submit_error"] = str(err)[:500]
    elif payload:
        send({"method": "session/update", "params": {"sessionId": req["params"]["sessionId"],
              "update": {"sessionUpdate": "agent_message_chunk", "content": {
                  "type": "text", "text": json.dumps({"CHAINWORKS_OUTPUT": payload}, ensure_ascii=False)}}}})
    observation = ROOT / "fixture-events" / f'{time.time_ns()}-{uuid.uuid4()}.json'
    temporary = observation.with_suffix(".tmp")
    temporary.write_text(json.dumps(event))
    temporary.replace(observation)
    return {"stopReason": "end_turn", "sessionId": req["params"]["sessionId"]}


def main():
    if any(arg in ("--version", "-V", "version") for arg in sys.argv[1:]):
        print("1.0-p117-route")
        return
    for line in sys.stdin:
        req = json.loads(line)
        if "id" not in req:
            continue
        try:
            method = req.get("method")
            value = {}
            if method == "initialize":
                value = {"protocolVersion": 1, "agentCapabilities": {
                    "loadSession": True, "mcpCapabilities": {"http": True, "sse": True}}}
            elif method in ("session/new", "session/load", "session/resume"):
                value = {"sessionId": req.get("params", {}).get("sessionId") or str(uuid.uuid4())}
            elif method == "session/prompt":
                value = prompt(req)
            send({"id": req["id"], "result": value})
        except Exception as exc:
            send({"id": req["id"], "error": {"code": -32603, "message": str(exc)}})


if __name__ == "__main__":
    main()
