"""Supplementary unmodified Forge control with no companion history writer."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import datetime
from pathlib import Path
import re
import sqlite3
import threading
import time

from forge_fixture import Client, Fixture, HERE, DEFAULT_BINARY, wait_for
from measure import ANSI, at, command_request, freeze_transport, load_status, ms, run_window, save, verify, writer_timings


def catalog(fixture):
    out={}
    for surface in ("resources/list","resources/templates/list"):
        try:
            response=fixture.client.rpc(surface,{})
            out[surface]=[i.get("uri") or i.get("uriTemplate") or i.get("name")
                          for entries in response.values() if isinstance(entries,list) for i in entries]
        except RuntimeError as err:
            out[surface]={"error":str(err)[:300]}
    tools=fixture.client.known
    out["tool_names"]=sorted(tools)
    out["command_schemas"]={n:tools[n]["inputSchema"]["required"] for n in ("stages_retry","approvals_resolve")}
    return out


def native_window(fixture,runs):
    tier=len(runs)
    pairs=fixture.command_targets(20,f"native-{tier}")
    clients=[Client(fixture.port,fixture.token) for _ in range(40)]
    holder=sqlite3.connect(f"{fixture.database.as_uri()}?mode=ro",uri=True)
    holder.execute("BEGIN")
    holder.execute("SELECT COUNT(*) FROM command_journal").fetchone()
    wal_path=Path(str(fixture.database)+"-wal")
    wal=lambda:wal_path.stat().st_size
    baseline=wal()
    offset=(fixture.root/"daemon.log").stat().st_size
    t0=time.monotonic()+.2
    epoch_zero=time.time()+(t0-time.monotonic())
    def monitor():
        samples=[];live=[];tick=0
        while time.monotonic()<t0+10:
            at(t0+tick*.025)
            samples.append([ms(t0),wal()])
            if tick%20==0:
                live.append([ms(t0),load_status(fixture,runs)])
            tick+=1
        return samples,live
    try:
        with ThreadPoolExecutor(max_workers=41) as pool:
            watch=pool.submit(monitor);jobs=[]
            for i,pair in enumerate(pairs):
                for pos,name in enumerate(("approve","retry")):
                    idx=2*i+pos
                    jobs.append((pair[name],pool.submit(command_request,clients[idx],pair[name],t0,1+idx*.12,name,i)))
            at(t0+4)
            release_wal=wal()
            holder.rollback()
            release=ms(t0)
            at(t0+5)
            one=wal()
            samples,live=watch.result()
            end=wal()
            rows=[(c,job.result()) for c,job in jobs]
        traces=writer_timings(fixture,offset)
        ids={}
        import hashlib
        for case,row in rows:
            row["journal_unique"],row["state_verified"],jid=verify(fixture,case,row["command"])
            if jid:
                h=hashlib.sha256(jid.encode()).hexdigest()[:16]
                ids[h]=row
                row.update(traces.get(h,{}))
        # Native logs stamp execution start and truncate its wait to whole ms.
        upper=lower=0
        with (fixture.root/"daemon.log").open("rb") as stream:
            stream.seek(offset)
            for raw in stream:
                line=ANSI.sub("",raw.decode(errors="replace"))
                if "DbWriter: executing write" not in line:
                    continue
                match=re.search(r"write_id_hash=([0-9a-f]{16}).*?queue_wait_ms=(\d+)",line)
                if not match or match[1] not in ids:
                    continue
                start=(datetime.datetime.fromisoformat(line.split(" ",1)[0].replace("Z","+00:00")).timestamp()-epoch_zero)*1000
                wait=int(match[2]);ids[match[1]]["writer_execution_start_ms"]=round(start,3)
                lower+=int(start-wait<=release<=start)
                upper+=int(start-wait-1<=release<=start)
        outstanding=[row for _,row in rows if row["send_ms"]<=release<=row["reply_ms"]]
        return {"background_runs":tier,"operator":[r for _,r in rows],"process_samples":live,"wal_sample_ms_bytes":samples,
                "wal":{"baseline_bytes":baseline,"pinned_peak_bytes":max([baseline,release_wal]+[w for t,w in samples if t<=release]),
                       "release_bytes":release_wal,"post_release_1s_bytes":one,"end_stream_bytes":end,"peak_window_bytes":max(w for _,w in samples)},
                "reader_release":{"relative_ms":release,"network_requests_outstanding":len(outstanding),
                       "last_outstanding_reply_after_release_ms":max((r["reply_ms"]-release for r in outstanding),default=None),
                       "operator_write_transactions_in_queue_lower_bound":lower,
                       "operator_write_transactions_in_queue_upper_bound":upper}}
    finally:
        holder.close()


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,default=DEFAULT_BINARY)
    parser.add_argument("--out",type=Path,default=HERE/"db-native-control.json")
    parser.add_argument("--placement-only",action="store_true")
    parser.add_argument("--start-gate",type=Path,help="Optional external marker; wait after fixture startup, before any placement timing")
    args=parser.parse_args()
    fixture=Fixture(args.binary)
    try:
        fixture.start()
        data={"catalog":catalog(fixture),"windows":[]}
        runs=[]
        for tier in ([10] if args.placement_only else [1,10]):
            while len(runs)<tier:
                runs.append(fixture.launch(f"background-{len(runs)}","load"))
            wait_for(lambda:load_status(fixture,runs)["workspaces_with_two_live_agents"]==tier,
                     timeout=210,interval=.25,description=f"{2*tier} real ACP providers")
            if args.placement_only:
                print("post hoc placement ready: 20 active fixture ACP",flush=True)
                break
            data["windows"].append(native_window(fixture,runs))
            print("native-only control",tier,"complete",flush=True)
            save(args.out,data)
            from trace import collect
            collect(fixture.root,data["windows"],args.out.with_name("db-approval-trace.json"))
        placements=[]
        transport=freeze_transport(fixture.root)
        if args.start_gate:
            print("waiting for external placement start",flush=True)
            wait_for(args.start_gate.is_file,timeout=2400,interval=.25,description="explicit measurement window")
        for arm in ("F","S","A"):
            sidecar=fixture.root/"version-sidecar.db" if arm=="S" else None
            # With no pinned long reader between arms, reset physical high water.
            with sqlite3.connect(fixture.database,timeout=2) as checkpoint:
                baseline_reset=list(checkpoint.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone())
            window=run_window(fixture,runs,10,arm,"placement-"+arm,sidecar=sidecar,transport=transport)
            placements.append({"placement":arm,"main_checkpoint_before_setup":baseline_reset,"window":window})
            save(args.out.with_name("db-placement.json"),{"order":"FSA","windows":placements,
                 "frozen_module_sha256":{p.name:__import__("hashlib").sha256(p.read_bytes()).hexdigest()
                    for p in (Path(transport.__file__),fixture.root/"validation.py")}})
            print("post hoc placement",arm,"complete",flush=True)
    finally:
        fixture.close()
