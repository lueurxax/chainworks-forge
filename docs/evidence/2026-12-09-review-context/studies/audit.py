"""Check frozen bytes and exact selectors without calling a model."""
import base64
import json

from study import HERE, exact_evidence, load, save, sha, snapshot_records
import archived_retrieval as retrieval


def main():
    assert sha((HERE/"study.py").read_bytes())==load(HERE/"protocol.json")["measurement_driver_sha256"]
    files = fragments = largest = 0
    for spec in load(HERE / "stage-specs.json"):
        for source in spec["files"]:
            assert sha((HERE / source["path"]).read_bytes()) == source["sha256"]
            files += 1
        keys = list(spec["evidence"])
        for offset in range(0, len(keys), 12):
            for record in exact_evidence(spec, keys[offset:offset + 12]):
                raw = base64.b64decode(record["fragment_base64"])
                assert sha(raw) == record["fragment_sha256"]
                assert json.loads(raw) == spec["evidence"][record["ref"]]["record"]
                fragments += 1
                largest = max(largest, len(raw))
    sources = load(HERE / "retrieval-source-manifest.json")
    assert len({s["run_id"][:8] for s in sources}) == len(sources)
    for source in sources:
        assert sha((HERE / source["snapshot_path"]).read_bytes()) == source["sha256"]
    _,records=snapshot_records()
    lookup={(r["run"][:8],r["id"]):r for r in records}
    checked_quotes=0
    retrieval_result=HERE/"results/retrieval.json"
    for row in (load(retrieval_result)["measurements"] if retrieval_result.exists() else []):
        target=lookup[(row["goal_run"],row["goal_id"])]["item"]
        answer=row["answer"]
        quote=" ".join(str(answer.get("quote","")).split())
        source_ok=answer.get("run")==row["goal_run"] and answer.get("id")==row["goal_id"]
        quote_ok=4<=len(quote.split())<=12 and any(quote in " ".join(s.split()) for s in retrieval.strings(target))
        assert row["correct_source"]==source_ok and row["verifiable_quote"]==quote_ok
        assert row["correct_source_with_quote"]==(source_ok and quote_ok)
        checked_quotes+=1
    packages={p["case_id"]:p for p in load(HERE/"runtime-package-snapshot.json")["packages"]}
    measured=0
    for path in (HERE/"results/paired").glob("*/*/metrics.json"):
        metrics=load(path)
        package=packages[metrics["case"]]
        expected=({r["name"]:r["source_sha256"] for r in package["delivered_inputs"]}
            if package["runtime_status"]=="verified" else {name:sha(content.encode()) for name,content in package["original_inputs"].items()})
        assert expected==metrics["mandatory_input_hashes"]
        measured+=1
    result = {"frozen_refinement_files_verified": files, "registered_raw_fragments_verified": fragments,
        "largest_registered_fragment_bytes": largest, "retrieval_files_verified": len(sources),
        "retrieval_records": sum(s["items"] for s in sources), "retrieval_run_prefixes_unique": True,
        "measured_arms_bound_to_runtime_snapshot":measured}
    result["retrieval_quote_outcomes_rechecked"]=checked_quotes
    save(HERE / "dataset-audit.json", result)
    print(result, flush=True)


if __name__ == "__main__":
    main()
