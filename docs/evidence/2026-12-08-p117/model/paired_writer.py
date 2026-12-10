"""Reproduce the P117 Qwen 4 writer trials. prepare imports frozen data; run reads only its arm."""

import argparse
import ast
from collections import Counter
import hashlib
import json
from pathlib import Path
import sys
import time
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
PROTOCOL = json.loads((HERE / "protocol.json").read_bytes())
DIGESTS = json.loads((HERE.parents[1] / "2026-12-07-agent-data/measurements.json").read_bytes())["archives"]
HOST = "http://127.0.0.1:11434"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
sys.path.insert(0, str(HERE.parent / "replay"))


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()


def sha(value):
    return hashlib.sha256(value).hexdigest()


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".writing")
    tmp.write_bytes(json.dumps(value, ensure_ascii=False, indent=2).encode() + b"\n")
    tmp.replace(path)


def client(work, mode):
    from transport import ApiClient, FileClient
    if mode == "file":
        return FileClient(work / "files")
    return ApiClient(work / "api.sqlite")


def archive(path):
    expected = DIGESTS[path.name]["sha256"]
    if sha(path.read_bytes()) != expected:
        raise ValueError(f"Archive digest mismatch: {path.name}")
    return zipfile.ZipFile(path)


def evidence_key(ref):
    return "evidence-" + sha(ref.encode())


def prepare(work, archives):
    work.mkdir(parents=True, exist_ok=True)
    program = work / "program"
    program.mkdir(exist_ok=True)
    with archive(archives / "forge-acceptance-replay.zip") as old, archive(archives / "forge-presentation-replay.zip") as earlier:
        legacy = old.read("inputs/old/runner.py")
        expected = json.loads(old.read("protocol.json"))["sha256"]["legacy_editor"]
        assert sha(legacy) == expected
        (program / "legacy_runner.py").write_bytes(legacy)
        repair = earlier.read("repair.py").decode()
        names = {"form", "plan", "finish", "feedback"}
        bodies = [ast.get_source_segment(repair, node) for node in ast.parse(repair).body
                  if isinstance(node, ast.FunctionDef) and node.name in names]
        assert len(bodies) == len(names)
        header = "import copy\nimport legacy_runner as r\nreserved=('proposal_revision_summary','proposal_feedback_coverage')\n"
        (program / "legacy_repair.py").write_text(header + "\n\n".join(bodies) + "\n")
        specs = json.loads(old.read("inputs/old/prepared/stage-specs.json"))
        included = {c for c, _ in PROTOCOL["order"]}
        for mode in ("file", "api"):
            store = client(work, mode)
            try:
                for spec in specs:
                    case = spec["name"]
                    if case not in included:
                        continue
                    sources = {}
                    for f in spec["files"]:
                        if f["name"] in ("proposal_current", "idea_brief"):
                            member = "inputs/old/corpus/" + case + "/inputs/" + Path(f["path"]).name
                            payload = old.read(member)
                            assert sha(payload) == f["sha256"]
                            sources[f["name"]] = payload
                    meta = {k: spec[k] for k in ("name", "pass", "run", "original_role", "all_ids")}
                    sources["metadata"] = compact(meta)
                    for i, finding in enumerate(spec["open_items"]):
                        sources[f"finding-{i:03d}"] = compact(finding)
                    for ref, row in spec["evidence"].items():
                        sources[evidence_key(ref)] = compact(row)
                    store.seed(case, sources)
            finally:
                store.close()
    save(work / "preparation.json", {"protocol_sha256": sha((HERE / "protocol.json").read_bytes()),
                                       "archive_digests": {n: v["sha256"] for n, v in DIGESTS.items()
                                                           if n in ("forge-acceptance-replay.zip", "forge-presentation-replay.zip")},
                                       "legacy_editor_sha256": expected,
                                       "prepared_utc": time.strftime("%FT%TZ", time.gmtime())})


def call(messages, limit=None):
    options = dict(PROTOCOL["options"])
    if limit is not None:
        options["num_predict"] = limit
    payload = {"model": PROTOCOL["model"], "messages": messages, "options": options,
               "format": "json", "think": False, "stream": False, "keep_alive": "5m"}
    request = urllib.request.Request(HOST + "/api/chat", data=compact(payload),
                                     headers={"Content-Type": "application/json"})
    with HTTP.open(request, timeout=600) as response:
        return json.load(response)


def read_packet(store, case, legacy):
    read = lambda k: store.get(case, k)
    meta = json.loads(read("metadata"))
    base = read("proposal_current")
    cards = []
    refs = set()
    for pos in range(len(meta["all_ids"])):
        item = json.loads(read(f"finding-{pos:03d}"))
        refs.update(item["links"])
        if item["links"]:
            item["first_source"] = json.loads(read(evidence_key(item["links"][0])))
        cards.append(item)
    assert [c["record"]["id"] for c in cards] == meta["all_ids"]
    data = {"run": meta["run"], "source_review_pass_id": meta["pass"], "idea": read("idea_brief").decode(),
            "proposal_current": legacy.parse_data(base.decode()), "current_review_items": cards,
            "available_refs": sorted(refs)}
    instruction = (meta["original_role"].strip() + "\n\n" + legacy.RULES
                   + "\nClassify each supplied backlog ID exactly once. Preserve any explicit external hold. "
                   + "Your submission is an edit to the supplied version. Never add review receipts inside the proposal.")
    messages = [{"role": "system", "content": instruction}, {"role": "user", "content": compact(data).decode()}]
    return messages, meta, data["proposal_current"], refs, sha(base)


def validate(meta, base, submission, legacy):
    doc = legacy.apply_edits(base, submission["proposal_edits"])
    legacy.vet(meta, submission, doc)
    if doc == base or doc.get("proposal_revision_id") == base.get("proposal_revision_id"):
        raise ValueError("update the proposal and bind a new proposal_revision_id")
    if doc.get("source_review_pass_id") != meta["pass"]:
        raise ValueError("set proposal_current.source_review_pass_id to the supplied current review pass in the proposal patch")
    if set(doc).intersection({"proposal_revision_summary", "proposal_feedback_coverage"}) - set(base):
        raise ValueError("deliver summary and coverage in their dedicated output slots")
    cov = submission["proposal_feedback_coverage"]
    groups = {}
    classified = []
    for category in legacy.CATEGORIES:
        for item in cov[category]:
            key = item if isinstance(item, str) else item["id"]
            classified.append(key)
            groups[key] = category
    observed = Counter(classified)
    expected = Counter(meta["all_ids"])
    if observed != expected:
        raise ValueError(f"Classify all supplied current IDs exactly once. Missing {list(expected - observed)}. Duplicate {list(observed - expected)}.")
    if meta["name"] == "p070-r4" and groups.get("P070-OBSROLL-R4-003") not in ("backlog_items_deferred", "backlog_items_unresolved"):
        raise ValueError("Preserve the stated external hold P070-OBSROLL-R4-003.")
    return {"proposal_current": doc, "proposal_revision_summary": submission["proposal_revision_summary"],
            "proposal_feedback_coverage": cov}


def run_one(work, case, mode, legacy, repair):
    log = work / "audit" / case / mode
    if (log / "result.json").exists():
        return
    with HTTP.open(HOST + "/api/tags", timeout=10) as response:
        installed = json.load(response)["models"]
    assert any(v["name"] == PROTOCOL["model"] and v["digest"] == PROTOCOL["digest"] for v in installed)
    warm = call([{"role": "user", "content": "Reply with the JSON object {\"ready\":true} only."}], 64)
    assert warm["done_reason"] == "stop" and json.loads(warm["message"]["content"]) == {"ready": True}
    print("BEGIN", case, mode, time.strftime("%FT%TZ", time.gmtime()), flush=True)
    start = time.perf_counter()
    store = client(work, mode)
    events, transcripts, rejected, pending_key = [], [], 0, None
    accepted = None
    try:
        messages, spec, base, refs, base_sha = read_packet(store, case, legacy)
        first_hash = sha(compact(messages))
        started_utc = time.time()
        for turn in range(1, 6):
            event = {"turn": turn, "input_sha256": sha(compact(messages))}
            t = time.perf_counter()
            result = call(messages)
            event["wall_s"] = time.perf_counter() - t
            text = result["message"]["content"]
            event.update({k: result.get(k) for k in ("model", "done_reason", "prompt_eval_count", "eval_count",
                                                     "load_duration", "prompt_eval_duration", "eval_duration")})
            events.append(event)
            transcripts.append(text)
            response = None
            try:
                if result["done_reason"] != "stop":
                    raise ValueError("response stopped at " + str(result["done_reason"]))
                response = json.loads(text)
                action = response.get("action")
                event["action"] = action
                if action == "read_evidence":
                    requested = response["refs"]
                    if not isinstance(requested, list) or not 1 <= len(requested) <= 12 or not all(k in refs for k in requested):
                        raise ValueError("request 1 to 12 of the exact available_refs")
                    obs = "Evidence:\n" + compact([json.loads(store.get(case, evidence_key(k))) for k in requested]).decode()
                else:
                    if action == "repair" and pending_key:
                        pending = repair.plan(base, json.loads(store.get(case, pending_key)))
                        submission = repair.finish(response, pending)
                    elif action == "submit":
                        submission = response
                    else:
                        raise ValueError("use read_evidence, submit or an offered repair")
                    bundle = validate(spec, base, submission, legacy)
                    raw = compact(bundle)
                    store.put(case, "accepted-bundle", 0, "publish-" + sha(raw), raw)
                    assert store.get(case, "accepted-bundle") == raw
                    accepted = {"sha256": sha(raw), "parts": {k: sha(compact(v)) for k, v in bundle.items()},
                                "patch": submission["proposal_edits"], "bundle": bundle}
                    break
            except (KeyError, ValueError, TypeError, IndexError, AttributeError) as err:
                rejected += 1
                event["error"] = str(err)[:600]
                if rejected >= 3:
                    break
                pending = None
                pending_key = None
                if isinstance(response, dict) and response.get("action") == "submit":
                    pending = repair.plan(base, response)
                    raw = compact(response)
                    pending_key = "draft-" + sha(raw)
                    store.put(case, pending_key, 0, "draft-" + sha(raw), raw)
                obs = repair.feedback(str(err), pending, spec)
            messages.extend([{"role": "assistant", "content": text}, {"role": "user", "content": obs}])
            if turn == 4:
                messages[-1]["content"] += "\nFinal turn: submit the deliverables now."
    except Exception as error:
        failure = {"error": type(error).__name__, "detail": str(error), "case": case, "mode": mode,
                   "seconds": time.perf_counter() - start, "stop_unix": time.time(),
                   "calls": events, "responses": transcripts}
        save(work / "audit_failures" / case / mode / (str(time.time_ns()) + ".json"), failure)
        raise
    finally:
        store.close()
    elapsed = time.perf_counter() - start
    # These are observer receipts. The writer never consumes them as stage input.
    save(log / "transcript.json", transcripts)
    if accepted:
        save(log / "candidate.json", accepted["bundle"])
        save(log / "patch.json", accepted["patch"])
    result = {"case": case, "mode": mode, "run": spec["run"], "pass": spec["pass"], "first_request_sha256": first_hash,
              "base_sha256": base_sha, "status": "delivered" if accepted else "not_delivered", "seconds": elapsed,
              "from_unix": started_utc, "to_unix": time.time(), "rejections": rejected, "calls": events,
              "accepted_sha256": accepted["sha256"] if accepted else None, "parts": accepted["parts"] if accepted else {},
              "current_id_count": len(spec["all_ids"])}
    save(log / "result.json", result)
    print("END", case, mode, result["status"], round(elapsed, 2), len(events), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["prepare", "run"])
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--archives", type=Path)
    parser.add_argument("--max-trials", type=int, default=8)
    parser.add_argument("--awake-repeat", action="store_true", help="Run the separate registered P106-R5 timing control in a fresh --work directory")
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.work, args.archives)
        return
    sys.path.insert(0, str(args.work / "program"))
    import legacy_runner
    import legacy_repair
    assert json.loads((args.work / "preparation.json").read_bytes())["protocol_sha256"] == sha((HERE / "protocol.json").read_bytes())
    completed = 0
    order = PROTOCOL["order"]
    if args.awake_repeat:
        control = json.loads((HERE / "awake-protocol.json").read_bytes())
        order = [(control["case"], mode) for mode in control["order"]]
    for case, mode in order:
        if (args.work / "audit" / case / mode / "result.json").exists():
            continue
        if (args.work / "pause").exists() or completed >= args.max_trials:
            break
        run_one(args.work, case, mode, legacy_runner, legacy_repair)
        completed += 1


if __name__ == "__main__":
    main()
