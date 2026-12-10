"""Prepare neutral accepted-candidate paths; keep arm identity in judge-key.json."""
import json

from study import HERE, load, sha


def put(path, data):
    if path.exists():
        assert path.read_bytes()==data, "accepted judge input changed"
    else:
        path.write_bytes(data)


def save(path,value):
    pending=path.with_suffix(path.suffix+".tmp")
    pending.write_text(json.dumps(value,ensure_ascii=False,indent=2)+"\n")
    pending.replace(path)


def main():
    packages = {p["case_id"]: p for p in load(HERE / "runtime-package-snapshot.json")["packages"]}
    specs = {s["name"]: s for s in load(HERE / "stage-specs.json")}
    candidates, key = [], {}
    for path in sorted((HERE / "results/paired").glob("*/*/metrics.json")):
        metrics = load(path)
        if not metrics["valid_submission"]:
            continue
        case, arm = metrics["case"], metrics["arm"]
        proposal = path.parent / "proposal_current"
        proposal_hash = sha(proposal.read_bytes())
        opaque = sha((case + "|" + arm + "|" + proposal_hash).encode())[:12]
        folder = HERE / "judge-candidates" / case / opaque
        folder.mkdir(parents=True, exist_ok=True)
        for name in ("proposal_current", "proposal_revision_summary.json", "proposal_feedback_coverage.json", "edits.json"):
            put(folder/name,(path.parent/name).read_bytes())
        baseline = HERE / "judge-candidates" / case / "baseline"
        baseline.mkdir(parents=True, exist_ok=True)
        package = packages[case]
        bodies = ({r["name"]: r["content"] for r in package["delivered_inputs"]}
            if package["runtime_status"] == "verified" else package["original_inputs"])
        for name, content in bodies.items():
            put(baseline/name,content.encode())
        for source in specs[case]["files"]:
            if source["name"].startswith("selected/"):
                dest = baseline / source["name"]
                dest.parent.mkdir(parents=True, exist_ok=True)
                put(dest,(HERE/source["path"]).read_bytes())
        candidates.append({"case": case, "candidate_id": opaque, "proposal_sha256": proposal_hash,
            "candidate_path": str(folder.relative_to(HERE)), "baseline_path": str(baseline.relative_to(HERE)),
            "runtime_package_status": package["runtime_status"],
            "backlog_ids": list(metrics["coverage_by_id"]),
            "assessment_scope": "proposal text versus supplied backlog/evidence; no execution proof and no live review authority"})
        key[opaque] = {"case": case, "arm": arm, "metrics_path": str(path.relative_to(HERE))}
    save(HERE / "judge-manifest.json", candidates)
    save(HERE / "judge-key.json", key)
    print({"accepted_candidates_prepared": len(candidates)}, flush=True)


if __name__ == "__main__":
    main()
