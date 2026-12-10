#!/usr/bin/env python3
"""Export an allowlisted native result. No prompt, response body, bearer or raw log is copied."""
import argparse
import collections
import hashlib
import json
import subprocess
from pathlib import Path

from native_replay import CASES, DEFAULT_BINARY, HERE, REPO, read_json, sha, write_json


def file_hash(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def manifest_sources(root):
    manifest = read_json(root / "archive-manifest.json")
    for case in CASES:
        files = root / "responses" / case
        member_ids = {row["id"] for row in read_json(files / "score-lift-backlog.json")["items"]}
        coverage = read_json(files / "feedback-coverage.json")
        counts = collections.Counter(v for k, values in coverage.items()
            if k.startswith("backlog_items_") for v in values if isinstance(v,str))
        missing = sorted(member_ids - counts.keys())
        manifest[case]["coverage_filing"] = {"backlog_ids":len(member_ids),"distinct_bucket_ids":len(counts),
            "duplicate_bucket_ids":sorted(k for k,n in counts.items() if n>1),
            "absent_bucket_ids":missing,"unlisted_ids_in_notes":[i for i in missing if i in str(coverage.get("notes"))]}
    return manifest


def extra_run(root,label):
    p=root/f"private-current-{label}.json"
    if not p.exists():
        return None
    c=read_json(p)
    reports=read_json(root/f"private-report-{label}.json")["reports"]
    return {"id":c["id"],"state":c.get("current_state"),"status":c.get("status"),"workflow_snapshot":c["workflow_snapshot_hash"],
            "stages":[{k:s.get(k) for k in ("stage_id","id","attempt_number","status","settlement_kind")} for s in read_json(root/f"private-stages-{label}.json")],
            "failure_summaries":[v["failed_stage_evidence"]["failure_summary"] for v in reports if v.get("failed_stage_evidence")],
            "candidates":[{k:t.get(k) for k in ("when","result","required_artifacts","missing_artifacts")} for v in reports if isinstance(v.get("workflow_conflict"),dict) for t in (v["workflow_conflict"].get("candidate_transitions") or [])],
            "agents":[{"role":a["agent_id"],"profile":a.get("backend_profile_id"),"provider":a["provider"],"status":a["status"],
                       "missing":(a.get("discovery_diagnostics") or {}).get("missing_required_output_count"),
                       "stale":(a.get("discovery_diagnostics") or {}).get("stale_output_count")}
                       for v in reports for a in v.get("agent_executions") or []]}


def verify_rollout_candidate(full_root, source):
    if not source.is_file():
        return None
    contract=json.loads(source.read_bytes())["rollout_contract_v1"]
    snapshot=full_root/"candidate-rollout-contract.json"
    write_json(snapshot,contract)
    validator=REPO/"scripts/lint-rollout-contract"
    result=subprocess.run([validator,snapshot],capture_output=True,text=True)
    references=[contract["readback_fixture"],*contract["negative_fixtures"].values()]
    # Validate exactly the candidate served by this test, using the full checkout's project fixtures.
    return {"proposal_sha256":file_hash(source),"validator_sha256":file_hash(validator),"exit_code":result.returncode,
            "stdout":result.stdout.splitlines(),"fixture_hashes":{path:file_hash(REPO/path) for path in references}}


def summarize(root,archives,out,checkpoint_root,cohort_root,full_root):
    bins = {"packaged":DEFAULT_BINARY,
            "cached_debug":Path.home()/"Library/Caches/Chainworks Forge/cargo-target/debug/control-plane"}
    full_workflow="examples/workflows/full-mvp-live.yaml"
    catalog="examples/agents/agents.yaml"
    policy="examples/agents/codex-model-variant-matrix.v1.json"
    raw=read_json(root/"discovery.json")
    result={"executable_sha256":{k:file_hash(v) for k,v in bins.items() if v.is_file()},
        "packaged_git_revision":"46cc685bd9d65dc5fc2108fa214b8aabbc1a64f5",
        "checkout_git_revision":subprocess.check_output(["git","-C",REPO,"rev-parse","HEAD"],text=True).strip(),
        "checkout_inputs":{k:{"sha256":file_hash(REPO/k),"bytes":(REPO/k).stat().st_size} for k in (full_workflow,catalog,policy)},
        "packaged_inputs":{k:{"sha256":file_hash(root/k),"bytes":(root/k).stat().st_size} for k in (full_workflow,catalog,policy)},
        "zip_sha256":{n:file_hash(archives/n) for n in ("forge-refinement-replay-2026-12-07.zip","forge-acceptance-replay.zip")},
        "cases":manifest_sources(root),"mcp":{"tool_count":len(raw["tools"]),"tools":sorted(raw["tools"]),
        "resource_templates":[v["uriTemplate"] for v in raw["templates"]["resourceTemplates"]],
        "candidate_calls":{k:v["rpc_error"]["code"] for k,v in raw.items() if k.startswith("artifacts.")}},
        "runs":{},"input_binding":"existing frozen full-mvp-live (file paths)",
        "fixture_events":[]}
    for label, config in read_json(root/"policy.json").items():
        if not config.get("run_id") or not (root/f"private-current-{label}.json").exists():
            continue
        current=read_json(root/f"private-current-{label}.json")
        stages=read_json(root/f"private-stages-{label}.json")
        reports=read_json(root/f"private-report-{label}.json").get("reports",[])
        evidence={"id":config["run_id"], "archive_case":config["archive_case"],"status":current["status"],
            "current_state":current.get("current_state"),"snapshot":current.get("workflow_snapshot_hash"),
            "catalog":current.get("catalog_snapshot_hash"),
            "stages":[{k:s.get(k) for k in ("stage_id","id","attempt_number","status","settlement_kind")} for s in stages],
            "failures":[], "artifact_index":[]}
        runroot=root/"workspaces"/label/".chainworks"/"runs"/config["run_id"]
        evidence["sampled_canonical_files"]={k:{"bytes":(runroot/k).stat().st_size,"sha256":file_hash(runroot/k)}
            for k in ("context/idea.md","state/run-state.json","summaries/orchestrator.md","proposals/current/proposal.md",
                      "proposals/current/revision-summary.md","reviews/proposal/feedback-coverage.json","release/delivery-receipt.json")
            if (runroot/k).is_file()}
        for item in reports:
            if item.get("failed_stage_evidence"):
                failure=item["failed_stage_evidence"]
                evidence["failures"].append({k:failure.get(k) for k in ("stage_id","stage_attempt_number","failure_class","failure_summary","raw_outputs_exist")})
            if item.get("workflow_conflict"):
                conflict=item["workflow_conflict"]
                if isinstance(conflict,dict):
                    evidence["transition_diagnostic"]={k:conflict[k] for k in ("conflict_kind","kind","status","classification","reason","reason_code","current_state_id") if k in conflict}
            for a in item.get("agent_executions") or []:
                details=a.get("discovery_diagnostics") or {}
                evidence.setdefault("dispatch",[]).append({"agent":a["agent_id"],"profile":a["backend_profile_id"],"provider":a["provider"],
                    "status":a["status"],"stale":details.get("stale_output_count"),"missing":details.get("missing_required_output_count")})
        rows=read_json(root/f"private-artifacts-{label}.json")
        for row in rows:
            if row.get("name") in ("idea_brief","proposal_current","proposal_revision_summary","proposal_feedback_coverage","delivery_receipt"):
                evidence["artifact_index"].append({k:row.get(k) for k in ("name","id","checksum_sha256","artifact_generation_id","source_generation_verified","output_settlement")})
        result["runs"][label]=evidence
    for line in (root/"provider-events.jsonl").read_text().splitlines():
        e=json.loads(line)
        result["fixture_events"].append({k:e[k] for k in ("case","run","stage","declared","outputs","prompt_sha256")})
        if e.get("fixture_sources"):
            result["fixture_events"][-1]["fixture_sources"]=e["fixture_sources"]
    for name in ("native-recovery","crash-before"):
        if (root/(name+".json")).is_file():
            data=read_json(root/(name+".json"))
            if name=="native-recovery":
                result[name]={k:data.get(k) for k in ("approval","route","initial_retry_commands","read_existing_artifact_resource","artifact_readback","graphql_surface","version_api_by_case")}
                eff=data.get("effects")
                result[name]["effects_count"]=len(eff["effects"]) if isinstance(eff,dict) and isinstance(eff.get("effects"),list) else None
            else:
                result[name]=data
    if checkpoint_root:
        result["crash-before"]=read_json(checkpoint_root/"crash-before.json")
        result["crash-before"]["final_run"]=extra_run(checkpoint_root,"refine-crash-before")
        checkpoint_catalog=read_json(checkpoint_root/"discovery.json")
        result["checkpoint_binary_compatibility"]={"processes":[json.loads(x) for x in (checkpoint_root/"processes.jsonl").read_text().splitlines()],
            "same_mcp_tools":sorted(checkpoint_catalog["tools"])==sorted(raw["tools"]),
            "same_resource_templates":checkpoint_catalog["templates"]==raw["templates"]}
    if cohort_root:
        result["second_archived_full_pair"]={k:extra_run(cohort_root,k) for k in ("canonical-p106-api","canonical-p106-files")}
        result["second_archived_full_pair"]["provider_declared_and_written"]=[{k:e[k] for k in ("run","declared","outputs")}
            for e in map(json.loads,(cohort_root/"provider-events.jsonl").read_text().splitlines())]
    if full_root and (full_root/"full-control.json").exists():
        additional=read_json(full_root/"full-control.json")
        result["full_control_followthrough"]={k:additional.get(k) for k in ("route","approvals","effects")}
        prior=full_root/"first-full-evidence.json"
        result["full_control_followthrough"]["run"]=read_json(prior) if prior.is_file() else extra_run(full_root,"canonical-p070-file-followthrough")
        if additional.get("effects") is not None:
            result["full_control_followthrough"]["rollout_recheck_with_available_project_fixtures"]=verify_rollout_candidate(full_root,full_root/"responses/p070-r14/proposal-final.md")
        if (full_root/"provider-events.jsonl").is_file():
            result["full_control_followthrough"]["provider"]=[{k:e[k] for k in ("run","stage","declared","outputs","fixture_sources","unavailable") if k in e}
                for e in map(json.loads,(full_root/"provider-events.jsonl").read_text().splitlines())]
        if (full_root/"verified-retry.json").is_file():
            verified=read_json(full_root/"verified-retry.json")
            verified["run_readback"]=extra_run(full_root,"canonical-p070-file-followthrough")
            verified["rollout_recheck"]=verify_rollout_candidate(full_root,full_root/"responses/p070-r14/verified-proposal_current")
            result["full_control_verified_retry"]=verified
    write_json(out,result)


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--root",type=Path,required=True)
    parser.add_argument("--archives",type=Path,required=True)
    parser.add_argument("--checkpoint-root",type=Path)
    parser.add_argument("--cohort-root",type=Path)
    parser.add_argument("--full-root",type=Path)
    parser.add_argument("--output",type=Path,default=HERE/"native-results.json")
    args=parser.parse_args()
    summarize(args.root,args.archives,args.output,args.checkpoint_root,args.cohort_root,args.full_root)
