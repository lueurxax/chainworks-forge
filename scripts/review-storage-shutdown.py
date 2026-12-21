"""Interrupt the held ACP invocations after sampling and verify the restarted owner."""
from collections import Counter
from contextlib import closing
import http.client
import json
import time
import uuid


SCHEMA = "postgresql_inflight_shutdown_v1"


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def snapshot(lab, runs, rejected):
    # The observer checks the disposable instance, database, owner and read-only
    # binding at connect. Take one consistent image of attempts and effects.
    with closing(lab.connection()) as conn:
        with conn:
            conn.execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            def rows(sql):
                return conn.execute(sql, [json.dumps(sorted(runs))]).dictionaries()

            work = rows("""SELECT w.id, w.run_id, w.status, w.attempt_count,
                       w.payload_json::jsonb->>'task_name' AS task,
                       w.payload_json::jsonb->'p058_claimed'->>'agent_execution_id' AS agent,
                       w.payload_json::jsonb->>'stage_execution_id' AS stage,
                       a.status AS agent_status, r.current_state, r.status AS run_status
                  FROM public.work_items w JOIN forge.runs r ON r.id=w.run_id
                  LEFT JOIN forge.agent_executions a
                    ON a.id=w.payload_json::jsonb->'p058_claimed'->>'agent_execution_id'
                 WHERE w.store_id=current_setting('chainworks.store_id') AND w.kind='invoke_agent'
                   AND w.stage_id='tail' AND w.run_id IN (SELECT json_array_elements_text(?::json))
                 ORDER BY w.id""")
            receipts = rows("""SELECT work_item_id,run_id,stage_id,attempt_count,agent_execution_id,receipt_id
                  FROM public.work_item_completions
                 WHERE store_id=current_setting('chainworks.store_id') AND kind='invoke_agent'
                   AND run_id IN (SELECT json_array_elements_text(?::json))
                 ORDER BY work_item_id,attempt_count""")
            published = rows("""SELECT run_id,generation,agent_execution_id,idempotency_key
                  FROM public.workflow_output_generations
                 WHERE store_id=current_setting('chainworks.store_id')
                   AND run_id IN (SELECT json_array_elements_text(?::json)) ORDER BY run_id,generation""")
            advances = rows("""SELECT w.id, w.run_id, w.status, w.attempt_count, c.receipt_id
                  FROM public.work_items w LEFT JOIN public.work_item_completions c
                    ON c.store_id=w.store_id AND c.kind=w.kind AND c.work_item_id=w.id
                   AND c.run_id=w.run_id AND c.attempt_count=w.attempt_count
                 WHERE w.store_id=current_setting('chainworks.store_id') AND w.kind='advance_run'
                   AND w.run_id IN (SELECT json_array_elements_text(?::json)) ORDER BY w.id,c.receipt_id""")
            attempts = rows("""SELECT a.id,a.stage_execution_id AS stage,a.status,a.completed_at
                  FROM forge.agent_executions a JOIN forge.stage_executions s ON s.id=a.stage_execution_id
                 WHERE s.stage_id='tail' AND s.run_id IN (SELECT json_array_elements_text(?::json))
                 ORDER BY a.id""")
            rejected_rows = conn.execute("""SELECT count(*) FROM public.publication_guards
                 WHERE store_id=current_setting('chainworks.store_id')
                   AND relation IN ('control_command_journal','control_command_idempotency')
                   AND facts->>'request_id'=?""",[rejected["request_id"]]).fetchone()[0]
    return dict(work=work, advances=advances, receipts=receipts, published=published, attempts=attempts, rejected_rows=rejected_rows)


def advances_settled(image):
    # A run can reach done before the handler which advanced it commits its
    # completion. Include newly enqueued continuations in the same DB snapshot.
    return bool(image["advances"]) and all(
        a["status"]=="completed" and a["attempt_count"]>0 and a["receipt_id"]
        for a in image["advances"])


def reconcile(proof, events, runs, publications):
    issues = {name: [] for name in ("missing_evidence","unresolved","duplicates","lost_work")}
    before, stopped, resumed = (proof[k] for k in ("before","stopped","resumed"))
    check(proof["schema_version"] == SCHEMA and proof["before_pid"] != proof["after_pid"]
          and proof["stop_code"] == 0 and proof["restart_stop_code"] == 0
          and 0 < proof["recovery_ms"] <= 120000, "incomplete in-flight restart")
    rejection = proof["rejected"]
    check(rejection["code"] == -32000 and rejection["message"]=="unauthorized"
          and rejection["stage_id"] in {w["stage"] for w in before["work"]} and all(str(uuid.UUID(rejection[k]))==rejection[k]
          for k in ("request_id","stage_id")), "missing pre-acceptance rejection")
    if any(image["rejected_rows"] != 0 for image in (before,stopped,resumed)):
        issues["unresolved"].append("rejection_recorded_as_command")
    starts = [e for e in events if e["stage"]=="tail" and e["type"]=="begin"]
    ends = Counter(e["agent_execution_id"] for e in events if e["stage"]=="tail" and e["type"]=="finish")
    check(all(e["type"] in ("begin","finish") for e in events if e["stage"]=="tail"),
          "unexpected tail action")
    expected = {(rid,"tail_"+role) for rid in runs for role in ("alpha","beta")}
    check(expected and all(not e["declared_names"] and not e["file_outputs_declared"] for e in starts),
          "changed tail specification")
    if len(starts)!=2*len(expected) or len(set(e["agent_execution_id"] for e in starts))!=len(starts):
        issues["missing_evidence"].append("peer_attempts")
    by_agent = {e["agent_execution_id"]:e for e in starts}
    initial = {w["id"]:w for w in before["work"]}
    after = {w["id"]:w for w in resumed["work"]}
    if len(initial)!=len(expected) or {(w["run_id"],w["task"]) for w in initial.values()}!=expected:
        issues["missing_evidence"].append("initial_claims")
    if not advances_settled(before) or not advances_settled(resumed):
        issues["unresolved"].append("advance_chain")
    original = {a["id"]:a for a in before["advances"]}
    advances = {a["id"]:a for a in resumed["advances"]}
    if (len(advances)!=len(resumed["advances"]) or len(original)!=len(before["advances"])
            or len(advances)!=len({a["receipt_id"] for a in advances.values()})):
        issues["duplicates"].append("advance")
    if any(advances.get(key)!=entry for key,entry in original.items()):
        issues["lost_work"].append("previous_advances")
    for key, item in initial.items():
        advance = "advance-after-invoke:"+key
        if advance in original or advances.get(advance,{}).get("run_id")!=item["run_id"]:
            issues["lost_work"].append(advance)
    if before != stopped:
        issues["unresolved"].append("interrupted_owner_changed")
    if initial.keys()!=after.keys():
        issues["lost_work"].append("restarted_claims")
    if len(initial)!=len(before["work"]) or len(after)!=len(resumed["work"]):
        issues["duplicates"].append("claim")
    old = before["receipts"]
    current = resumed["receipts"]
    if len(old)!=publications or len({c["receipt_id"] for c in old})!=publications:
        issues["missing_evidence"].append("initial_receipts")
    if len(before["published"])!=publications or before["published"]!=resumed["published"]:
        issues["unresolved"].append("unexpected_publication")
    if [r for r in current if r["stage_id"]!="tail"]!=old:
        issues["lost_work"].append("accepted_receipts")
    if len({r["receipt_id"] for r in current}) != len(current) or len(current)>publications+len(expected):
        issues["duplicates"].append("receipt")
    if {r["agent_execution_id"] for r in old}!={p["agent_execution_id"] for p in before["published"]}:
        issues["missing_evidence"].append("publication_receipt")
    original_agents = {w["agent"] for w in initial.values()}
    interrupted = {row["agent"]:row["stage"] for row in initial.values()}
    for a in before["attempts"]:
        if (a["status"]!="running" or a["completed_at"] is not None
                or a["stage"]!=interrupted.get(a["id"])):
            issues["unresolved"].append(a["id"])
    history = {a["id"]:a for a in resumed["attempts"]}
    if ({a["id"] for a in before["attempts"]}!=original_agents or len(before["attempts"])!=len(expected)
            or set(history)!=set(by_agent) or len(history)!=len(resumed["attempts"])):
        issues["missing_evidence"].append("attempt_history")
    for agent, attempt in history.items():
        if (attempt["stage"] != by_agent.get(agent,{}).get("stage_execution_id")
                or not attempt["completed_at"]
                or attempt["status"] != ("cancelled" if agent in original_agents else "completed")):
            issues["unresolved"].append(agent)
    if original_agents & ({c["agent_execution_id"] for c in current}|set(ends)):
        issues["unresolved"].append("interrupted_attempt_effect")
    for item, a in initial.items():
        b = after.get(item)
        if b is None:
            issues["lost_work"].append(item)
            continue
        if not (a["status"]==a["agent_status"]=="running" and a["current_state"]=="tail"
                and a["attempt_count"]>0 and b["attempt_count"]==a["attempt_count"]+1
                and a["agent"]!=b["agent"] and b["run_id"]==a["run_id"] and b["stage"]==a["stage"]
                and b["task"]==a["task"] and b["status"]==b["agent_status"]=="completed"
                and b["run_status"]=="completed" and b["current_state"]=="done"):
            issues["unresolved"].append(item)
        for w in (a,b):
            e = by_agent.get(w["agent"])
            if not e or (e["run_id"],e["stage_execution_id"],e["task"])!=(w["run_id"],w["stage"],w["task"]):
                issues["missing_evidence"].append(item)
        matches = [r for r in current if r["work_item_id"]==item]
        if len(matches)>1 or ends[b["agent"]]>1:
            issues["duplicates"].append(item)
        elif (len(matches)!=1 or ends[b["agent"]]!=1 or matches[0]["agent_execution_id"]!=b["agent"]
              or matches[0]["attempt_count"]!=b["attempt_count"] or matches[0]["run_id"]!=b["run_id"]
              or not matches[0]["receipt_id"] or matches[0]["stage_id"]!="tail"):
            issues["lost_work"].append(item)
    return dict(passed=not any(issues.values()), interrupted=len(initial), accepted=len(old),
                advances=len(advances), new_advances=len(advances)-len(original),
                resumed_receipts=len(current)-len(old), issues=issues)


def exercise(lab, output, runs, publications, wait_for, write):
    proof = dict(schema_version=SCHEMA, before_pid=lab.process.pid, store_id=lab.store_id)
    def active():
        events = [e for e in lab.log_events() if e["stage"]=="tail" and e["type"]=="begin"]
        return len(events)==2*len(runs)
    wait_for(active, timeout=60, description="all tail providers running before shutdown")
    # Send one valid retry target without a credential to this disposable
    # loopback listener. Only the typed authentication denial is evidence.
    rejection = dict(request_id=str(uuid.uuid4()))
    def ready():
        image = snapshot(lab,runs,rejection)
        return image if advances_settled(image) else None
    proof["before"] = wait_for(ready, timeout=60, description="settled advances and live invocations")
    rejection["stage_id"] = proof["before"]["work"][0]["stage"]
    payload = dict(jsonrpc="2.0",id=1,method="tools/call",params=dict(name="stages.retry",
                   arguments=dict(stage_execution_id=rejection["stage_id"],
                                  caller_request_id=rejection["request_id"])))
    with closing(http.client.HTTPConnection("127.0.0.1",lab.port,timeout=10)) as client:
        client.request("POST","/mcp",json.dumps(payload),
                       {"Content-Type":"application/json","Accept":"application/json"})
        response = client.getresponse()
        denial = json.loads(response.read())
        check(response.status==200 and "result" not in denial and denial["error"]["code"]==-32000
              and denial["error"]["message"]=="unauthorized", "missing typed authentication denial")
        proof["rejected"] = dict(**rejection,code=denial["error"]["code"],message=denial["error"]["message"])
    write(output/"running-claims.json",proof)
    lab.stop()
    proof["stop_code"] = lab.process.returncode
    proof["stopped"] = snapshot(lab,runs,rejection)
    write(output/"stopped-claims.json",proof)
    check(proof["stop_code"]==0, "daemon drain failed")
    start = time.monotonic_ns()
    # Only the resumed, independently authorized attempts can see this release.
    (lab.root/"release-tail").touch(exist_ok=False)
    lab.start()
    proof["after_pid"] = lab.process.pid
    def settled():
        image = snapshot(lab,runs,rejection)
        proof["resumed"] = image
        return image if advances_settled(image) and len(image["work"])==2*len(runs) and all(
            w["run_status"] in ("completed","failed","blocked","cancelled")
            or w["status"]=="failed" for w in image["work"]) else None
    try:
        wait_for(settled, timeout=120, description="resumed tail completions")
    finally:
        proof["recovery_ms"]=(time.monotonic_ns()-start)/1e6
        write(output/"resumed-claims.json",proof)
    lab.stop()
    proof["restart_stop_code"] = lab.process.returncode
    proof["resumed"] = snapshot(lab,runs,rejection)
    proof["decision"] = reconcile(proof,lab.log_events(),runs,publications)
    write(output/"shutdown.json",proof)
    check(proof["decision"]["passed"], "in-flight shutdown reconciliation failed")


def verify(home, window, read, digest):
    proof = read(home/"shutdown.json")
    fields = {"schema_version","before_pid","store_id","before","rejected"}
    witnesses = {}
    for name, additions in (("running",{}),("stopped",{"stop_code","stopped"}),
                            ("resumed",{"after_pid","resumed","recovery_ms"})):
        fields.update(additions)
        path = home/(name+"-claims.json")
        check(read(path)=={k:proof[k] for k in fields}, "changed in-flight snapshot")
        witnesses[name] = digest(path)
    lines = (home/"daemon.log").read_bytes()
    check(b"shutdown_admission_denied" not in lines and b"source_dispatch_stopping" not in lines,
          "unreconciled failure during worker drain")
    events = [read(path) for path in (home/"peer-events").glob("*.json")]
    runs = {e["run_id"] for e in window["accepted"]}
    result = reconcile(proof,events,runs,len(window["accepted"]))
    check(proof["decision"]==result and result["passed"] and proof["store_id"]==window["postgresql_owner"]
          and window["launches"][-2:]==[["daemon",proof["before_pid"],0],["daemon",proof["after_pid"],0]],
          "unverified shutdown results")
    owner = read(home/"postgresql-owner.json")
    check(proof["rejected"]["request_id"] not in {row["request_id"] for row in owner["operator_commits"]},
          "rejection found in committed actions")
    completed = {c["receipt_id"]:c for c in owner["completions"]}
    pending = {row["id"]:row for row in owner["advance_queue"] if row["run_id"] in runs}
    finished = [c for c in owner["completions"] if c["kind"]=="advance_run" and c["run_id"] in runs]
    check(len(finished)==len(pending)==result["advances"], "unexpected AdvanceRun count")
    for a in proof["resumed"]["advances"]:
        row = pending.get(a["id"])
        receipt = completed.get(a["receipt_id"])
        check(row and receipt and receipt["kind"]=="advance_run" and receipt["work_item_id"]==a["id"]
              and receipt["run_id"]==a["run_id"] and receipt["attempt_count"]==a["attempt_count"]
              and all(row[k]==a[k] for k in ("run_id","status","attempt_count")),
              "unverified AdvanceRun completion")
    for c in proof["resumed"]["receipts"]:
        witness = completed.get(c["receipt_id"])
        check(witness and all(witness.get(k)==v for k,v in c.items()),"missing independent completion")
    return dict(**result, sha256=digest(home/"shutdown.json"), snapshots_sha256=witnesses,
                rejected_without_effect=1, recovery_ms=proof["recovery_ms"])
