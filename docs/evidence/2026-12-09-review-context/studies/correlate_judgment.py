"""Correlate a completed blind text assessment without modifying its evidence."""
from collections import Counter
import hashlib
import json


VERDICTS = ("corrected", "partially_corrected", "not_corrected", "justified_deferred")
ASSESSMENTS = ("satisfied", "partial", "missing", "externally_held")


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def counts():
    return {**dict.fromkeys(VERDICTS, 0), "total": 0,
        "corrected_already_satisfied_in_baseline": 0, "newly_corrected": 0}


def correlate(root, measured):
    source = root / "independent-judgment.json"
    if not source.exists():
        return None
    judgment = json.loads(source.read_bytes())
    key = json.loads((root / "judge-key.json").read_bytes())
    manifest = {c["candidate_id"]: c for c in json.loads((root / "judge-manifest.json").read_bytes())}
    metric_map = {(m["case"], m["arm"]): m for m in measured}
    accepted = {identity for identity, m in metric_map.items() if m["valid_submission"]}
    candidates = judgment["candidates"]
    assert len({c["candidate_id"] for c in candidates}) == len(candidates)
    assert {c["candidate_id"] for c in candidates} == set(manifest) == set(key)
    arms = {}
    for arm in ("files", "records"):
        rows = [m for m in measured if m["arm"] == arm]
        arms[arm] = {**counts(), "accepted_candidates": sum(m["valid_submission"] for m in rows),
            "all_backlog_ids": sum(len(m["coverage_by_id"]) for m in rows),
            "unaccepted_backlog_ids": sum(len(m["coverage_by_id"]) for m in rows if not m["valid_submission"]),
            "source_criterion_assessments": dict.fromkeys(ASSESSMENTS, 0),
            "satisfied_criteria_within_fully_corrected_items": 0}
    correlated, seen = [], set()
    totals = counts()
    for candidate in candidates:
        identity = key[candidate["candidate_id"]]
        case, arm = identity["case"], identity["arm"]
        assert candidate["case"] == case == manifest[candidate["candidate_id"]]["case"]
        assert (case, arm) in accepted and (case, arm) not in seen
        seen.add((case, arm))
        metrics = metric_map[(case, arm)]
        neutral = manifest[candidate["candidate_id"]]
        expected_hash = candidate["proposal_sha256"]
        assert expected_hash == neutral["proposal_sha256"]
        assert sha(root / candidate["candidate_proposal"]) == expected_hash
        assert sha(root / "results/paired" / case / arm / "proposal_current") == expected_hash
        assert sha(root / candidate["baseline_proposal"]) == candidate["baseline_sha256"]
        items = candidate["items"]
        ids = [item["backlog_id"] for item in items]
        assert len(ids) == len(set(ids)) and set(ids) == set(metrics["coverage_by_id"])
        assert set(ids) == set(neutral["backlog_ids"])
        assert all(m["answered"] for m in metrics["coverage_by_id"].values())
        result = {"case": case, "arm": arm, "candidate_id": candidate["candidate_id"],
            "proposal_sha256": expected_hash, "counts": counts(), "items": {}}
        for item in items:
            verdict = item["verdict"]
            assert verdict in VERDICTS
            criteria = item["criteria"]
            assert criteria and len({c["criterion_id"] for c in criteria}) == len(criteria)
            assessments = Counter(c["assessment"] for c in criteria)
            assert set(assessments) <= set(ASSESSMENTS)
            all_satisfied = all(c["assessment"] == "satisfied" for c in criteria)
            fully_closed = verdict == "corrected" and all_satisfied and not item["material_gaps"]
            # A positive subcriterion never closes a partially corrected item.
            # Fail on an inconsistent verdict rather than silently promoting it.
            assert (verdict == "corrected") == fully_closed
            preexisting = fully_closed and item["already_satisfied_in_baseline"]
            for output in (result["counts"], arms[arm], totals):
                output[verdict] += 1
                output["total"] += 1
                output["corrected_already_satisfied_in_baseline"] += int(preexisting)
                output["newly_corrected"] += int(fully_closed and not preexisting)
            for assessment, count in assessments.items():
                arms[arm]["source_criterion_assessments"][assessment] += count
            if fully_closed:
                arms[arm]["satisfied_criteria_within_fully_corrected_items"] += len(criteria)
            result["items"][item["backlog_id"]] = {
                "verdict": verdict, "all_source_criteria_satisfied": all_satisfied,
                "fully_closed_proposal_text": fully_closed,
                "corrected_already_satisfied_in_baseline": bool(preexisting),
                "newly_corrected": fully_closed and not preexisting,
                "source_criterion_assessments": dict(assessments),
                "material_gap_count": len(item["material_gaps"]),
            }
        correlated.append(result)
    assert seen == accepted
    assert totals == judgment["counts"], (totals, judgment["counts"])
    for arm in arms.values():
        assert arm["total"] + arm["unaccepted_backlog_ids"] == arm["all_backlog_ids"]
    paired_cases = sorted({case for case, arm in accepted if all((case, a) in accepted for a in ("files", "records"))})
    paired = [r for r in correlated if r["case"] in paired_cases]
    return {
        "schema_version": "correlated_independent_proposal_text_assessment_v1",
        "scope": judgment["scope"],
        "judgment_json": "independent-judgment.json", "judgment_json_sha256": sha(source),
        "judgment_markdown": "independent-judgment.md", "judgment_markdown_sha256": sha(root / "independent-judgment.md"),
        "judge_key_sha256": sha(root / "judge-key.json"), "judge_manifest_sha256": sha(root / "judge-manifest.json"),
        "closure_rule": "corrected verdict, every decomposed source requirement satisfied, and no material gaps; partial items and external deferrals never count as fully closed",
        "baseline_rule": "already-satisfied corrected wording is preserved compliance, not a new correction; baseline external holds remain deferrals",
        "invalid_submission_rule": "no accepted proposal, no accepted receipt IDs, and no correction credit; excluded from the text-judgment denominator",
        "runtime_verification": "not_performed; no source-origin verification or live review authority inferred",
        "totals": totals, "arms": arms, "candidates": correlated,
        "cases_with_both_arms_accepted": paired_cases,
        "matched_accepted_candidates": [{"case": r["case"], "arm": r["arm"], "counts": r["counts"]} for r in paired],
    }
