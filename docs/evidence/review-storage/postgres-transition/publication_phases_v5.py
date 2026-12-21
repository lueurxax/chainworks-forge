"""Read the three elapsed intervals within each fresh publication. Diagnostic only."""
import datetime
import hashlib
import json
import math
from pathlib import Path
import re
import sys


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def describe(rows):
    if not rows:
        return {"count": 0}
    out = {"count": len(rows)}
    for index, key in enumerate(("total", "to_draft_commit", "draft_to_prompt_return", "prompt_return_to_acceptance")):
        ordered = sorted(row[index] for row in rows)
        out[key+"_ms"] = {f"p{q}": round(ordered[math.ceil(q*len(rows)/100)-1], 3) for q in (50, 95, 99)}
    return out


def measure(path):
    window = json.loads((path/"window.json").read_bytes())
    log = (path/"daemon.log").read_bytes()
    check(hashlib.sha256(log).hexdigest() == window["runtime_events"]["daemon_sha256"], "changed daemon log")
    events = [json.loads(p.read_bytes()) for p in (path/"peer-events").glob("*-begin.json")]
    peers = {p["agent_execution_id"]: p for p in events}
    check(len(peers) == len(events), "duplicate peer")
    commits, returns = {}, {}
    for raw in re.sub(rb"\x1b\[[0-9;]*m", b"", log).decode().splitlines():
        if "review_storage_native_arrival" in raw:
            key = re.search(r"agent_execution_id=(\S+)", raw)[1]
            check(key not in commits, "duplicate draft commit")
            target = commits
        elif "P053 ACP prompt duration measured" in raw:
            key = re.search(r"run_id=(\S+) stage_id=(\S+) provider=(\S+)", raw).groups()
            check(key not in returns, "ambiguous prompt")
            target = returns
        else:
            continue
        stamp = datetime.datetime.fromisoformat(raw.split()[0].replace("Z","+00:00"))
        target[key] = round(stamp.timestamp()*1e6)
    rows = []
    for output in window["accepted"]:
        identity = output["agent_execution_id"]
        peer = peers[identity]
        check(peer["run_id"] == output["run_id"] and output["name"] in peer["declared_names"], "changed peer")
        # CommitNotice runs after PostgreSQL returns a successful synchronous
        # commit. Its log carries the original arrival as a separate field.
        draft = commits[identity]
        reply = returns[output["run_id"], output["stage"], peer["provider"]]
        start, end = (1000*output[k] for k in ("received_at_ms", "accepted_at_ms"))
        check(start <= draft <= reply <= end and (end-start) == 1000*output["fresh_publication_ms"],
              "non-monotone timeline")
        rows.append(((end-start)/1000, (draft-start)/1000, (reply-draft)/1000, (end-reply)/1000))
    check(len(rows) == 400 and len(rows) == len(commits), "incomplete sample")
    return rows


def report(gate):
    result, totals = {}, []
    for index in range(1,11):
        name = f"10-{index}-P"
        rows = measure(gate/"load"/name)
        totals.extend(rows)
        result[name] = dict(all=describe(rows), at_or_above_439=describe([r for r in rows if r[0] >= 439]))
    return dict(trial=json.loads((gate/"trial.json").read_bytes())["trial"],
                diagnostic_only=True, windows=result, aggregate=describe(totals))


if __name__ == "__main__":
    print(json.dumps(report(Path(sys.argv[1])), indent=2, sort_keys=True))
