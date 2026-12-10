"""Rebuild the machine-readable P117 evidence index from the recorded observations."""

import hashlib
import json
import math
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sources = {}


def load(name, lines=False):
    raw = (ROOT / name).read_bytes()
    sources[name] = hashlib.sha256(raw).hexdigest()
    return [json.loads(row) for row in raw.splitlines()] if lines else json.loads(raw)


def rank(rows, p):
    return sorted(rows)[math.ceil(len(rows)*p)-1]


def daemon_windows(prefix, fixed):
    info = load(prefix + "db-summary.json")
    values = {}
    count = 0
    for block in range(1, 7):
        source = load(prefix + f"db-block-{block}.json")
        for w in source["windows"]:
            profile = w["background_runs"]
            for _, observed in w["process_samples"]:
                assert observed["runs"] == profile and observed["live_acp_pids"] == 2*profile
            assert w["history"]["all_version_bytes_verified"] and w["history"]["race_verified"]
            assert w["reader"]["exact_pinned"]
            for op in ("approve","retry"):
                rows = [r for r in w["operator"] if r["command"] == op]
                count += len(rows)
                valid = [r["latency_ms"] for r in rows if r["accepted"] and r["journal_unique"] and r["state_verified"]]
                assert len(rows) == 20
                label = (profile,w["arm"],op)
                metrics = values.setdefault(label, {"p95_ms": [], "p99_ms": [], "errors": 0})
                metrics["p95_ms"].append(rank(valid,.95) if valid else None)
                metrics["p99_ms"].append(rank(valid,.99) if valid else None)
                metrics["errors"] += len(rows)-len(valid)
            if fixed:
                assert source["frozen_transport_sha256"] == fixed["source_sha256"]["replay/transport.py"]
                assert source["frozen_validation_sha256"] == fixed["source_sha256"]["replay/validation.py"]
    assert count == 480
    for (profile,arm,op), row in values.items():
        published = info["comparison"][str(profile)][op]
        for key in ("p95_ms","p99_ms"):
            assert row[key] == published[key]["file" if arm == "F" else "experimental_api"]
    return {"commands": count, "ten_runs": {arm: {op:values[10,arm,op] for op in ("approve","retry")} for arm in ("F","A")},
            "pinned_growth_bytes": {arm: [r["wal"]["pinned_growth_bytes"] for r in info["windows"]
                                          if r["profile"] == 10 and r["arm"] == arm] for arm in ("F","A")}}


def main():
    native = load("native/native-results.json")
    assert native["runs"]["canonical-api"]["current_state"] == "state_1_idea_received"
    assert native["full_control_verified_retry"]["after"]["current_state"] == "state_4_proposal_reviewed"
    pairs = {}
    for item in load("replay/raw.jsonl", lines=True):
        key = (item["case"],item["scenario"],item["repeat"])
        down = item["downstream"]
        assert len(down["durable_handoffs"]) == 1 and down["publication"]["version"] == 2
        assert down["competitor"] == "stale_version" and down["different_payload"] == "idempotency_key_reused"
        pairs.setdefault(key,{})[item["backend"]] = down
    assert len(pairs) == 24 and all(s["file"] == s["api"] for s in pairs.values())
    replay = load("replay/summary.json")
    assert replay["episodes"] == 48 and replay["bounded_worker_observer"]["named_attempts"] == 0
    receiver = load("delivery/results.json")["cases"]
    assert len(receiver) == 48 and all(x["external_effects"] == 1 for x in receiver)
    restart = load("db/db-restart.json")
    assert restart["normalized_control_matches"] and len(restart["after_replay"]) == 8
    original = daemon_windows("db/",None)
    registered = load("db/confirm/registration.json")
    confirmed = daemon_windows("db/confirm/",registered)
    pg = load("placement/pg-load-results.json")
    pg_windows = [dict(pair=pair["pair"],arm=w["arm"],**w["summary"]) for pair in pg["pairs"] for w in pair["windows"]]
    assert len(pg_windows) == 4 and all(w["verified_all_generations"] for w in pg_windows)
    for pair in pg["pairs"]:
        for w in pair["windows"]:
            raw, summary = w["raw"], w["summary"]
            assert all(p["runs"] == 10 and p["live_acp_pids"] == 20 for _,p in raw["process_samples"])
            for name in ("approve","retry"):
                samples = [r["latency_ms"] for r in raw["operator"] if r["command"] == name and
                           r["accepted"] and r["journal_unique"] and r["state_verified"]]
                assert len(samples) == summary["commands"][name]["accepted_and_verified"] == 20
                assert rank(samples,.95) == summary["commands"][name]["p95_ms"]
                assert rank(samples,.99) == summary["commands"][name]["p99_ms"]
            if w["arm"] == "P":
                assert summary["pg"]["within_30s"] and summary["pg"]["release_initial_heads"] == 10
                assert summary["pg"]["accepted_unique_writes_after_first_full_read"] > 0
    restored = load("placement/results.json")
    assert len(restored["without_later_archive"]["unavailable"]) == 4 and not restored["with_later_archive"]["unavailable"]
    model = load("model/results.json")
    assert len(model["per_trial"]) == 8 and all(x["identical_first_request"] for x in model["pairs"].values())
    assert all("blind_grades" in x for x in model["pairs"].values())
    awake = load("model/awake-results.json")
    assert len(awake["per_trial"]) == 2 and len({r["first_request_sha256"] for r in awake["per_trial"]}) == 1
    windows = [w for block in range(1,7) for w in load(f"db/confirm/db-block-{block}.json")["windows"]]
    windows += [w["raw"] for pair in pg["pairs"] for w in pair["windows"]]
    for window in windows:
        start = datetime.fromisoformat(window["start_utc"]).timestamp()
        end = start + max(t for t,_ in window["wal_sample_ms_bytes"]) / 1000
        assert all(r["to_unix"] <= start or r["from_unix"] >= end for r in model["per_trial"] + awake["per_trial"])
    report = {"date":"2026-12-08","proposal":"P117","native_cutover_accepted":False,
              "native":{"build":native["packaged_git_revision"], "tools":native["mcp"]["tool_count"],
                        "fileless_stopped_at":"state_1_idea_received","file_control_completed_state_12":False},
              "replay":{"paired_outcomes_equal":len(pairs),"episodes":replay["episodes"],"receiver_trials":len(receiver),
                        "receiver_duplicates":sum(r["external_effects"]-1 for r in receiver)},
              "load":{"initial":original,"fixed_revision":confirmed,"postgres_placement":pg_windows,
                      "native_replayed_commands":len(restart["after_replay"]),"postgres_restored_generations":len(restored["with_later_archive"]["verified"])},
              "model":{"id":model["model"],"digest":model["digest"],"totals":model["totals"],
                       "disjoint_absolute_db_windows_verified":len(windows),
                       "awake_seconds":{r["mode"]:r["seconds"] for r in awake["per_trial"]}},
              "sources_sha256":dict(sorted(sources.items()))}
    (ROOT / "results.json").write_text(json.dumps(report,indent=2,ensure_ascii=False)+"\n")


if __name__ == "__main__":
    main()
