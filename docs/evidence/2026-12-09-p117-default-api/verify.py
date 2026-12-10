"""Reconcile command results, frozen transports, resource bytes and receiver evidence."""
import json
import math
import sys
from pathlib import Path

from stock_route import CASES, GATE
from common import digest_file, read, write


def main(root):
    load = read(root / "load/summary.json")
    assert load["accepted_commands"] == 240 and load["matched_publications"]
    checks = read(root / "load/verification.json")
    assert len(checks) == 6 and all(v["actual_frozen_workload_runs"] == 10 for v in checks.values())
    route_manifest = read(root / "routes/verification.json")
    for name, result in route_manifest["results"].items():
        assert result["exit"] == 0 and result["sha256"] == digest_file(root / "routes" / (name + ".json"))
    host = read(root / "routes/host-admission.json")
    report = {"binary_sha256": load["binary_sha256"], "paired_load": {},
              "relative_db1": load["all_api_inside_file_ceiling"], "stock_routes": {}, "crash_recovery": {}}
    for mode in ("api", "files"):
        windows = [w for w in load["windows"] if w["mode"] == mode]
        assert len(windows) == 3
        peaks, growth = [], []
        commands = {}
        for w in windows:
            d = read(root / "load" / w["file"])
            peaks.append(d["reader"]["whole_workload_wal_peak_bytes"])
            growth.append(peaks[-1] - d["wal_samples"][0][1])
        for cmd in ("approve", "retry"):
            commands[cmd] = {p: max(w["commands"][cmd][p] for w in windows) for p in ("p95","p99")}
            for name in ("n", "verified", "errors", "timeouts", "busy"):
                commands[cmd][name] = sum(w["commands"][cmd][name] for w in windows)
        report["paired_load"][mode] = {"commands_ms": commands, "peak_wal_bytes": max(peaks),
            "peak_growth_over_first_window_sample_bytes": max(growth),
            "publications_checked": sum(checks[w["file"]]["native_source_bytes_matched"] for w in windows)}
    for case in CASES:
        d = read(root / "routes" / ("stock-" + case + ".json"))
        row = report["stock_routes"][case] = {"run_id": d.get("run_id"), "source_run": d["historical_run"],
            "frozen_transport": d.get("frozen", {}).get("effective"), "route": d["route"],
            "stop": d.get("stop") or d.get("error"), "completed": d.get("completed_stock_route", False)}
        if "outcome" not in d:
            continue
        assert d["preset_sha256"] == route_manifest["preset_sha256"] and d["catalog_sha256"] == route_manifest["catalog_sha256"]
        assert host[case]["run_id"] == row["run_id"]
        gate = d["approvals"].get(GATE, {})
        row.update(approval_replayed_once=bool(d["approval_replay_once"] and gate.get("committed_before_kill")
                   and gate["first"]["reply_bytes_consumed"] == 0 and gate["stopped"]["pid"] != gate["restart_pid"]
                   and gate["reply"]["status"] == "accepted" and gate["reply"]["request_id"] == gate["request"]["caller_request_id"]
                   and host[case]["initial_gate_decisions"] == ["granted"]),
            exact_archived_idea=d["records"]["idea_brief"].get("sha256") == d["idea_input_sha256"]
                                and d["records"]["idea_brief"].get("exact_bytes") is True,
            operator_retries=sum(r["reply"].get("status") == "accepted" and
                                 r["reply"].get("request_id") == r["request"]["caller_request_id"] for r in d["attempts"]),
            files_in_run_root=len(d["files_in_run_root"]),
            acp_executions=len(d["peer_events"]), file_destinations_seen=d["file_handoff_in_peer_prompts"],
            observed_state=d["outcome"]["state"], observed_status=d["outcome"]["status"],
            xcode_admission_at_startups=host[case]["xcode_admission_at_startups"],
            queue_after_observation=host[case]["work_items_by_status_after_observation"],
            failures=d["work_errors"] + d["validation"],
            matching_repair_bytes=sum(d["records"].get(n, {}).get("sha256") == h and
                                     d["records"][n].get("exact_bytes") is True
                                     for n, h in d["expected_repair_outputs"].items()))
    for case in ("p070-r14","p106-r5"):
        d = read(root / "routes" / ("writer-crash-" + case + ".json"))
        proof = next(iter(d["runs"].values()))["durable_recovery_checks"]
        report["crash_recovery"][case] = {k: proof[k] for k in ("one_provider_invocation","all_three_bytes_match",
                                                              "one_author_generation","unchanged_after_redelivery")}
        assert all(report["crash_recovery"][case].values())
    git = read(root / "routes/git-recovery.json")
    assert all(git["checks"].values())
    connect = read(root / "routes/connect.json")
    report["release"] = {"git_fault_checks_passed": len(git["checks"]),
        "connect_completed_suffix": connect.get("completed_release_suffix", False),
        "external_delivery_confirmed": connect.get("external_delivery_confirmed", False),
        "receiver_controls": connect.get("receiver_control"), "receiver_forge_requests": connect.get("receiver_requests_from_forge"),
        "local_connect_status": connect.get("local_connect_receipt", {}).get("status"), "probe_error": connect.get("error")}
    tracer = read(root / "trace-calibration.json")
    report["strict_e1"] = {"full_tree_observed": tracer["all_required_paths_observed"],
                          "calibration_parent_completed": tracer["parent_completed"],
                          "calibration_child_completed": tracer["child_completed"]}
    stock = read(root / "stock-load.json")
    samples = stock["wal_samples_ms_bytes"]
    first, peak, last = samples[0][1], max(v for _, v in samples), samples[-1][1]
    assert stock["wal"] == {"starting_bytes": first, "peak_bytes": peak, "growth_bytes": peak - first, "final_bytes": last}
    actual = report["stock_load"] = {"error": stock.get("error"), "runs": len(stock["runs"]),
                                    "bursts": {}, "wal": stock["wal"]}
    actual["frozen_api_runs"] = sum(r["transport"]["effective"] == "versioned_api" for r in stock["runs"].values())
    actual["durable_grants"] = sum(r.get("granted_decisions") == [{"decision": "granted"}] for r in stock["runs"].values())
    for cmd, burst in stock["bursts"].items():
        good = [r for r in burst["requests"] if len(r["journal"]) == 1 and
                r["journal"][0]["result_status"] == "completed" and r.get("reply", {}).get("status") == "accepted"
                and r["reply"].get("request_id") == r["request"]["caller_request_id"]]
        assert len(good) == burst["accepted"] and len({r["run"] for r in good}) == len(good)
        vals = sorted(r["latency_ms"] for r in good)
        times = {f"p{p}": vals[math.ceil(p*len(vals)/100)-1] if vals else None for p in (95,99)}
        assert times == burst["nearest_rank_ms"]
        actual["bursts"][cmd] = {"accepted": len(good), "total": len(burst["requests"]), **times}
    actual["retries_with_verified_bytes"] = sum(r.get("correct_bytes") is True for r in stock["runs"].values())
    actual["failed_retry_cases"] = [r["case"] for r in stock["runs"].values() if r.get("new_attempt", {}).get("status") == "failed"]
    report["stock_routes_finished"] = sum(row["completed"] for row in report["stock_routes"].values())
    report["stock_approvals_recovered"] = sum(row.get("approval_replayed_once", False) for row in report["stock_routes"].values())
    write(root / "results.json", report)
    print(json.dumps({k:v for k,v in report.items() if k in ("paired_load","stock_load","release")}, ensure_ascii=False))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
