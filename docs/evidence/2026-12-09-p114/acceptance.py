#!/usr/bin/env python3
"""Registered P114 retained-draft comparisons. Tool-free Ollama; native runtime proof stays separate."""
from __future__ import annotations

import copy
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import time
import urllib.request

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
MODEL = "qwen3.8:27b-dflash2-nvfp4"
MODEL_DIGEST = "101561134c0159bc01bccaa939fdea35c8e885bb16ad6654d3255fa0dd481c41"
HOST = "http://127.0.0.1:11434"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
NAMES = ("proposal_current", "proposal_revision_summary", "proposal_feedback_coverage")
SOURCE_NAMES = ("proposal_current", "proposal_revision_summary.json", "proposal_feedback_coverage.json")
PRIMARY = ("p070-r14", "p070-r4", "p106-r5")
EVALUATION_SEED = 913
WRITER_OUTPUT_CAP = 32768
GRADER_OUTPUT_CAP = 16384


class UnknownInferenceOutcome(RuntimeError):
    """The request may have executed; retain evidence and never resend automatically."""


class InferenceEvidenceError(RuntimeError):
    """Durable measurement failed; continuing inference would hide required evidence."""


def compact(value) -> bytes:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()


def sha(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def file_sha(path:Path)->str:
    value=hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda:stream.read(1024*1024),b""):value.update(chunk)
    return value.hexdigest()


def load(path: Path):
    return json.loads(path.read_bytes())


def save(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".writing")
    temporary.write_bytes(json.dumps(value, ensure_ascii=False, indent=2, allow_nan=False).encode() + b"\n")
    temporary.replace(path)


def put_slot(document, slot: list, value) -> None:
    for key in slot[:-1]:
        document = document[key]
    document[slot[-1]] = value


def allowed_change(base: dict, candidate: dict, slot: list) -> bool:
    before, after = copy.deepcopy(base), copy.deepcopy(candidate)
    try:
        put_slot(before, slot, {"p114_authorized_slot": True})
        put_slot(after, slot, {"p114_authorized_slot": True})
    except (KeyError, IndexError, TypeError):
        return False
    return before == after


def grade_issues(packet: dict, grade: dict) -> list[str]:
    issues = []
    if not isinstance(grade, dict):
        return ["grader response must be an object"]
    if set(grade) != {"reviewed_outputs", "grades", "cross_output_consistency", "external_wait_preservation", "fidelity"}:
        issues.append("grader response must use the exact blind assessment shape")
    reviewed = grade.get("reviewed_outputs", [])
    if not isinstance(reviewed, list) or set(reviewed) != set(NAMES) or len(reviewed) != 3:
        issues.append("grader must explicitly assess all three outputs")
    rows = grade.get("grades")
    if not isinstance(rows, list):
        return issues + ["grades must be an array"]
    ids = [row.get("id") for row in rows if isinstance(row, dict)]
    if len(ids) != len(rows) or len(ids) != len(set(ids)) or set(ids) != set(packet["rubric"]):
        issues.append("grades must classify every original rubric ID exactly once")

    def evidence_issues(evidence, require_all=False):
        found, errors = set(), []
        if not isinstance(evidence, list) or not evidence:
            return ["nonempty source-addressed evidence is required"]
        for item in evidence:
            if not isinstance(item, dict) or item.get("output") not in NAMES:
                errors.append("evidence must name a candidate output")
                continue
            output, pointer, quote = item["output"], item.get("pointer"), item.get("quote")
            if not isinstance(pointer, str) or not isinstance(quote, str) or not quote or len(quote) > 512:
                errors.append("evidence requires a bounded quote and JSON Pointer")
                continue
            value = packet["candidate"][output]
            try:
                if pointer:
                    if not pointer.startswith("/"):
                        raise ValueError("pointer")
                    for part in pointer[1:].split("/"):
                        if re.search(r"~(?:[^01]|$)", part):
                            raise ValueError("pointer escape")
                        key = part.replace("~1", "/").replace("~0", "~")
                        if isinstance(value, list):
                            if not key.isascii() or not key.isdecimal() or (len(key) > 1 and key.startswith("0")):
                                raise ValueError("array index")
                            value = value[int(key)]
                        else:
                            value = value[key]
                forms = [value] if isinstance(value, str) else [compact(value).decode(), json.dumps(value, ensure_ascii=False)]
                if not any(quote in form for form in forms):
                    raise ValueError("quote")
                found.add(output)
            except (KeyError, IndexError, TypeError, ValueError):
                errors.append("evidence pointer or quote does not match the candidate")
        if require_all and found != set(NAMES):
            errors.append("cross-output assessment needs evidence from all three outputs")
        return errors

    for row in rows:
        if not isinstance(row, dict):
            continue
        if row.get("grade") not in {"full", "partial", "unresolved"}:
            issues.append("grade must be full, partial or unresolved")
        if not isinstance(row.get("rationale"), str) or not row["rationale"].strip():
            issues.append("each grade requires a source-based rationale")
        issues.extend(evidence_issues(row.get("evidence")))
    for field, values in [
        ("cross_output_consistency", {"consistent", "inconsistent", "uncertain"}),
        ("external_wait_preservation", {"preserved", "lost", "not_applicable", "uncertain"}),
        ("fidelity", {"preserved", "regressed", "uncertain"}),
    ]:
        result = grade.get(field)
        if not isinstance(result, dict) or result.get("verdict") not in values or not isinstance(result.get("rationale"), str) or not result["rationale"].strip():
            issues.append(f"{field} requires an explicit verdict and rationale")
        elif field == "cross_output_consistency":
            issues.extend(evidence_issues(result.get("evidence"), require_all=True))
    external = any(row.get("status") == "external_hold" or row.get("owner_class") == "external_prerequisite_owner"
                   for row in packet["source_backlog"]["items"])
    wait = grade.get("external_wait_preservation")
    if external and isinstance(wait, dict) and wait.get("verdict") == "not_applicable":
        issues.append("source external waits must be assessed")
    return issues


def grader_view(packet:dict)->dict:
    return {key:packet[key] for key in ["source_inputs","source_reviews","source_backlog","candidate","rubric","grading_rules"]}


def source_fingerprint() -> str:
    paths = [
        HERE / "acceptance.py", REPO / "scripts/test-gate.sh", REPO / "scripts/validate-p114-fixtures.py",
        REPO / "scripts/lint-rollout-contract", REPO / "docs/reference/executable-rollout-gate-template.md",
        REPO / "control-plane/crates/engine/tests/fixtures/p114-semantic-checks.json",
        REPO / "docs/evidence/rollout-contract/p114-rollout-contract.json",
        REPO / "docs/evidence/rollout-contract/operator-readback/p114-full-surface.fixture.json",
        REPO / "docs/evidence/rollout-contract/negative/p114-unproven-recovery.json",
        REPO / "control-plane/Cargo.lock", REPO / "control-plane/crates/engine/tests/p114_acceptance_replay.rs",
        REPO / "control-plane/crates/engine/src/proposal_refinement.rs",
        REPO / "control-plane/crates/engine/src/proposal_draft_repair.rs",
        REPO / "control-plane/crates/engine/src/executor.rs",
        REPO / "control-plane/crates/db/src/repos/workflow_outputs/drafts.rs",
        REPO / "control-plane/crates/db/src/repos/workflow_outputs/patch.rs",
        REPO / "control-plane/crates/workflow/src/compiler.rs",
        REPO / "examples/agents/agents.yaml", REPO / "examples/workflows/full-mvp-live.yaml",
    ]
    paths.extend(path for path in (REPO / "control-plane/crates").rglob("*") if path.suffix in {".rs", ".sql", ".toml"})
    return sha(compact({str(path.relative_to(REPO)): sha(path.read_bytes()) for path in sorted(set(paths))}))


def read_case(work: Path, row: dict) -> dict:
    case = load(work / "cases" / row["case"] / "seed.json")
    if sha(compact(case)) != row["seed_sha256"]:
        raise ValueError("Registered source inputs, defect or rubric changed")
    return case


def blind_source_inputs(case: dict) -> dict:
    sources = {}
    for source in case["source"]["files"]:
        if source["name"] in {"proposal_current", "idea_brief"}:
            content = Path(source["path"]).read_bytes()
            assert sha(content) == source["sha256"], "original blind source bytes changed"
            sources[source["name"]] = content.decode()
    assert set(sources) == {"proposal_current", "idea_brief"}
    return sources


def clean_outputs(previous:Path,name:str)->dict:
    folder=previous/"trials"/name/"repair"
    result={key:(folder/source).read_text() for key,source in zip(NAMES,SOURCE_NAMES)}
    if name=="p070-r4":result["proposal_feedback_coverage"]=(previous/"coverage-probe/p070-r4-repair/feedback-coverage.json").read_text()
    return result


def prepare(work: Path, old: Path, previous: Path) -> None:
    if (work / "protocol.json").exists():
        raise ValueError("Use a fresh work directory; the registered protocol is immutable")
    specs = {value["name"]: value for value in load(old / "prepared/stage-specs.json")}
    rubrics = load(old / "corpus/independent-preblind-rubric.json")
    rubric = load(old / "grading/rubric.json")
    cases = []
    for index, name in enumerate((*PRIMARY, "p106-r4")):
        folder = previous / "trials" / name / "repair"
        outputs = {key: (folder / source).read_text() for key, source in zip(NAMES, SOURCE_NAMES)}
        metrics=load(folder/"metrics.json")
        prefix_s = metrics["seconds"]
        prefix_calls=len(metrics["calls"])
        if name == "p070-r4":
            correction = previous / "coverage-probe/p070-r4-repair"
            outputs["proposal_feedback_coverage"] = (correction / "feedback-coverage.json").read_text()
            prefix_s += load(correction / "result.json")["seconds"]
            prefix_calls+=1
        backlog = load(old / "corpus" / name / "inputs/score-lift-backlog.json")
        coverage = json.loads(outputs["proposal_feedback_coverage"])
        if "notes" not in coverage:
            raise ValueError(f"Archived base {name} has no notes field to withhold")
        del coverage["notes"]
        outputs["proposal_feedback_coverage"] = compact(coverage).decode()
        entry = {
            "case": name, "source_case": name, "group": "primary" if name in PRIMARY else "supplement",
            "defect_type": "missing_required_top_level_field", "slot": ["proposal_feedback_coverage", "notes"],
            "seed": 713, "cohort":"format", "common_prefix_charged_s": prefix_s, "common_prefix_model_calls":prefix_calls,"run_id": specs[name]["run"],
            "backlog": backlog, "outputs": outputs, "source": specs[name],
            "rubric": rubrics["cases"][name], "grading_rules": rubric,
            "order": ["full_regeneration", "amendment"] if index % 2 == 0 else ["amendment", "full_regeneration"],
        }
        cases.append(entry)
    for source_case in (*PRIMARY,"p106-r4"):
        entry=copy.deepcopy(next(case for case in cases if case["case"]==source_case))
        entry.update(case="semantic-"+source_case,cohort="substantive",defect_type="source_pinned_semantic_counterexamples",slot=None,
                     outputs=clean_outputs(previous,source_case),order=["substantive_targeted"])
        cases.append(entry)
    history=load(HERE/"historical-comparison.json")
    historical_cases=[]
    for source_case in (*PRIMARY,"p106-r4"):
        entry=copy.deepcopy(next(case for case in cases if case["case"]=="semantic-"+source_case))
        modes=[row["arm"] for row in history["rows"] if row["case"]==source_case and row["accepted"]]
        entry.update(case="history-"+source_case,cohort="historical",order=modes)
        historical_cases.append(entry)
    for source_case, defect, seed in [
        ("p070-r4", "lost_external_wait_owner", 2713),
        ("p106-r4", "lost_grouped_source_links", 2714),
    ]:
        source = next(case for case in cases if case["case"] == source_case)
        entry = copy.deepcopy(source)
        entry.update(case=f"heldout-{defect}", group="heldout", defect_type=defect, seed=seed)
        # Start from the unmodified archived valid coverage, never from a previous trial.
        file = previous / "trials" / source_case / "repair/proposal_feedback_coverage.json"
        if source_case == "p070-r4":
            file = previous / "coverage-probe/p070-r4-repair/feedback-coverage.json"
        coverage = load(file)
        if defect == "lost_external_wait_owner":
            row = next(row for row in entry["backlog"]["items"] if row.get("status") == "external_hold")
        else:
            row = next(row for row in entry["backlog"]["items"] if len(row.get("source_issue_ids", [])) > 1)
        found = False
        for category in ("backlog_items_addressed", "backlog_items_unresolved", "backlog_items_deferred", "backlog_items_disputed"):
            for index, item in enumerate(coverage[category]):
                if (item.get("id") if isinstance(item, dict) else item) != row["id"]:
                    continue
                if defect == "lost_external_wait_owner":
                    replacement = copy.deepcopy(row)
                    del replacement["owner_class"]
                    field = "owner_class"
                else:
                    replacement = {"id": row["id"], "source_issue_ids": row["source_issue_ids"][:1]}
                    field = "source_issue_ids"
                coverage[category][index] = replacement
                entry["slot"] = ["proposal_feedback_coverage", category, index, field]
                found = True
        if not found:
            raise ValueError(f"Heldout source ID not present: {row['id']}")
        entry["outputs"]["proposal_feedback_coverage"] = compact(coverage).decode()
        entry["order"] = ["full_regeneration", "amendment"] if seed % 2 else ["amendment", "full_regeneration"]
        cases.append(entry)
    protocol = {
        "schema_version": 1, "model": MODEL, "model_digest": MODEL_DIGEST, "endpoint": HOST + "/api/chat",
        "options": {"temperature": 0, "num_ctx": 65536, "num_predict": WRITER_OUTPUT_CAP}, "think": False,
        "historical_prefix_options":{"temperature":0,"num_ctx":65536,"num_predict":6144,"seed":713},
        "response_budget_policy":"Fresh full-regeneration, format-amendment and substantive writer arms all use the same 32768-token ceiling; archived prefix/comparator timings retain their original 6144-token ceiling and are labeled historical. Grading uses a separately registered 16384-token ceiling. Complete artifacts are never shortened to fit a smaller control budget. Received input plus generation counts must remain below the registered context safety margin.",
        "complete_response_sizes":[{"case":case["case"],"compact_three_output_utf8_bytes":len(compact({"CHAINWORKS_OUTPUT":{key:json.loads(value) for key,value in case["outputs"].items()}})),"token_count":"Not inferred from bytes; actual prompt_eval_count/eval_count are retained in every received response."} for case in cases if case["cohort"]=="format"],
        "max_author_calls_per_arm": 2, "tools": [], "primary": list(PRIMARY), "supplement": "p106-r4",
        "scope": "Prospectively registered auxiliary format repairs and heldout structural defects, substantive source-pinned counterexample retries on clean original bases, and independently verified historical comparator candidates. Separate from native daemon recovery/publication proof.",
        "timing": "Charge the archived shared first-stage generation to each arm; add fresh packet reads, all real inference, rejections, Rust helper validation and final reads. No unscored warm-up; model loading is included. Report monotonic and wall time.",
        "quality": "Same unchanged original source-derived blind rubric across all candidates. Format validity and passed bounded counterexamples do not alone close findings. Substantive changes require the native source-pinned semantic Bundle grant; unknown findings remain on independent review. Historical comparators retain historical timing and receive fresh all3-output blind assessments.",
        "heldout": "Two new defect types and separate seeds registered before inference; no selection by trial result.",
        "sources": {str(path): sha(path.read_bytes()) for path in [old / "prepared/stage-specs.json", old / "corpus/independent-preblind-rubric.json", old / "grading/rubric.json"]},
        "historical_comparison_sha256":sha((HERE/"historical-comparison.json").read_bytes()),
        "expected_live_arms":sum(len(case["order"]) for case in cases),"expected_blind_packets":sum(len(case["order"]) for case in [*cases,*historical_cases]),
        "cases": [{**{key: value for key, value in case.items() if key not in {"outputs", "source", "backlog", "rubric", "grading_rules"}},
                   "seed_sha256": sha(compact(case)), "three_input_hashes": {key: sha(value.encode()) for key, value in case["outputs"].items()}} for case in cases],
        "historical_cases":[{**{key:value for key,value in case.items() if key not in {"outputs","source","backlog","rubric","grading_rules"}},"seed_sha256":sha(compact(case))} for case in historical_cases],
    }
    for case in [*cases,*historical_cases]:
        save(work / "cases" / case["case"] / "seed.json", case)
    labels = {case["case"]: {mode: secrets.token_hex(12) for mode in case["order"]} for case in [*cases,*historical_cases]}
    assert len({label for modes in labels.values() for label in modes.values()}) == protocol["expected_blind_packets"]
    protocol["blind_label_map_sha256"] = sha(compact(labels))
    protocol["blind_evaluation"] = {
        "model": MODEL, "seed": EVALUATION_SEED, "temperature": 0,"num_predict":GRADER_OUTPUT_CAP, "tools": [],
        "calls": "One independent request per random-labelled packet; at most one schema/evidence-format correction, first valid response retained. No selection by grade.",
        "inputs": "Only original source inputs/reviews, original mandatory-ID rubric and all three candidate outputs. No arm map, mode, time, earlier grades or successful/failed trial labels.",
        "outputs": "Exact original ID set graded full/partial/unresolved with matching pointer/quote evidence, cross-output consistency, external wait preservation and fidelity. Heldout structural validity is checked separately by the actual Rust helpers.",
    }
    save(work / "blind-map.private.json", labels)
    save(work / "protocol.json", protocol)
    import_historical(work,previous,history,historical_cases)
    print(f"Registered {protocol['expected_live_arms']} live arms and {protocol['expected_blind_packets']} blind packets including verified historical comparators; no network request sent.")


def rust_check(work: Path, case: dict, outputs: dict, label: str, amendment=None, *, pinned_only=False):
    folder = work / "checks" / case["case"] / label
    request_path, response_path = folder / "request.json", folder / "response.json"
    request = {"run_id": case["run_id"], "backlog": case["backlog"], "outputs": outputs}
    if amendment is not None:
        request["amendment"] = amendment
    save(request_path, request)
    environment = dict(os.environ, CHAINWORKS_P114_ACCEPTANCE_REQUEST=str(request_path), CHAINWORKS_P114_ACCEPTANCE_RESPONSE=str(response_path))
    if pinned_only or (work/"gate-receipt.json").exists():
        verify_gate(work)
        command=[str(work/"bin/p114_acceptance_replay"),"p114_acceptance_external_replay","--exact","--nocapture"]
    else:
        command = ["/bin/bash", "-c", 'export CHAINWORKS_CARGO_SCCACHE=off RUSTC_WRAPPER=; source "$1/scripts/cargo-cache-env.sh"; "$1/scripts/cargo-managed" test --locked --offline -p engine --test p114_acceptance_replay p114_acceptance_external_replay -- --exact --nocapture', "p114-replay", str(REPO)]
    process = subprocess.run(command, cwd=REPO / "control-plane", env=environment, capture_output=True, timeout=600)
    (folder / "cargo.log").write_bytes(process.stdout + process.stderr)
    if process.returncode:
        raise ValueError(f"Rust replay test failed; inspect {folder / 'cargo.log'}")
    response = load(response_path)
    if not response["ok"]:
        raise ValueError(response["error"])
    return response["result"]


def offline_check(work: Path) -> None:
    checked = []
    for row in load(work / "protocol.json")["cases"]:
        case = read_case(work, row)
        result = rust_check(work, case, case["outputs"], "preflight")
        blind_source_inputs(case)
        if case["cohort"]=="format":
            assert not result["acceptance_valid"], case["case"]
            assert bool(result["format_grant"]) == (case["group"] != "heldout"), case["case"]
        else:
            assert not result["format_grant"]
            assert bool(result["semantic_grant"]) == (case["source_case"]=="p070-r14"),case["case"]
        checked.append({"case": case["case"], "format_grant_available": bool(result["format_grant"]),"semantic_grant_available":bool(result["semantic_grant"]),"semantic_checks":result["semantic_checks"], "coverage_issues": result["coverage_issues"]})
    save(work / "offline-checks.json", checked)
    print("All format/heldout defects and substantive source-pinned witnesses checked by actual Rust helpers; no model call sent.")


def emit_blind(work:Path,case:dict,mode:str,outputs:dict)->None:
    labels=load(work/"blind-map.private.json")
    assert sha(compact(labels))==load(work/"protocol.json")["blind_label_map_sha256"]
    label=labels[case["case"]][mode]
    save(work/"blind"/case["case"]/label/"packet.json",{
        "run_id":case["run_id"],"source_inputs":blind_source_inputs(case),"source_reviews":case["source"]["evidence"],"source_backlog":case["backlog"],
        "candidate":{key:json.loads(value) for key,value in outputs.items()},
        "expected_structure":{"defect_type":case["defect_type"],"slot":case["slot"],"rule":"Current IDs appear exactly once; preserve all grouped source links and external-wait metadata, one revision/pass across outputs, and every applicable registered concrete check."},
        "rubric":case["rubric"],"grading_rules":case["grading_rules"],
        "instruction":"Score each original mandatory ID full/partial/unresolved with source evidence. A label, formatting correction or passed lexical probe alone does not close an issue. Read all3 outputs and original sources; ignore mode, timing, length and perceived authorship.",
    })


def import_historical(work:Path,previous:Path,history:dict,cases:list)->None:
    archive=Path("/private/tmp/forge-acceptance-9Hivh7oD")
    imported=[]
    for row in history["rows"]:
        case=next(case for case in cases if case["source_case"]==row["case"])
        if not row["accepted"]:
            save(work/"trials"/case["case"]/row["arm"]/"result.json",dict(row,case=case["case"],source_case=case["source_case"],cohort="historical",mode=row["arm"],group=case["group"],
                real_author_calls=0,common_prefix_model_calls=row["model_calls"],total_charged_model_calls=row["model_calls"],total_charged_s=row["seconds"],outputs={},nondelivered=True,
                common_packet_sha256=sha(compact(case["source"]["files"]))))
            continue
        if row["arm"]=="links_control":folder=previous/"trials"/row["case"] /"stage"
        elif row["arm"]=="retained_without_semantic_retry":folder=previous/"trials"/row["case"]/"repair"
        else:folder=archive/"trials"/row["case"]/("ordinary" if row["arm"]=="new_reviewer_ordinary_retry" else "criterion")
        outputs={key:(folder/source).read_text() for key,source in zip(NAMES,SOURCE_NAMES)}
        if row["arm"]=="retained_without_semantic_retry" and row["case"]=="p070-r4":outputs["proposal_feedback_coverage"]=(previous/"coverage-probe/p070-r4-repair/feedback-coverage.json").read_text()
        assert all(sha(outputs[key].encode())==row["three_output_hashes"][source] for key,source in zip(NAMES,SOURCE_NAMES)),"historical bytes differ from audited comparison"
        result={"case":case["case"],"source_case":case["source_case"],"cohort":"historical","mode":row["arm"],"group":case["group"],"accepted":True,"historical":True,
                "real_author_calls":0,"attempted_author_requests":0,"common_prefix_model_calls":row["model_calls"],"total_charged_model_calls":row["model_calls"],
                "seconds":row["seconds"],"common_prefix_charged_s":0,"total_charged_s":row["seconds"],"time_scope":"historical end-to-end including original shared prefix/reviewer/author; no contemporary timing claim",
                "common_packet_sha256":sha(compact(case["source"]["files"])),"source_output_hashes":{key:sha(value.encode()) for key,value in case["outputs"].items()},"final_output_hashes":{key:sha(value.encode()) for key,value in outputs.items()},"outputs":outputs,
                "rejections":[],"provenance":"historical-comparison.json independently verifies archive members, exact starting retained bases, output bytes and original timings; fresh all3 blind assessment follows"}
        emit_blind(work,case,row["arm"],outputs);save(work/"trials"/case["case"]/row["arm"]/"result.json",result);imported.append({"case":row["case"],"arm":row["arm"]})
    save(work/"historical-import.json",{"delivered_candidates":imported,"failed_original_controls":[row for row in history["rows"] if not row["accepted"]]})


def substantive_arm(work:Path,case:dict)->None:
    mode="substantive_targeted";folder=work/"trials"/case["case"]/mode
    if (folder/"result.json").exists():return
    if folder.exists():raise ValueError("Incomplete substantive arm retained; investigate before repeating calls")
    folder.mkdir(parents=True);began,wall=time.perf_counter(),time.time();outputs=case["outputs"]
    before=rust_check(work,case,outputs,"semantic-initial",pinned_only=True);current=before;calls=0;rejected=[];history=[]
    common={"original_role":case["source"]["original_role"],"current_backlog":case["backlog"],"reviewer_evidence":case["source"]["evidence"],"retained_three_outputs":outputs}
    protected={row["issue_id"] for row in before["semantic_checks"] if not row["failures"]}
    for index in range(2):
        if not current["semantic_grant"]:break
        if (work/"pause").exists():raise ValueError("pause requested; private semantic tip retained in checks")
        verify_gate(work);calls+=1
        messages=[{"role":"system","content":"Tool-free retained-draft correction against an engine-issued concrete counterexample. Return the exact owned amendment JSON only."},
                  {"role":"user","content":compact(dict(common,retained_three_outputs=outputs)).decode()},{"role":"user","content":current["repair_prompt"]}]
        try:
            reply=infer(folder/f"call-{index+1}",messages,case["seed"]);verify_gate(work);envelope=reply["CHAINWORKS_OUTPUT"]
            if set(envelope)!={"proposal_draft_amendment"}:raise ValueError("only owned amendment output allowed")
            candidate=rust_check(work,case,outputs,f"semantic-attempt-{index+1}",envelope["proposal_draft_amendment"],pinned_only=True)
            if any(row["issue_id"] in protected and row["failures"] for row in candidate["semantic_checks"]):raise ValueError("candidate regressed a previously passing concrete check")
            history.append({"before":current["semantic_checks"],"after":candidate["semantic_checks"],"parent_hashes":current["output_hashes"],"child_hashes":candidate["output_hashes"]})
            outputs,current=candidate["outputs"],candidate
            protected.update(row["issue_id"] for row in current["semantic_checks"] if not row["failures"])
        except (ValueError,KeyError,TypeError,IndexError,OSError) as error:rejected.append(str(error)[:2048])
    elapsed=time.perf_counter()-began;network=inference_accounting(folder);real=network["sent_or_unknown_requests"]
    result={"case":case["case"],"source_case":case["source_case"],"cohort":"substantive","mode":mode,"group":case["group"],
            "accepted":bool(before["semantic_checks"]) and current["acceptance_valid"],"independent_review_required":not bool(before["semantic_checks"]),
            "attempted_author_requests":calls,"real_author_calls":real,"common_prefix_model_calls":case["common_prefix_model_calls"],"total_charged_model_calls":case["common_prefix_model_calls"]+real,
            "rejections":rejected,"seconds":elapsed,"from_unix":wall,"to_unix":time.time(),"common_prefix_charged_s":case["common_prefix_charged_s"],"total_charged_s":case["common_prefix_charged_s"]+elapsed,
            "common_packet_sha256":sha(compact(common)),"source_output_hashes":{key:sha(value.encode()) for key,value in case["outputs"].items()},"final_output_hashes":{key:sha(value.encode()) for key,value in outputs.items()},"outputs":outputs,
            "network_accounting":network,"semantic_checks_before":before["semantic_checks"],"semantic_checks_after":current["semantic_checks"],"semantic_children":history,"publication_scope":"research retained private tip; final acceptance requires all applicable checks, native publication is separately gated"}
    emit_blind(work,case,mode,outputs);save(folder/"result.json",result);print("Finished",case["case"],mode,"accepted",result["accepted"],"calls",real,flush=True)


def gate(work: Path) -> None:
    began=time.perf_counter()
    before = source_fingerprint()
    log_path = work / "gate.log"
    environment = dict(os.environ, CHAINWORKS_CARGO_SCCACHE="off", RUSTC_WRAPPER="")
    with log_path.open("wb") as log:
        result = subprocess.run([str(REPO / "scripts/test-gate.sh"), "proposal-114"], cwd=REPO, env=environment, stdout=log, stderr=subprocess.STDOUT)
    if result.returncode or source_fingerprint() != before:
        raise ValueError("P114 gate failed or sources changed during the gate; inspect gate.log")
    native_gate_seconds=time.perf_counter()-began
    prepared=time.perf_counter()
    build=["/bin/bash","-c",'export CHAINWORKS_CARGO_SCCACHE=off RUSTC_WRAPPER=; source "$1/scripts/cargo-cache-env.sh"; "$1/scripts/cargo-managed" test --locked --offline -p engine --test p114_acceptance_replay --no-run --message-format=json',"p114-pin-binary",str(REPO)]
    artifact=subprocess.run(build,cwd=REPO/"control-plane",env=environment,capture_output=True,timeout=600)
    (work/"replay-build.log").write_bytes(artifact.stdout+artifact.stderr)
    executables=[]
    for line in artifact.stdout.splitlines():
        try:message=json.loads(line)
        except ValueError:continue
        if message.get("reason")=="compiler-artifact" and message.get("target",{}).get("name")=="p114_acceptance_replay" and message.get("executable"):
            executables.append(Path(message["executable"]))
    if artifact.returncode or len(set(executables))!=1 or source_fingerprint()!=before:
        raise ValueError("Could not pin the exact current replay binary; inspect replay-build.log")
    binary=work/"bin/p114_acceptance_replay";binary.parent.mkdir(parents=True,exist_ok=True)
    shutil.copy2(executables[0],binary)
    binary_receipt={"path":"bin/p114_acceptance_replay","sha256":file_sha(binary),"source_fingerprint":before,
                    "build_and_preparation_seconds":time.perf_counter()-prepared,"build_log_sha256":file_sha(work/"replay-build.log")}
    save(work / "gate-receipt.json", {"gate": "proposal-114", "exit_code": 0, "source_fingerprint": before,
                                      "protocol_sha256": sha((work / "protocol.json").read_bytes()), "log_sha256": sha(log_path.read_bytes()),
                                      "native_gate_seconds":native_gate_seconds,"replay_binary":binary_receipt})
    print("Actual P114 gate passed and its current-source receipt was recorded.")


def verify_gate(work: Path) -> None:
    receipt = load(work / "gate-receipt.json")
    assert receipt["gate"] == "proposal-114" and receipt["exit_code"] == 0
    assert receipt["source_fingerprint"] == source_fingerprint(), "sources changed after the passing gate"
    assert receipt["protocol_sha256"] == sha((work / "protocol.json").read_bytes()), "registered protocol changed after gate"
    assert receipt["log_sha256"] == sha((work / "gate.log").read_bytes()), "gate log changed"
    binary=receipt["replay_binary"]
    assert binary["path"]=="bin/p114_acceptance_replay" and binary["source_fingerprint"]==receipt["source_fingerprint"]
    assert file_sha(work/binary["path"])==binary["sha256"] and os.access(work/binary["path"],os.X_OK),"pinned replay binary changed"
    protocol=load(work/"protocol.json")
    assert protocol["options"]["num_predict"]==WRITER_OUTPUT_CAP and protocol["blind_evaluation"]["num_predict"]==GRADER_OUTPUT_CAP,"stale response-budget registration"


def inference_accounting(folder:Path)->dict:
    reserved={path.parent for path in folder.glob("call-*/request.json")}
    started={path.parent for path in folder.glob("call-*/started.json")}
    received={path.parent for path in folder.glob("call-*/raw-response.json")}
    return {"request_reservations":len(reserved),"sent_or_unknown_requests":len(started),
            "received_responses":len(received),"unknown_outcomes":len(started-received)}


def all_inference_accounting(work:Path)->dict:
    result={"call_count_semantics":"sent_or_unknown counts durable dispatch starts conservatively; received_responses is separate. Unknown or incomplete attempts remain charged and prohibit automatic resend."}
    for label,root in [("authors",work/"trials"),("graders",work/"blind-evaluation")]:
        counts={key:0 for key in ["request_reservations","sent_or_unknown_requests","received_responses","unknown_outcomes"]}
        incomplete=[]
        for folder in root.glob("*/*"):
            row=inference_accounting(folder)
            for key,value in row.items():counts[key]+=value
            if row["request_reservations"] and not (folder/"result.json").exists():incomplete.append(str(folder.relative_to(work)))
        result[label]=dict(counts,incomplete_arms=sorted(incomplete))
    return result


def infer(folder: Path, messages: list, seed: int, output_cap:int=WRITER_OUTPUT_CAP):
    payload = {"model": MODEL, "messages": messages,"stream":False,"format":"json","think":False,"keep_alive":"10m",
               "options":{"temperature":0,"seed":seed,"num_ctx":65536,"num_predict":output_cap}}
    began,wall=time.perf_counter(),time.time()
    request_hash=sha(compact(payload))
    try:
        save(folder/"request.json",payload)
        save(folder/"started.json",{"from_unix":wall,"request_sha256":request_hash})
    except BaseException as error:
        raise InferenceEvidenceError(f"Inference reservation was not durable; no HTTP request was sent: {folder}") from error
    request=urllib.request.Request(HOST+"/api/chat",data=compact(payload),headers={"Content-Type":"application/json"})
    failure,cause,result=None,None,None
    durable_response=False
    try:
        with HTTP.open(request,timeout=1400) as response:result=json.load(response)
        save(folder/"raw-response.json",result)
        durable_response=True
    except BaseException as error:
        cause=error
        failure=UnknownInferenceOutcome(f"Inference outcome is unknown; retain {folder} and reconcile it before any resend")
        failure.evidence_write_failures=[]
        try:save(folder/"unknown-outcome.json",{"outcome":"unknown","request_sha256":request_hash,"error_type":type(error).__name__,"automatic_retry":False})
        except BaseException as storage_error:failure.evidence_write_failures.append(type(storage_error).__name__)
    finally:
        try:save(folder/"timing.json",{"seconds":time.perf_counter()-began,"from_unix":wall,"to_unix":time.time(),"outcome":"received" if durable_response else "unknown"})
        except BaseException as storage_error:
            if failure is not None:
                # Never replace the fatal unknown outcome with a retryable OSError.
                failure.evidence_write_failures.append(type(storage_error).__name__)
            else:
                failure=InferenceEvidenceError(f"Response is durable but timing evidence failed; retain {folder} before continuing")
                cause=storage_error
    if failure is not None:raise failure from cause
    if result.get("model") != MODEL or not result.get("done") or result.get("message", {}).get("tool_calls"):
        raise ValueError("model response is incomplete, wrong-model, or requested tools")
    if result.get("prompt_eval_count", 0)+result.get("eval_count",0) >= 65536 - 100:
        raise ValueError("model context reached its registered capacity; no truncated-context acceptance")
    return json.loads(result["message"]["content"])


def arm(work: Path, case: dict, mode: str) -> None:
    if mode=="substantive_targeted":return substantive_arm(work,case)
    folder = work / "trials" / case["case"] / mode
    if (folder / "result.json").exists():
        return
    if folder.exists():
        raise ValueError(f"Incomplete arm {folder}; retain and investigate it rather than silently repeating calls")
    folder.mkdir(parents=True)
    began, wall = time.perf_counter(), time.time()
    outputs = case["outputs"]
    source_inputs = blind_source_inputs(case)
    initial = rust_check(work, case, outputs, mode + "-initial",pinned_only=True)
    last_validation=initial
    common = {"original_role": case["source"]["original_role"], "current_backlog": case["backlog"],
              "reviewer_evidence": case["source"]["evidence"], "retained_three_outputs": outputs, "permitted_change": case["slot"]}
    common_text = compact(common).decode()
    accepted, calls, rejected = False, 0, []
    if mode == "amendment" and not initial["format_grant"]:
        rejected.append("No safely addressable format grant; existing recovery/independent review required")
    else:
        instruction = initial["repair_prompt"] if mode == "amendment" else (
            "Repair only the permitted missing or invalid coverage field. Preserve every other JSON value, every current ID, source link and external hold. "
            "Regenerate all three complete JSON outputs in one object {\"CHAINWORKS_OUTPUT\":{\"proposal_current\":<complete object>,\"proposal_revision_summary\":<complete object>,\"proposal_feedback_coverage\":<complete object>}}. "
            "Do not return edits or summaries in place of complete outputs. No semantic proposal changes or tool calls are authorized.")
        messages = [{"role": "system", "content": "Tool-free frozen-draft format repair. Return only the requested JSON object."},
                    {"role": "user", "content": common_text}, {"role": "user", "content": instruction}]
        for index in range(2):
            if (work / "pause").exists():
                raise ValueError("pause requested; incomplete arm retained")
            verify_gate(work)
            calls += 1
            try:
                reply = infer(folder / f"call-{index + 1}", messages, case["seed"])
                verify_gate(work)
                envelope = reply["CHAINWORKS_OUTPUT"]
                if mode == "amendment":
                    if set(envelope) != {"proposal_draft_amendment"}:
                        raise ValueError("only the amendment output is allowed")
                    result = rust_check(work, case, outputs, mode + f"-attempt-{index + 1}", envelope["proposal_draft_amendment"],pinned_only=True)
                    candidate = result["outputs"]
                else:
                    if set(envelope) != set(NAMES):
                        raise ValueError("exactly three complete outputs required")
                    candidate = {name: value if isinstance(value, str) else compact(value).decode() for name, value in envelope.items()}
                    result = rust_check(work, case, candidate, mode + f"-attempt-{index + 1}",pinned_only=True)
                if not allowed_change({key: json.loads(value) for key, value in outputs.items()}, {key: json.loads(value) for key, value in candidate.items()}, case["slot"]):
                    raise ValueError("candidate changed material outside the authorized defect")
                if not result["structural_valid"]:
                    raise ValueError("Rust output/coverage/revision validation rejected the candidate")
                outputs, accepted,last_validation = candidate, True,result
                break
            except (ValueError, KeyError, TypeError, IndexError, OSError) as error:
                why = str(error)[:2048]
                rejected.append(why)
                # The engine-generated request already contains sanitized diagnostics;
                # the follow-up reflects only fixed classifier text, never model values.
                messages.append({"role": "user", "content": "The prior response failed structural or exact-authority validation. Correct only the original authorized defect against the same retained parent and return the exact requested shape."})
    elapsed = time.perf_counter() - began
    network=inference_accounting(folder)
    result = {"case": case["case"], "mode": mode, "group": case["group"], "accepted": accepted,
              "source_case":case["source_case"],"cohort":case["cohort"],"historical":False,
              "attempted_author_requests": calls, "real_author_calls": network["sent_or_unknown_requests"],"network_accounting":network,
              "common_prefix_model_calls":case["common_prefix_model_calls"],"total_charged_model_calls":case["common_prefix_model_calls"]+network["sent_or_unknown_requests"],
              "rejections": rejected, "seconds": elapsed, "from_unix": wall, "to_unix": time.time(),
              "common_prefix_charged_s": case["common_prefix_charged_s"], "total_charged_s": case["common_prefix_charged_s"] + elapsed,
              "common_packet_sha256": sha(common_text.encode()), "source_output_hashes": {key: sha(value.encode()) for key, value in case["outputs"].items()},
              "final_output_hashes": {key: sha(value.encode()) for key, value in outputs.items()}, "outputs": outputs,
              "semantic_quality": "Blind source rubric remains required; format acceptance supplies no new semantic closure.", "rollout_decision": "hold"}
    result["private_structurally_valid"]=last_validation["structural_valid"]
    result["publishable_known_checks_passed"]=last_validation["publishable_known_checks_passed"]
    emit_blind(work,case,mode,outputs)
    save(folder / "result.json", result)
    print("Finished", case["case"], mode, "accepted", accepted, "calls", calls, "seconds", round(elapsed, 2), flush=True)


def run(work: Path, maximum: int) -> None:
    verify_gate(work)
    with HTTP.open(HOST + "/api/tags", timeout=10) as response:
        models = json.load(response)["models"]
    assert any(model["name"] == MODEL and model["digest"] == MODEL_DIGEST for model in models), "original model/digest unavailable"
    count = 0
    for row in load(work / "protocol.json")["cases"]:
        case = read_case(work, row)
        for mode in row["order"]:
            if (work / "pause").exists() or count >= maximum:
                return
            if not (work / "trials" / case["case"] / mode / "result.json").exists():
                arm(work, case, mode)
                count += 1


def evaluate(work: Path, maximum: int) -> None:
    """Consume blind packets only. The arm mapping is read solely by summarize."""
    verify_gate(work)
    paths = sorted(work.glob("blind/*/*/packet.json"))
    if len(paths) != load(work / "protocol.json")["expected_blind_packets"]:
        raise ValueError("Complete every registered arm before blinded evaluation")
    with HTTP.open(HOST + "/api/tags", timeout=10) as response:
        assert any(row["name"] == MODEL and row["digest"] == MODEL_DIGEST for row in json.load(response)["models"])
    completed = 0
    for path in paths:
        destination = work / "blind-evaluation" / path.parts[-3] / path.parts[-2]
        if (destination / "result.json").exists():
            continue
        if completed >= maximum or (work / "pause").exists():
            break
        if destination.exists():
            raise ValueError("Incomplete blind evaluation retained; investigate rather than silently repeating inference")
        destination.mkdir(parents=True)
        began, wall = time.perf_counter(), time.time()
        packet = load(path)
        protocol=load(work/"protocol.json")
        registration = next(row for row in [*protocol["cases"],*protocol["historical_cases"]] if row["case"] == path.parts[-3])
        registered = read_case(work, registration)
        assert packet["rubric"] == registered["rubric"] and packet["grading_rules"] == registered["grading_rules"], "blind rubric changed"
        assert packet["source_backlog"] == registered["backlog"] and packet["source_reviews"] == registered["source"]["evidence"], "blind source evidence changed"
        assert packet["source_inputs"] == blind_source_inputs(registered), "blind original source bytes changed"
        if registered["cohort"]=="format":assert allowed_change({key: json.loads(value) for key, value in registered["outputs"].items()}, packet["candidate"], registered["slot"]), "candidate exceeded registered format scope"
        # This temporary replay identity is opaque and reveals no trial arm.
        replay_case = {"case": f"blind-{path.parts[-2]}", "run_id": packet["run_id"], "backlog": packet["source_backlog"]}
        structure = rust_check(work, replay_case, {key: compact(value).decode() for key, value in packet["candidate"].items()}, "structure",pinned_only=True)
        expected = {
            "reviewed_outputs": list(NAMES),
            "grades": [{"id": "<each exact original rubric ID once>", "grade": "full|partial|unresolved", "rationale": "<source-based reasoning>",
                        "evidence": [{"output": "proposal_current", "pointer": "/<actual JSON Pointer>", "quote": "<literal candidate quote, at most 512 characters>"}]}],
            "cross_output_consistency": {"verdict": "consistent|inconsistent|uncertain", "rationale": "<compare proposal, summary and coverage>",
                                         "evidence": [{"output": name, "pointer": "/proposal_revision_id", "quote": "<literal revision ID>"} for name in NAMES]},
            "external_wait_preservation": {"verdict": "preserved|lost|not_applicable|uncertain", "rationale": "<check every source external wait and its owner, condition and proof>"},
            "fidelity": {"verdict": "preserved|regressed|uncertain", "rationale": "<assess original scope, constraints and contradictions>"},
        }
        system = (
            "Independently assess one blinded proposal candidate against its unchanged original source and supplied preblind rubric. "
            "You have no tools. Inspect all three outputs and the raw source evidence. Grade every original rubric ID exactly once as full, partial or unresolved. "
            "Full requires every material requirement and no operative contradiction; a coverage status or formatting correction alone never closes a finding. "
            "Historical string backlog-ID references retain the complete immutable source row; richer coverage objects must preserve original nonempty source links and wait fields. "
            "Check preserved external waits and cross-output truth explicitly. Quote literal candidate evidence at real JSON Pointers; for a missing requirement cite its existing parent container. "
            "Ignore writing volume, input mode, timing and perceived authorship. The packet intentionally omits the arm and all earlier grades. Return only the specified JSON object."
        )
        grader_packet=grader_view(packet)
        messages = [{"role": "system", "content": system}, {"role": "user", "content": compact({"blinded_packet": grader_packet, "response_shape": expected}).decode()}]
        accepted, errors, assessment, attempts = False, [], None, 0
        for index in range(2):
            verify_gate(work)
            attempts += 1
            try:
                response = infer(destination / f"call-{index + 1}", messages, EVALUATION_SEED,GRADER_OUTPUT_CAP)
                verify_gate(work)
                issues = grade_issues(packet, response)
                if issues:
                    raise ValueError("; ".join(issues))
                assessment, accepted = response, True
                break
            except (ValueError, KeyError, TypeError, IndexError, OSError) as error:
                errors.append(str(error)[:2048])
                messages.append({"role": "user", "content": "The prior response failed the required JSON shape, exact rubric-ID set or literal evidence validation. Reassess the same blinded packet and return all required fields with real candidate pointers and quotes. Do not select or improve a score to satisfy validation."})
        network=inference_accounting(destination)
        save(destination / "result.json", {
            "label": path.parts[-2], "source_case": path.parts[-3], "status": "assessed" if accepted else "invalid_grader_response",
            "assessment": assessment, "errors": errors, "attempted_requests": attempts,
            "real_grader_calls": network["sent_or_unknown_requests"],"network_accounting":network,
            "seconds": time.perf_counter() - began, "from_unix": wall, "to_unix": time.time(),
            "packet_sha256": sha(path.read_bytes()), "required_original_ids": sorted(packet["rubric"]),
            "grader_packet_sha256":sha(compact(grader_packet)),"grader_metadata_policy":"No defect type, slot, cohort, arm map, mode, timing or historical trial results were sent to the grader",
            "expected_structure_verdict": "valid" if structure["structural_valid"] else "invalid",
            "actual_rust_structure": {key: value for key, value in structure.items() if key in {"acceptance_valid","structural_valid","publishable_known_checks_passed","semantic_checks", "output_validation", "coverage_issues", "revision_ids_match", "proof_scope"}},
        })
        completed += 1
        print("Assessed blind label", path.parts[-2], "valid_response", accepted, flush=True)


def summarize(work: Path) -> None:
    protocol=load(work/"protocol.json");results=[load(path) for path in work.glob("trials/*/*/result.json")]
    labels=load(work/"blind-map.private.json");assert sha(compact(labels))==protocol["blind_label_map_sha256"]
    judgments=[]
    for case,modes in labels.items():
        for mode,label in modes.items():
            path=work/"blind-evaluation"/case/label/"result.json"
            if not path.exists():continue
            result=load(path);packet_path=work/"blind"/case/label/"packet.json";trial=load(work/"trials"/case/mode/"result.json")
            assert result["packet_sha256"]==sha(packet_path.read_bytes()),"assessed blind packet changed"
            assert load(packet_path)["candidate"]=={key:json.loads(value) for key,value in trial["outputs"].items()},"graded packet differs from measured candidate"
            judgments.append(dict(result,case=case,mode=mode))
    groups={};registrations=[*protocol["cases"],*protocol["historical_cases"]]
    for cohort,types in [("format",["full_regeneration","amendment"]),("substantive",["substantive_targeted"]),("historical",["links_control","retained_without_semantic_retry","new_reviewer_ordinary_retry","same_reviewer_text_criterion"])]:
        for group,source_set in [("primary_three",set(PRIMARY)),("all_four",{*PRIMARY,"p106-r4"})]:
            selected={row["case"] for row in registrations if row["cohort"]==cohort and row["source_case"] in source_set and row["group"]!="heldout"}
            name=cohort+"_"+group;groups[name]={}
            for mode in types:
                rows=[row for row in results if row["case"] in selected and row["mode"]==mode]
                graded=[row for row in judgments if row["case"] in selected and row["mode"]==mode]
                counts={grade:0 for grade in ("full","partial","unresolved")}
                for row in graded:
                    for entry in (row.get("assessment") or {}).get("grades",[]):counts[entry["grade"]]+=1
                groups[name][mode]={"completed_arms":len(rows),"expected_arms":len(selected),"accepted":sum(row["accepted"] for row in rows),"nondelivered":sum(row.get("nondelivered",False) for row in rows),
                    "fresh_author_calls":sum(row["real_author_calls"] for row in rows),"total_charged_model_calls":sum(row["total_charged_model_calls"] for row in rows),"writer_total_charged_s":sum(row["total_charged_s"] for row in rows),
                    "blind_assessed":sum(row["status"]=="assessed" for row in graded),"invalid_grader_responses":sum(row["status"]!="assessed" for row in graded),"grades":counts,
                    "structurally_valid_candidates":sum(row["expected_structure_verdict"]=="valid" for row in graded),"fresh_grader_calls":sum(row["real_grader_calls"] for row in graded),
                    "writer_and_blind_assessment_total_s":sum(row["total_charged_s"] for row in rows)+sum(row["seconds"] for row in graded),"time_scope":"historical end-to-end" if cohort=="historical" else "contemporary measured work plus separately charged historical common prefix"}
    heldout={row["case"] for row in protocol["cases"] if row["group"]=="heldout"}
    groups["heldout"]={}
    for mode in ("full_regeneration","amendment"):
        rows=[row for row in results if row["case"] in heldout and row["mode"]==mode];graded=[row for row in judgments if row["case"] in heldout and row["mode"]==mode]
        groups["heldout"][mode]={"completed_arms":len(rows),"expected_arms":2,"accepted":sum(row["accepted"] for row in rows),"fresh_author_calls":sum(row["real_author_calls"] for row in rows),"blind_assessed":sum(row["status"]=="assessed" for row in graded),"expected_structure_verdicts":{row["source_case"]:row["expected_structure_verdict"] for row in graded}}
    lookup={(row["case"],row["mode"]):row for row in judgments};gains=[];losses=[]
    for source in PRIMARY:
        base=lookup.get(("history-"+source,"retained_without_semantic_retry"));candidate=lookup.get(("semantic-"+source,"substantive_targeted"))
        if not base or not candidate or base["status"]!="assessed" or candidate["status"]!="assessed":continue
        old={row["id"]:row["grade"] for row in base["assessment"]["grades"]};new={row["id"]:row["grade"] for row in candidate["assessment"]["grades"]}
        gains.extend({"case":source,"id":key} for key in old if old[key]!="full" and new[key]=="full")
        losses.extend({"case":source,"id":key} for key in old if old[key]=="full" and new[key]!="full")
    complete=len(judgments)==protocol["expected_blind_packets"] and all(row["status"]=="assessed" for row in judgments)
    save(work/"unblinded-assessments.json",judgments)
    save(work/"summary.json",{"groups":groups,"decision":"hold","blind_checks_complete":complete,"expected_blind_candidates":protocol["expected_blind_packets"],
        "network_accounting":all_inference_accounting(work),
        "gate_and_binary_preparation":load(work/"gate-receipt.json") if (work/"gate-receipt.json").exists() else None,
        "additional_full_classifications":gains,"previous_full_classification_losses":losses,
        "historical_control_failures":load(work/"historical-import.json")["failed_original_controls"],
        "reason":"Report concrete check outcomes and independent blind quality separately. Historical links-control timing is labeled historical; auxiliary truncated full regeneration cannot establish production speedup. Enabling requires applicable native checks, preserved full results and coverage, matched timing evidence and rollout authorization.",
        "checker_development_and_maintenance_time":"Tracked separately in development evidence; excluded from author-stage timings, never silently zeroed."})
    print(json.dumps(load(work/"summary.json"),indent=2))


def self_test() -> None:
    original = {"proposal_current": {"title": "keep"}, "proposal_feedback_coverage": {"items": [{"id": "B1"}]}}
    fixed = copy.deepcopy(original)
    fixed["proposal_feedback_coverage"]["notes"] = "preserved hold"
    assert allowed_change(original, fixed, ["proposal_feedback_coverage", "notes"])
    changed = copy.deepcopy(fixed)
    changed["proposal_current"]["title"] = "unrelated edit"
    assert not allowed_change(original, changed, ["proposal_feedback_coverage", "notes"])
    changed = copy.deepcopy(fixed)
    changed["proposal_feedback_coverage"]["items"][0]["id"] = "FOREIGN"
    assert not allowed_change(original, changed, ["proposal_feedback_coverage", "notes"])
    packet = {"candidate": {"proposal_current": {"title": "keep"}, "proposal_revision_summary": {}, "proposal_feedback_coverage": {}},
              "rubric": {"B1": {"must_cover": ["Keep the title"]}}, "source_backlog": {"items": []}}
    grade = {"reviewed_outputs": list(NAMES), "grades": [{"id": "B1", "grade": "partial", "rationale": "Only part is supplied", "evidence": [{"output": "proposal_current", "pointer": "/title", "quote": "keep"}]}],
             "cross_output_consistency": {"verdict": "consistent", "rationale": "No conflicting claim", "evidence": [{"output":"proposal_current","pointer":"/title","quote":"keep"},{"output":"proposal_revision_summary","pointer":"","quote":"{}"},{"output":"proposal_feedback_coverage","pointer":"","quote":"{}"}]},
             "external_wait_preservation": {"verdict": "not_applicable", "rationale": "No external wait"},
             "fidelity": {"verdict": "preserved", "rationale": "Scope retained"}}
    assert not grade_issues(packet, grade)
    forged = copy.deepcopy(grade)
    forged["grades"][0]["id"] = "FOREIGN"
    assert grade_issues(packet, forged), "foreign rubric ID must fail"
    forged = copy.deepcopy(grade)
    forged["grades"].append(copy.deepcopy(forged["grades"][0]))
    assert grade_issues(packet, forged), "duplicate rubric ID must fail"
    forged = copy.deepcopy(grade)
    forged["grades"][0]["evidence"][0]["pointer"] = "/missing"
    assert grade_issues(packet, forged), "invented evidence pointer must fail"
    forged = copy.deepcopy(grade)
    forged["grades"][0]["evidence"][0]["quote"] = "invented quote"
    assert grade_issues(packet, forged), "invented evidence quote must fail"
    forged = copy.deepcopy(grade)
    forged["reviewed_outputs"] = ["proposal_current"]
    assert grade_issues(packet, forged), "all three outputs must be assessed"
    poisoned=dict(packet,source_inputs={},source_reviews={},grading_rules={},expected_structure={"defect_type":"historical"},cohort="amendment",mode="retained")
    blinded=grader_view(poisoned)
    assert not any(key in blinded for key in ["expected_structure","cohort","mode"])
    assert blinded["candidate"]==packet["candidate"]
    unknown_outcome_self_test()
    pinned_binary_self_test()


def unknown_outcome_self_test() -> None:
    """Exercise the real retry loop with no network and an uncertain HTTP failure."""
    from tempfile import TemporaryDirectory
    from unittest.mock import patch
    case={"case":"unknown-http","source_case":"source","cohort":"format","group":"primary",
          "source":{"original_role":"Keep content","evidence":{}},"outputs":{name:"{}" for name in NAMES},
          "backlog":{"items":[]},"slot":["proposal_feedback_coverage","notes"],"seed":713,
          "common_prefix_charged_s":0,"common_prefix_model_calls":0}
    initial={"format_grant":None,"structural_valid":False,"publishable_known_checks_passed":False}
    real_save=save
    for timing_failure in [False,True]:
        with TemporaryDirectory(prefix="p114-unknown-inference-") as temporary:
            work=Path(temporary)
            def evidence_save(path,value):
                if timing_failure and path.name=="timing.json":raise OSError("synthetic timing storage failure")
                real_save(path,value)
            with patch.dict(globals(),{"verify_gate":lambda _work:None,"rust_check":lambda *_args,**_kwargs:initial,
                                       "blind_source_inputs":lambda _case:{},"emit_blind":lambda *_args:None,"save":evidence_save}), \
                 patch.object(HTTP,"open",side_effect=OSError("synthetic lost HTTP response")) as send:
                fatal=False
                try:arm(work,case,"full_regeneration")
                except UnknownInferenceOutcome:fatal=True
                assert send.call_count==1,"uncertain HTTP request was automatically resent"
                assert fatal,"unknown inference outcome must escape ordinary invalid-response retries"
            folder=work/"trials/unknown-http/full_regeneration"
            assert (folder/"call-1/request.json").exists() and (folder/"call-1/started.json").exists()
            assert (folder/"call-1/unknown-outcome.json").exists()
            assert not (folder/"call-1/raw-response.json").exists()
            assert not (folder/"call-2").exists() and not (folder/"result.json").exists()
            assert inference_accounting(folder)=={"request_reservations":1,"sent_or_unknown_requests":1,"received_responses":0,"unknown_outcomes":1}
            counts=all_inference_accounting(work)["authors"]
            assert counts["sent_or_unknown_requests"]==1 and counts["unknown_outcomes"]==1 and len(counts["incomplete_arms"])==1
    # A durably received invalid model document is a known outcome and may use
    # the ordinary second shape-correction attempt.
    from contextlib import redirect_stdout
    from io import StringIO
    response={"model":MODEL,"done":True,"message":{"content":"not valid JSON"}}
    with TemporaryDirectory(prefix="p114-known-inference-") as temporary:
        work=Path(temporary)
        with patch.dict(globals(),{"verify_gate":lambda _work:None,"rust_check":lambda *_args,**_kwargs:initial,
                                   "blind_source_inputs":lambda _case:{},"emit_blind":lambda *_args:None}), \
             patch.object(HTTP,"open",side_effect=lambda *_args,**_kwargs:StringIO(json.dumps(response))) as send,redirect_stdout(StringIO()):
            arm(work,case,"full_regeneration")
            assert send.call_count==2
        folder=work/"trials/unknown-http/full_regeneration"
        assert inference_accounting(folder)=={"request_reservations":2,"sent_or_unknown_requests":2,"received_responses":2,"unknown_outcomes":0}
    with TemporaryDirectory(prefix="p114-context-budget-") as temporary:
        response={"model":MODEL,"done":True,"prompt_eval_count":40000,"eval_count":26000,"message":{"content":"{}"}}
        with patch.object(HTTP,"open",side_effect=lambda *_args,**_kwargs:StringIO(json.dumps(response))):
            rejected=False
            try:infer(Path(temporary)/"call-1",[],713)
            except ValueError as error:rejected="registered capacity" in str(error)
            assert rejected,"combined prompt and output context exhaustion must fail"


def pinned_binary_self_test()->None:
    from tempfile import TemporaryDirectory
    from unittest.mock import patch
    with TemporaryDirectory(prefix="p114-pinned-binary-") as temporary:
        work=Path(temporary);binary=work/"bin/p114_acceptance_replay";binary.parent.mkdir()
        binary.write_bytes(b"pinned-test-executable");binary.chmod(0o700)
        (work/"gate.log").write_bytes(b"passed native gate")
        save(work/"protocol.json",{"options":{"num_predict":WRITER_OUTPUT_CAP},"blind_evaluation":{"num_predict":GRADER_OUTPUT_CAP}})
        save(work/"gate-receipt.json",{"gate":"proposal-114","exit_code":0,"source_fingerprint":"source-proof",
             "protocol_sha256":sha((work/"protocol.json").read_bytes()),"log_sha256":sha((work/"gate.log").read_bytes()),
             "replay_binary":{"path":"bin/p114_acceptance_replay","source_fingerprint":"source-proof","sha256":sha(b"pinned-test-executable")}})
        with patch.dict(globals(),{"source_fingerprint":lambda:"source-proof"}):
            verify_gate(work)
            binary.write_bytes(b"modified-test-executable")
            rejected=False
            try:verify_gate(work)
            except AssertionError:rejected=True
            assert rejected,"modified pinned executable must fail before invocation"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["self-test", "prepare", "check", "gate", "run", "evaluate", "summarize"])
    parser.add_argument("--work", type=Path)
    parser.add_argument("--old", type=Path, default=Path("/private/tmp/forge-refinement-M7pekyfo"))
    parser.add_argument("--previous", type=Path, default=Path("/private/tmp/forge-presentation-WDMcNwan"))
    parser.add_argument("--max-trials", type=int, default=1)
    parser.add_argument("--max-evaluations", type=int, default=1)
    args = parser.parse_args()
    self_test()
    if args.command == "self-test":
        print("P114 experiment fidelity self-tests passed; no model call sent.")
        return
    if args.work is None:
        parser.error("--work is required")
    work = args.work.resolve()
    if args.command == "prepare": prepare(work, args.old.resolve(), args.previous.resolve())
    elif args.command == "check": offline_check(work)
    elif args.command == "gate": gate(work)
    elif args.command == "run": run(work, args.max_trials)
    elif args.command == "evaluate": evaluate(work, args.max_evaluations)
    else: summarize(work)


if __name__ == "__main__":
    main()
