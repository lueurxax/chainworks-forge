"""Reproduce the native operator measurement. See protocol.md before running."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import datetime
import functools
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import tempfile
import zipfile

from forge_fixture import Client, Fixture, HERE, DEFAULT_BINARY, digest_file, wait_for

sys.path.insert(0, str(HERE.parent / "replay"))
from transport import ApiClient, FileClient, Conflict


BLOCKS = [(1, "FA"), (10, "AF"), (1, "AF"), (10, "FA"), (1, "FA"), (10, "AF")]
OPERATIONS = {"approve": "ResolveApproval", "retry": "RetryStage"}
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def save(path, obj):
    temp = path.with_suffix(".writing")
    temp.write_text(json.dumps(obj, separators=(",", ":"), allow_nan=False) + "\n")
    temp.replace(path)


def at(t):
    time.sleep(max(0, t - time.monotonic()))


def ms(zero):
    return round((time.monotonic() - zero) * 1000, 3)


def percentile(series, p):
    return sorted(series)[math.ceil(len(series) * p / 100) - 1] if series else None


def load_status(fixture, runs):
    rows = fixture.read("""SELECT count(*) AS agents,count(DISTINCT s.run_id) AS runs
                         FROM agent_executions a JOIN stage_executions s ON a.stage_execution_id=s.id
                         JOIN runs r ON r.id=s.run_id
                         WHERE s.stage_id='load' AND a.status='running' AND r.status='running'""")[0]
    live = []
    for _, workspace in runs:
        count = 0
        for marker in workspace.glob("active-*"):
            try:
                os.kill(int(marker.name.split("-")[1]), 0)
                count += 1
            except ProcessLookupError:
                pass
        live.append(count)
    rows["live_acp_pids"] = sum(live)
    rows["workspaces_with_two_live_agents"] = live.count(2)
    return rows


@functools.cache
def history_sources():
    default = (Path.home()/".codex/visualizations/2026/12/07/01a24f39-d1cc-7a30-94f6-f9042e148c58"
               /"forge-refinement-replay-2026-12-07.zip")
    archive = Path(os.environ.get("P117_REFINEMENT_ARCHIVE",default))
    with zipfile.ZipFile(archive) as source:
        return [source.read(f"corpus/{case}/inputs/proposal.md")
                for case in ("p070-r4","p070-r14","p106-r4","p106-r5")]


def body_for(lane, n):
    n = n - 1 if n % 3 == 2 else n
    size = 32768 if n % 4 == 0 else 4096
    original = history_sources()[(lane+n)%4]
    offset = (lane*97+n*389)%(len(original)-size+1)
    return original[offset:offset+size]


def command_request(client, case, zero, schedule, name, index):
    at(zero + schedule)
    row = {"command": name, "ordinal": index, "scheduled_ms": round(schedule*1000),
           "send_ms": ms(zero), "accepted": False}
    try:
        value = client.call(case["tool"], case["args"])
        row["accepted"] = (value.get("status") == "accepted" and
                           value.get("request_id") == case["args"]["caller_request_id"])
        if not row["accepted"]:
            row["error"] = str(value)[:380]
    except Exception as exc:
        row["error"] = str(exc)[:380]
        row["timeout"] = isinstance(exc, TimeoutError) or "timed out" in str(exc).lower()
        row["busy"] = any(marker in str(exc).lower() for marker in ("database is locked", "sqlite_busy", "busy exhausted"))
    row["reply_ms"] = ms(zero)
    row["latency_ms"] = round(row["reply_ms"]-row["send_ms"],3)
    return row


def verify(fixture, case, name):
    rows = fixture.read("SELECT id,command_type,result_status FROM command_journal WHERE request_id=?",
                        (case["args"]["caller_request_id"],))
    correct = len(rows) == 1 and rows[0]["command_type"] == OPERATIONS[name] and rows[0]["result_status"] == "completed"
    if name == "approve":
        decisions = fixture.read("SELECT decision FROM approvals WHERE id=?", (case["args"]["approval_id"],))
        domain_ok = len(decisions) == 1 and decisions[0]["decision"] in ("approved", "granted")
    else:
        attempts = fixture.read("SELECT status,attempt_number FROM stage_executions WHERE run_id=? ORDER BY attempt_number",
                                (case["run"],))
        domain_ok = len(attempts) == 2 and attempts[0]["status"] == "skipped" and attempts[1]["attempt_number"] == 2
    return correct, domain_ok, rows[0]["id"] if correct else None


def writer_timings(fixture, offset, *, epoch_zero=None, rebuilds=None):
    timings = {}
    active = None
    with (fixture.root/"daemon.log").open("rb") as stream:
        stream.seek(offset)
        for line in stream:
            line = ANSI.sub("", line.decode(errors="replace"))
            if epoch_zero is not None and ("Full projection rebuild complete" in line or "DbWriter: committed" in line or
                                           "DbWriter: executing write" in line):
                entry_ms=(datetime.datetime.fromisoformat(line.split(" ",1)[0].replace("Z","+00:00")).timestamp()-epoch_zero)*1000
                if rebuilds is not None and "Full projection rebuild complete" in line:
                    found=re.search(r"run_id=([0-9a-f-]{36})",line)
                    if found:
                        rebuilds.setdefault(found[1],[]).append(entry_ms)
                elif "DbWriter: committed" in line and active:
                    fingerprint=re.search(r"write_id_hash=([0-9a-f]{16})",line)
                    if fingerprint and fingerprint[1]==active[1]:
                        timings[active[1]]["writer_commit_ms"]=round(entry_ms,3)
            if "DbWriter: executing write" in line:
                match = re.search(r'operation_name="(command\.(?:ResolveApproval|RetryStage))".*?write_id_hash=([0-9a-f]{16}).*?queue_wait_ms=(\d+)', line)
                active = (match[1], match[2]) if match else None
                if match:
                    timings[match[2]] = {"queue_wait_ms": int(match[3])}
                    if epoch_zero is not None:
                        timings[match[2]]["writer_execution_start_ms"]=round(entry_ms,3)
            elif active and "sqlite write lock acquired" in line and f'db_operation="{active[0]}"' in line:
                match = re.search(r"write_lock_wait_ms=(\d+) busy_retries=(\d+)", line)
                if match:
                    timings[active[1]].update(lock_wait_ms=int(match[1]), busy_retries=int(match[2]))
    return timings


def freeze_transport(root):
    source=HERE.parent/"replay/transport.py"
    sandbox_module=root/"frozen-p117-transport.py"
    if not sandbox_module.exists():
        shutil.copyfile(source,sandbox_module)
        shutil.copyfile(source.with_name("validation.py"),root/"validation.py")
    spec=importlib.util.spec_from_file_location("p117_frozen_transport",sandbox_module)
    module=importlib.util.module_from_spec(spec)
    validation_spec=importlib.util.spec_from_file_location("validation",root/"validation.py")
    validation=importlib.util.module_from_spec(validation_spec)
    validation_spec.loader.exec_module(validation)
    previous=sys.modules.get("validation")
    try:
        sys.modules["validation"]=validation
        spec.loader.exec_module(module)
    finally:
        if previous is None:
            sys.modules.pop("validation",None)
        else:
            sys.modules["validation"]=previous
    return module


def run_window(fixture, background, tier, arm, prefix, sidecar=None, transport=None,
               *, store_factory=None, conflict_error=None, event_hook=None):
    """Measure native operations and one history transport. Hooks run on the coordinator thread.

    An external store factory creates independent clients. Each supports seed, put,
    exact-version get, list_keys and close. A stale expected version raises conflict_error.
    Hook results must be JSON serializable and safe to publish. Context names the case,
    profile, relative monotonic time and the accepted version/hash per history scope.
    """
    observations=[]
    def observe(phase, zero=None, heads=None):
        if event_hook is None:
            return
        mapped={f"run-{i}":{"version":v,"sha256":h} for i,(v,h) in (heads or {}).items()}
        context={"arm":arm,"profile":tier,"prefix":prefix,"relative_ms":ms(zero) if zero else None,"heads":mapped}
        start=time.monotonic()
        value=event_hook(phase,context)
        observations.append({"phase":phase,"context":context,"duration_ms":ms(start),"result":value})
    observe("setup")
    pairs = fixture.command_targets(20, prefix)
    clients = [Client(fixture.port, fixture.token) for _ in range(40)]
    file_type,api_type,conflict_type=(transport.FileClient,transport.ApiClient,transport.Conflict
                                      ) if transport else (FileClient,ApiClient,Conflict)
    if conflict_error is not None:
        conflict_type=conflict_error
    new_store = store_factory or ((lambda: file_type(fixture.root/"workspaces"/("file-"+prefix)))
                 if arm == "F" else (lambda: api_type(sidecar or fixture.database)))
    if sidecar is not None or store_factory is not None:
        # Initialize an empty backend before creating simultaneous clients.
        boot=new_store()
        try:
            boot.list_keys("initialize-before-load")
        finally:
            boot.close()
    stores = [new_store() for _ in range(tier)]
    reader_store = new_store()
    racers = [new_store(),new_store()]
    seed_heads={}
    for i, store in enumerate(stores):
        initial_body=body_for(i,-1)
        store.seed(f"run-{i}", {"history":initial_body})
        seed_heads[i]=(1,hashlib.sha256(initial_body).hexdigest())
    for store in racers:
        store.list_keys("race")  # finish starting the adapter before t0
    lock = threading.Lock()
    receipt_heads = {}
    wal_path = Path(str(fixture.database)+"-wal")
    wal = lambda: wal_path.stat().st_size if wal_path.exists() else 0
    telemetry = []
    publications = []
    processes = []
    reader = sqlite3.connect(f"{fixture.database.as_uri()}?mode=ro", uri=True)
    reader.execute("BEGIN")
    reader.execute("SELECT count(*) FROM command_journal").fetchone()
    baseline = wal()
    aux_reader = None
    aux_samples = []
    aux = {}
    if sidecar is not None:
        aux_path = Path(str(sidecar)+"-wal")
        aux_wal = lambda: aux_path.stat().st_size if aux_path.exists() else 0
        aux_reader = sqlite3.connect(f"{sidecar.as_uri()}?mode=ro",uri=True)
        aux_reader.execute("BEGIN")
        aux_reader.execute("SELECT count(*) FROM p117_versions").fetchone()
        aux["baseline_bytes"] = aux_wal()
    observe("before_window",heads=seed_heads)
    trace_offset = (fixture.root/"daemon.log").stat().st_size
    zero = time.monotonic()+.25
    epoch_zero=time.time()+(zero-time.monotonic())
    def publish(i):
        scope, store = f"run-{i}", stores[i]
        current = 1
        for tick in range(100):
            at(zero + tick*.10)
            replay = tick % 5 == 4
            if not replay:
                n = current
                body = body_for(i, n)
                expected = current
                idem = f"version-{n}"
            start = ms(zero)
            receipt = store.put(scope,"history",expected,idem,body)
            end = ms(zero)
            if not replay:
                current += 1
            assert receipt["version"] == current and receipt["sha256"] == hashlib.sha256(body).hexdigest()
            with lock:
                publications.append([i,tick,start,end,current,replay])
                receipt_heads[i] = (current,receipt["sha256"])
        # Verify every generation against original bytes outside the timed interval.
        return current
    def race(actor):
        at(zero+2.25)
        try:
            receipt = racers[actor].put("race","same-head",0,f"actor-{actor}",bytes([actor])*4096)
            return {"actor":actor,"outcome":"accepted","hash":receipt["sha256"]}
        except conflict_type:
            return {"actor":actor,"outcome":"conflict"}
    def monitor():
        out = []
        health_client = Client(fixture.port,fixture.token)
        t = 0
        while time.monotonic() < zero+10:
            at(zero+t*.025)
            out.append([ms(zero),wal()])
            if aux_reader is not None:
                aux_samples.append([ms(zero),aux_wal()])
            if t % 20 == 0:
                processes.append([ms(zero),load_status(fixture,background)])
            if t % 40 == 0:
                stats = health_client.call("storage.write_pressure",{})
                snap = (stats.get("latestSnapshot") or {}).get("payload",{}).get("rollup",{})
                telemetry.append({"time_ms":ms(zero),"freshness_age_ms":stats.get("freshness",{}).get("ageMs"),
                    "queue_depth":snap.get("totalQueued"),"lanes":{v["lane"]:v["queuedDepth"] for v in snap.get("lanes",[])}})
            t += 1
        return out
    try:
        with ThreadPoolExecutor(max_workers=44+tier) as pool:
            watcher = pool.submit(monitor)
            writes = [pool.submit(publish,i) for i in range(tier)]
            races = [pool.submit(race,i) for i in range(2)]
            scheduled = []
            for index, pair in enumerate(pairs):
                for position, name in enumerate(("approve","retry")):
                    ordinal = 2*index+position
                    scheduled.append((pair[name],pool.submit(command_request,clients[ordinal],pair[name],
                                     zero,1+ordinal*.12,name,index)))
            at(zero+3.65)
            with lock:
                heads = dict(receipt_heads)
            exact_pinned = all(hashlib.sha256(reader_store.get(f"run-{i}","history",v)).hexdigest()==sha
                               for i,(v,sha) in heads.items())
            observe("pinned_exact",zero,heads)
            at(zero+4)
            before_release = wal()
            reader.rollback()
            if aux_reader is not None:
                aux["release_bytes"] = aux_wal()
                aux_reader.rollback()
            release_ms = ms(zero)
            with lock:
                release_heads=dict(receipt_heads)
            if event_hook:
                observe("reader_release",zero,release_heads)
            at(zero+5)
            post_one = wal()
            if aux_reader is not None:
                aux["post_release_1s_bytes"] = aux_wal()
            if event_hook:
                with lock:
                    after_heads=dict(receipt_heads)
                observe("post_release_1s",zero,after_heads)
            race_results = [future.result() for future in races]
            final_versions = [future.result() for future in writes]
            timeline = watcher.result()
            end_wal = wal()
            if aux_reader is not None:
                aux["end_stream_bytes"] = aux_wal()
            if event_hook:
                with lock:
                    stream_heads=dict(receipt_heads)
                observe("end_stream",zero,stream_heads)
            requests = [(case,fut.result()) for case,fut in scheduled]
        with lock:
            end_heads = dict(receipt_heads)
        exact_results = []
        for i,version in enumerate(final_versions):
            scope = f"run-{i}"
            for gen in range(1,version+1):
                expected = body_for(i,-1 if gen==1 else gen-1)
                assert reader_store.get(scope,"history",gen)==expected
            exact_results.append([i, version, end_heads[i][1]])
        winner = next(x for x in race_results if x["outcome"]=="accepted")
        race_ok = (sum(x["outcome"]=="conflict" for x in race_results)==1 and
                   hashlib.sha256(reader_store.get("race","same-head")).hexdigest()==winner["hash"])
        observe("verified",zero,end_heads)
        rebuilds={}
        traces = writer_timings(fixture,trace_offset,epoch_zero=epoch_zero,rebuilds=rebuilds)
        for case,row in requests:
            row["journal_unique"], row["state_verified"], journal_id = verify(fixture,case,row["command"])
            if journal_id:
                journal_hash = hashlib.sha256(journal_id.encode()).hexdigest()[:16]
                row.update(traces.get(journal_hash,{}))
                if "writer_commit_ms" in row:
                    completion=[t for t in rebuilds.get(case["run"],[]) if row["writer_commit_ms"]<=t<=row["reply_ms"]+.5]
                    row["last_full_rebuild_to_reply_ms"]=round(row["reply_ms"]-max(completion),3) if completion else None
            row["overlapping_history_calls"] = sum(start <= row["reply_ms"] and end >= row["send_ms"]
                                  for _,_,start,end,_,_ in publications)
        pending = [row for _,row in requests if row["send_ms"]<=release_ms<=row["reply_ms"]]
        queued_bounds=[sum(r["writer_execution_start_ms"]-r["queue_wait_ms"]-rounding<=release_ms<=r["writer_execution_start_ms"]
                         for _,r in requests if "writer_execution_start_ms" in r) for rounding in (0,1)]
        peak_pinned = max([baseline,before_release]+[v for t,v in timeline if t<=release_ms])
        extra = {}
        if aux:
            aux["pinned_peak_bytes"] = max([aux["baseline_bytes"],aux["release_bytes"]]+[v for t,v in aux_samples if t<=release_ms])
            aux["pinned_growth_bytes"] = aux["pinned_peak_bytes"]-aux["baseline_bytes"]
            aux["peak_window_bytes"] = max([aux["end_stream_bytes"]]+[v for _,v in aux_samples])
            extra = {"sidecar_wal":aux,"sidecar_wal_sample_ms_bytes":aux_samples}
        if event_hook:
            extra["external_observations"]=observations
        return {"background_runs":tier,"arm":arm,"operator":[r for _,r in requests],
                **extra,
                "start_utc":datetime.datetime.fromtimestamp(epoch_zero,datetime.timezone.utc).isoformat(),
                "process_samples":processes,"writer_samples":telemetry,"wal_sample_ms_bytes":timeline,
                "wal":{"baseline_bytes":baseline,"pinned_peak_bytes":peak_pinned,"pinned_growth_bytes":peak_pinned-baseline,
                       "release_bytes":before_release,"post_release_1s_bytes":post_one,"end_stream_bytes":end_wal,
                       "peak_window_bytes":max([end_wal]+[v for _,v in timeline])},
                "reader":{"release_ms":release_ms, "outstanding_at_release":len(pending),
                          "outstanding_verified":sum(r["journal_unique"] and r["state_verified"] for r in pending),
                          "operator_write_transactions_in_queue_lower_upper":queued_bounds,
                          "marked_versions_at_release":[release_heads[i][0] for i in sorted(release_heads)],
                          "last_outstanding_reply_after_release_ms":max((r["reply_ms"]-release_ms for r in pending),default=None),
                          "exact_pinned":exact_pinned and len(heads)==tier,"pinned_head_versions":[heads[i][0] for i in sorted(heads)]},
                "history":{"calls":sorted(publications),"all_version_bytes_verified":True,"end_heads":exact_results,
                           "race":race_results,"race_verified":race_ok}}
    finally:
        reader.close()
        if aux_reader is not None:
            aux_reader.close()
        for store in stores+[reader_store]+racers:
            store.close()


def run_block(i,tier,order,binary,transport):
    f = Fixture(binary)
    try:
        f.start()
        runs = [f.launch(f"load-{i}", "load") for i in range(tier)]
        def all_active():
            return load_status(f,runs)=={"agents":2*tier,"runs":tier,"live_acp_pids":2*tier,"workspaces_with_two_live_agents":tier}
        wait_for(all_active, timeout=160, interval=.25, description=f"{tier} actual runs and {2*tier} ACP processes")
        print(f"block {i} start {tier} runs {2*tier} active ACP",flush=True)
        out = []
        for arm in order:
            out.append(run_window(f,runs,tier,arm,f"w{i}{arm}",transport=transport))
            print(f"block {i} {arm} done",flush=True)
        return {"block":i,"tier":tier,"order":order,"windows":out,
                "frozen_transport_sha256":digest_file(Path(transport.__file__)),
                "frozen_validation_sha256":digest_file(Path(transport.__file__).with_name("validation.py"))}
    finally:
        f.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,default=DEFAULT_BINARY)
    parser.add_argument("--blocks",nargs="*",type=int,default=list(range(1,7)))
    parser.add_argument("--out",type=Path,required=True,help="Directory for a new independent measurement")
    parser.add_argument("--transport-bundle",type=Path,help="Use the exact two modules from a registered immutable ZIP")
    opt=parser.parse_args()
    opt.out.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(dir="/private/tmp",prefix="p117-transport-") as scratch:
        if opt.transport_bundle:
            with zipfile.ZipFile(opt.transport_bundle) as bundle:
                for member,target in (("transport.py","frozen-p117-transport.py"),("validation.py","validation.py")):
                    (Path(scratch)/target).write_bytes(bundle.read(member))
        transport=freeze_transport(Path(scratch))
        for i in opt.blocks:
            tier,order=BLOCKS[i-1]
            data=run_block(i,tier,order,opt.binary,transport)
            save(opt.out/f"db-block-{i}.json",data)
