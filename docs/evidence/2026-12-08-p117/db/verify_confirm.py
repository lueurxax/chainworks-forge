"""Verify the frozen repeat against the registration, raw records and retained first series."""

import hashlib
import json
import math
from pathlib import Path
import zipfile

from forge_fixture import DEFAULT_BINARY, HERE, digest_file
from measure import body_for, save


def load(path):
    return json.loads(path.read_text())


def quantile(values, p):
    if not values:
        return None
    return sorted(values)[math.ceil(len(values)*p/100)-1]


def window_checks(raw):
    tier=raw["background_runs"]
    calls=raw["history"]["calls"]
    rows=raw["operator"]
    for lane in range(tier):
        events=[e for e in calls if e[0]==lane]
        assert [e[1] for e in events]==list(range(100))
        generation=1
        for _,tick,start,end,version,replay in events:
            assert replay==(tick%5==4) and start<=end
            generation+=not replay
            assert version==generation
        want=hashlib.sha256(body_for(lane,80)).hexdigest()
        assert raw["history"]["end_heads"][lane]==[lane,81,want]
    assert raw["history"]["all_version_bytes_verified"] and raw["history"]["race_verified"]
    assert sorted(x["outcome"] for x in raw["history"]["race"])==["accepted","conflict"]
    assert all(r["agents"]==2*tier and r["runs"]==tier and r["live_acp_pids"]==2*tier and
               r["workspaces_with_two_live_agents"]==tier for _,r in raw["process_samples"])
    release=raw["reader"]["release_ms"]
    pending=[r for r in rows if r["send_ms"]<=release<=r["reply_ms"]]
    assert raw["reader"]["outstanding_at_release"]==len(pending)
    wal=raw["wal"]
    peak=max([wal["baseline_bytes"],wal["release_bytes"]]+[v for t,v in raw["wal_sample_ms_bytes"] if t<=release])
    assert wal["pinned_peak_bytes"]==peak and wal["pinned_growth_bytes"]==peak-wal["baseline_bytes"]
    status={}
    for name in ("approve","retry"):
        subset=[r for r in rows if r["command"]==name]
        assert [r["ordinal"] for r in subset]==list(range(20))
        assert all(r["overlapping_history_calls"]==sum(s<=r["reply_ms"] and e>=r["send_ms"]
                   for _,_,s,e,_,_ in calls) for r in subset)
        accepted=[r for r in subset if r["accepted"] and r["journal_unique"] and r["state_verified"]]
        traced=[r for r in accepted if "writer_execution_start_ms" in r and "writer_commit_ms" in r]
        after_commit=[r["reply_ms"]-r["writer_commit_ms"] for r in traced]
        own_write=[r["writer_commit_ms"]-r["writer_execution_start_ms"] for r in traced]
        rebuild=[r["last_full_rebuild_to_reply_ms"] for r in traced if r.get("last_full_rebuild_to_reply_ms") is not None]
        status[name]={"submitted":len(subset),"verified":len(accepted),"errors":sum(not r["accepted"] for r in subset),
                      "timeouts":sum(r.get("timeout",False) for r in subset),"busy":sum(r.get("busy",False) for r in subset),
                      "queue_and_lock_timed":sum("queue_wait_ms" in r and "lock_wait_ms" in r for r in subset),
                      "overlapped_history":sum(r["overlapping_history_calls"]>0 for r in subset),
                      "trace":{"own_transaction_p50_ms":quantile(own_write,50),
                               "commit_to_reply_p50_ms":quantile(after_commit,50),
                               "commit_to_reply_p95_ms":quantile(after_commit,95),
                               "matched_rebuild_completions":len(rebuild),
                               "rebuild_to_reply_p95_ms":quantile(rebuild,95)},
                      "p95_ms":quantile([r["latency_ms"] for r in accepted],95),
                      "p99_ms":quantile([r["latency_ms"] for r in accepted],99)}
    return status


def compare(original,confirm):
    result=[]
    for tier in (1,10):
        for name in ("approve","retry"):
            for p in (95,99):
                field=f"p{p}_ms"
                first=original["comparison"][str(tier)][name][field]
                second=confirm["comparison"][str(tier)][name][field]
                result.append({"background_runs":tier,"operation":name,"percentile":p,
                   "first_file_max_ms":first["file_ceiling"],"first_api_max_ms":max(first["experimental_api"]),
                   "first_api_within_file":first["within_file_ceiling"],
                   "confirm_file_max_ms":second["file_ceiling"],"confirm_api_max_ms":max(second["experimental_api"]),
                   "confirm_api_within_file":second["within_file_ceiling"],
                   "verdict_changed":first["within_file_ceiling"]!=second["within_file_ceiling"]})
    return result


def main():
    confirm=HERE/"confirm"
    registration=load(confirm/"registration.json")
    start=load(confirm/"baseline.json")
    source_hashes=registration["source_sha256"]
    bundle=confirm/"transport-snapshot.zip"
    assert registration["bundle_sha256"]==digest_file(bundle)
    with zipfile.ZipFile(bundle) as archive:
        for name,want in source_hashes.items():
            contents=archive.read(Path(name).name) if name.startswith("replay/") else (HERE.parent/name).read_bytes()
            assert hashlib.sha256(contents).hexdigest()==want, name
    assert digest_file(DEFAULT_BINARY)==load(HERE/"db-environment.json")["binary_sha256"]
    old={p.name:digest_file(p) for p in sorted(HERE.glob("db-block-*.json"))}
    assert old==start["original_block_sha256"]
    primary=load(HERE/"db-summary.json")
    repeated=load(confirm/"db-summary.json")
    result=[]
    expected=registration["order"]
    for i,(tier,order) in enumerate(expected,1):
        path=confirm/f"db-block-{i}.json"
        block=load(path)
        assert (block["block"],block["tier"],block["order"])==(i,tier,order)
        assert block["frozen_transport_sha256"]==source_hashes["replay/transport.py"]
        assert block["frozen_validation_sha256"]==source_hashes["replay/validation.py"]
        assert "".join(w["arm"] for w in block["windows"])==order
        for window in block["windows"]:
            stats=window_checks(window)
            summary=next(w for w in repeated["windows"] if w["block"]==i and w["arm"]==window["arm"])
            for name in stats:
                for p in ("p95_ms","p99_ms"):
                    assert stats[name][p]==summary["operator"][name][p]
            result.append({"block":i,"arm":window["arm"],"start_utc":window["start_utc"],"tier":tier,
                "operator":stats,"history_calls":len(window["history"]["calls"]),
                "pinned_exact":window["reader"]["exact_pinned"],
                "outstanding_at_release":window["reader"]["outstanding_at_release"],
                "outstanding_verified":window["reader"]["outstanding_verified"],
                "release_queue_bounds":window["reader"]["operator_write_transactions_in_queue_lower_upper"],
                "peak_wal_bytes":window["wal"]["peak_window_bytes"]})
    assert len(result)==12
    output={"registration_hashes_verified":True,"native_binary_sha256":digest_file(DEFAULT_BINARY),
            "frozen_module_sha256":{"transport":source_hashes["replay/transport.py"],"validation":source_hashes["replay/validation.py"]},
            "old_raw_files_unchanged":True,"first_block_sha256":old,
            "confirm_block_sha256":{p.name:digest_file(p) for p in sorted(confirm.glob("db-block-*.json"))},
            "windows":result,"file_ceilings_comparison":compare(primary,repeated)}
    save(confirm/"verification.json",output)
    print("verified registered source, 6 retained original files, 6 fixed-byte blocks, and 12 windows")


if __name__=="__main__":
    main()
