#!/usr/bin/env python3
"""Pair archived R4 candidate settlement on API and native files without inference."""
import argparse
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
R4 = REPO / ".chainworks/research/2026-12-10-p114-r4"
OLD_DOCS = HERE.parent / "2026-12-10-p114-r4"
WORK = R4.with_name("2026-12-10-p114-r4-transport")
TEST = "p114_transport_cost::p114_transport_cost_candidate_settlement"
CONTROL = "links_control"
FIXTURES = tuple(
    "docs/evidence/rollout-contract/" + name for name in (
        "operator-readback/p084-full-surface.fixture.json",
        "negative/missing-operator-decision-fields.json",
        "negative/missing-hold-and-rollback.json",
    )
)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".writing")
    with temporary.open("x") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2, allow_nan=False)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)


def hashes(mapping):
    return {key:digest(value.encode()) for key,value in mapping.items()}


def source_pins():
    paths = [
        str(Path(__file__).relative_to(REPO)),
        "control-plane/crates/engine/tests/support/p114_transport_cost.rs",
        "examples/workflows/full-mvp-live.yaml","examples/agents/agents.yaml",
        str((OLD_DOCS / "registered-protocol.json").relative_to(REPO)),
        str((OLD_DOCS / "model-study-summary.json").relative_to(REPO)),
        *FIXTURES,
    ]
    return {name:file_sha(REPO / name) for name in paths}


def build_candidate(row, case, mode, source):
    folder = source / "trials" / case / mode
    prior_path = folder / "result.json"
    prior = read(prior_path)
    owner = next(path for path in folder.glob("native*/native-receipt.json")
                 if file_sha(path) == prior["native_receipt_sha256"])
    old = read(owner)["receipt"]
    request = read(owner.with_name("native-request.json"))
    inputs = request["task_inputs"]
    seed = read(source / "cases" / case / "seed.json")
    if hashes(inputs) != prior["input_sha256"] or hashes(seed["outputs"]) != row["three_initial_output_sha256"]:
        raise RuntimeError(f"recorded R4 input basis diverged in {case}/{mode}")
    raw_paths = sorted(folder.rglob("raw-response.json"))
    raw_hashes = {str(path.relative_to(folder)):file_sha(path) for path in raw_paths}
    original_completion = None
    if mode == CONTROL and not prior["delivered_model_delta"]:
        # R4 used an archival fallback for blind assessment in these lanes.
        # It is never put into the provider output of this replay control.
        candidate, kind = None, "control_no_materialized_bundle"
        if raw_paths:
            original_completion = read(raw_paths[-1])["message"]["content"]
    elif old["publication"]:
        candidate = {key:value["body"] for key,value in old["publication"]["outputs"].items()}
        kind = "exact_r4_published_candidate"
    elif old.get("private_tip"):
        candidate = old["private_tip"]["outputs"]
        kind = "exact_r4_held_private_tip"
    else:
        candidate = request["candidate_outputs"]
        kind = "exact_r4_native_rejected_candidate"
    candidate_sha = hashes(candidate) if candidate is not None else {}
    if candidate is not None and candidate_sha != prior["final_sha256"]:
        raise RuntimeError(f"R4 candidate changed in {case}/{mode}")
    return {
        "case":case,"group":row["group"],"mode":mode,"candidate_kind":kind,
        "r4_delivered":prior["accepted"],"r4_result_sha256":file_sha(prior_path),
        "r4_native_receipt_sha256":file_sha(owner),"r4_native_request_sha256":file_sha(owner.with_name("native-request.json")),
        "r4_raw_response_sha256":raw_hashes,"r4_rejected_response_reasons":prior["rejected_responses"],
        "r4_review_validation_errors":prior["review_validation_errors"],
        "r4_shared_prefix_s":prior["prefix_seconds"],"r4_shared_prefix_calls":prior["prefix_calls"],
        "r4_arm_charged_s":prior["charged_seconds"],"r4_arm_charged_calls":prior["charged_calls"],
        "r4_candidate_hashes_if_available":prior["final_sha256"],
        "request":{
            "inputs":inputs,"input_sha256":prior["input_sha256"],"starting_draft_sha256":prior["start_sha256"],
            "candidate":candidate,"candidate_sha256":candidate_sha,"original_completion":original_completion,
            "completion_sha256":digest(original_completion.encode()) if original_completion is not None else None,
            "rollout_fixtures":request["rollout_fixtures"],
        },
    }


def prepare(work, source, cargo_output):
    if (work / "protocol.json").exists() or (HERE / "registered-protocol.json").exists():
        raise FileExistsError("supplement already registered")
    messages = [json.loads(line) for line in cargo_output.read_text().splitlines()]
    binary = Path(next(item["executable"] for item in messages
        if item["reason"] == "compiler-artifact" and item["target"]["name"] == "p114_executor"
        and item.get("executable")))
    compiled = next(dict(item["env"])["CHAINWORKS_REVIEW_STORAGE_COMPILED_SOURCE"] for item in messages
        if item["reason"] == "build-script-executed" and item["package_id"].endswith("engine#0.1.0"))
    pinned_binary = work / "bin" / "p114_executor"
    pinned_binary.parent.mkdir(parents=True, exist_ok=False)
    shutil.copy2(binary, pinned_binary)
    if compiled.encode() not in pinned_binary.read_bytes():
        raise RuntimeError("Rust source stamp is absent from the pinned test executable")
    original = read(source / "protocol.json")
    if file_sha(source / "protocol.json") != file_sha(OLD_DOCS / "registered-protocol.json"):
        raise RuntimeError("R4 portable and raw registrations disagree")
    original_total = read(OLD_DOCS / "model-study-summary.json")
    if original_total["valid_blind_assessments"] != 30 or original_total["rollout"] != "HOLD":
        raise RuntimeError("need the closed matched R4 study")
    pairs = []
    for row in original["cases"]:
        for mode in row["order"]:
            packet = build_candidate(row, row["case"], mode, source)
            path = work / "packets" / row["case"] / (mode + ".json")
            save(path, packet)
            metadata = {k:v for k,v in packet.items() if k not in
                        {"request","r4_rejected_response_reasons","r4_review_validation_errors"}}
            order = ["versioned_api","native_file"] if len(pairs)%2 == 0 else ["native_file","versioned_api"]
            packet_fields = {key:value for key,value in packet["request"].items() if key.endswith("sha256")}
            pairs.append({**metadata,**packet_fields,"packet_sha256":file_sha(path),"order":order})
    protocol = {
        "schema_version":1,"registered_at_unix":time.time(),"pairs":pairs,
        "r4_protocol_sha256":file_sha(source / "protocol.json"),
        "r4_summary_sha256":file_sha(OLD_DOCS / "model-study-summary.json"),
        "source_pins":source_pins(),"cargo_output_sha256":file_sha(cargo_output),
        "compiled_native_source_sha256":compiled,"native_binary_sha256":file_sha(pinned_binary),
        "native_test":TEST,"real_inference_calls":0,"threads":"one instrumented fixture execution at a time",
        "replay_policy":"Both transports use current stock targeted_v1 checks, with the atomic_v1 file switch only on the file leg. Fresh synthetic claims do not reuse, rewrite or impersonate original grant authority. The model-free adapter supplies exact archived candidate bytes, or exact recorded completion text and no declared outputs where the original control supplied no materialized bundle. Any requested amendment is recorded as a failed fixture response with no model send and no new patch.",
        "cost_policy":"Historical author, review and shared-prefix units remain in R4 and are reported for provenance without adding them to replay seconds. Inputs, fixture transfer, settlement and readback use monotonic clocks. Capture-to-stage, stage-to-check, check-to-accept and accepted-to-file-publish are database record wall intervals; API acceptance and visibility share one commit. No file-model arm or combined latency gain is estimated.",
        "decision":"HOLD. This zero-inference supplement measures physical settlement and preservation of rejection, separate from matched quality and original times.",
    }
    save(work / "protocol.json", protocol)
    save(HERE / "registered-protocol.json", protocol)
    print("REGISTERED",len(pairs),"pairs",file_sha(work / "protocol.json"),compiled,flush=True)


def elapsed_at(start, end):
    return (datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds() if start and end else None


def breakdown(receipt):
    returned = receipt["timing"]["first_fixture_return_at"]
    submission = receipt["submission_record_at"]
    begin = receipt["validation_checks"][0]["at"] if receipt["validation_checks"] else None
    finish = receipt["validation_checks"][-1]["at"] if receipt["validation_checks"] else None
    pub = receipt["publication"] or {}
    reject = receipt["native_rejection"] or {}
    generation = pub.get("generation_record_at")
    return {
        "first_return_to_staged_submission_s":elapsed_at(returned,submission),
        "staged_submission_to_first_check_record_s":elapsed_at(submission,begin),
        "first_to_last_check_record_s":elapsed_at(begin,finish),
        "last_check_to_generation_record_s":elapsed_at(finish,generation),
        "generation_record_to_file_pointer_published_record_s":
            elapsed_at(generation,pub.get("published_record_at")) if receipt["file_control"] else None,
        "first_return_to_validation_rejection_record_s":elapsed_at(returned,reject.get("at")),
    }


def run_leg(work, protocol, row, mode):
    folder = work / "measurements" / row["case"] / row["mode"] / mode
    folder.mkdir(parents=True, exist_ok=False)
    start = time.perf_counter()
    packet_path = work / "packets" / row["case"] / (row["mode"] + ".json")
    if file_sha(packet_path) != row["packet_sha256"]:
        raise RuntimeError("preregistered candidate contents changed")
    packet = read(packet_path)
    reads = time.perf_counter() - start
    request = folder / "request.json"
    reply = folder / "receipt.json"
    save(request, {
        **packet["request"],"compiled_source_sha256":protocol["compiled_native_source_sha256"],
        "file_control":mode == "native_file",
    })
    env = dict(os.environ, RUST_MIN_STACK="8388608",
               CHAINWORKS_P114_TRANSPORT_COST_REQUEST=str(request), CHAINWORKS_P114_TRANSPORT_COST_RECEIPT=str(reply))
    with (folder / "test.log").open("xb") as stream:
        subprocess.run([str(work/"bin/p114_executor"),"--ignored","--exact",TEST,"--nocapture"],
                       env=env,stdout=stream,stderr=subprocess.STDOUT,check=True,timeout=240)
    receipt = read(reply)
    total = time.perf_counter() - start
    for name in ("input_sha256","starting_draft_sha256","candidate_sha256","completion_sha256"):
        if receipt[name] != row[name]:
            raise RuntimeError(f"native {name} differs from preregistration")
    if receipt["inference_calls"] != 0:
        raise RuntimeError("supplement attempted inference")
    pub = receipt["publication"]
    if pub and not row["candidate_sha256"]:
        raise RuntimeError("missing control candidate falsely published")
    result = {
        "published":bool(pub),"generation":pub["generation"] if pub else None,"work_status":receipt["work_status"],
        "candidate_sha256":row["candidate_sha256"],"file_manifest_sha256":pub["file_manifest_sha256"] if pub else None,
        "published_sha256":{key:value["sha256"] for key,value in pub["outputs"].items()} if pub else {},
        "direct_file_refs":receipt["direct_file_refs"],"fixture_invocations":receipt["fixture_invocations"],
        "suppressed_repair_turns":receipt["suppressed_repair_turns"],"inference_calls":receipt["inference_calls"],
        "receipt_sha256":file_sha(reply), "native_test_log_sha256":file_sha(folder / "test.log"),
        "native_check_count":len(receipt["validation_checks"]),
        "failure_class":((receipt["native_rejection"] or {}).get("record",{})).get("failure_class"),
        "failure_summary":((receipt["native_rejection"] or {}).get("record",{})).get("failure_summary"),
        "checkpoint_intervals_s":breakdown(receipt),
        "observed_seconds":{**receipt["timing"],"runner_capsule_read_s":reads,"whole_leg_s":total},
        "per_output_read_s":receipt["output_read_times_s"],
    }
    save(folder / "result.json", result)
    print(row["case"],row["mode"],mode,"published",result["published"],"executor_s",
          round(result["observed_seconds"]["executor_s"],4),flush=True)
    return result


def run(work):
    protocol = read(work / "protocol.json")
    if file_sha(work / "protocol.json") != file_sha(HERE / "registered-protocol.json"):
        raise RuntimeError("supplement registration changed")
    if protocol["source_pins"] != source_pins() or file_sha(work / "bin/p114_executor") != protocol["native_binary_sha256"]:
        raise RuntimeError("supplement binary, fixture, or method changed")
    pairs=[]
    for row in protocol["pairs"]:
        measured={mode:run_leg(work,protocol,row,mode) for mode in row["order"]}
        pairs.append({"case":row["case"],"group":row["group"],"mode":row["mode"],"candidate_kind":row["candidate_kind"],
                      "same_delivery":len({leg["published"] for leg in measured.values()})==1,"legs":measured})
    result = {"schema_version":1,"protocol_sha256":file_sha(work/"protocol.json"),"pairs":pairs,
              "paired_cases":len(pairs),"legs":len(pairs)*2,"inference_calls":0,
              "native_publishes":{mode:sum(row["legs"][mode]["published"] for row in pairs)
                  for mode in ("versioned_api","native_file")},
              "holds":{mode:sum(not row["legs"][mode]["published"] for row in pairs)
                  for mode in ("versioned_api","native_file")},
              "source_sha256":protocol["compiled_native_source_sha256"],
              "binary_sha256":protocol["native_binary_sha256"],"rollout":"HOLD"}
    save(work / "transport-summary.json",result)
    save(HERE / "transport-summary.json",result)
    print({key:value for key,value in result.items() if key!="pairs"},flush=True)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command",choices=("prepare","run"))
    parser.add_argument("--work",type=Path,default=WORK)
    parser.add_argument("--r4",type=Path,default=R4)
    parser.add_argument("--cargo-output",type=Path)
    args=parser.parse_args()
    os.umask(0o077)
    if args.command=="prepare":
        prepare(args.work.resolve(),args.r4.resolve(),args.cargo_output.resolve())
    else:
        run(args.work.resolve())


if __name__=="__main__":
    main()
