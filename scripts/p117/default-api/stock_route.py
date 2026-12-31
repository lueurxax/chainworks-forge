"""Replay the shipped preset and catalog on one historical pass in a private Forge instance."""
import argparse
import json
import re
import shlex
import subprocess
import sys
import time
import uuid
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "history/native-cutover"
sys.path.insert(0, str(PRIOR))
from archive import CASES, OUTPUTS, approvals, discard_reply, get_body, pack, read_latest, run_files, select_fast_p070_r4
from common import Lab, REPO, digest_file, outcome, read, sha, wait_for, write
from p117_evidence import rollout_fixture
from review_storage_fixture import approval_request

PRESET = REPO / "examples/workflows/full-mvp-live.yaml"
CATALOG = REPO / "examples/agents/agents.yaml"
FIRST, DRAFT, GATE, REVIEW, REFINE = (
    "state_1_idea_received", "state_2_proposal_drafted", "state_3_initial_proposal_approval",
    "state_4_proposal_reviewed", "state_5_proposal_refined")
DECOMPOSE = "state_5a_proposal_decomposition_reviewed"
PROVISION = "state_7_implementation_started"
QUALITY = "state_9_implementation_reviewed"
END = "state_12_workflow_complete"


def fixture(lab, case, archives, catalog):
    source = pack(lab, archives, PRIOR / "retained-scopes")
    data = source[case]
    original, candidate = data["inputs"], data["outputs"]
    corrected = data.get("verified_outputs", candidate)
    if case == "p070-r4":
        select_fast_p070_r4(lab, archives, source)
        corrected = data["outputs"]
    original_root = REPO / ".chainworks/runs" / data["historical_run_id"]
    local = {}
    mapping = {}
    for name, template in catalog["artifacts"].items():
        relative = template.removeprefix("${CHAINWORKS_META_ROOT:-.chainworks}/")
        path = original_root / relative
        if path.is_file():
            mapping[name] = relative
    for path in (original_root / "reviews/proposal").glob("*.json"):
        name = "proposal_review_" + path.stem.replace("-", "_")
        if name in data["reviews"]:
            mapping[name] = path.relative_to(original_root).as_posix()
    def historical(names):
        chosen = {}
        for name in names:
            if name in mapping:
                relative = mapping[name]
                chosen[name] = lab.put((original_root / relative).read_bytes())
                local[relative] = chosen[name]
        return chosen
    first_review = {**original, **data["reviews"], "reviewer_scope_plan": data["retained_reviewer_scope_plan"],
                    "orchestrator_summary": original["proposal_review_summary"], "run_state": data["historical_run_state"]}
    later_review = historical(first_review.keys())
    later_review["orchestrator_summary"] = later_review["proposal_review_summary"]
    later_review["run_state"] = data["historical_run_state"]
    stages = {
        FIRST: {"idea_brief": original["idea_brief"], "orchestrator_summary": lab.put(b"Archive replay.\n"),
                "run_state": data["historical_run_state"]},
        DRAFT: {"proposal_current": original["proposal_current"],
                "proposal_revision_summary": lab.put(b"Initial archive revision.\n")},
        REVIEW: {"initial": first_review, "later": later_review}, REFINE: candidate,
        DECOMPOSE: historical(["proposal_decomposition_plan"]),
        PROVISION: historical(["implementation_plan", "implementation_backlog", "run_state", "implementation_progress",
                               "implementation_self_assessment", "changed_files_manifest", "tests_result"]),
        QUALITY: historical(["security_report", "docs_report", "docs_delta", "audit_report", "prepush_review_report",
                             "implementation_review_summary", "orchestrator_summary", "run_state"]),
    }
    plan = {"original_proposal": original["proposal_current"], "after_retry": corrected, "stages": stages}
    write(lab.root / "source-plan.json", plan)
    return data, local, plan


def guarded_daemon(lab, catalog):
    # Apply before exec, including after restarts, throughout this private process tree.
    prefix = "${CHAINWORKS_META_ROOT:-.chainworks}/"
    suffixes = sorted({v[len(prefix):] for v in catalog["artifacts"].values() if v.startswith(prefix)})
    if not suffixes or any(".." in Path(p).parts for p in suffixes):
        raise ValueError("unexpected catalog path")
    profile = lab.root / "declared-outputs.sb"
    groups = sorted({s.split("/")[0] for s in suffixes})
    rules = []
    params = []
    for i, group in enumerate(groups):
        paths = [re.escape(s) for s in suffixes if s.split("/")[0] == group]
        expression = "^" + re.escape(str(lab.root.resolve())) + "/(.*/)?(" + "|".join(paths) + ")$"
        key = f"DEST_{i}"
        params.extend(["-D", key + "=" + expression])
        rules.append(f'(regex (param "{key}"))')
    profile.write_text("(version 1)\n(allow default)\n(deny file-read* file-write* " +
                       " ".join(rules) + " (with send-signal SIGKILL))\n")
    probe = lab.root / "guard-control/context/idea.md"
    probe.parent.mkdir(parents=True)
    probe.write_text("observer control")
    guard = ["/usr/bin/sandbox-exec", *params, "-f", str(profile)]
    check = subprocess.run([*guard, "/bin/cat", probe],
                           capture_output=True)
    if check.returncode != -9:
        raise RuntimeError(f"guard failed calibration ({check.returncode}): {check.stderr[:500]!r}")
    inherited = subprocess.run([*guard, sys.executable, "-c",
        "import subprocess,sys; sys.exit(subprocess.run(['/bin/cat',sys.argv[1]]).returncode != -9)", probe],
        capture_output=True)
    if inherited.returncode:
        raise RuntimeError("child read of a declared destination escaped the guard")
    missing = lab.root / "guard-control/proposals/current/proposal.md"
    missing.parent.mkdir(parents=True)
    absent = subprocess.run([*guard, "/usr/bin/stat", "-f", "%z", missing], capture_output=True)
    create = subprocess.run([*guard, "/usr/bin/touch", missing], capture_output=True)
    if create.returncode != -9 or missing.exists():
        raise RuntimeError(f"write guard failed calibration: {create.returncode}")
    wrapper = lab.root / "stock-daemon"
    wrapper.write_text("#!/bin/sh\nexec " + shlex.join([*guard, str(lab.binary)]) + ' "$@"\n')
    wrapper.chmod(0o700)
    lab.binary = wrapper
    return {"guarded_legacy_suffixes": suffixes, "calibration_cat_exit": check.returncode,
            "child_read_killed": True, "create_exit": create.returncode, "stat_of_missing_exit": absent.returncode,
            "scope": "all daemon descendants under the private root, known catalog destination suffixes",
            "limitations": "no kernel-wide event log; missing-name stat, arbitrary other names and escaped paths unverified"}


def retry_evidence(lab, ws, case):
    expected = read(PRIOR.parent / "native/native-results.json")["full_control_verified_retry"]["attached_fixture_sha256"]
    if case.startswith("p106"):
        expected = {p: d for p, d in expected.items() if not p.endswith("missing-operator-decision-fields.json")}
    for relative, digest in expected.items():
        assert relative.startswith("docs/evidence/rollout-contract/") and ".." not in Path(relative).parts
        body = rollout_fixture(relative).read_bytes()
        assert sha(body) == digest
        dest = ws / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(body)
    return expected


def main(args):
    lab = Lab(args.binary.resolve())
    catalog = yaml.safe_load(CATALOG.read_bytes())
    data, later, plan = fixture(lab, args.case, args.archives, catalog)
    row = {"case": args.case, "historical_run": data["historical_run_id"], "historical_pass": data["historical_review_pass_id"],
           "binary_sha256": digest_file(args.binary), "preset_sha256": digest_file(PRESET),
           "catalog_sha256": digest_file(CATALOG), "additional_later_historical_files_sha256": later,
           "idea_input_sha256": data["inputs"]["idea_brief"], "expected_repair_outputs": plan["after_retry"],
           "route": [], "approvals": {}, "attempts": [],
           "strict_full_filesystem_observation": False, "private_root": str(lab.root)}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    rid = None
    try:
        row["observer"] = guarded_daemon(lab, catalog)
        launcher = lab.root / "private-release-enabled"
        launcher.write_text("#!/bin/sh\nunset CHAINWORKS_XCODE_BROKER_DISABLED\n"
                            "export CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED=true\nexec " +
                            shlex.quote(str(lab.binary)) + ' "$@"\n')
        launcher.chmod(0o700)
        lab.binary = launcher
        lab.provider.write_text("#!/bin/sh\nexport P117_ROUTE_ROOT=" + shlex.quote(str(lab.root)) + "\nexec " +
                                shlex.join([sys.executable, "-B", str(HERE / "route_peer.py")]) + ' "$@"\n')
        lab.start()
        original_call = lab.client.call
        def exact_preset(name, arguments):
            if name == "runs.start":
                path = Path(arguments["workflow_yaml_path"])
                path.write_bytes(PRESET.read_bytes())
                assert digest_file(path) == row["preset_sha256"]
                assert digest_file(Path(arguments["agent_catalog_yaml_path"])) == row["catalog_sha256"]
            return original_call(name, arguments)
        lab.client.call = exact_preset
        response, ws = lab.spawn(args.case, yaml.safe_load(PRESET.read_bytes()), CATALOG.read_text(), {"mode": "api"},
                                 get_body(lab, data["inputs"]["idea_brief"]).decode(), delivery=True)
        rid = response.get("id")
        if not rid:
            raise RuntimeError(f"runs.start preflight: {str(response)[:800]}")
        row["run_id"] = rid
        row["frozen"] = lab.check_transport(rid, "api")
        remote = lab.root / "receiver.git"
        subprocess.run(["git", "init", "-q", "--bare", remote], check=True)
        subprocess.run(["git", "remote", "add", "origin", remote], cwd=ws, check=True)
        with (ws / ".git/info/exclude").open("a") as out:
            out.write("\n/.chainworks/\n")
        deadline = time.monotonic() + args.timeout
        approval_seen = set()
        while time.monotonic() < deadline:
            run = lab.client.call("runs.get", {"run_id": rid})
            state, status = run["current_state"], run["status"]
            if not row["route"] or [state, status] != row["route"][-1]:
                row["route"].append([state, status])
                write(args.out, row)
                print(args.case, state, status, flush=True)
            if status in ("completed", "failed", "cancelled"):
                break
            if status == "blocked":
                latest = lab.read("SELECT id,attempt_number,status FROM stage_executions WHERE run_id=? AND stage_id=? ORDER BY attempt_number DESC LIMIT 1", (rid, state))[0]
                if state == REFINE and row["attempts"] and (row["attempts"][-1]["stage"]["id"] == latest["id"]
                                                           or latest["status"] not in ("failed", "blocked")):
                    time.sleep(.2)
                    continue
                if state != REFINE or row["attempts"]:
                    row["stop"] = "stock workflow blocked"
                    break
                req = {"stage_execution_id": latest["id"], "caller_request_id": str(uuid.uuid4())}
                attached = retry_evidence(lab, ws, args.case)
                (lab.root / "operator-retried").touch()
                row["attempts"].append({"stage": latest, "request": req, "project_evidence": attached,
                                        "reply": lab.client.call("stages.retry", req)})
                time.sleep(.2)
            if state == REFINE and any(x[0] == DECOMPOSE for x in row["route"]):
                row["stop"] = "source decomposition returned to refinement; no subsequent historical repair in this pass"
                break
            if status == "waiting_approval":
                pending = [a for a in approvals(lab, rid) if a.get("subject_id") not in approval_seen]
                if pending:
                    aid = pending[0]["subject_id"]
                    approval_seen.add(aid)
                    req = approval_request(lab.client, aid, "approve")
                    proof = row["approvals"][state] = {"request": req}
                    if state == GATE:
                        name = "approvals.resolve" if "approvals.resolve" in lab.client.known else "approvals_resolve"
                        proof["first"] = discard_reply(lab.client, name, req)
                        def committed():
                            rows = lab.read("SELECT id,result_status FROM command_journal WHERE run_id=? AND request_id=?",
                                            (rid, req["caller_request_id"]))
                            if len(rows) == 1 and rows[0]["result_status"] == "completed":
                                return rows[0]
                        proof["committed_before_kill"] = wait_for(committed, timeout=10, description="durable approval")
                        old = lab.process.pid
                        lab.stop(crash=True)
                        proof["stopped"] = {"pid": old, "exit": lab.process.returncode}
                        lab.start()
                        proof["restart_pid"] = lab.process.pid
                        proof["frozen_after_restart"] = lab.check_transport(rid, "api")
                        assert proof["frozen_after_restart"]["workflow_snapshot_hash"] == row["frozen"]["workflow_snapshot_hash"]
                    proof["reply"] = lab.client.call("approvals.resolve", req)
            time.sleep(.18)
        else:
            row["stop"] = "observation deadline"
        row["outcome"] = outcome(lab, rid)
        row["records"] = read_latest(lab, rid, ["idea_brief", *OUTPUTS, "proposal_decomposition_plan",
                                               "approved_proposal", "git_push_receipt", "connect_upload_receipt", "delivery_receipt"])
        row["effects"] = lab.client.call("effects.list", {"run_id": rid}).get("effects", [])
        row["validation"] = lab.read("SELECT failure_class,failure_summary FROM validation_failure_records WHERE run_id=?", (rid,))
        row["work_errors"] = lab.read("SELECT kind,last_error FROM work_items WHERE run_id=? AND status='failed'", (rid,))
        row["files_in_run_root"] = run_files(lab, rid, args.case)
        row["peer_events"] = lab.log_events()
        row["operator_journal"] = [dict(request=op["request"]["caller_request_id"],
            rows=lab.read("SELECT result_status,command_type FROM command_journal WHERE run_id=? AND request_id=?",
                          (rid, op["request"]["caller_request_id"]))) for op in [*row["approvals"].values(), *row["attempts"]]]
        row["completed_stock_route"] = row["outcome"]["state"] == END and row["outcome"]["status"] == "completed"
        row["approval_replay_once"] = GATE in row["approvals"] and all(
            len(op["rows"]) == 1 for op in row["operator_journal"])
        row["file_handoff_in_peer_prompts"] = any(event["file_destinations"] for event in row["peer_events"])
    except Exception as exc:
        row["error"] = repr(exc)
        if lab.process:
            row["daemon_exit_before_managed_stop"] = lab.process.poll()
        if rid:
            row["peer_events_at_error"] = lab.log_events()
            row["files_in_run_root_at_error"] = run_files(lab, rid, args.case)
        raise
    finally:
        write(args.out, row)
        lab.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "archives", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--case", required=True, choices=CASES)
    parser.add_argument("--timeout", type=int, default=540)
    main(parser.parse_args())
