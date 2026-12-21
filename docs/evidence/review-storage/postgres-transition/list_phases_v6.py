"""Replay list intervals and attribute measured continuation calls in a v6 trial."""
from collections import defaultdict
import hashlib
import json
import math
from pathlib import Path
import re
import sys


def require(ok, label):
    if not ok:
        raise ValueError(label)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def describe(times):
    ordered = sorted(times)
    return dict(count=len(ordered), **{
        f"p{q}_ms": ordered[math.ceil(q*len(ordered)/100)-1]/1000
        for q in (50, 95, 99)
    })


def measure(root):
    receipt = (root/"receipt.json").read_bytes()
    registration = json.loads((root/"trial.json").read_bytes())
    summary = json.loads((root/"load/comparison.json").read_bytes())
    ordered = [f"{tier}-{i}-P" for tier in (10, 1) for i in range(1,11)]
    require([w["directory"] for w in summary["windows"]] == ordered, "unexpected window order")
    by_name = {w["directory"]: w for w in summary["windows"]}
    require(json.loads(receipt)["source_sha256"] == registration["source_sha256"],
            "different registered source")
    totals = {}
    windows = {}
    for tier in (10, 1):
        times = defaultdict(list)
        counts = defaultdict(int)
        for index in range(1, 11):
            name = f"{tier}-{index}-P"
            directory = root/"load"/name
            raw = json.loads((directory/"window.json").read_bytes())
            intervals = (directory/"list-intervals.json").read_bytes()
            log = (directory/"daemon.log").read_bytes()
            require(digest(log) == raw["runtime_events"]["daemon_sha256"], name+" changed daemon log")
            require(digest(intervals) == by_name[name]["list_intervals_sha256"],
                    name+" changed intervals")
            links = {}
            for line in log.splitlines():
                if b"run continuation intervals" not in line:
                    continue
                fields = dict(re.findall(rb"\b(\w+)=([0-9]+)\b", re.sub(rb"\x1b\[[0-9;]*m", b"", line)))
                ingress, start, end, rows = (int(fields[k]) for k in (
                    b"ingress_us", b"links_start_us", b"links_end_us", b"links_count"))
                require(ingress not in links, name+" duplicate continuation span")
                links[ingress] = (start, end, rows)
            page = json.loads(intervals)
            require(len(page) == len(raw["run_list_requests"]) > 0, name+" incomplete list sample")
            current = defaultdict(list)
            for record, request in zip(page, raw["run_list_requests"]):
                require(all(record.get(k) == v for k,v in request.items()), name+" changed request")
                stamps = record["stamps_us"]
                durations = record["durations_us"]
                require(stamps == sorted(stamps) and sum(durations.values()) == stamps[-1]-stamps[0],
                        name+" list duration")
                current["policy"].append(durations["policy"])
                current["reply_preparation"].append(durations["reply_preparation"])
                latency = (record["end_ns"]-record["start_ns"])/1000
                current["total"].append(latency)
                if links:
                    start, end, rows = links[record["ingress_us"]]
                    require(stamps[-3] <= start <= end <= stamps[-2] and rows == record["rows"],
                            name+" continuation order or row count")
                    current["continuation"].append(end-start)
                counts["requests"] += 1
                counts["rows"] += record["rows"]
                if latency >= 500000:
                    counts["slow"] += 1
                    counts["slow_after_last_effect"] += int(record["after_last_effect"])
                    counts["slow_during_publication"] += bool(record["publication_waves"])
            for key, data in current.items():
                times[key].extend(data)
            windows[name] = {key:describe(data) for key,data in current.items()}
        require(len(times.get("continuation", ())) in (0, counts["requests"]), "partial timing coverage")
        totals[str(tier)] = dict(counts=dict(counts), timings={key:describe(data) for key,data in times.items()})
    return dict(trial=registration["trial"], receipt_sha256=digest(receipt),
                diagnostic_only=True, windows=windows, totals=totals)


if __name__ == "__main__":
    print(json.dumps(measure(Path(sys.argv[1])), indent=2, sort_keys=True))
