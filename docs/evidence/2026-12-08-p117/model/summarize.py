"""Prepare blind review packets, then publish paired timing and quality results."""
import argparse
from collections import Counter
import gzip
import hashlib
import json
import secrets
from pathlib import Path
import subprocess

from paired_writer import HERE, PROTOCOL, archive, compact, save, sha


def check_rollout(contract, path):
    validator = HERE.parents[3] / "scripts" / "lint-rollout-contract"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(compact(contract))
    lint = subprocess.run([str(validator), str(path)], capture_output=True, text=True)
    assert lint.returncode in (0, 1)
    return {"exit": lint.returncode, "report": lint.stdout.strip().splitlines(),
            "validator_sha256": sha(validator.read_bytes())}


def mask(work, sources):
    blind = work / "blind"
    secret = work / "blind-key"
    if not secret.exists():
        secret.write_bytes(secrets.token_bytes(32))
    mapping = {}
    with archive(sources / "forge-acceptance-replay.zip") as old:
        for case in sorted({c for c, _ in PROTOCOL["order"]}):
            folder = blind / case
            folder.mkdir(parents=True, exist_ok=True)
            for name in ("rubric", "definitions"):
                (folder / (name + ".json")).write_bytes(old.read(f"blind/{case}/{name}.json"))
            prefix = f"inputs/old/corpus/{case}/"
            for n in old.namelist():
                if n.startswith((prefix + "inputs/", prefix + "selected/")):
                    path = folder / n.removeprefix(prefix)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(old.read(n))
            root = f"inputs/previous/trials/{case}/repair/"
            if case == "p070-r14":
                root = "trials/p070-r14/verified_status/"
            ref = {k: json.loads(old.read(root + k + ("" if k == "proposal_current" else ".json")))
                   for k in ("proposal_current", "proposal_revision_summary", "proposal_feedback_coverage")}
            if case == "p070-r4":
                ref["proposal_feedback_coverage"] = json.loads(old.read("inputs/previous/coverage-probe/p070-r4-repair/feedback-coverage.json"))
            candidates = {"historical": ref}
            pair = {}
            for mode in ("file", "api"):
                path = work / "audit" / case / mode / "candidate.json"
                if path.exists():
                    candidates[mode] = json.loads(path.read_bytes())
            for mode, bundle in candidates.items():
                revision = bundle["proposal_current"].get("proposal_revision_id")
                def hide(node):
                    if isinstance(node, dict):
                        return {k: hide(v) for k, v in node.items()}
                    if isinstance(node, list):
                        return [hide(v) for v in node]
                    return "MASKED-REVISION" if revision and node == revision else node
                clean = hide(bundle)
                normalized = json.dumps(clean, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()
                label = hashlib.sha256(secret.read_bytes() + normalized).hexdigest()[:12]
                save(folder / "candidates" / (label + ".json"), clean)
                checked = check_rollout(bundle["proposal_current"].get("rollout_contract_v1"),
                                        work / "offline-check" / (label + ".json"))
                save(folder / "validation" / (label + ".json"), checked)
                pair[mode] = label
            mapping[case] = pair
    save(work / "blind-map.json", mapping)


def publish(work):
    full = []
    deltas = {}
    responses = {}
    proof = work / "offline-check"
    proof.mkdir(exist_ok=True)
    for case, mode in PROTOCOL["order"]:
        loc = work / "audit" / case / mode
        result = json.loads((loc / "result.json").read_bytes())
        result["clock_interval_seconds"] = result["to_unix"] - result["from_unix"]
        result["inference_request_seconds"] = sum(c["wall_s"] for c in result["calls"])
        result["seconds_outside_inference"] = result["seconds"] - result["inference_request_seconds"]
        full.append(result)
        texts = json.loads((loc / "transcript.json").read_bytes())
        assert len(texts) == len(result["calls"])
        responses.setdefault(case, {})[mode] = texts
        if result["status"] == "delivered":
            doc = json.loads((loc / "candidate.json").read_bytes())
            components = {k: sha(compact(v)) for k, v in doc.items()}
            assert components == result["parts"]
            proposal = doc["proposal_current"]
            assert all(part["source_review_pass_id"] == result["pass"] and
                       part["proposal_revision_id"] == proposal["proposal_revision_id"] for part in doc.values())
            result["offline_rollout_check"] = check_rollout(proposal.get("rollout_contract_v1"),
                                                          proof / f"{case}-{mode}.json")
            deltas.setdefault(case, {})[mode] = {
                "edits": json.loads((loc / "patch.json").read_bytes()),
                "summary": doc["proposal_revision_summary"], "coverage": doc["proposal_feedback_coverage"]}
    payload = {"protocol_sha256": sha((HERE / "protocol.json").read_bytes()), "model": PROTOCOL["model"],
               "digest": PROTOCOL["digest"], "per_trial": full, "pairs": {}, "totals": {}}
    for case in sorted({r["case"] for r in full}):
        sides = {r["mode"]: r for r in full if r["case"] == case}
        a, b = sides["file"], sides["api"]
        assert a["first_request_sha256"] == b["first_request_sha256"] and a["base_sha256"] == b["base_sha256"]
        payload["pairs"][case] = {"identical_first_request": True, "identical_three_outputs": (
            a["accepted_sha256"] == b["accepted_sha256"] if a["accepted_sha256"] and b["accepted_sha256"] else None),
            "api_minus_file_seconds": b["seconds"] - a["seconds"]}
    for group, allowed in (("primary", set(PROTOCOL["primary"])), ("all", set(payload["pairs"]))):
        payload["totals"][group] = {}
        for mode in ("file", "api"):
            trials = [r for r in full if r["mode"] == mode and r["case"] in allowed]
            payload["totals"][group][mode] = {
                "seconds": sum(r["seconds"] for r in trials), "delivered": sum(r["status"] == "delivered" for r in trials),
                "clock_interval_seconds": sum(r["clock_interval_seconds"] for r in trials),
                "inference_request_seconds": sum(r["inference_request_seconds"] for r in trials),
                "seconds_outside_inference": sum(r["seconds_outside_inference"] for r in trials),
                "prompt_processing_seconds": sum(c["prompt_eval_duration"] for r in trials for c in r["calls"]) / 1e9,
                "generation_seconds": sum(c["eval_duration"] for r in trials for c in r["calls"]) / 1e9,
                "trials": len(trials), "rejections": sum(r["rejections"] for r in trials),
                "prompt_tokens": sum(c["prompt_eval_count"] for r in trials for c in r["calls"]),
                "output_tokens": sum(c["eval_count"] for r in trials for c in r["calls"])}
    for case in payload["pairs"]:
        p = work / "blind" / case / "grades.json"
        if p.exists():
            grades = json.loads(p.read_bytes())
            ids = set(json.loads((p.parent / "rubric.json").read_bytes()))
            labels = json.loads((work / "blind-map.json").read_bytes())[case]
            assert set(grades) == set(labels.values())
            for g in grades.values():
                assert set(g) == ids and all(v["grade"] in ("F", "P", "U") for v in g.values())
            by_arm = {m: grades[label] for m, label in labels.items()}
            payload["pairs"][case]["blind_grades"] = by_arm
            historical_full = {k for k,g in by_arm["historical"].items() if g["grade"] == "F"}
            payload["pairs"][case]["formerly_full_now_below_full"] = {
                arm: sorted(k for k in historical_full if items[k]["grade"] != "F")
                for arm,items in by_arm.items() if arm != "historical"}
    for group, allowed in (("primary", set(PROTOCOL["primary"])), ("all", set(payload["pairs"]))):
        for mode, totals in payload["totals"][group].items():
            counts = Counter(item["grade"] for case in sorted(allowed)
                             for item in payload["pairs"][case].get("blind_grades",{}).get(mode,{}).values())
            totals["blind_semantic_grades_for_delivered"] = {grade:counts[grade] for grade in ("F","P","U")}
            totals["mandatory_ids_graded"] = sum(counts.values())
    interruption = json.loads((HERE / "interrupted-trial.json").read_bytes())
    payload["interrupted_attempt"] = {"case": interruption["case"], "arm": interruption["arm"],
                                      "clock_seconds_approx": interruption["clock_seconds_approx"],
                                      "detail": "interrupted-trial.json"}
    for group in ("primary", "all"):
        for mode, totals in payload["totals"][group].items():
            additional = interruption["clock_seconds_approx"] if mode == interruption["arm"] else 0
            totals["clock_interval_including_aborted_approx"] = totals["clock_interval_seconds"] + additional
    save(HERE / "results.json", payload)
    for name, value in (("accepted-edits.json.gz", deltas), ("responses.json.gz", responses)):
        with (HERE / name).open("wb") as fd:
            with gzip.GzipFile(fileobj=fd, mode="wb", mtime=0) as compressed:
                compressed.write(compact(value))


def publish_awake(work):
    registration = HERE / "awake-protocol.json"
    protocol = json.loads(registration.read_bytes())
    main = json.loads((HERE / "results.json").read_bytes())
    case = protocol["case"]
    first = {r["first_request_sha256"] for r in main["per_trial"] if r["case"] == case}
    assert len(first) == 1
    records = []
    responses = {}
    for mode in protocol["order"]:
        loc = work / "audit" / case / mode
        trial = json.loads((loc / "result.json").read_bytes())
        assert trial["first_request_sha256"] in first
        responses[mode] = json.loads((loc / "transcript.json").read_bytes())
        assert len(responses[mode]) == len(trial["calls"])
        trial["clock_interval_seconds"] = trial["to_unix"] - trial["from_unix"]
        if trial["status"] == "delivered":
            doc = json.loads((loc / "candidate.json").read_bytes())
            assert {k: sha(compact(v)) for k,v in doc.items()} == trial["parts"]
            trial["offline_rollout_check"] = check_rollout(doc["proposal_current"].get("rollout_contract_v1"),
                                                          work / "offline-check" / (mode + ".json"))
        records.append(trial)
    save(HERE / "awake-results.json", {"protocol_sha256": sha(registration.read_bytes()), "per_trial": records})
    with (HERE / "awake-responses.json.gz").open("wb") as fd:
        with gzip.GzipFile(fileobj=fd, mode="wb", mtime=0) as compressed:
            compressed.write(compact(responses))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["mask", "publish", "publish-awake"])
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--archives", type=Path)
    args = parser.parse_args()
    if args.command == "mask":
        mask(args.work, args.archives)
    elif args.command == "publish-awake":
        publish_awake(args.work)
    else:
        publish(args.work)
