"""Rebuild DB statistics from the recorded native-command and WAL samples."""

import argparse
import json
from pathlib import Path

from forge_fixture import HERE, DEFAULT_BINARY, digest_file
from measure import percentile, save, history_sources
import hashlib


def rate(ops):
    successful = [r for r in ops if r["accepted"] and r["journal_unique"] and r["state_verified"]]
    return {"submitted":len(ops),"accepted_verified":len(successful),"errors":sum(not r["accepted"] for r in ops),
            "unverified":sum(r["accepted"] and not(r["journal_unique"] and r["state_verified"]) for r in ops),
            "timeouts":sum(r.get("timeout",False) for r in ops), "busy":sum(r.get("busy",False) for r in ops),
            "overlap_with_history":sum(r.get("overlapping_history_calls",0)>0 for r in ops) if "overlapping_history_calls" in ops[0] else None,
            "max_dispatch_lateness_ms":max(r["send_ms"]-r["scheduled_ms"] for r in ops),
            **{name:percentile([r[field] for r in successful if field in r],p)
               for name,field,p in (("p95_ms","latency_ms",95),("p99_ms","latency_ms",99),
                   ("queue_p95_ms","queue_wait_ms",95),("queue_p99_ms","queue_wait_ms",99),
                   ("lock_p95_ms","lock_wait_ms",95),("lock_p99_ms","lock_wait_ms",99))},
            "queue_samples":sum("queue_wait_ms" in r for r in successful),
            "lock_samples":sum("lock_wait_ms" in r for r in successful),
            "sqlite_busy_retries":sum(r.get("busy_retries",0) for r in successful)}


def main(source):
    rows=[]; ceilings={}; all_ops=[]
    for path in sorted(source.glob("db-block-*.json")):
        block=json.loads(path.read_text())
        for w in block["windows"]:
            profile=w["background_runs"]
            durations=[r[3]-r[2] for r in w["history"]["calls"]]
            row={"block":block["block"],"profile":profile,"arm":w["arm"],
                "min_live_acp":min(s["live_acp_pids"] for _,s in w["process_samples"]),
                "min_active_runs":min(s["runs"] for _,s in w["process_samples"]),
                "all_workspaces_live":all(s["workspaces_with_two_live_agents"]==profile for _,s in w["process_samples"]),
                "operator":{name:rate([r for r in w["operator"] if r["command"]==name]) for name in ("approve","retry")},
                "wal":w["wal"],"reader":w["reader"],
                "history":{"calls":len(durations),"replays":sum(x[-1] for x in w["history"]["calls"]),
                   "verified_versions":sum(x[1] for x in w["history"]["end_heads"]),
                   "verified_all":w["history"]["all_version_bytes_verified"],"race_verified":w["history"]["race_verified"],
                   "manifest_digest":hashlib.sha256(json.dumps(w["history"]["end_heads"]).encode()).hexdigest(),
                   "p95_ms":percentile(durations,95),"p99_ms":percentile(durations,99),
                   "max_lateness_ms":max(start-tick*100 for _,tick,start,_,_,_ in w["history"]["calls"])},
                "max_observed_lane_depth":max((s["lanes"].get("operator_command",0) for s in w["writer_samples"]),default=None),
                "max_wal_mib":round(w["wal"]["peak_window_bytes"]/2**20,3),
                "reader_growth_mib":round(w["wal"]["pinned_growth_bytes"]/2**20,3)}
            rows.append(row)
            for record in w["operator"]:
                all_ops.append((str(profile),w["arm"],record))
    for profile in (1,10):
        comp={}
        for command in ("approve","retry"):
            group=[r for r in rows if r["profile"]==profile]
            ops={}
            for field in ("p95_ms","p99_ms"):
                vals={a:[r["operator"][command][field] for r in group if r["arm"]==a] for a in ("F","A")}
                complete=all(len(v)==3 and None not in v for v in vals.values())
                ops[field]={"file":vals["F"],"experimental_api":vals["A"],
                            "file_ceiling":max(vals["F"]) if vals["F"] and None not in vals["F"] else None,
                            "within_file_ceiling":max(vals["A"])<=max(vals["F"]) if complete else None}
            ops["pooled"]={a:rate([r for tier,arm,r in all_ops if tier==str(profile) and arm==a and
                     r["command"]==command]) for a in ("F","A") if any(tier==str(profile) and arm==a for tier,arm,r in all_ops)}
            comp[command]=ops
        ceilings[str(profile)]=comp
    metadata=json.loads((HERE/"db-environment.json").read_text())
    report={"metadata":metadata,"windows":rows,"comparison":ceilings}
    for filename,key in (("db-native-control.json","native_control"),("db-placement.json","post_hoc_placement")):
        path=source/filename
        if not path.exists():
            continue
        raw=json.loads(path.read_text())
        report[key]=[]
        for item in raw["windows"]:
            w=item.get("window",item)
            report[key].append({"arm":item.get("placement","native"),"runs":w["background_runs"],
              "wal":w["wal"],"sidecar_wal":w.get("sidecar_wal"),"reader":w.get("reader_release",w.get("reader")),
              "min_live_acp":min(s["live_acp_pids"] for _,s in w["process_samples"]),
              "operator":{n:rate([r for r in w["operator"] if r["command"]==n]) for n in ("approve","retry")}})
    save(source/"db-summary.json",report)
    for row in rows:
        print(row["block"],row["profile"],row["arm"],row["min_active_runs"],row["min_live_acp"],
              row["max_wal_mib"],row["reader_growth_mib"],
              [(n,s["accepted_verified"],s["p95_ms"],s["p99_ms"],s["queue_samples"],s["lock_samples"]) for n,s in row["operator"].items()])


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input",type=Path,default=HERE)
    main(parser.parse_args().input)
