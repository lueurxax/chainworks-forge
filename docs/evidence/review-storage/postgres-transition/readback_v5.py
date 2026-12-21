"""Independent numeric readback for one complete PostgreSQL trial. No admission changes."""
from collections import Counter, defaultdict
from pathlib import Path
import hashlib
import json
import math
import sys


def read(path):
    return json.loads(path.read_bytes())


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(condition, message):
    if not condition:
        raise ValueError(message)


def stats(samples):
    ordered = sorted(samples)
    n = len(ordered)
    verify(n and all(type(v) in (float, int) and math.isfinite(v) and v >= 0 for v in ordered), "invalid sample")
    return {"count": n, "max_ms": ordered[-1], **{f"p{q}_ms": ordered[math.ceil(q*n/100)-1] for q in (50, 95, 99)}}


def report(gate, reference):
    trial, receipt = read(gate/"trial.json"), read(gate/"receipt.json")
    limits = read(reference)
    verify(trial["reference_sha256"] == digest(reference) == receipt["reference_sha256"] ==
           "dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267", "reference")
    # The numerical design is identical. Bind each revision to its own declaration.
    # This offline reader grants no qualification and never changes earlier decisions.
    revisions = {
        "review-storage-postgresql-only-v5": "d85e2e5b85fcb3f6dd9c3d78e175aa638bf23f421275edd9fae23583637f471d",
        "review-storage-postgresql-only-v6": "9f6665c255ae849311a583b929cdc9fe819bd23a07dff34a080a72b6a0bf3adb",
    }
    version = receipt["revision"]
    verify(version in revisions and trial["declaration_sha256"] == receipt["declaration_sha256"] ==
           revisions[version] and receipt["schema_version"] == "review_storage_gate_receipt_"+version[-2:], "declaration")
    verify(digest(gate/"trial.json") == receipt["registration_sha256"] and
           trial["binary_sha256"] == receipt["binary_sha256"] and
           trial["source_sha256"] == receipt["source_sha256"], "registration")
    series = gate/"load"
    schedule = [f"{n}-{i}-P" for n in (10,1) for i in range(1,11)]
    verify(trial["profile"]["schedule"] == schedule and
           sorted(p.parent.name for p in series.glob("*/window.json")) == sorted(schedule), "schedule")
    matrix = read(series/"registration.json")
    verify(matrix["trial_sha256"] == receipt["registration_sha256"] and matrix["schedule"] == schedule
           and matrix["profile"] == trial["profile"] and matrix["binary_sha256"] == trial["binary_sha256"]
           and matrix["reference_sha256"] == digest(reference)
           and trial["host"] == limits["host"] and trial["image"] == limits["postgres_image"], "matrix")
    comparison = read(series/"comparison.json")
    verify(comparison["revision"] == trial["revision"] == version
           and comparison["registration_sha256"] == digest(series/"registration.json")
           and comparison["reference_sha256"] == digest(reference)
           and comparison["declaration_sha256"] == receipt["declaration_sha256"], "comparison identity")
    verify([row["directory"] for row in comparison["windows"]] == schedule, "summary schedule")
    owners = read(gate/"load-owners.json")
    verify(owners["verified"] and owners["verified_publications"] == owners["verified_direct_settlements"] == 4400,
           "owners")
    clocks = defaultdict(list)
    phases = defaultdict(list)
    listing = defaultdict(Counter)
    endpoints = defaultdict(list)
    windows = {}
    seen = defaultdict(set)
    shutdown = Counter()
    end = trial["registered_ns"]
    breaches = []
    for name, summary in zip(schedule, comparison["windows"]):
        home = series/name
        tier = int(name.split("-")[0])
        stamp = read(home/"collection.json")
        raw = read(home/"window.json")
        verify(stamp["trial"] == trial["trial"] and stamp["binary_sha256"] == trial["binary_sha256"]
               and stamp["window_sha256"] == digest(home/"window.json") == summary["window_sha256"]
               and stamp["host"] == trial["host"] and stamp["registration_sha256"] == comparison["registration_sha256"]
               and digest(home/"collection.json") == summary["collection_sha256"]
               and digest(home/"operator-intervals.json") == summary["intervals_sha256"]
               and digest(home/"list-intervals.json") == summary["list_intervals_sha256"]
               and summary["bodies_sha256"] == limits["bodies_sha256"][str(tier)]
               and end < stamp["start_ns"] < raw["effect_clock_zero"]*1e9 < stamp["end_ns"], name+" binding")
        end = stamp["end_ns"]
        commands = raw["commands"]
        effects = {e["request_id"]: e for e in raw["effects"]}
        verify(len(raw["effects"]) == len(commands) == len(effects) == 40
               and len(raw["accepted"]) == 40*tier and raw["effect_poll_seconds"] == .025, name+" coverage")
        rows = defaultdict(list)
        for command in commands:
            kind = command["kind"]
            effect = effects[command["request_id"]]
            for key in ("request_id", "journal_id", "run_id", "original_stage_execution_id"):
                value = command[key]
                verify(value and value == effect[key] and value not in seen[key], name+" identity "+key)
                seen[key].add(value)
            verify(effect["verified"] and command["accepted"] and effect["command"] == kind and
                   effect["status"] == {"approve":"completed","retry":"waiting_approval"}[kind], name+" effect")
            response = round(command["reply_ms"]-command["send_ms"],3)
            elapsed = (effect["observed_monotonic_ns"]/1e9 - raw["effect_clock_zero"])*1000-command["send_ms"]
            verify(response == command["latency_ms"], name+" reply")
            for endpoint, value in (("response",response),("effect",elapsed),("until_both",max(response,elapsed))):
                clocks[f"{tier}:{kind}:{endpoint}"].append(value)
            rows[kind].append(response)
            for key in ("queue","lock"):
                rows[key].append(command["writer_timing"][key+"_wait_ms"])
        verify(len(rows["retry"]) == len(rows["approve"]) == 20, name+" command count")
        for interval in read(home/"operator-intervals.json"):
            for key,value in interval["durations_us"].items():
                phases[f"{tier}:{interval['kind']}:{key}"].append(value/1000)
        rows["list"] = raw["run_list_latencies_ms"]
        intervals = read(home/"list-intervals.json")
        verify(len(intervals) == len(rows["list"]) and intervals, name+" list count")
        last = max(e["observed_monotonic_ns"] for e in effects.values())
        after = 0
        for item, latency in zip(intervals, rows["list"]):
            durations = item["durations_us"]
            start, finish = item["start_ns"], item["end_ns"]
            verify(sum(durations.values()) == finish//1000-start//1000 and min(durations.values()) >= 0
                   and abs((finish-start)/1e6-latency) < .01, name+" list timing")
            lo, hi = [(raw["wall_at_zero"] + (t/1e9-raw["effect_clock_zero"]))*1000 for t in (start, finish)]
            waves = {int(p["stage"].split("_")[1]) for p in raw["accepted"]
                     if p["received_at_ms"] <= hi and p["accepted_at_ms"] >= lo}
            late = start > last
            verify(sorted(waves) == item["publication_waves"] and late == item["after_last_effect"],
                   name+" publication timing")
            after += late
            listing[tier].update(dict(count=1, after=late, with_publication=bool(waves), warn=latency >= 350,
                                      slow=latency >= 500, slow_after=late and latency >= 500,
                                      slow_with_publication=bool(waves) and latency >= 500))
            for key, value in durations.items():
                phases[f"{tier}:list:{key}"].append(value/1000)
        verify(after == summary["list_after_last_effect"], name+" list after effect")
        rows["publication"] = [r["accepted_at_ms"]-r["received_at_ms"] for r in raw["accepted"]]
        for key, field in (("search","elapsed_ms"),("mandatory_list","elapsed_ms"),("projection_lag","lag_ms")):
            endpoints[f"{tier}:{key}"].extend(s[field] for s in raw["review_observations"][key])
        decision = read(home/"shutdown.json")["decision"]
        verify(decision["passed"] and decision["interrupted"] == 2*tier == decision["resumed_receipts"]
               and not any(decision["issues"].values()), name+" shutdown")
        shutdown.update({key:v for key,v in decision.items() if type(v) is int})
        p = {key:stats(values)["p95_ms"] for key,values in rows.items()}
        p["global_lock"] = raw["global_writer_health"]["max_observed_lock_p95_ms"]
        verify(p["publication"] == raw["fresh_publication_p95_ms"]
               and p["list"] == raw["run_list_p95_ms"] and p["queue"] == raw["writer_queue"]["p95_ms"]
               and p["lock"] == raw["writer_lock"]["p95_ms"], name+" ranks")
        for key, limit in (("retry",2000),("approve",2000),("list",500),("queue",500),("lock",500),
                           ("global_lock",500),("publication",439 if tier == 10 else math.inf)):
            if p[key] >= limit:
                breaches.append(name+":"+key)
        if raw["wal_peak_bytes"] >= 128*1024**2:
            breaches.append(name+":wal_peak")
        windows[name] = dict(p95_ms=p, wal_peak_bytes=raw["wal_peak_bytes"],
                             wal_written_bytes=raw["postgres_wal_delta_bytes"], list_samples=len(rows["list"]),
                             list_after_last_effect=summary["list_after_last_effect"], errors=raw["errors"],
                             runtime_blocking=summary["runtime_events"]["blocking"])
    pooled = {k:stats(v) for k,v in clocks.items()}
    verify(all(v["count"] == 200 for v in pooled.values()) and len(seen["request_id"]) == 800, "samples")
    metrics = {}
    for key, record in limits["metrics"].items():
        group, rank = key.rsplit(":",1)
        value = pooled[group][rank+"_ms"]
        verify(comparison["metrics"][key]["candidate_ms"] == value, key)
        metrics[key] = dict(candidate_ms=value, limit_ms=record["limit_ms"], within=value <= record["limit_ms"])
    verify(len(metrics)==16, "metrics")
    verify(sorted(k for k,r in metrics.items() if ":effect:" in k and not r["within"])
           == sorted(comparison["regressions"]), "effect decision")
    return dict(trial=trial["trial"], receipt_sha256=digest(gate/"receipt.json"),
                comparison_sha256=digest(series/"comparison.json"), windows=windows, commands=pooled, metrics=metrics,
                absolute_breaches=breaches, list_samples=dict(listing), search={k:stats(v) for k,v in endpoints.items()},
                stages={k:stats(v) for k,v in phases.items()}, shutdown=dict(shutdown),
                status="numeric_readback_only", production_eligible=False)


if __name__ == "__main__":
    print(json.dumps(report(Path(sys.argv[1]), Path(sys.argv[2])), indent=2, sort_keys=True, allow_nan=False))
