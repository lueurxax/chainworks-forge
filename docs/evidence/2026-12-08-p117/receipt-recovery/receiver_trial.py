"""Verify an accepted real Git push across two daemon kills and a lost operator response."""
import argparse
import datetime as dt
import hashlib
import json
import signal
import subprocess
import sys
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "native-cutover"
sys.path.insert(0, str(PRIOR))
from archive import discard_reply, safe_call
from common import digest_file, new_key, outcome, resources, version, wait_for, write
from release_suffix import END, FINAL, GATE, PROPOSAL, SOURCE, body, digest, run_arm, run_git, utc

CLEAR = "effects.clear_after_manual_verification"


def kill(lab):
    pid = lab.process.pid
    lab.process.kill()
    code = lab.process.wait(timeout=5)
    assert code == -signal.SIGKILL
    return {"pid": pid, "exit": code, "at": utc()}


def decision(eid, ref, commit):
    verification = {"schema_version": "side_effect_decision_v1", "decision": "manual_verified",
                    "effect_id": eid, "verified_ref": ref, "verified_commit": commit,
                    "operator_notes": "Verified exact ref and commit against the private Git receiver."}
    return {"effect_id": eid, "disposition_id": str(uuid.uuid4()), "idempotency_key": new_key(),
            "decision_json": json.dumps(verification, sort_keys=True)}


def exercise(lab, remote, row, approval):
    rid = row["run_id"]
    ref = "refs/heads/" + row["branch"]
    counts = remote / "accepted-ref-updates"
    hook_returned = remote / "returned-hook"
    release_hook = remote / "release-hook"
    with (remote / "hooks/post-receive").open("a") as hook:
        hook.write('n=0\nwhile [ ! -e release-hook ] && [ "$n" -lt 600 ]; do n=$((n+1)); sleep 0.1; done\n')
        hook.write('touch returned-hook\n')
    row["approval"] = {"at": utc(), "request": approval, "reply": lab.client.call("approvals.resolve", approval)}
    wait_for(lambda: counts.is_file() and counts.read_text().strip(), timeout=45, description="receiver commit")
    received = run_git(remote, "rev-parse", ref)
    assert not hook_returned.exists() and counts.read_text().split()[1:] == [received, ref]
    effect = lab.read("""SELECT id, stage_execution_id, agent_execution_id, status, lease_expires_at,
        external_write_attempted FROM side_effects WHERE run_id=? AND effect_kind='git_push'""", (rid,))
    assert len(effect) == 1 and effect[0]["status"] == "executing" and effect[0]["external_write_attempted"] == 1
    eid = effect[0]["id"]
    row.update(initial_effect=effect[0], received_commit=received, ref=ref)

    def published():
        return lab.read("""SELECT generation, name, sha256 FROM workflow_output_versions
            WHERE run_id=? AND name IN ('git_push_receipt','delivery_receipt') ORDER BY generation,name""", (rid,))

    def settlements():
        return lab.read("""SELECT id, settlement_source, applied_by, disposition_id
            FROM side_effect_settlements WHERE side_effect_id=?""", (eid,))

    def probe():
        return lab.client.call("effects.reconcile", {"effect_id": eid})

    def negative(label, assertion, expected_state=None):
        readback = probe()
        result = safe_call(lab.client, CLEAR, assertion)
        seen = {"readback": readback, "clear": result, "accepted": published(), "settlements": settlements()}
        row.setdefault("negative_controls", {})[label] = seen
        assert not seen["accepted"] and not seen["settlements"] and "error" in result, label
        if expected_state:
            assert readback["report_details"]["receiver_verification"]["status"] in expected_state, label
            assert "GIT_PUSH_RECONCILIATION_REQUIRED" in result["error"], label

    assert not published() and not settlements()
    try:
        if "receiver_verification" in probe()["report_details"]:
            negative("unexpired_live_executor", decision(eid, ref, received), {"verified"})
        row["kill_after_receive"] = kill(lab)
    finally:
        release_hook.touch()
    wait_for(hook_returned.exists, timeout=8, description="receiver hook exit")
    expiry = dt.datetime.fromisoformat(effect[0]["lease_expires_at"])
    wait_for(lambda: dt.datetime.now(dt.timezone.utc) > expiry, timeout=65, description="original release lease expiry")
    lab.start()
    row["restarted_pid"] = lab.process.pid
    row["approval_replay"] = lab.client.call("approvals.resolve", approval)
    row["stage_retry"] = safe_call(lab.client, "stages.retry", {
        "stage_execution_id": effect[0]["stage_execution_id"], "caller_request_id": str(uuid.uuid4())})
    row["readback_before_clear"] = probe()
    assert row["readback_before_clear"]["report_details"]["receipt"] is None
    request = decision(eid, ref, received)
    row["clear_request"] = request
    if "receiver_verification" not in row["readback_before_clear"]["report_details"]:
        row["original_clear"] = safe_call(lab.client, CLEAR, request)
        row["publications"] = published()
        row["settlements"] = settlements()
        row["receiver_updates"] = counts.read_text().splitlines()
        assert "error" in row["original_clear"] and not row["publications"] and not row["settlements"]
        raise RuntimeError("The correct receiver-verified decision returned an error; no Git receipt or settlement exists")
    negative("wrong_operator_sha", decision(eid, ref, row["base"]), {"verified"})

    run_git(remote, "update-ref", ref, row["base"], received)
    try:
        negative("receiver_advertises_base", decision(eid, ref, received), {"mismatch"})
        # P083 force takes a three-field disposition; the receiver-specific
        # ref and SHA belong to the separate manual verification contract.
        force = {"side_effect_id": eid, "caller_request_id": str(uuid.uuid4()),
                 "decision_json": json.dumps({"schema_version": "side_effect_decision_v1",
                    "decision": "manual_verified", "operator_notes": "Operator independently checked the remote."})}
        row["force_with_mismatched_ref"] = safe_call(lab.client, "side_effects.force_reconcile", force)
        assert "GIT_PUSH_RECONCILIATION_REQUIRED" in row["force_with_mismatched_ref"].get("error", ""), "force route missed native guard"
        row["force_journal"] = lab.read("""SELECT id,result_status,error FROM command_journal
            WHERE command_type='ForceReconcileSideEffect' AND payload_json LIKE ?""", ("%" + eid + "%",))
        assert len(row["force_journal"]) == 1 and row["force_journal"][0]["result_status"] == "failed"
        assert not settlements() and not published(), "force disposition consumed an unverified push"
    finally:
        run_git(remote, "update-ref", ref, received, row["base"])
    assert run_git(remote, "rev-parse", ref) == received

    # A second disposable receiver offers *identical* bytes and ref to catch endpoint redirection.
    mirror = lab.root / "other-receiver.git"
    worktree = Path(row["worktree"])
    run_git(lab.root, "clone", "--quiet", "--mirror", "--local", str(remote), str(mirror))
    assert run_git(mirror, "rev-parse", ref) == received
    run_git(worktree, "config", "--local", "remote.origin.pushurl", str(mirror))
    try:
        negative("same_commit_different_receiver", decision(eid, ref, received), {"mismatch", "unavailable"})
    finally:
        run_git(worktree, "config", "--local", "--unset", "remote.origin.pushurl")

    name = CLEAR if CLEAR in lab.client.known else CLEAR.replace(".", "_")
    row["clear_started"] = utc()
    row["lost_response"] = discard_reply(lab.client, name, request)
    assert row["lost_response"] == {"http_status": 200, "reply_bytes_consumed": 0}
    row["durable_before_second_kill"] = wait_for(lambda: published() and settlements(),
                                                  timeout=20, description="durable receipt and settlement")
    row["kill_after_clear"] = kill(lab)
    lab.start()
    row["second_restart_pid"] = lab.process.pid
    row["replayed_clear"] = lab.client.call(CLEAR, request)
    altered = {**request, "decision_json": decision(eid, ref, row["base"])["decision_json"]}
    row["conflicting_key_replay"] = safe_call(lab.client, CLEAR, altered)
    assert "IDEMPOTENCY_CONFLICT" in row["conflicting_key_replay"].get("error", "")
    row["same_disposition_new_key"] = lab.client.call(CLEAR, {**request, "idempotency_key": new_key()})
    row["after_replay"] = probe()
    assert row["after_replay"]["readback_source"] == "verified_workflow_receipt"
    receipt = row["after_replay"]["report_details"]["receipt"]
    issued = resources(lab.client, receipt["resource"])
    receipt_bytes = json.loads(issued["content"])
    row.update(receipt=receipt, receipt_content=receipt_bytes)
    assert receipt["effect_id"] == eid and receipt["agent_execution_id"] == effect[0]["agent_execution_id"]
    assert receipt["stage_execution_id"] == effect[0]["stage_execution_id"]
    assert receipt["generation"] == issued["generation"] and receipt["sha256"] == digest(issued["content"]) == issued["sha256"]
    assert receipt_bytes["status"] == "success" and receipt_bytes["branch"] == row["branch"]
    assert receipt_bytes["commit_sha"] == received and receipt_bytes["remote"] == "origin"
    wait_for(lambda: lab.client.call("runs.get", {"run_id": rid})["status"] == "completed",
             timeout=110, interval=.25, description="recovered state 12 completion")
    row["outcome"] = outcome(lab, rid)
    row["settlements"] = settlements()
    row["publications"] = published()
    row["effects"] = lab.read("SELECT id,effect_kind,status FROM side_effects WHERE run_id=? ORDER BY created_at", (rid,))
    row["decisions"] = lab.read("SELECT id,stage_id,decision FROM approvals WHERE run_id=? ORDER BY requested_at", (rid,))
    row["receiver_updates"] = counts.read_text().splitlines()
    events = (json.loads(line) for line in (lab.root / "git-trace.jsonl").read_text().splitlines())
    row["git_push_invocations"] = [ev["argv"] for ev in events if ev.get("event") == "start" and ev["argv"][1:2] == ["push"]]
    raw = subprocess.check_output(["git", "-C", str(remote), "cat-file", "commit", received])
    row["receiver_parent"] = run_git(remote, "rev-parse", received + "^")
    row["receiver_tree"] = run_git(remote, "rev-parse", received + "^{tree}")
    delivery = version(lab.client, rid, "latest", "delivery_receipt")
    delivered = json.loads(delivery["content"])
    row["delivery_receipt"] = {"generation": delivery["generation"], "sha256": delivery["sha256"], "data": delivered}
    finalizers = [ev for ev in lab.log_events() if ev["task"] == "finalize_run_and_produce_receipts"]
    row["finalizers"] = finalizers
    observed = version(lab.client, rid, "latest", "git_push_receipt")
    row["checks"] = {
        "one_receiver_update_and_push": len(row["receiver_updates"]) == len(row["git_push_invocations"]) == 1,
        "same_receiver_commit": hashlib.sha1(f"commit {len(raw)}\0".encode() + raw).hexdigest() == received
            == run_git(remote, "rev-parse", ref) == delivered["release_result"]["commit_sha"],
        "approved_release_binding": [d["id"] for d in row["decisions"] if d["stage_id"] == GATE and d["decision"] == "granted"]
            == [approval["approval_id"]] and delivered["base_revision"] == row["base"] == row["receiver_parent"]
            and delivered["run_id"] == rid and delivered["worktree_root"] == row["worktree"] and delivered["release_result"]["succeeded"],
        "unique_operator_settlement": len(row["settlements"]) == 1 and row["settlements"][0]["disposition_id"] == request["disposition_id"],
        "pinned_generation_and_bytes_survive_redelivery": observed["generation"] == receipt["generation"]
            and observed["sha256"] == receipt["sha256"] and observed["content"] == issued["content"]
            and row["replayed_clear"]["receipt"] == row["same_disposition_new_key"]["receipt"] == receipt,
        "single_git_and_delivery_receipts": sorted(v["name"] for v in published()) == ["delivery_receipt", "git_push_receipt"],
        "receipt_timed_at_verification": dt.datetime.fromisoformat(row["clear_started"])
            <= dt.datetime.fromisoformat(receipt_bytes["timestamp"]) <= dt.datetime.fromisoformat(row["kill_after_clear"]["at"]),
        "one_reconciled_push_and_one_of_each_other_effect": sorted((e["effect_kind"], e["status"]) for e in row["effects"])
            == sorted([("git_push", "reconciled"), ("git_commit", "settled"),
                       ("build_archive", "settled"), ("connect_upload", "settled")]),
        "one_finalizer_reads_approved_proposal_and_both_receipts": len(finalizers) == 1
            and finalizers[0]["inputs"]["approved_proposal"]["sha256"] == digest(PROPOSAL)
            and finalizers[0]["inputs"]["git_push_receipt"] == {"generation": receipt["generation"], "sha256": receipt["sha256"]}
            and finalizers[0]["inputs"]["delivery_receipt"] == {"generation": delivery["generation"], "sha256": delivery["sha256"]},
        "terminal_report": row["outcome"]["state"] == END and row["outcome"]["status"] == "completed"
            and version(lab.client, rid, "latest", "run_report")["content"] == body(FINAL["run_report"]),
        "no_reconciliation_report_files": not list(lab.root.rglob("reconciliation-report.json")),
    }
    assert all(row["checks"].values()), row["checks"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error("output already exists")
    result = {"binary_sha256": digest_file(args.binary), "workflow_sha256": digest_file(SOURCE),
              "scenario_sha256": digest_file(Path(__file__)), "started_at": utc()}
    try:
        run_arm(args.binary.resolve(), "api", result, True, exercise)
    except Exception as error:
        result["error"] = f"{type(error).__name__}: {error}"
    result["finished_at"] = utc()
    write(args.out, result)
    if "error" in result:
        raise SystemExit(result["error"])
