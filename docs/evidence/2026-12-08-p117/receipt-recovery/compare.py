"""Verify the comparison and derive the before/after numbers directly from individual windows."""
import argparse
import hashlib
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASELINE = HERE.parent / "native-cutover/candidate-d7752e27b912"


def read(path):
    return json.loads(path.read_text())


def summarize(directory):
    summary = read(directory / "load-summary.json")
    registered = read(directory / "registration.json")
    raw_checks = read(directory / "load-verification.json")
    assert raw_checks["binary_sha256"] == summary["binary_sha256"] == registered["binary_sha256"]
    assert summary["accepted_commands"] == 240 and not summary["errors_or_unverified"] and summary["matched_publications"]
    result = {"sha256": summary["binary_sha256"], "commands": summary["accepted_commands"],
              "publications": 0, "threshold_2s_passed": summary["all_below_2s"],
              "relative_gate_passed": summary["all_api_inside_file_ceiling"],
              "wal_warning_clear": summary["all_below_warning"], "modes": {}, "relative_misses": []}
    for mode in ("files", "api"):
        windows = [w for w in summary["windows"] if w["mode"] == mode]
        assert len(windows) == 3
        out = result["modes"][mode] = {}
        out["wal_peak_bytes"] = max(w["whole_workload_wal_peak"] for w in windows)
        out["max_peak_minus_start_same_window_bytes"] = max(w["whole_workload_wal_peak"] - w["wal_baseline"] for w in windows)
        out["publications"] = sum(w["publication_count"] for w in windows)
        assert out["publications"] == 240
        result["publications"] += out["publications"]
        for kind in ("retry", "approve"):
            cmd = out[kind] = {}
            for rank in ("p95", "p99"):
                cmd[rank + "_ms"] = max(w["commands"][kind][rank] for w in windows)
            for w in windows:
                v = w["commands"][kind]
                assert v["n"] == v["verified"] == v["writer_traced"] == 20
                assert not any(v[k] for k in ("timeouts", "unverified", "busy", "errors"))
                for rank, limit in summary["file_ceiling_ms"][kind].items():
                    if mode == "api" and v[rank] > limit:
                        result["relative_misses"].append({"window": w["file"], "command": kind, "rank": rank,
                                                         "api_ms": v[rank], "file_ceiling_ms": limit})
            elapsed = [w["commands"][kind]["followthrough_from_send_ms"]["p95"] / 1000 for w in windows]
            cmd["outcome_p95_range_s"] = [round(min(elapsed), 3), round(max(elapsed), 3)]
    return result


def main(directory):
    registered = read(directory / "registration.json")
    assert read(BASELINE / "registration.json")["archive_sha256"] == registered["archive_sha256"]
    old = summarize(BASELINE)
    new = summarize(directory)
    arch = read(directory / "archive-verification.json")
    recovery = read(directory / "receiver-recovery.json")
    legacy = read(directory / "legacy-receiver-probe.json")
    settled = read(directory / "legacy-settled-readback.json")
    assert arch["binary_sha256"] == recovery["binary_sha256"] == legacy["probe_binary_sha256"] == new["sha256"]
    assert all(v["all_six_archive_inputs_match"] and v["all_accepted_bytes_match"] for v in arch["clean"].values())
    assert all(recovery["checks"].values()) and len(recovery["receiver_updates"]) == len(recovery["git_push_invocations"]) == 1
    assert not legacy.get("error") and not legacy["accepted_git_receipt"] and not legacy["additional_push_invocations"]
    assert legacy["readback"]["report_details"]["receiver_verification"]["status"] == "unavailable"
    assert "GIT_PUSH_RECONCILIATION_REQUIRED" in legacy["manual_verification"]["error"]
    assert settled["binary_sha256"] == new["sha256"] and settled["previous_receipt"] == settled["current_receipt"]
    assert all(arch["db3"].values()) and all(arch["cas"].values())
    example = {"correct_operator_verification": recovery["readback_before_clear"]["report_details"]["receiver_verification"],
               "receipt_generation": recovery["receipt"]["generation"], "receipt_sha256": recovery["receipt"]["sha256"],
               "ref_updates": len(recovery["receiver_updates"]), "git_push_processes": len(recovery["git_push_invocations"]),
               "operator_settlements": len(recovery["settlements"]), "terminal_state": recovery["outcome"]["state"],
               "finalizer_calls": len(recovery["finalizers"]), "negative_cases": list(recovery["negative_controls"]),
               "historical_receiver_check": legacy["readback"]["report_details"]["receiver_verification"]}
    inputs = ["registration.json", "archive-verification.json", "load-summary.json", "load-verification.json",
              "receiver-recovery.json", "legacy-receiver-probe.json", "legacy-settled-readback.json"]
    report = {"archives_sha256": registered["archive_sha256"], "previous": old, "repeat": new,
              "git": example, "verified_inputs": {name: hashlib.sha256((directory / name).read_bytes()).hexdigest()
                                                  for name in inputs}}
    (directory / "comparison.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    main(parser.parse_args().directory)
