#!/usr/bin/env python3
"""Provider-side ACP fixture. Never invokes a model or a tool from the prompt."""
import hashlib
import json
import os
import re
import sys
import time
import uuid
from pathlib import Path

root = Path(__file__).resolve().parent


def send(message):
    print(json.dumps(message), flush=True)


def record(event):
    with (root / "provider-events.jsonl").open("a") as out:
        out.write(json.dumps(event, sort_keys=True) + "\n")


def prompt_result(params, session_id):
    prompt = "\n".join(p.get("text", "") for p in params.get("prompt", []) if isinstance(p, dict))
    stage_match = re.search(r"- Stage id: `([^`]+)`", prompt)
    stage = stage_match[1] if stage_match else "unknown"
    run_match = re.search(r"- Run id: `([^`]+)`", prompt)
    run_id = run_match[1] if run_match else "unknown"
    outputs = dict(re.findall(r"^- `([^`]+)`(?: companion)? -> `([^`]+)`", prompt, re.M))
    policy_path = root / "policy.json"
    config = json.loads(policy_path.read_text())
    # Stage-1 normalization may race the client's runs.start response.
    # Identify the case from the isolated workspace embedded in the task.
    case = next((name for name in config if f"/{name}/" in prompt), None)
    if not case:
        case = next((name for name, cfg in config.items() if cfg.get("run_id") == run_id), None)
    cfg = config.get(case, {})
    event = {"session": session_id, "run": run_id, "stage": stage, "case": case,
             "prompt_sha256": hashlib.sha256(prompt.encode()).hexdigest(),
             "declared": list(outputs), "outputs": {}, "fixture_sources": {}}
    invocation = re.search(r"- Stage execution id: `([^`]+)`", prompt)
    event["stage_execution_id"] = invocation[1] if invocation else None
    (root / f"private-prompt-{run_id}-{stage}.txt").write_text(prompt)
    contents = root / "responses" / cfg.get("archive_case", "p070-r14")
    previous_path=root/"provider-events.jsonl"
    if cfg.get("one_archived_review_pass") and stage == "state_4_proposal_reviewed" and previous_path.exists():
        prior=[json.loads(line) for line in previous_path.read_text().splitlines()]
        if any(e["run"]==run_id and e["stage"]==stage and e.get("stage_execution_id")!=event["stage_execution_id"] for e in prior):
            event["unavailable"]="No next review of the revised replay candidate is present in the archive."
            record(event)
            return {"stopReason":"end_turn","sessionId":session_id}
    mappings = {"idea_brief": "idea.md", "run_state": "run-state.json",
                "proposal_current": "proposal.md", "proposal_revision_summary": "revision-summary.json",
                "proposal_feedback_coverage": "feedback-coverage.json"}
    for name, raw_path in outputs.items():
        target = Path(raw_path)
        if not target.is_absolute() or not target.resolve().is_relative_to((root / "workspaces").resolve()):
            raise ValueError(f"fixture output escapes temporary workspace for {name}")
        if not cfg or cfg["mode"] == "api" or (cfg["mode"] == "missing" and name == "idea_brief"):
            continue
        if cfg.get("verified_status") and stage == "state_5_proposal_refined" and name in mappings:
            response_file=contents/("verified-"+name)
            if not response_file.is_file():
                continue
            payload=response_file.read_bytes()
            event["fixture_sources"][name]="trials/p070-r14/verified_status"
        elif cfg.get("one_archived_review_pass") and name == "orchestrator_summary" and stage == "state_4_proposal_reviewed":
            payload = (contents / "summary.json").read_bytes()
            event["fixture_sources"][name] = "archived aggregate summary.json"
        elif cfg.get("one_archived_review_pass") and name == "proposal_revision_summary" and stage == "state_2_proposal_drafted":
            digest=hashlib.sha256((contents/"proposal.md").read_bytes()).hexdigest()
            payload=f"Initial archived draft SHA-256 {digest}\n".encode()
            event["fixture_sources"][name] = "initial draft checksum receipt"
        elif name == "orchestrator_summary":
            payload = b"Archived idea submitted to the isolated replay.\n"
        elif name == "proposal_current" and "refin" in stage:
            payload = (contents / "proposal-final.md").read_bytes()
        elif name.startswith("proposal_review_") and name != "proposal_review_summary":
            suffix = name.removeprefix("proposal_review_").replace("_", "-")
            selected = contents / ("selected-" + suffix + ".json")
            if not selected.is_file():
                candidates = {"architect": "apple-architect", "product-owner":"observability-rollout"}
                alternate = contents / ("selected-" + candidates.get(suffix, "") + ".json")
                if not alternate.is_file():
                    continue
                example = json.loads(alternate.read_bytes())
                example["agent_id"] = "proposal_reviewer_" + suffix.replace("-","_")
                example["role"] = suffix
                payload = json.dumps(example,ensure_ascii=False).encode()
                event["fixture_sources"][name] = alternate.name + " (fixture role and agent rebound)"
            else:
                payload = selected.read_bytes()
        elif name in ("proposal_review_summary", "score_lift_backlog", "review_corpus_bundle_v2", "proposal_fact_digest"):
            archive_name = {"proposal_review_summary":"summary.json", "score_lift_backlog":"score-lift-backlog.json",
                            "review_corpus_bundle_v2":"review-corpus-bundle.v2.json", "proposal_fact_digest":"fact-digest.json"}
            payload = (contents / archive_name[name]).read_bytes()
        elif name in mappings and (contents / mappings[name]).is_file():
            payload = (contents / mappings[name]).read_bytes()
        elif (contents / ("retained-" + name)).is_file():
            payload = (contents / ("retained-" + name)).read_bytes()
            event["fixture_sources"][name] = "retained final historical file"
        elif name == "witness":
            payload = b"confirmed\n"
        else:
            continue
        if name == "proposal_feedback_coverage":
            if cfg["mode"] == "pause":
                continue
            if cfg["mode"] == "invalid":
                payload = b'{"source_review_pass_id":"wrong-pass","items":[]}\n'
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(payload)
        event["outputs"][name] = hashlib.sha256(payload).hexdigest()
    record(event)
    if cfg.get("mode") == "pause":
        # Controller stops its own daemon after observing two writes and before the ACP reply.
        with (root / "interrupted-provider.json").open("w") as marker:
            json.dump({"pid":os.getpid(),"run":run_id,"stage":stage,"outputs":event["outputs"]},marker)
        for _ in range(120):
            if (root / "release-interrupted-provider").exists():
                break
            time.sleep(0.25)
        sys.exit(0)
    return {"stopReason": "end_turn", "sessionId": session_id}


if len(sys.argv) > 1 and sys.argv[1] in ("--version", "-V", "version"):
    print("0.0.1-p117-archive-fixture")
    sys.exit(0)
session_id = str(uuid.uuid4())
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    if "id" not in request:
        continue
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True,
                  "mcpCapabilities": {"http": True, "sse": True}},
                  "agentInfo": {"name": "p117-archive-fixture", "version": "1"}}
    elif method in ("session/new", "session/load", "session/resume"):
        session_id = request.get("params", {}).get("sessionId", session_id)
        result = {"sessionId": session_id}
    elif method == "session/prompt":
        result = prompt_result(request["params"], session_id)
    else:
        result = {}
    send({"jsonrpc": "2.0", "id": request["id"], "result": result})
