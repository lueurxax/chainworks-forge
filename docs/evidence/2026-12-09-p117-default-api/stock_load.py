"""Time real approval and refinement retry commands in ten concurrent stock runs on one SQLite."""
import argparse
import concurrent.futures
import json
import math
import threading
import time
import uuid
from pathlib import Path

import yaml
from stock_route import CASES, CATALOG, GATE, PRESET, PRIOR, REFINE
from archive import OUTPUTS, canonical, pack, read_latest, select_fast_p070_r4
from common import Client, Lab, REPO, digest_file, read, wait_for, write


def main(args):
    if args.after:
        deadline = time.monotonic() + 7200
        while not args.after.is_file():
            if time.monotonic() >= deadline:
                raise TimeoutError("functional runs did not finish")
            time.sleep(2)
    baseline = read(PRIOR.parent / "receipt-recovery/candidate-28e0660b08a6/registration.json")
    assert digest_file(args.binary) == baseline["binary_sha256"]
    assert all(digest_file(args.archives / n) == h for n, h in baseline["archive_sha256"].items())
    report = {"scope": "ten in-flight stock runs on one daemon and SQLite; synchronized commands to their actual stage IDs",
              "binary_sha256": baseline["binary_sha256"], "archive_sha256": baseline["archive_sha256"],
              "preset_sha256": digest_file(PRESET), "catalog_sha256": digest_file(CATALOG),
              "runs": {}, "bursts": {}, "wal_samples_ms_bytes": []}
    lab = Lab(args.binary.resolve())
    source = pack(lab, args.archives, PRIOR / "retained-scopes")
    select_fast_p070_r4(lab, args.archives, source)
    refs = read(PRIOR.parent / "native/native-results.json")["full_control_verified_retry"]["attached_fixture_sha256"]
    snapshots = {}
    corrected = {}
    failed_body = lab.put(b'{"source_review_pass_id":"wrong-pass","items":[]}\n')
    stop = threading.Event()
    start = time.monotonic()
    clock = lambda: round((time.monotonic() - start) * 1000, 3)
    wal = Path(str(lab.database) + "-wal")
    def sample():
        while not stop.is_set():
            try:
                size = wal.stat().st_size
            except FileNotFoundError:
                size = 0
            report["wal_samples_ms_bytes"].append([clock(), size])
            stop.wait(.05)
    pressure = threading.Thread(target=sample)
    try:
        lab.start()
        pressure.start()
        start_call = lab.client.call
        def exact_call(name, arguments):
            if name == "runs.start":
                assert digest_file(Path(arguments["agent_catalog_yaml_path"])) == report["catalog_sha256"]
                Path(arguments["workflow_yaml_path"]).write_bytes(PRESET.read_bytes())
            return start_call(name, arguments)
        lab.client.call = exact_call
        spawn = lab.spawn
        preset = yaml.safe_load(PRESET.read_bytes())
        def stock_spawn(label, workflow, catalog, fixture, idea, **kw):
            assert workflow == preset
            stage = fixture["stages"][REFINE]
            stage["first_outputs"] = {**stage["outputs"], "proposal_feedback_coverage": failed_body}
            new_label = label + "-" + str(len(report["runs"]))
            fixture["workspace_evidence"] = {
                name: lab.put((REPO / name).read_bytes()) for name in refs
                if "p106" not in label or not name.endswith("missing-operator-decision-fields.json")}
            assert all(refs[key] == value for key, value in fixture["workspace_evidence"].items())
            response, ws = spawn(new_label, workflow, catalog, fixture, idea, **kw)
            rid = response["id"]
            report["runs"][rid] = {"fixture": new_label, "transport": lab.check_transport(rid, "api")}
            corrected[rid] = dict(stage["outputs"])
            return response, ws
        lab.spawn = stock_spawn
        for i in range(10):
            case = CASES[i % len(CASES)]
            _, response, _, _ = canonical(lab, source[case], case, "api")
            report["runs"][response["id"]]["case"] = case
        ids = list(report["runs"])
        def stage_barrier(stage, status):
            rows = {r["id"]: [r["current_state"], r["status"]] for r in lab.read("SELECT id,current_state,status FROM runs")}
            snapshots.update(rows)
            return all(rows.get(r) == [stage, status] for r in ids)
        def await_barrier(stage, status):
            wait_for(lambda: stage_barrier(stage, status), timeout=args.timeout, interval=.3, description=f"10 at {stage}/{status}")
        def burst(command, tool, requests):
            peers = [Client(lab.port, lab.token) for _ in ids]
            gate = threading.Barrier(len(ids))
            def submit(i):
                req = requests[i]
                gate.wait(timeout=10)
                sent = clock()
                try:
                    reply = peers[i].call(tool, req)
                    result = {"reply": reply}
                except Exception as exc:
                    result = {"error": str(exc)}
                ended = clock()
                return {"run": ids[i], "request": req, "send_ms": sent, "reply_ms": ended,
                        "latency_ms": round(ended - sent, 3), **result}
            with concurrent.futures.ThreadPoolExecutor(max_workers=10) as pool:
                rows = list(pool.map(submit, range(10)))
            for item in rows:
                item["journal"] = lab.read("SELECT command_type,result_status FROM command_journal WHERE run_id=? AND request_id=?",
                                            (item["run"],item["request"]["caller_request_id"]))
            valid = [r for r in rows if r.get("reply", {}).get("status") == "accepted"
                     and r["reply"].get("request_id") == r["request"]["caller_request_id"]
                     and len(r["journal"]) == 1 and r["journal"][0]["result_status"] == "completed"]
            times = sorted(r["latency_ms"] for r in valid)
            report["bursts"][command] = {"requests": rows, "accepted": len(valid),
                "nearest_rank_ms": {f"p{p}": times[math.ceil(p * len(times)/100) - 1] if times else None for p in (95,99)}}
            write(args.out, report)
            assert len(valid) == len(ids), f"{command}: {len(valid)}/10"
        await_barrier(GATE, "waiting_approval")
        approvals = {r["run_id"]: r["subject_id"] for r in lab.client.call("approvals.list", {}) if r["run_id"] in ids}
        burst("approve", "approvals.resolve", [{"approval_id": approvals[r], "resolution": "approve",
              "caller_request_id": str(uuid.uuid4())} for r in ids])
        await_barrier(REFINE, "blocked")
        retry = []
        for rid in ids:
            old = lab.read("SELECT id,attempt_number FROM stage_executions WHERE run_id=? AND stage_id=? ORDER BY attempt_number DESC LIMIT 1", (rid, REFINE))[0]
            report["runs"][rid]["blocked_attempt"] = old
            (lab.root / ("correct-" + report["runs"][rid]["fixture"])).touch()
            retry.append({"stage_execution_id": old["id"], "caller_request_id": str(uuid.uuid4())})
        burst("retry", "stages.retry", retry)
        def retries_settled():
            for rid in ids:
                old = report["runs"][rid]["blocked_attempt"]
                stages = lab.read("SELECT id,attempt_number,status FROM stage_executions WHERE run_id=? AND stage_id=? AND attempt_number>? ORDER BY attempt_number",
                                  (rid, REFINE, old["attempt_number"]))
                if not stages or stages[-1]["status"] not in ("completed", "failed", "blocked"):
                    return False
                report["runs"][rid]["new_attempt"] = stages[-1]
            return True
        wait_for(retries_settled, timeout=args.timeout, interval=.5, description="10 terminal retry attempts")
        for rid in ids:
            output = read_latest(lab, rid, OUTPUTS)
            run = report["runs"][rid]
            run["correct_bytes"] = all(output[n].get("sha256") == h and output[n].get("exact_bytes")
                                       for n,h in corrected[rid].items())
            run["granted_decisions"] = lab.read("SELECT decision FROM approvals WHERE run_id=? AND id=?", (rid, approvals[rid]))
    except Exception as exc:
        report["error"] = repr(exc)
        report["states_at_error"] = snapshots
        if lab.database.exists():
            report["work_errors"] = lab.read("SELECT run_id,stage_id,kind,last_error FROM work_items WHERE status='failed' LIMIT 20")
        raise
    finally:
        stop.set()
        if pressure.is_alive():
            pressure.join()
        samples = report["wal_samples_ms_bytes"]
        if samples:
            peak = max(s[1] for s in samples)
            report["wal"] = {"starting_bytes": samples[0][1], "peak_bytes": peak,
                             "growth_bytes": peak - samples[0][1], "final_bytes": samples[-1][1]}
        write(args.out, report)
        lab.stop()


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "archives", "out"):
        p.add_argument("--" + arg, required=True, type=Path)
    p.add_argument("--after", type=Path)
    p.add_argument("--timeout", type=int, default=900)
    main(p.parse_args())
