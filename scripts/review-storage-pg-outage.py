#!/usr/bin/env python3
"""Exercise the sealed owner through two real server and daemon restarts."""
from pathlib import Path
import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT / "scripts"))
from review_storage_pg import ADVANCE, FIRST_NATIVE, approval, native, pending, proof, require, restart, session
gate = native._module(ROOT / "scripts/review-storage-gate.py")
load = native._module(ROOT / "scripts/review-storage-load.py")


class Lab(load.PostgresLab):
    def read(self, sql, args=()):
        # Reuse the registered command, reviewer and provider checks against
        # the same records, including the order of every source admission.
        # Select the complete custody query before translating legacy JSON
        # expressions. The relay uses the exact frozen query as its selector.
        if sql == load.LIVE_SCOPES:
            return super().read(sql, args)
        if sql.startswith("SELECT 1 FROM execution_source_scopes "):
            # The live grant is retired after completion. Count every observed
            # launch using its persistent custody record, including retired grants.
            records = super().read("""SELECT c.scope_id,c.execution_facts_json,c.observation_json
                FROM public.execution_source_custody c
                WHERE c.store_id=current_setting('chainworks.store_id')
                    AND c.execution_facts_json::jsonb->>'run_id'=? AND c.observed_at IS NOT NULL""", args)
            for record in records:
                facts = json.loads(record["execution_facts_json"])
                observation = json.loads(record["observation_json"])
                require(facts["run_id"] == args[0] and observation["scope_id"] == record["scope_id"]
                        and observation["agent_execution_id"] == facts["agent_execution_id"]
                        and observation["provider"] == facts["provider"], "provider observation changed")
            return records
        if "confined_graph_json FROM review_source_release_admissions" in sql:
            sql = sql.replace("confined_graph_json FROM", "confined_graph_json,rowid AS admission_order FROM")
        return super().read(sql.replace("json_extract(", "forge.field("), args)

    def refuse_start(self, case):
        # Launch the exact production artifact. Never substitute a test entry.
        env = self._environment()
        if case == "missing":
            del env[session.CONFIG]
        if case == "malformed":
            Path(env[session.CONFIG]).write_text("{")
        log = self.root / "daemon.log"
        offset = log.stat().st_size
        with log.open("ab") as out:
            self.process = self.start_session_process([str(self.binary)], cwd=self.root, env=env,
                stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
            until = time.monotonic() + session.STARTUP_SECONDS
            while self.process.poll() is None:
                with socket.socket() as check:
                    check.settimeout(session.POLL_SECONDS)
                    require(check.connect_ex((session.LOOPBACK, self.port)) != 0, "API opened during refused startup")
                require(time.monotonic() < until, "startup did not refuse unavailable authority")
                time.sleep(session.POLL_SECONDS)
        with log.open("rb") as stream:
            stream.seek(offset)
            tail = stream.read()
        tag = session.STARTUP_ERRORS[case]
        require(self.process.returncode == 1 and tag.encode() in tail, "unexpected startup refusal " + case)
        return dict(case=case, tag=tag, pid=self.process.pid, exit_code=self.process.returncode,
                    log_start=offset, log_bytes=len(tail), log_sha256=hashlib.sha256(tail).hexdigest())

    def disconnect(self):
        if self.observer is not None:
            self.observer.close()
            self.observer = None


def snapshot(container, lab):
    # Omit private custody keys and operational counters. Read all original
    # authority tables from one snapshot. The retired change feed has no role
    # in this owner. A missing relation or owner fails the proof.
    names = (*native.TABLES, "session_stores", *proof.EXECUTION_TABLES,
             *(name for name in proof.AUTHORITY_TABLES if name != "publication_changes"),
             "principal_release_admissions")
    require(len(names) == len(set(names)) and set(names) <= set(gate.POSTGRES["TABLES"]), "unexpected relations")
    parts = [f"'{name}',(SELECT coalesce(jsonb_agg(to_jsonb(t)),'[]') FROM public.{name} t WHERE store_id=:'store')"
             for name in names]
    sql = "BEGIN READ ONLY; SELECT jsonb_build_object(" + ",".join(parts) + "); COMMIT;"
    rows = json.loads(subprocess.check_output(
        ["docker","exec","-i",container,"psql","-XqAtw","-v","ON_ERROR_STOP=1",
         "-v","store="+str(uuid.UUID(lab.store_id)),"-U","postgres","-d","review_storage","-f","-"],
        input=sql,text=True,timeout=native.QUERY_TIMEOUT))
    store, = rows["session_stores"]
    expected = hashlib.sha256(("forge-postgresql-execution-v1:" + lab.store_id).encode()).hexdigest()
    require(store["import_sha256"] == expected and store["store_id"] == lab.store_id
            and len(rows["execution_frontiers"]) == 1, "wrong execution owner")
    return rows


def settled(container, lab, runs):
    def sample():
        rows = snapshot(container,lab)
        if any(w["run_id"] in runs and w["status"] in ("running","pending") for w in rows["work_items"]):
            return None
        if any(p["run_id"] in runs and p["revision"] != p["applied_revision"] for p in rows["run_progress"]):
            return None
        if any(not any(p["run_id"]==run for p in rows["run_progress"]) for run in runs):
            return None
        return rows
    return load.wait_for(sample,timeout=session.GATE_SECONDS,interval=proof.POLL_SECONDS,
                         description="durable completion and progress")


def effect(container, lab, run, request, before, ack):
    results = []
    for replay in (False,True):
        if replay:
            require(approval.submit(lab,request)==ack,"replay changed response")
        rows = settled(container,lab,{run})
        state = {"binding":rows["session_stores"][0],
                 "agents":lab.read("SELECT s.run_id,s.stage_id,a.id,a.status FROM agent_executions a "
                                   "JOIN stage_executions s ON s.id=a.stage_execution_id "
                                   "WHERE s.run_id=? ORDER BY a.id",(run,))}
        command = restart._effect(lab,container,state,rows,run,request)
        proof._verify_recovery(before,rows,[],run,command)
        public = session._public(lab,run,rows)
        results.append({"command":command,"public":public,"observed":session._release_counts(lab,run)})
        before=rows
    require(results[0]==results[1],"replay changed command, provider handoff or public state")
    return dict(results[0],acknowledgement_sha256=ack,replayed=True)


def custody(lab):
    # Compare every observed launch without exporting private keys or runtime paths.
    row, = lab.read("""SELECT encode(sha256(convert_to(COALESCE(jsonb_agg(
                    to_jsonb(c)-'custody_key' ORDER BY scope_id)::text,'[]'),'UTF8')),'hex') AS digest
                FROM public.execution_source_custody c
                WHERE store_id=current_setting('chainworks.store_id')""")
    return row["digest"]


def stopped(lab, container, owner):
    # A PostgreSQL reader cannot poll after the deliberate server stop.
    # Drain observed peers and prove there is no live execution left to relay.
    require(lab.relay is not None, "private ACP observer required")
    lab.relay.stop()
    require(not lab.relay.scopes and not lab.read(load.LIVE_SCOPES,(lab.process.pid,)),
            "provider still active at outage cut")
    lab.custody_before_stop = custody(lab)
    lab.disconnect()
    restart._stop_store(gate,container,owner,lab.postgres_port)


def bind_observer(port):
    # _ready checks the owner label and loopback mapping of this container.
    # Docker can change its published port on restart. Keep the instance UUID
    # fixed so the observer still refuses a different PostgreSQL installation.
    require(1024 < int(port) < 65536 and int(port) != 5432, "unexpected outage port")
    url=f"postgres://postgres@127.0.0.1:{int(port)}/review_storage"
    os.environ.update(REVIEW_STORAGE_TEST_DATABASE_URL=url,CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES=url)


def resume(lab, container, owner, before):
    session._inspect(gate,container,owner,running=False)
    gate.docker("start",container)
    lab.postgres_port=session._ready(gate,container,owner,load)
    bind_observer(lab.postgres_port)
    instance,=lab.read("SELECT current_setting('chainworks.test_instance') AS id")
    require(instance["id"]==os.environ["REVIEW_STORAGE_TEST_INSTANCE"],"changed PostgreSQL installation")
    require(custody(lab)==lab.custody_before_stop,"provider custody changed across offline window")
    rows=snapshot(container,lab)
    require(session._digests(rows)==session._digests(before),"committed rows differ after server restart")
    return rows


def crash(lab):
    pid=lab.process.pid
    lab.stop(crash=True)
    require(lab.process.returncode==-signal.SIGKILL,"daemon was not killed")
    return pid


def no_dispatch(lab,run):
    # PostgreSQL is down. Check all drained peer events, then compare
    # every durable command and provider session before the next daemon boot.
    require(not any(event["run_id"]==run for event in lab.log_events()),"provider released offline")


def manual(lab, label):
    name = "proposal_review_alpha"
    catalog = load.generic_catalog({name: ".json"}, profiles={"alpha": "codex_writer_high"})
    task = {"agent": "alpha", "task": "review", "inputs": [], "outputs": [name]}
    states = {
        "ready": {"type": "manual_gate", "label": "Ready", "owner": "alpha", "approval": "required",
                  "transitions": [{"to": "review", "when": "approval.granted == true"}]},
        "review": {"label": "Review", "owner": "alpha", "run": {"sequence": [task]},
                   "transitions": [{"to": "done", "when": "true"}]},
        "done": {"type": "end", "label": "Done", "owner": "alpha"},
    }
    workflow = load.frozen_mode({"schema_version": 1, "workflow": {"id": "session-recovery", "name": label},
                                 "initial_state": "ready", "states": states}, "api")
    body = {"review_pass_id": "pass-0", "score": 8.0,
            "items": [{"id": "item-0", "item_revision": 1, "summary": "Session restart readback"}]}
    work = {"outputs": {name: lab.put(json.dumps(body).encode())}, "submit": True}
    plan = {"mode": "api", "stages": {"review": {"tasks": {"review": work}}}}
    result, _ = lab.spawn(label, workflow, catalog, plan, "Exercise session storage recovery")
    run = result["id"]
    requested = load.wait_for(
        lambda: lab.read("SELECT id FROM approvals WHERE run_id=? AND decision='requested'", (run,)),
        timeout=session.GATE_SECONDS, description="session recovery approval")
    require(lab.read("SELECT backend,state,epoch FROM review_storage_routes WHERE run_id=?", (run,)) ==
            [{"backend":"postgresql_v1","state":"active","epoch":1}], "missing native route")
    return run, {"approval_id": requested[0]["id"], "resolution": "approve", "caller_request_id": str(uuid.uuid4())}


def healthy(lab,label):
    run,request=manual(lab,label)
    approval.submit(lab,request)
    complete(lab,run)
    return run


def complete(lab,run):
    load.wait_for(lambda: lab.read("SELECT 1 FROM runs WHERE id=? AND status='completed'",(run,)),
                  timeout=session.GATE_SECONDS, description="original work did not finish")


def pending_work(snapshot,run,request):
    key = request["caller_request_id"]
    guards = snapshot["publication_guards"]
    journal, = [g for g in guards if g["relation"] == "control_command_journal"
                and g["facts"]["request_id"] == key]
    lease, = [g for g in guards if g["relation"] == "control_command_idempotency"
              and g["facts"]["request_id"] == key]
    decision, = [g for g in guards if g["relation"] == "control_approvals" and g["identity"] == request["approval_id"]]
    outcome = json.loads(lease["facts"]["outcome_json"])
    require(decision["facts"]["decision"] == "granted" and lease["facts"]["lease_state"] == "committed"
            and lease["facts"]["command"] == "approvals.resolve" and outcome["decision"] == "approve"
            and journal["facts"]["result_status"] == "completed" and journal["facts"]["command_type"] == "ResolveApproval"
            and journal["identity"] == journal["facts"]["id"] == outcome["journal_id"]
            and journal["facts"]["run_id"] == outcome["run_id"] == decision["facts"]["run_id"] == run
            and outcome["request_id"] == key and outcome["approval_id"] == request["approval_id"],
            "pending continuation has no matching grant")
    item = outcome["advance_work_item_id"]
    row, = [w for w in snapshot["work_items"] if w["id"] == item]
    require(row["run_id"] == run and row["kind"] == ADVANCE and row["status"] == "pending"
            and row["queue_rowid"] >= FIRST_NATIVE and row["attempt_count"] == 0
            and row["started_at"] is None and row["completed_at"] is None
            and json.loads(row["payload_json"]) == {"run_id": run}, "advance was not pending")
    require(not any(c["work_item_id"] == item for c in snapshot["work_item_completions"])
            and len([w for w in snapshot["work_items"] if w["id"] == item]) == 1,
            "approval advance duplicated or completed before release")
    return {"id": item, "queue_rowid": row["queue_rowid"], "run_id": run, "request_id": key,
            "journal_id": journal["identity"], "command_sha256": session._hash([journal, lease, decision]),
            "row_sha256": session._hash(row)}


def run_outage(lab, container, owner, setup, budget):
    live=healthy(lab,"healthy-before")
    run,request=manual(lab,"blocked-offline")
    search=proof._search(lab,load,setup["run_id"])
    prior=settled(container,lab,{live,run})
    public=session._public(lab,live,prior)
    review=session._review(lab,load,setup)
    before=settled(container,lab,{live,run})
    proof._prove_live(before,live)
    pages=proof._search_receipt(before,search)
    control=approval.local_control(lab,run,request)
    approval.pending(control,before,run,request)
    require(session._release_counts(lab,run)==approval.NO_RELEASE,"premature release")
    start=time.monotonic()
    stopped(lab,container,owner)
    refusal=approval.refuse(lab,request)
    denial=proof._search_refusal(lab,search)
    original_pid=crash(lab)
    no_dispatch(lab,run)
    refused=[lab.refuse_start("offline")]
    no_dispatch(lab,run)
    restored=resume(lab,container,owner,before)
    require(proof._search_receipt(restored,search)==pages,"search cursor lost during restart")
    for case in ("missing","malformed"):
        refused.append(lab.refuse_start(case))
        no_dispatch(lab,run)
        require(session._digests(snapshot(container,lab))==session._digests(before)
                and approval.local_control(lab,run,request)==control
                and session._release_counts(lab,run)==approval.NO_RELEASE,"invalid startup changed authority")
    lab.start()
    require(lab.process.pid!=original_pid,"daemon pid reused")
    recovered=settled(container,lab,{live,run})
    proof._verify_recovery(before,recovered,[],run,None)
    proof._prove_live(recovered,live)
    pending_control=approval.local_control(lab,run,request)
    approval.pending(pending_control,recovered,run,request)
    require(control==pending_control and session._release_counts(lab,run)==approval.NO_RELEASE,
            "approval or release before explicit retry")
    require(proof._search_receipt(recovered,search)==pages and proof._search(lab,load,setup["run_id"])==search,
            "cursor or pages changed after restart")
    require(session._public(lab,live,recovered)==public and session._review(lab,load,setup)==review,
            "readback changed before retry")
    ack=approval.submit(lab,request)
    complete(lab,run)
    result=effect(container,lab,run,request,recovered,ack)
    fresh=healthy(lab,"healthy-after")
    final=settled(container,lab,{live,run,fresh})
    proof._prove_live(final,fresh)
    session._public(lab,fresh,final)
    proof._verify_recovery(recovered,final,[],run,result["command"])
    elapsed=(time.monotonic()-start)*1000
    require(elapsed<=budget,"offline recovery exceeded RTO")
    return dict(result,challenge=refusal,search_refusal_sha256=denial,search=pages,
                original_pid=original_pid,restarted_pid=lab.process.pid,startup_denials=refused,
                fresh_run=fresh,review=review,before=session._digests(before),restored=session._digests(restored),
                recovery_ms=elapsed)


def run_pending(lab, container, owner, budget):
    run,request=manual(lab,"pending-advance")
    ready=settled(container,lab,{run})
    approval.pending(approval.local_control(lab,run,request),ready,run,request)
    session._inspect(gate,container,owner,running=True)
    with pending._paused_claim(container,load,lab.store_id,run) as waiting:
        ack=approval.submit(lab,request)
        load.wait_for(waiting,timeout=session.ATTEMPT_SECONDS,description="held pending claim")
        before=snapshot(container,lab)
        work=pending_work(before,run,request)
        require(session._release_counts(lab,run)==approval.NO_RELEASE,"premature handoff")
        start=time.monotonic()
        stopped(lab,container,owner)
        pid=crash(lab)
    no_dispatch(lab,run)
    restored=resume(lab,container,owner,before)
    proof._verify_recovery(before,restored,[],run,None)
    require(work==pending_work(restored,run,request),"substituted pending continuation")
    pending._remove_pause(container,run)
    lab.start()
    require(lab.process.pid!=pid,"pending restart reused daemon pid")
    complete(lab,run)
    result=effect(container,lab,run,request,before,ack)
    require(result["command"]["advance_work_item_id"]==work["id"]
            and result["command"]["journal_id"]==work["journal_id"],"pending grant replaced")
    elapsed=(time.monotonic()-start)*1000
    require(elapsed<=budget,"pending recovery exceeded RTO")
    return dict(result,work=work,original_pid=pid,restarted_pid=lab.process.pid,
                before=session._digests(before),restored=session._digests(restored),
                recovery_ms=elapsed,trigger_removed_before_restart=True)


def main(directory,seed):
    require("DOCKER_HOST" not in os.environ and gate.docker("context","inspect","--format",
            "{{.Endpoints.docker.Host}}").startswith("unix://"),"local Docker context required")
    root=directory.resolve(strict=True)
    out=root/"outage"
    out.mkdir(mode=0o700)
    build=load.read(root/"build-receipt.json")
    binary=root/"control-plane"
    budgets=load.read(native.BUDGETS)
    require(not binary.is_symlink() and build["source_sha256"]==gate.fingerprint()
            and build["binary_sha256"]==gate.digest(binary) and build["budgets"]==budgets,
            "candidate identity or budgets changed")
    require(shutil.disk_usage(root).free>=budgets["minimum_free_disk_bytes"],"insufficient disk")
    owner=uuid.uuid4().hex
    volumes=set()
    report={"schema_version":"postgresql_execution_outage_v1","source_sha256":build["source_sha256"],
            "binary_sha256":build["binary_sha256"],"budget_ms":budgets["rto_seconds"]*1000,
            "manifest_sha256":gate.digest(seed/"manifest.json"),"passed":False}
    try:
        try:
            name="chainworks-review-storage-"+uuid.uuid4().hex[:12]
            cid=gate.ATTESTATION["start_fixture"](gate.docker,(
                "run","--detach","--pull=never","--name",name,
                "--cap-drop=ALL","--security-opt=no-new-privileges","--user","postgres",
                "-e","POSTGRES_HOST_AUTH_METHOD=trust","-e","POSTGRES_DB=review_storage",
                "--publish","127.0.0.1::5432",gate.IMAGE),out,owner)
            inspected=session._inspect(gate,cid,owner,running=True)
            require(inspected["Name"]=="/"+name and all(m["Type"]=="volume" and
                    re.fullmatch("[a-f0-9]{64}",m["Name"]) for m in inspected["Mounts"]),"unverified mounts")
            volumes.update(m["Name"] for m in inspected["Mounts"])
            port=session._ready(gate,cid,owner,load)
            os.environ["REVIEW_STORAGE_TEST_INSTANCE"]=gate.POSTGRES["provision_disposable"](cid,port,restart_owner=owner)
            bind_observer(port)
            lab=Lab(binary,port)
            try:
                setup=load.restore_accepted_seed(seed,lab)
                report.update(store_id=lab.store_id,seed_seal=lab.recovery_point["seal"]["sha256"])
                lab.start()
                report["offline"]=run_outage(lab,cid,owner,setup,report["budget_ms"])
                report["pending"]=run_pending(lab,cid,owner,report["budget_ms"])
                lab.stop()
                require(lab.process.returncode==0,"unclean shutdown")
                report["confirmed_frontier"]=lab.admin("receipt")
            finally:
                lab.collect_and_close(out)
                report["launches"] = lab.launch_witnesses()
                require(not lab.root.exists() and (lab.process is None or lab.process.poll() is not None),
                        "unconfirmed daemon cleanup")
        finally:
            session._drain(gate,owner,out,volumes)
        require(gate.digest(seed/"manifest.json")==report["manifest_sha256"]
                and gate.fingerprint()==report["source_sha256"] and gate.digest(binary)==report["binary_sha256"],
                "outage inputs changed")
        report.update(passed=True,cleanup_verified=True)
    finally:
        load.write(out/"recovery.json",report)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gate",type=Path,required=True)
    parser.add_argument("--accepted-seed",type=Path,required=True)
    args=parser.parse_args()
    main(args.gate,args.accepted_seed)
