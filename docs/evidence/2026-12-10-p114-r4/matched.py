#!/usr/bin/env python3
"""Measure a preregistered, tool-free five-arm P114 experiment on localhost."""
import argparse
import ast
import copy
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
OLD = HERE.parent / "2026-12-09-p114"
V5 = REPO / ".chainworks/research/2026-12-09-p114-v5"
DEFAULT_WORK = V5.with_name("2026-12-10-p114-r4")
LEGACY = Path("/private/tmp/forge-refinement-M7pekyfo/runner.py")
SCOPES = Path("/private/tmp/forge-acceptance-9Hivh7oD/scope.py")


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


v5 = load_module("p114_v5", OLD / "acceptance.py")
editor = load_module("p114_archive_editor", LEGACY)
grade = load_module("p114_matched_grader", HERE / "blind.py")
NAMES, MODEL, DIGEST = v5.NAMES, v5.MODEL, v5.MODEL_DIGEST
compact, sha, file_sha, load = v5.compact, v5.sha, v5.file_sha, v5.load
LINKS = "links_control"
RETAINED = "retained_without_semantic_retry"
ORDINARY = "new_reviewer_ordinary_retry"
CRITERION = "same_reviewer_text_criterion"
TARGETED = "substantive_targeted"
MODES = (LINKS, RETAINED, ORDINARY, CRITERION, TARGETED)
CASES = (
    "history-p070-r14", "history-p070-r4", "history-p106-r5", "history-p106-r4",
    "heldout-lost_external_wait_owner", "heldout-lost_grouped_source_links",
)
TEST = "p114_matched_native::p114_matched_native_bridge"
ROLLOUT_FIXTURES = tuple(
    "docs/evidence/rollout-contract/" + name
    for name in (
        "operator-readback/p084-full-surface.fixture.json",
        "negative/missing-operator-decision-fields.json",
        "negative/missing-hold-and-rollback.json",
    )
)
CAP = 6144
CTX = 65536
MAX_AUTHOR = 2
MAX_LINKS = 2
MAX_REVIEW = 2
MAX_GRADE = 2
GRADE_SEED = 913
TASK_INPUTS = (
    "idea_brief", "proposal_current", "proposal_review_summary", "review_corpus_bundle_v2",
    "score_lift_backlog", "proposal_fact_digest", "run_state",
)
REVIEW_PROMPT = """Independently re-review one retained proposal. Compare each supplied issue to its own
underlying evidence and the existing operative clauses. A material change may already be sufficient.
Return {"items":[{"id":"exact supplied ID","decision":"retry|satisfied|external","gap":"concrete
unmet requirement or reason for disposition","criteria":["at most three verifiable acceptance
scenarios"]}]}. Use every ID exactly once. Give a substantive gap and at least one criterion
for each retry. A design requirement does not imply the test has run. Don't prescribe new scope."""
RETRY_PROMPT = """Refine the retained design on the supplied reviewer gaps. Edit only under the
supplied paths, preserving valid decisions, current source links and external waits. Do not invent
validation evidence. Respond with {"edits":[{"op":"add|replace|remove","path":"/exact/pointer",
"value":"use valid JSON type, omit for remove"}],"items":[{"id":"each assigned ID",
"note":"substantive change or residual gap"}]}. Treat criteria, if given, as examples of observable
acceptance, and retain style and schema. An empty edit list is appropriate when no grounded change
is possible. The harness will assemble the three output records and validate them."""


def durable(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".writing")
    with temporary.open("xb") as stream:
        stream.write(compact(value) + b"\n")
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)
    descriptor = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def stamps():
    return time.perf_counter(), time.time()


def elapsed(started):
    return {"seconds":time.perf_counter() - started[0], "from_unix":started[1], "to_unix":time.time()}


def model_probe():
    endpoints = {}
    for suffix in ("version", "tags", "ps"):
        with v5.HTTP.open(v5.HOST + "/api/" + suffix, timeout=15) as response:
            endpoints[suffix] = json.load(response)
    row = next(row for row in endpoints["tags"]["models"] if row["name"] == MODEL)
    if row["digest"] != DIGEST:
        raise RuntimeError("local model digest differs from the frozen model")
    return {"version":endpoints["version"], "model":row, "loaded":[
        item["name"] for item in endpoints["ps"]["models"]
    ]}


def infer(folder, messages, seed, schema=None):
    """A reserved directory can never be reused after an ambiguous send."""
    folder.mkdir(parents=True, exist_ok=False)
    payload = {
        "model": MODEL, "messages":messages, "stream":False, "format":schema or "json",
        "think": False, "keep_alive": "10m",
        "options": {"temperature":0, "seed":seed, "num_ctx":CTX, "num_predict":CAP},
    }
    started = stamps()
    claim = {"request_sha256":sha(compact(payload)), "from_unix":started[1]}
    durable(folder / "request.json", payload)
    durable(folder / "send-reserved.json", claim)
    req = v5.urllib.request.Request(v5.HOST + "/api/chat", data=compact(payload),
                                  headers={"Content-Type":"application/json"})
    try:
        with v5.HTTP.open(req, timeout=1400) as response:
            body = json.load(response)
        durable(folder / "raw-response.json", body)
    except BaseException as error:
        durable(folder / "unknown-outcome.json", {**claim,"error":type(error).__name__,"resend":False,
                                                 **elapsed(started)})
        raise v5.UnknownInferenceOutcome(f"Preserved unresolved send at {folder}") from error
    durable(folder / "timing.json", {**claim, **elapsed(started),
        "prompt_tokens":body.get("prompt_eval_count"), "output_tokens":body.get("eval_count"),
        "load_ns":body.get("load_duration"), "prefill_ns":body.get("prompt_eval_duration"),
        "decode_ns":body.get("eval_duration"),"done_reason":body.get("done_reason"),
    })
    if (body.get("model") != MODEL or not body.get("done") or body.get("done_reason") == "length"
        or body.get("message", {}).get("tool_calls")
        or body.get("prompt_eval_count", 0) + body.get("eval_count", 0) >= CTX - 100):
        raise ValueError("wrong, truncated, tool-bearing or incomplete model response")
    return json.loads(body["message"]["content"])


def output_hashes(outputs):
    return {name:sha(body.encode()) for name, body in outputs.items()}


def source_files(case):
    records = {}
    for item in case["source"]["files"]:
        data = Path(item["path"]).read_bytes()
        if sha(data) != item["sha256"]:
            raise RuntimeError(f"source hash mismatch for {item['name']}")
        records[item["name"]] = data.decode()
    return records


def scoped_paths():
    declarations = ast.parse(SCOPES.read_text()).body
    for statement in declarations:
        if isinstance(statement, ast.Assign) and [node.id for node in statement.targets] == ["SCOPES"]:
            return ast.literal_eval(statement.value)
    raise RuntimeError("missing archived author scopes")


def fingerprint():
    return {str(path.relative_to(REPO) if path.is_relative_to(REPO) else path):file_sha(path)
            for path in (Path(__file__), HERE / "blind.py", OLD / "acceptance.py", LEGACY, SCOPES,
                         OLD / "registered-protocol.json", REPO / "examples/workflows/full-mvp-live.yaml",
                         REPO / "examples/agents/agents.yaml",
                         REPO / "control-plane/crates/engine/tests/support/p114_matched_native.rs",
                         *(REPO / name for name in ROLLOUT_FIXTURES))}


def prepare(work, binary):
    if (work / "protocol.json").exists():
        raise FileExistsError("Native research protocol is already registered")
    v5_receipt = load(OLD / "registered-protocol.json")
    v5_rows = {row["case"]:row for row in v5_receipt["cases"] + v5_receipt["historical_cases"]}
    rows, labels = [], {}
    for index, name in enumerate(CASES):
        case = v5.read_case(V5, v5_rows[name])
        sources = source_files(case)
        row = dict(v5_rows[name])
        row.update(
            three_initial_output_sha256=output_hashes(case["outputs"]),
            source_file_sha256=output_hashes(sources),
            rubric_sha256=sha(compact(case["rubric"])),
            grading_rules_sha256=sha(compact(case["grading_rules"])),
            order=list(MODES[index % len(MODES):] + MODES[:index % len(MODES)]),
        )
        durable(work / "cases" / name / "seed.json", case)
        rows.append(row)
        labels[name] = {mode:secrets.token_hex(10) for mode in MODES}
    installed = model_probe()
    native = work / "bin" / "p114_executor"
    native.parent.mkdir(parents=True, exist_ok=True)
    if native.exists():
        raise FileExistsError(native)
    import shutil
    shutil.copy2(binary, native)
    protocol = {
        "schema_version": 1, "registered_at_unix":time.time(),
        "intent":"Matched continuation from the same frozen retained three-output bundle in every arm; fresh local model calls after the historical charged prefix.",
        "model":MODEL, "model_digest":DIGEST, "endpoint":v5.HOST + "/api/chat",
        "ollama_version":installed["version"], "options":{"temperature":0,"num_ctx":CTX,"num_predict":CAP},
        "think":False,"tools":[],"keep_alive":"10m",
        "sources_sha256":fingerprint(), "native_binary_sha256":file_sha(native), "native_test":TEST,
        "supplement_origin":"P106-R4 previously failed to deliver in the historical links control; exclude from primary totals regardless of this outcome.",
        "native_test_stack_bytes":8388608,
        "native_scope":"Real BackgroundExecutor against an isolated migrated SQLite control plane with test-only fixture admission and tool-free Ollama response transport. No production-provider rollout.",
        "bounds":{"author":MAX_AUTHOR,"links_read_turns":MAX_LINKS,"shared_reviewer":MAX_REVIEW,
                  "native_targeted_repair":2,"blind_grade":MAX_GRADE,"blind_grader_seed":GRADE_SEED},
        "arms":{
            LINKS:"Use the archived links control wire protocol on the same initial draft. Reveal only contemporaneously requested scoped source links; materialize editor delta and send three resulting records through ordinary native settlement.",
            RETAINED:"Resume archived durable proposal without substantive retry. Native ordinary schema and current-pass validation may hold it.",
            ORDINARY:"Share one fresh independent reviewer with criteria arm, charge it in full here. Execute the reviewer-gap delta without the criteria text via ordinary native settlement.",
            CRITERION:"Identical shared review, packet, scopes, writer and limits to ordinary arm, with the frozen reviewer-generated criteria appended.",
            TARGETED:"Resume the frozen draft in prospective targeted_v1 fixture mode. Only real native grants can admit model amendment. Apply and publish solely inside native executor. Unknown issues receive no fabricated checker.",
        },
        "charge_policy":"Charge entire archived common prefix to every arm, plus seed/source reads, link reads, model sends (including rejected), reviewer where applicable, actual native DB work, receipt readback. Offline assessment and checker engineering are reported separately.",
        "cases":rows, "blind_label_map_sha256":sha(compact(labels)),
        "blind_policy":"Score every case/arm, including available unaccepted fallback candidates. Run v5's unchanged original rubric, grading rules and literal pointer/quote validator. Quote catalog is candidate-only and provides validated evidence handles. The model sees only the blind candidate, its original sources and those handles. No arm/cohort/timing/settlement/earlier-grade metadata.",
        "decision":"HOLD unless primary targeted delivery has extra full closure against links control, all baseline full results and coverage are preserved, overall time is lower, and held-out delivery/preservation and independent rollout authorization succeed. Invalid or missing grades preclude a positive conclusion.",
    }
    durable(work / "blind-map.private.json", labels)
    durable(work / "model-preflight.json", installed)
    durable(work / "protocol.json", protocol)
    durable(HERE / "registered-protocol.json", protocol)


def pinned(work):
    protocol = load(work / "protocol.json")
    if protocol != load(HERE / "registered-protocol.json") or protocol["sources_sha256"] != fingerprint():
        raise RuntimeError("matching registration or source pins changed")
    if file_sha(work / "bin" / "p114_executor") != protocol["native_binary_sha256"]:
        raise RuntimeError("native bridge binary changed")
    return protocol


def case_inputs(work, row):
    case = v5.read_case(work, row)
    records = source_files(case)
    if output_hashes(case["outputs"]) != row["three_initial_output_sha256"]:
        raise RuntimeError("registered starting output hashes differ")
    inputs = {name:records[name] for name in TASK_INPUTS}
    inputs["score_lift_backlog"] = compact(case["backlog"]).decode()
    return case, records, inputs


def native(work, folder, case, inputs, outputs, *, targeted, offline=False):
    started = stamps()
    protocol = pinned(work)
    folder.mkdir(parents=True, exist_ok=False)
    request = folder / "native-request.json"
    receipt = folder / "native-receipt.json"
    durable(request, {"targeted":targeted, "task_inputs":inputs, "candidate_outputs":outputs,
                      "rollout_fixtures":{name:(REPO / name).read_text() for name in ROLLOUT_FIXTURES}})
    env = dict(os.environ, RUST_MIN_STACK="8388608",
               CHAINWORKS_P114_MATCHED_REQUEST=str(request), CHAINWORKS_P114_MATCHED_RESPONSE=str(receipt))
    spoke = set()
    with (folder / "native.log").open("xb") as log:
        proc = subprocess.Popen([str(work / "bin" / "p114_executor"), "--ignored", "--exact", TEST, "--nocapture"],
                                stdout=log, stderr=subprocess.STDOUT, env=env)
        try:
            while proc.poll() is None:
                for path in sorted(folder.glob("send-*.json")):
                    number = path.stem.split("-")[1]
                    if number in spoke:
                        continue
                    spoke.add(number)
                    send = load(path)
                    for item in send["inputs"]:
                        if sha(item["content"].encode()) != item["sha256"]:
                            raise RuntimeError("native dispatch record hash mismatch")
                    response = folder / f"response-{number}.json"
                    if offline:
                        durable(response, {"outcome":"unknown"})
                        continue
                    prompt = [
                        {"role":"system","content":"Tool-free author. Use only the exact engine grant, with its bounded scope. Return the native CHAINWORKS_OUTPUT envelope. Copy all authority bytes exactly."},
                        {"role":"user","content":compact(send["inputs"]).decode()},
                        {"role":"user","content":send["prompt"]},
                    ]
                    try:
                        reply = infer(folder / f"model-{number}", prompt, case["seed"])
                        body = reply["CHAINWORKS_OUTPUT"]
                        if set(reply) != {"CHAINWORKS_OUTPUT"} or set(body) != {"proposal_draft_amendment"}:
                            raise ValueError("bad native amendment envelope")
                    except v5.UnknownInferenceOutcome:
                        durable(response, {"outcome":"unknown"})
                        proc.wait(timeout=45)
                        raise
                    except (ValueError, KeyError, TypeError):
                        durable(response, {"outcome":"received_rejected_envelope"})
                    else:
                        durable(response, {"outcome":"received","amendment":body["proposal_draft_amendment"]})
                time.sleep(0.03)
        finally:
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=30)
    if not receipt.exists():
        raise RuntimeError(f"native bridge exited {proc.returncode} before writing its receipt; see {folder / 'native.log'}")
    native_result = load(receipt)
    durable(folder / "native-cost.json", elapsed(started))
    if proc.returncode or not native_result["ok"]:
        raise RuntimeError(f"native bridge failed for {folder}: {native_result.get('error')}")
    if protocol != pinned(work):
        raise RuntimeError("native source pins changed during measurement")
    result = native_result["receipt"]
    if result["input_sha256"] != output_hashes(inputs):
        raise RuntimeError("native frozen inputs differ")
    for item in (result["publication"] or {}).get("outputs", {}).values():
        if sha(item["body"].encode()) != item["sha256"] or item["generation"] != result["publication"]["generation"]:
            raise RuntimeError("native publication hash or generation drift")
    return result


def pointer(value, path):
    for part in path.split("/")[1:]:
        key = part.replace("~1", "/").replace("~0", "~")
        value = value[int(key)] if isinstance(value, list) else value[key]
    return value


def links_read(case, raw_sources, refs):
    if not isinstance(refs, list) or not 1 <= len(refs) <= 12 or len(set(refs)) != len(refs):
        raise ValueError("open between 1 and 12 distinct allowed evidence links")
    result = []
    for ref in refs:
        file, path = ref.split("#", 1)
        record = case["source"]["evidence"][ref]
        current = pointer(json.loads(raw_sources[file]), path)
        if current != record["record"] or sha(raw_sources[file].encode()) != record["source_sha256"]:
            raise RuntimeError("evidence link differs from frozen source")
        result.append(record)
    return result


def native_diagnostic(receipt):
    validation = receipt.get("native_validation_rejection") or {}
    return validation.get("failure_summary") or receipt["work_error"]


def links_author(work, folder, case, sources, inputs):
    spec = case["source"]
    refs = sorted(spec["evidence"])
    messages = [
        {"role":"system","content":spec["original_role"].strip() + "\n\n" + editor.RULES},
        {"role":"user","content":compact({
            "review_pass_id":case["backlog"]["review_pass_id"], "frozen_start":case["outputs"],
            "idea_brief":inputs["idea_brief"],"current_rows":spec["open_items"],
            "current_ids":[row["id"] for row in case["backlog"]["items"]],"allowed_links":refs,
        }).decode()},
    ]
    submissions, link_turns, last, receipt = 0, 0, case["outputs"], None
    for turn in range(1, MAX_AUTHOR + MAX_LINKS + 1):
        try:
            reply = infer(folder / f"author-{turn}", messages, case["seed"])
            if reply["action"] == "read_evidence":
                if link_turns >= MAX_LINKS:
                    raise ValueError("the two link-opening turns are spent; submit the proposal now")
                read_started = stamps()
                evidence = links_read(case, sources, reply["refs"])
                link_turns += 1
                durable(folder / f"link-read-{turn}.json", {"refs":reply["refs"], **elapsed(read_started)})
                observation = {"delivered_linked_evidence":evidence}
            elif reply["action"] == "submit":
                submissions += 1
                document = json.loads(case["outputs"]["proposal_current"])
                revised = editor.apply_edits(document, reply["proposal_edits"])
                candidate = {name:compact(value).decode() for name, value in zip(
                    NAMES, (revised, reply[NAMES[1]], reply[NAMES[2]]), strict=True)}
                last = candidate
                receipt = native(work, folder / f"native-{turn}", case, inputs, candidate, targeted=False)
                if receipt["publication"] or submissions >= MAX_AUTHOR:
                    break
                observation = {"validation_rejected":True,"error":native_diagnostic(receipt),"instruction":"Resubmit the full delta and receipts against the unchanged frozen start."}
            else:
                raise ValueError("required action: read_evidence or submit")
        except (ValueError, KeyError, IndexError, TypeError) as error:
            durable(folder / f"rejection-{turn}.json", {"reason":str(error)[:1500]})
            submissions += 1
            if submissions >= MAX_AUTHOR:
                break
            observation = {"invalid_response":str(error)[:900],"instruction":"Use the prescribed JSON action and retry."}
        messages.append({"role":"user","content":compact(observation).decode()})
    if receipt is None:
        receipt = native(work, folder / "native-fallback", case, inputs, last, targeted=False)
        return last, receipt, False
    return last, receipt, True


def slimmer(paths):
    return [path for path in sorted(set(paths))
            if not any(path.startswith(parent + "/") for parent in paths if parent != path)]


def review_shared(work, row, case, sources):
    folder = work / "reviews" / row["case"]
    path = folder / "result.json"
    if path.exists():
        return load(path)
    folder.mkdir(parents=True, exist_ok=False)
    started = stamps()
    scopes = scoped_paths()[case["source_case"]]
    doc = json.loads(case["outputs"][NAMES[0]])
    items = [item for item in case["source"]["open_items"] if item["record"]["id"] in scopes]
    if set(scopes) != {item["record"]["id"] for item in items}:
        raise RuntimeError("reviewer scope and original issues differ")
    items = [{"finding":item["record"],"evidence":links_read(case, sources, item["links"]),
              "paths":["/" + path for path in scopes[item["record"]["id"]].split()]}
             for item in items]
    sections = {path:pointer(doc, path) for path in slimmer([path for item in items for path in item["paths"]])}
    packet = {"items":items, "sections":sections}
    durable(folder / "packet.json", packet)
    messages = [{"role":"system","content":REVIEW_PROMPT},
                {"role":"user","content":compact(packet).decode()}]
    issues, result = [], None
    for attempt in range(1,MAX_REVIEW+1):
        try:
            reply = infer(folder / f"review-{attempt}", messages, case["seed"])
            values = reply["items"]
            ids = [item["id"] for item in values]
            if len(ids) != len(scopes) or set(ids) != set(scopes):
                raise ValueError("review must contain every scoped ID exactly once")
            for item in values:
                if item["decision"] not in {"retry","satisfied","external"} or not isinstance(item["gap"], str):
                    raise ValueError("bad review status or gap")
                if not isinstance(item["criteria"], list) or len(item["criteria"]) > 3 or any(
                    not isinstance(rule,str) or not rule.strip() for rule in item["criteria"]
                ) or item["decision"] == "retry" and (not item["gap"].strip() or not item["criteria"]):
                    raise ValueError("retry needs a source-based gap and testable criteria")
            result = values
            break
        except (ValueError, KeyError, TypeError, IndexError) as error:
            issues.append(str(error)[:1200])
            messages.append({"role":"user","content":"Invalid review. Reassess, using every exact supplied ID once with the prescribed fields."})
    out = {"review":result,"packet":packet,"errors":issues,**elapsed(started)}
    durable(path, out)
    return out


def ordinary_materialize(case, reply, selected, scopes):
    items = reply["items"]
    edits = reply["edits"]
    if (not isinstance(items,list) or len(items) != len(selected)
        or {item["id"] for item in items} != set(selected) or not isinstance(edits,list) or len(edits) > 128):
        raise ValueError("one disposition per selected ID and at most 128 operations required")
    if any(not isinstance(item["note"],str) or not item["note"].strip() for item in items):
        raise ValueError("each selected ID needs a concrete note")
    if any(not any(edit["path"] == path or edit["path"].startswith(path + "/") for path in scopes) for edit in edits):
        raise ValueError("ordinary delta exceeds the shared frozen sections")
    if not edits:
        return case["outputs"]
    out = {name:json.loads(body) for name,body in case["outputs"].items()}
    revised = editor.apply_edits(out[NAMES[0]], edits)
    out[NAMES[0]] = revised
    revision = "r4-research-" + sha(compact([revised["proposal_revision_id"],edits,items]))[:24]
    for document in out.values():
        document["proposal_revision_id"] = revision
    out[NAMES[1]]["matched_followup"] = items
    coverage = out[NAMES[2]]
    coverage["sections_changed"] = list(dict.fromkeys([*coverage["sections_changed"],
                                                       *(item["path"] for item in edits)]))
    return {name:compact(body).decode() for name,body in out.items()}


def ordinary_author(work, folder, case, inputs, mode, review):
    chosen = {item["id"]:item for item in review["review"] or [] if item["decision"] == "retry"}
    if not chosen:
        receipt = native(work, folder / "native-retained", case, inputs, case["outputs"], targeted=False)
        return case["outputs"], receipt, review["review"] is not None
    packet = review["packet"]
    selected = [item for item in packet["items"] if item["finding"]["id"] in chosen]
    paths = slimmer([path for item in selected for path in item["paths"]])
    document = json.loads(case["outputs"][NAMES[0]])
    prompt = {"items":selected, "sections":{path:pointer(document,path) for path in paths},
              "gaps":{key:value["gap"] for key,value in chosen.items()}}
    if mode == CRITERION:
        prompt["acceptance_criteria"] = {key:value["criteria"] for key,value in chosen.items()}
    messages = [{"role":"system","content":RETRY_PROMPT},
                {"role":"user","content":compact(prompt).decode()}]
    last, receipt = case["outputs"], None
    for attempt in range(1, MAX_AUTHOR+1):
        try:
            reply = infer(folder / f"author-{attempt}", messages, case["seed"])
            last = ordinary_materialize(case, reply, chosen, paths)
            receipt = native(work, folder / f"native-{attempt}", case, inputs, last, targeted=False)
            if receipt["publication"]:
                break
            error = ValueError(f"Native settlement rejected the candidate: {native_diagnostic(receipt)}")
        except (ValueError, KeyError, TypeError, IndexError) as problem:
            error = problem
        durable(folder / f"rejection-{attempt}.json", {"reason":str(error)[:1500]})
        messages.append({"role":"user","content":f"Correct the rejected submission against the same starting draft. Diagnostic: {str(error)[:1000]}"})
    if receipt is None:
        receipt = native(work, folder / "native-fallback", case, inputs, last, targeted=False)
        return last, receipt, False
    return last, receipt, True


def accounting(folder):
    requests = sorted(folder.rglob("send-reserved.json"))
    more = []
    for reservation in requests:
        request = load(reservation)
        measured = load(reservation.with_name("timing.json"))
        if request["request_sha256"] != sha(compact(load(reservation.with_name("request.json")))):
            raise RuntimeError("durable HTTP request changed")
        more.append({**measured, "receipt_sha256":file_sha(reservation.with_name("raw-response.json"))})
    return {"calls":len(requests),"seconds":sum(row["seconds"] for row in more),
            "tokens_in":sum(row["prompt_tokens"] or 0 for row in more),
            "tokens_out":sum(row["output_tokens"] or 0 for row in more),"calls_data":more}


def trial(work, row, mode, labels):
    folder = work / "trials" / row["case"] / mode
    if (folder / "result.json").exists():
        return
    folder.mkdir(parents=True,exist_ok=False)
    started = stamps()
    case, sources, inputs = case_inputs(work, row)
    seed_read = elapsed(started)["seconds"]
    shared_note, shared_s, shared_calls = None, 0.0, 0
    arm_start = stamps()
    if mode == LINKS:
        last, receipt, delivered = links_author(work, folder, case, sources, inputs)
    elif mode in (ORDINARY, CRITERION):
        shared_note = review_shared(work, row, case, sources)
        shared_s, shared_calls = shared_note["seconds"], accounting(work / "reviews" / row["case"])["calls"]
        arm_start = stamps()
        last, receipt, delivered = ordinary_author(work, folder, case, inputs, mode, shared_note)
    else:
        last = case["outputs"]
        receipt = native(work, folder / "native", case, inputs, last, targeted=mode == TARGETED)
        delivered = True
    arm_elapsed = elapsed(arm_start)
    accepted = bool(receipt["publication"]) and delivered
    if receipt["publication"]:
        last = {key:value["body"] for key,value in receipt["publication"]["outputs"].items()}
    elif receipt.get("private_tip"):
        last = receipt["private_tip"]["outputs"]
        if output_hashes(last) != receipt["private_tip"]["output_hashes"]:
            raise RuntimeError("private candidate hash mismatch")
    label = labels[row["case"]][mode]
    blind_folder = work / "blind" / label
    packet = {
        "source_inputs":{key:sources[key] for key in ("idea_brief","proposal_current")},
        "source_reviews":case["source"]["evidence"],"source_backlog":case["backlog"],
        "candidate":{name:json.loads(last[name]) for name in NAMES},"rubric":case["rubric"],
        "grading_rules":case["grading_rules"],
    }
    durable(blind_folder / "packet.json", packet)
    result = {
        "mode":mode,"case":row["case"],"source_case":row["source_case"],"group":row["group"],
        "accepted":accepted,"delivered_model_delta":delivered,"native_work_status":receipt["work_status"],
        "input_sha256":output_hashes(inputs),"start_sha256":output_hashes(case["outputs"]),
        "final_sha256":output_hashes(last),"candidate_packet_sha256":file_sha(blind_folder / "packet.json"),
        "native_receipt_sha256":file_sha(next(path for path in sorted(folder.glob("native*/native-receipt.json"), reverse=True)
                                if load(path)["receipt"] == receipt)),
        "accepted_generation":(receipt["publication"] or {}).get("generation"),
        "native_draft":receipt["draft"], "native_preflight_seconds":receipt["setup_seconds"],
        "native_execution_including_model_seconds":receipt["execution_seconds"],
        "native_readback_seconds":receipt["readback_seconds"],
        "native_validation_check_times_utc":[row["created_at"] for row in receipt["private_checks"]],
        "native_amendment_times_utc":[row["created_at"] for row in receipt["amendment_receipts"]],
        "native_publication_times_utc":{
            "generation_created":(receipt["publication"] or {}).get("created_at"),
            "work_completed":receipt["work_completion_utc"],
        },
        "input_read_seconds":seed_read,"arm_seconds":arm_elapsed["seconds"],"window":arm_elapsed,
        "prefix_seconds":case["common_prefix_charged_s"],"prefix_calls":case["common_prefix_model_calls"],
        "charged_shared_review_seconds":shared_s,"charged_shared_review_calls":shared_calls,
        "review_validation_errors":shared_note["errors"] if shared_note else [],
        "model":accounting(folder),
        "native_attempts":[load(path) for path in sorted(folder.glob("native*/native-cost.json"))],
        "link_reads":[load(path) for path in sorted(folder.glob("link-read-*.json"))],
        "rejected_responses":[load(path)["reason"] for path in sorted(folder.glob("rejection-*.json"))],
    }
    result["charged_seconds"] = result["prefix_seconds"] + shared_s + seed_read + arm_elapsed["seconds"]
    result["charged_calls"] = result["prefix_calls"] + shared_calls + result["model"]["calls"]
    durable(folder / "result.json", result)
    print("TRIAL", row["case"], mode, "accepted", accepted, "charged_seconds", round(result["charged_seconds"],2),
          "calls", result["charged_calls"], flush=True)


def run(work, maximum):
    protocol = pinned(work)
    if not (work / "native-preflight.json").exists():
        raise RuntimeError("prove the pinned bridge in preflight before authorization of model sends")
    if model_probe()["version"] != protocol["ollama_version"]:
        raise RuntimeError("Ollama version changed since registration")
    labels = load(work / "blind-map.private.json")
    if sha(compact(labels)) != protocol["blind_label_map_sha256"]:
        raise RuntimeError("private labels changed")
    count = 0
    for row in protocol["cases"]:
        for mode in row["order"]:
            if (work / "trials" / row["case"] / mode / "result.json").exists():
                continue
            if count >= maximum or (work / "pause").exists():
                return
            trial(work, row, mode, labels)
            count += 1


def preflight(work):
    protocol = pinned(work)
    row = protocol["cases"][1]
    case, _, inputs = case_inputs(work, row)
    non_targeted = native(work, work / "preflight" / "ordinary", case, inputs, case["outputs"], targeted=False, offline=True)
    if not non_targeted["publication"]:
        raise RuntimeError("retained valid archived bundle must have a real native publication")
    row = protocol["cases"][0]
    case, _, inputs = case_inputs(work, row)
    targeted = native(work, work / "preflight" / "targeted", case, inputs, case["outputs"], targeted=True, offline=True)
    if not targeted["private_checks"]:
        raise RuntimeError("targeted preflight did not exercise the native checked-draft path")
    durable(work / "native-preflight.json", {
        "ordinary_generation":non_targeted["publication"]["generation"],
        "ordinary_input_sha256":non_targeted["input_sha256"],
        "ordinary_receipt_sha256":file_sha(work / "preflight/ordinary/native-receipt.json"),
        "targeted_receipt_sha256":file_sha(work / "preflight/targeted/native-receipt.json"),
        "targeted_checks":len(targeted["private_checks"]), "targeted_grants":targeted["draft"],
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command",choices=("prepare","preflight","run","evaluate","summarize","self-test"))
    parser.add_argument("--work", type=Path, default=DEFAULT_WORK)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--maximum",type=int,default=30)
    args = parser.parse_args()
    work = args.work.resolve()
    os.umask(0o077)
    if args.command == "prepare":
        prepare(work, args.binary)
    elif args.command == "preflight":
        preflight(work)
    elif args.command == "run":
        run(work, args.maximum)
    elif args.command == "evaluate":
        grade.evaluate(sys.modules[__name__], work, args.maximum)
    elif args.command == "summarize":
        grade.summarize(sys.modules[__name__], work)
    else:
        grade.self_test(sys.modules[__name__])


if __name__ == "__main__":
    main()
