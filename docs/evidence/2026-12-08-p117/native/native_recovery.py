#!/usr/bin/env python3
"""Native restart, command readback and failed-output checkpoints for P117."""
import argparse
import json
import shutil
import subprocess
import time
import urllib.error
import urllib.request
import uuid
import zipfile
from pathlib import Path

from native_replay import CASES, DEFAULT_BINARY, HERE, REPO, checksums, discover, observe, read_json, sha, start, up, write_json


def fixture_sync(root, archives):
    shutil.copyfile(HERE / "replay_provider.py", root / "replay_provider.py")
    (root / "replay_provider.py").chmod(0o700)
    with zipfile.ZipFile(archives / "forge-refinement-replay-2026-12-07.zip") as z:
        for case in CASES:
            for name in z.namelist():
                if name.startswith(f"corpus/{case}/selected/") and name.endswith(".json"):
                    (root/"responses"/case/("selected-"+Path(name).name)).write_bytes(z.read(name))
    retained = {"reviewer_scope_plan":"reviews/proposal/reviewer-scope-plan.json",
                "proposal_decomposition_plan":"proposal/decomposition-plan.json",
                "implementation_plan":"implementation/plan.md","implementation_backlog":"implementation/backlog.yaml",
                "approved_proposal":"proposals/approved/proposal.md","implementation_progress":"implementation/progress.md",
                "implementation_self_assessment":"implementation/self-assessment.json","changed_files_manifest":"implementation/changed-files.json",
                "tests_result":"implementation/tests.json","audit_report":"audit/proposal-vs-implementation.json",
                "security_report":"security/report.json","docs_report":"docs/report.json","docs_delta":"docs/changed-files.json",
                "prepush_review_report":"review/prepush.json","implementation_review_summary":"review/implementation-summary.json"}
    for case, meta in read_json(root/"archive-manifest.json").items():
        for logical, name in retained.items():
            source=REPO/".chainworks"/"runs"/meta["run_id"]/name
            if source.is_file():
                shutil.copyfile(source,root/"responses"/case/("retained-"+logical))


def fields(client, root, run_id):
    resource = client.rpc("resources/read", {"uri": f"chainworks://runs/{run_id}/artifacts"})
    items = json.loads(resource["contents"][0]["text"])
    result = []
    for row in items:
        if row.get("name") not in ("idea_brief","proposal_current","proposal_revision_summary","proposal_feedback_coverage"):
            continue
        one = client.rpc("resources/read", {"uri":"artifact://"+row["id"]})
        body = json.loads(one["contents"][0]["text"])
        result.append({"name":row["name"],"id":row["id"],"sha256":row.get("checksum_sha256"),
                       "generation_id":row.get("artifact_generation_id"),"settlement":row.get("output_settlement"),
                       "resource_fields":sorted(body)})
    return result


def get_states(root, client):
    result = {}
    for name, cfg in read_json(root / "policy.json").items():
        if cfg.get("run_id"):
            result[name] = observe(client,root,name,cfg["run_id"])
    return result


def graphql_surface(client):
    query = "{__schema{queryType{fields{name}} mutationType{fields{name}}}}"
    req = urllib.request.Request(f"http://127.0.0.1:{client.port}/graphql",
        data=json.dumps({"query":query}).encode(),headers={"Content-Type":"application/json","Authorization":"Bearer "+client.token})
    try:
        with urllib.request.urlopen(req,timeout=10) as response:
            data=json.load(response)
    except urllib.error.HTTPError as error:
        return {"http_status":error.code}
    schema=(data.get("data") or {}).get("__schema") or {}
    return {"roots":{k:sorted(x["name"] for x in v["fields"]) for k,v in schema.items() if v},
            "errors":[e.get("message") for e in data.get("errors",[])]}


def finish(root, binary, archives):
    fixture_sync(root, archives)
    previous = read_json(root / "trace.json")
    report = {"initial_retry_commands":{},"approval":{},"route":{}}
    proc,client = up(root,binary)
    try:
        report["graphql_surface"]=graphql_surface(client)
        initial = get_states(root,client)
        report["before"] = initial
        identities = read_json(root/"archive-manifest.json")
        for case in CASES:
            rid = initial["refine-"+case]["id"]
            archive_pass = identities[case]["review_pass_id"]
            read_args = {"run_id":rid,"logical_name":"score_lift_backlog","version":archive_pass}
            write_args = {"run_id":rid,"expected_version":archive_pass,"idempotency_key":str(uuid.uuid7()),
                          "outputs":{"proposal_current_sha256":identities[case]["sha256"]["proposal-final.md"]}}
            probes = {name:client.call(name,args) for name,args in
                      (("artifacts.get_version",read_args),("artifacts.commit_generation",write_args))}
            report.setdefault("version_api_by_case",{})[case]={k:v.get("rpc_error",{}).get("code") for k,v in probes.items()}
        for tag, outcome in previous["retries"].items():
            report["initial_retry_commands"][tag] = {"accepted":outcome["reply"], "redelivered":client.call("stages.retry",outcome["request"])}
        canonical = read_json(root/"policy.json")["canonical-files"]["run_id"]
        report["read_existing_artifact_resource"] = fields(client,root,canonical)
        waiting = time.monotonic() + 210
        while time.monotonic() < waiting:
            states = get_states(root,client)
            for label, obs in states.items():
                step = [obs["status"],obs["current_state"]]
                route = report["route"].setdefault(label,[])
                if not route or route[-1] != step:
                    route.append(step)
            if not report["approval"]:
                inbox=client.call("approvals.list",{})
                pending=next((x for x in inbox if x["run_id"] == canonical and x.get("stage_id")=="state_3_initial_proposal_approval"),None)
                if pending:
                    command={"approval_id":pending["subject_id"],"resolution":"approve","caller_request_id":str(uuid.uuid4())}
                    delivery=client.discard_reply("approvals.resolve",command)
                    receipt_probe=client.call("approvals.list",{})
                    committed=all(x["subject_id"]!=pending["subject_id"] for x in receipt_probe)
                    report["approval"]={"command":command,"delivery":delivery,"removed_from_inbox_before_kill":committed,"before_pid":proc.pid}
                    if not committed:
                        raise RuntimeError("decision was still pending before crash")
                    proc.kill()
                    proc.wait(timeout=10)
                    report["approval"]["exit_code"]=proc.returncode
                    proc,client=up(root,binary)
                    report["approval"]["after_pid"]=proc.pid
                    report["approval"]["redelivered"]=client.call("approvals.resolve",command)
            report["after"]=states
            write_json(root/"native-recovery.json",report)
            settled=all(states[k]["current_state"]=="observed" or
                (states[k]["status"]=="blocked" and len(states[k]["agents"])>=2) for k in ("refine-p070-r14","refine-p106-r5"))
            gate_done=states["canonical-files"]["current_state"] not in ("state_1_idea_received","state_2_proposal_drafted","state_3_initial_proposal_approval")
            if settled and gate_done and states["canonical-files"]["status"]=="blocked":
                break
            time.sleep(3)
        for case in CASES:
            tag="refine-"+case
            rid=read_json(root/"policy.json")[tag]["run_id"]
            report.setdefault("artifact_readback",{})[case]=fields(client,root,rid)
        report["effects"]=client.call("effects.list",{"run_id":canonical})
        write_json(root/"native-recovery.json",report)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


def before_acceptance(root,binary):
    tag="refine-crash-before"
    proc,client=up(root,binary)
    report={}
    try:
        discover(client,root)
        rid,response=start(root,client,tag,"p070-r14","pause","refine")
        if not rid:
            raise RuntimeError(str(response)[:280])
        flag=root/"interrupted-provider.json"
        expiry=time.monotonic()+145
        while not flag.is_file() and time.monotonic()<expiry:
            time.sleep(.25)
        if not flag.is_file():
            raise RuntimeError("fixture did not reach pre-reply checkpoint")
        checkpoint=read_json(flag)
        if checkpoint["run"]!=rid:
            raise RuntimeError("checkpoint belongs to a different run")
        report["checkpoint"]=checkpoint
        report["before"]=observe(client,root,tag,rid)
        report["before_artifacts"]=fields(client,root,rid)
        proc.kill()
        proc.wait(timeout=10)
        report["exit_code"]=proc.returncode
        report["before_pid"]=proc.pid
        (root/"release-interrupted-provider").touch()
        policies=read_json(root/"policy.json")
        policies[tag]["mode"]="files"
        write_json(root/"policy.json",policies)
        proc,client=up(root,binary)
        report["after_pid"]=proc.pid
        local=root/"workspaces"/tag/".chainworks"/"runs"/rid
        report["files_after_restart"]={k:sha((local/k).read_bytes()) for k in
            ["proposals/current/proposal.md","proposals/current/revision-summary.md","reviews/proposal/feedback-coverage.json"] if (local/k).is_file()}
        report["after_restart"]=observe(client,root,tag,rid)
        expiry=time.monotonic()+145
        while time.monotonic()<expiry:
            current=observe(client,root,tag,rid)
            report["final"]=current
            write_json(root/"crash-before.json",report)
            if current["current_state"]=="observed":
                break
            if "retry" in report and current["status"]=="blocked" and len(current["agents"])>=2:
                break
            if current["status"]=="blocked" and "retry" not in report:
                stages=read_json(root/f"private-stages-{tag}.json")
                source=next((v for v in reversed(stages) if v["status"] in ("failed","interrupted","blocked")),None)
                if source:
                    args={"stage_execution_id":source["id"],"caller_request_id":str(uuid.uuid4())}
                    report["retry"]={"command":args,"reply":client.call("stages.retry",args)}
            time.sleep(2)
        report["final_artifacts"]=fields(client,root,rid)
        write_json(root/"crash-before.json",report)
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


def full_control(root,binary,archives):
    fixture_sync(root,archives)
    proc,client=up(root,binary)
    label="canonical-p070-file-followthrough"
    trace={"route":[],"approvals":[]}
    try:
        rid,reply=start(root,client,label,"p070-r14","files")
        if not rid:
            raise RuntimeError(str(reply)[:300])
        config=read_json(root/"policy.json")
        config[label]["one_archived_review_pass"]=True
        write_json(root/"policy.json",config)
        deadline=time.monotonic()+360
        while time.monotonic()<deadline:
            current=observe(client,root,label,rid)
            step=[current["status"],current["current_state"]]
            if not trace["route"] or trace["route"][-1]!=step:
                trace["route"].append(step)
            trace["final"]=current
            write_json(root/"full-control.json",trace)
            if current["status"] in ("completed","blocked","failed"):
                break
            if current["status"]=="waiting_approval":
                pending=next((x for x in client.call("approvals.list",{}) if x["run_id"]==rid),None)
                if pending and pending.get("subject_kind")=="stage_approval" and all(x["id"]!=pending["subject_id"] for x in trace["approvals"]):
                    command={"approval_id":pending["subject_id"],"resolution":"approve","caller_request_id":str(uuid.uuid4())}
                    trace["approvals"].append({"id":pending["subject_id"],"stage":pending.get("stage_id"),"reply":client.call("approvals.resolve",command)})
            time.sleep(2)
        trace["effects"]=client.call("effects.list",{"run_id":rid})
        write_json(root/"full-control.json",trace)
    finally:
        proc.terminate()
        proc.wait(timeout=15)


def verified_retry(root,binary,archives):
    from summarize import extra_run
    label="canonical-p070-file-followthrough"
    prior=read_json(root/"full-control.json")
    rid=prior["final"]["id"]
    if prior["final"]["current_state"]!="state_5_proposal_refined" or prior["final"]["status"]!="blocked":
        raise ValueError("the archived first-revision rejection must be present")
    # Preserve the readbacks at the failure point before subsequent snapshots replace them.
    initial_reports=read_json(root/f"private-report-{label}.json")["reports"]
    write_json(root/"first-full-evidence.json",extra_run(root,label))
    initial_failures=[x["failed_stage_evidence"]["failure_summary"] for x in initial_reports if "failed_stage_evidence" in x]
    ws=root/"workspaces"/label
    files={"proposal_current":"proposal_current","proposal_revision_summary":"proposal_revision_summary.json",
           "proposal_feedback_coverage":"proposal_feedback_coverage.json"}
    evidence={"run_id":rid,"before":prior["final"],"failure_before_retry":initial_failures,
              "candidate_sha256":{},"attached_fixture_sha256":{}}
    fixture_sync(root,archives)
    with zipfile.ZipFile(archives/"forge-acceptance-replay.zip") as z:
        sums=checksums(z)
        for logical, filename in files.items():
            member=f"trials/p070-r14/verified_status/{filename}"
            data=z.read(member)
            if sums[member]!=sha(data):
                raise ValueError(member)
            (root/"responses/p070-r14"/("verified-"+logical)).write_bytes(data)
            evidence["candidate_sha256"][logical]=sha(data)
    proposal=read_json(root/"responses/p070-r14/verified-proposal_current")
    rollout=proposal["rollout_contract_v1"]
    for path in [rollout["readback_fixture"],*rollout["negative_fixtures"].values()]:
        if not Path(path).is_relative_to("docs/evidence/rollout-contract") or ".." in Path(path).parts:
            raise ValueError(path)
        baseline=subprocess.check_output(["git","-C",REPO,"show",f"46cc685bd:{path}"])
        if baseline!=(REPO/path).read_bytes():
            raise ValueError(f"baseline/check-out fixture mismatch: {path}")
        (ws/path).parent.mkdir(parents=True,exist_ok=True)
        (ws/path).write_bytes(baseline)
        evidence["attached_fixture_sha256"][path]=sha(baseline)
    policies=read_json(root/"policy.json")
    policies[label]["verified_status"]=True
    write_json(root/"policy.json",policies)
    proc,client=up(root,binary)
    try:
        observe(client,root,label,rid)
        stage=next(s for s in reversed(read_json(root/f"private-stages-{label}.json")) if s["stage_id"]=="state_5_proposal_refined" and s["status"]=="failed")
        command={"stage_execution_id":stage["id"],"caller_request_id":str(uuid.uuid4()),
                 "operator_instruction":"Replay the archived verified_status revision and both matching receipts for the same review pass."}
        evidence["command"]=command
        evidence["reply"]=client.call("stages.retry",command)
        deadline=time.monotonic()+210
        evidence["route"]=[]
        while time.monotonic()<deadline:
            current=observe(client,root,label,rid)
            state=[current["status"],current["current_state"]]
            if not evidence["route"] or evidence["route"][-1]!=state:
                evidence["route"].append(state)
            evidence["after"]=current
            write_json(root/"verified-retry.json",evidence)
            if current["current_state"]=="state_4_proposal_reviewed":
                break
            stages=read_json(root/f"private-stages-{label}.json")
            if current["status"]=="blocked" and any(v["stage_id"]=="state_5_proposal_refined" and v["attempt_number"]>1 and v["status"]=="failed" for v in stages):
                break
            time.sleep(2)
        evidence["artifact_readback"]=fields(client,root,rid)
        evidence["effects"]=client.call("effects.list",{"run_id":rid})
        evidence["next_review_candidates"]={}
        with zipfile.ZipFile(archives/"forge-refinement-replay-2026-12-07.zip") as z:
            for name in z.namelist():
                if name.startswith("corpus/") and name.endswith("/case.json"):
                    case=json.loads(z.read(name))
                    if case.get("run_id")=="5130f641-768f-45e9-8562-015367637657":
                        evidence["next_review_candidates"][name]=case.get("reviewed_proposal_sha256")
        write_json(root/"verified-retry.json",evidence)
    finally:
        proc.terminate()
        proc.wait(timeout=15)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--root",type=Path,required=True)
    parser.add_argument("--archives",type=Path,required=True)
    parser.add_argument("--binary",type=Path,default=DEFAULT_BINARY)
    parser.add_argument("command",choices=["finish","crash-before","full-control","verified-retry"])
    options=parser.parse_args()
    root=options.root.resolve()
    if not root.is_relative_to(Path("/private/tmp")) or root==Path("/private/tmp"):
        raise ValueError("use only an isolated root under /private/tmp")
    if options.command=="finish":
        finish(root,options.binary,options.archives)
    elif options.command=="full-control":
        full_control(root,options.binary,options.archives)
    elif options.command=="verified-retry":
        verified_retry(root,options.binary,options.archives)
    else:
        before_acceptance(root,options.binary)
