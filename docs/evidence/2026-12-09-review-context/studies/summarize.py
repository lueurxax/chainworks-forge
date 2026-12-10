"""Derive tables from measured responses; never infer correction quality."""
import hashlib
import json
from pathlib import Path
import statistics

from correlate_judgment import correlate

ROOT = Path(__file__).resolve().parent


def load(path):
    return json.loads(Path(path).read_bytes())


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def main():
    retrieval = load(ROOT / "results/retrieval.json")
    language_metrics = {}
    for language in ("en", "ru"):
        rows = [r for r in retrieval["measurements"] if r["language"] == language]
        language_metrics[language] = {
            "questions": len(rows),
            "top3": {mode: sum((r["ranks"][mode] or 10**9) <= 3 for r in rows) for mode in ("fts", "dense", "rrf")},
            "correct_source": sum(r["correct_source"] for r in rows),
            "correct_source_with_verifiable_quote": sum(r["correct_source_with_quote"] for r in rows),
            "median_total_seconds": statistics.median(r["total_seconds"] for r in rows),
        }
    paired = [load(p) for p in sorted((ROOT / "results/paired").glob("*/*/metrics.json"))]
    by_case = {}
    for row in paired:
        by_case.setdefault(row["case"], {})[row["arm"]] = row
    completed_pairs = 0
    for case, arms in by_case.items():
        if set(arms) == {"files", "records"}:
            assert arms["files"]["mandatory_input_count"] == arms["records"]["mandatory_input_count"] == 7
            assert arms["files"]["mandatory_input_hashes"] == arms["records"]["mandatory_input_hashes"], case
            completed_pairs += 1
    aggregates = {}
    for arm in ("files", "records"):
        rows = [r for r in paired if r["arm"] == arm]
        aggregates[arm] = {
            "measured": len(rows), "valid_submissions": sum(r["valid_submission"] for r in rows),
            "initial_input_bytes": sum(r["initial_input_bytes"] for r in rows),
            "initial_input_tokens": sum(r["initial_input_tokens"] or 0 for r in rows),
            "all_call_input_tokens": sum(r["total_input_tokens"] for r in rows),
            "output_tokens": sum(r["output_tokens"] for r in rows),
            "prefill_seconds": sum(r["prefill_ms"] for r in rows) / 1000,
            "generation_seconds": sum(r["generation_ms"] for r in rows) / 1000,
            "total_seconds": sum(r["total_seconds"] for r in rows),
            "exact_fragment_reads": sum(r["exact_fragment_reads"] for r in rows),
            "exact_read_seconds": sum(read["seconds"] for r in rows for read in r["exact_reads"]),
            "answered_ids": sum(v["answered"] for r in rows for v in r["coverage_by_id"].values()),
            "backlog_ids": sum(len(r["coverage_by_id"]) for r in rows),
            "independently_verified_corrections": "not_measured",
        }
    independent = correlate(ROOT, paired)
    if independent:
        for arm in ("files", "records"):
            aggregates[arm].pop("independently_verified_corrections")
            aggregates[arm]["independent_proposal_text_assessment"] = independent["arms"][arm]
            aggregates[arm]["implementation_or_runtime_verification"] = "not_performed"
    package = load(ROOT / "runtime-package-snapshot.json")
    summary = {
        "schema_version": "review_context_local_study_summary_v1",
        "paired_complete": completed_pairs == 4,
        "completed_pairs": completed_pairs,
        "scope": "actual local Ollama probes with a separate independent proposal-text correction assessment; not live Forge ACP dispatch or implementation/runtime verification",
        "runtime_package_snapshot_sha256": digest(ROOT / "runtime-package-snapshot.json"),
        "runtime_status_by_case": {p["case_id"]: p["runtime_status"] for p in package["packages"]},
        "runtime_package_samples": package["delivery_samples"],
        "runtime_package_p95_ms": package["package_verification_p95_ms"],
        "runtime_timing_scope": package["measurement_scope"],
        "retrieval": language_metrics,
        "paired_aggregates": aggregates,
    }
    if independent:
        summary["independent_proposal_text_assessment"] = independent
    (ROOT / "results/summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    lines = [
        "# P113 local acceptance studies, 9 December 2026", "",
        "These are fresh calls to the installed local Ollama models. The paired refinement probes use the exported Forge package bodies, but run in a standalone editor controller. They do not execute ACP, change a live run, or enable admission.", "",
        (f"Across four complete pairs, files produced {aggregates['files']['valid_submissions']}/4 accepted submissions and {aggregates['files']['answered_ids']}/36 accepted author answer IDs; records produced {aggregates['records']['valid_submissions']}/4 and {aggregates['records']['answered_ids']}/36. Both arms retained all seven required input bodies. Lower elapsed time with fewer accepted results is not evidence of faster successful refinement. Independent correction quality is reported separately from these model receipts."
            if completed_pairs==4 else f"The paired study remains incomplete: {completed_pairs}/4 pairs measured."), "",
        (f"The blind proposal-text assessment found **{independent['totals']['newly_corrected']} newly corrected** item/candidate pairs: {independent['arms']['files']['newly_corrected']} for files and {independent['arms']['records']['newly_corrected']} for records. Two further fully corrected rows preserve wording already compliant in baseline. Detailed criteria and the differing assessed case mixes are reported below."
            if independent else "Independent proposal-text correction quality has not been measured."), "",
        "## Bilingual archive retrieval", "",
        "Frozen corpus: 311 findings from 30 backlog files. Twelve previously authored English/Russian question pairs target the same twelve historical findings. Sources and SHA-256 values are retained in `retrieval-source-manifest.json`; raw responses, rankings and timings are in `results/retrieval.json`.", "",
        "| Language | FTS top-3 | Dense top-3 | RRF top-3 | Correct source and verifiable quote | Median search + answer |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for language, row in language_metrics.items():
        lines.append(f"| {language.upper()} | {row['top3']['fts']}/{row['questions']} | {row['top3']['dense']}/{row['questions']} | {row['top3']['rrf']}/{row['questions']} | {row['correct_source_with_verifiable_quote']}/{row['questions']} | {row['median_total_seconds']:.3f} s |")
    lines += ["", "The quote check requires the gold run and finding ID plus 4–12 consecutive source words after whitespace normalization. It checks lexical support; semantic entailment and alternative relevant sources were not independently adjudicated. The fixed, manually selected question set is not a held-out sample. The English source corpus favors English lexical search.", "",
        "## Paired refinement probes", "",
        f"Completed pairs: {completed_pairs}/4. Both arms retain seven input bodies with matching SHA-256 values. The files arm wraps raw text in named blocks; the records arm uses ACP-style JSON record blocks. Both have the same controlled exact-evidence reader and editor validator. Arm order alternates by case; temperature is zero with seed 20261209. The four-turn ceiling includes evidence reads and rejected submissions.", "",
        "| Aggregate over all four cases, including failures | Files | Records |", "|---|---:|---:|",
        f"| Initial input bytes | {aggregates['files']['initial_input_bytes']} | {aggregates['records']['initial_input_bytes']} |",
        f"| Initial input tokens | {aggregates['files']['initial_input_tokens']} | {aggregates['records']['initial_input_tokens']} |",
        f"| All-call prefill | {aggregates['files']['prefill_seconds']:.2f} s | {aggregates['records']['prefill_seconds']:.2f} s |",
        f"| All-call generation | {aggregates['files']['generation_seconds']:.2f} s | {aggregates['records']['generation_seconds']:.2f} s |",
        f"| Successful exact fragments | {aggregates['files']['exact_fragment_reads']} | {aggregates['records']['exact_fragment_reads']} |",
        f"| Local exact-read time | {aggregates['files']['exact_read_seconds']*1000:.2f} ms | {aggregates['records']['exact_read_seconds']*1000:.2f} ms |",
        f"| Complete editor stage, including failures | {aggregates['files']['total_seconds']:.2f} s | {aggregates['records']['total_seconds']:.2f} s |", "",
        "| Case | Arm | Runtime package status | Input bytes | First input tokens | Prefill | Generation | Exact fragments | Exact read time | Total | Accepted answer IDs |",
        "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for row in paired:
        answered = sum(v["answered"] for v in row["coverage_by_id"].values())
        read_ms=sum(read["seconds"] for read in row["exact_reads"])*1000
        lines.append(f"| {row['case']} | {row['arm']} | {row['runtime_package_status']} | {row['initial_input_bytes']} | {row['initial_input_tokens']} | {row['prefill_ms']/1000:.2f} s | {row['generation_ms']/1000:.2f} s | {row['exact_fragment_reads']} | {read_ms:.2f} ms | {row['total_seconds']:.2f} s | {answered}/{len(row['coverage_by_id'])} |")
    lines += ["", "Per-ID author dispositions, applicability checks, model stop reasons and all-call token counts are in each `results/paired/<case>/<arm>/metrics.json`. Raw attempts and accepted proposals/patches are retained beside them. A coverage receipt is an author statement; the independent text assessment below is a separate outcome. Failed submissions and their time remain in the measurements. Exact-fragment counts include successful reads; rejected read actions remain in call errors and complete stage time. Isolated rejected-reader validation time was not measured.", "",
        "The measured runtime snapshot has these outcomes:", "",
    ]
    for case, status in summary["runtime_status_by_case"].items():
        lines.append(f"- `{case}`: `{status}`.")
    lines += ["", "Held historical cases are model probes over retained legacy inputs, not evidence that v1 dispatch was admitted. Missing historical source identity was not invented to turn a hold into a pass.", "",
        f"The accompanying engine export verified 48 original source hashes. Its {package['delivery_samples']} package checks had p95 {package['package_verification_p95_ms']:.3f} ms. This measures in-memory SQLite input verification and reconstruction checks; it excludes recipient authorization, ACP, filesystem projection and provider latency. The sample count and outcomes belong to the frozen export, not any later regenerated report.", "",
    ]
    if independent:
        totals = independent["totals"]
        lines += ["## Independent proposal-text correction assessment", "",
            "The blind judge assessed five opaque accepted candidates before the arm key was opened. Proposal/baseline hashes and all 45 stable candidate/backlog-ID pairs were checked during correlation. The original [JSON](independent-judgment.json) and [wording report](independent-judgment.md) retain source criteria, proposal pointers, baseline comparisons and remaining gaps. Author receipts and arm/timing data were excluded from the judgment. Original metric logs retain the `not_measured` status recorded before independent review; this later assessment is joined by proposal hash in the summary.", "",
            f"Of {totals['total']} assessed item/candidate pairs, {totals['corrected']} satisfy every source-required proposal-text condition; {totals['corrected_already_satisfied_in_baseline']} already satisfied those conditions in baseline, leaving **{totals['newly_corrected']} newly corrected**. Another {totals['partially_corrected']} are partial, {totals['not_corrected']} are not corrected, and {totals['justified_deferred']} are justified external deferrals. This is wording assessment, not implementation execution, source-origin verification, schema-validation success, or live review authority.", "",
            "| Arm | Assessed accepted IDs | Fully corrected text | Already compliant baseline | Newly corrected | Partial | Not corrected | External deferral | IDs without accepted submission |",
            "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
        ]
        for arm in ("files", "records"):
            c = independent["arms"][arm]
            lines.append(f"| {arm} | {c['total']} | {c['corrected']} | {c['corrected_already_satisfied_in_baseline']} | {c['newly_corrected']} | {c['partially_corrected']} | {c['not_corrected']} | {c['justified_deferred']} | {c['unaccepted_backlog_ids']} |")
        lines += ["", "| Case | Arm | Fully corrected (new) | Partial | Not corrected | External deferral |",
            "|---|---|---:|---:|---:|---:|",
        ]
        for candidate in independent["candidates"]:
            c = candidate["counts"]
            lines.append(f"| {candidate['case']} | {candidate['arm']} | {c['corrected']} ({c['newly_corrected']}) | {c['partially_corrected']} | {c['not_corrected']} | {c['justified_deferred']} |")
        lines += ["", "A fully corrected item requires a corrected verdict, every decomposed source criterion satisfied, and no material gap. Satisfied subcriteria inside partial items do not close the item. Existing compliant wording earns no new-correction credit; justified external prerequisites remain held and unverified. Invalid arms retain zero accepted receipts and receive no correction credit from rejected or last-applicable drafts.", "",
            "The per-arm quality totals contain different case mixes because only accepted candidates were judged. P070-R4 is the only case with both arms accepted: each has one newly corrected item, seven partial items and one justified external deferral. These counts do not establish a causal treatment effect. No live `verified_item_count` or other runtime decision was written or inferred.", "",
        ]
    else:
        lines += ["Independent proposal-text correction quality has not been measured.", ""]
    lines += [
        "## Reproduction and limits", "",
        "Use Python 3.11+ with SQLite FTS5 and the already installed models recorded in `model-environment.json`. No downloads are required. The host was an Apple M5 Pro, 48 GiB, macOS 27.2.1. Models, parameter limits, harness digests and package snapshot digest are in `protocol.json`.", "",
        "Copy this directory to a fresh location and remove only the copied `results/` directory before rerunning, because the paired runner deliberately skips completed trials. Also remove the copied `independent-judgment.json` and `.md` for a fresh model run: their assessments bind the old candidate hashes and must not be reused for new outputs. The existing evidence can be checked offline with `audit.py` and `summarize.py` without deleting anything. From the repository root:", "",
        "```sh", "python3 /path/to/fresh/studies/audit.py", "python3 /path/to/fresh/studies/study.py retrieval",
        "python3 /path/to/fresh/studies/study.py paired --runtime-report /path/to/fresh/studies/runtime-package-snapshot.json",
        "python3 /path/to/fresh/studies/summarize.py", "```", "",
        "The exact reader resolves JSON token spans from frozen original bytes, checks the source SHA-256 and 64 KiB limit, and returns raw fragment bytes/hash plus readable text. This reader is part of the standalone harness; its timings are not MCP round-trip timings. The copied archived harnesses supply the edit/coverage validator and fixed retrieval questions; their digests are recorded. Current wrappers retain all seven inputs and do not reuse the earlier two-input reduced arm.", "",
        "Four selected refinement cases and one run per arm do not establish p95 refinement latency or a causal performance or correction-quality improvement. Prompt representation, repeated validation, prefix caching, local system load and decoding variance can affect timing. No reduction in required context is claimed. "
            + ("The independent assessment establishes proposal-text dispositions for the five hash-bound accepted candidates, not execution or rollout success." if independent else "An independent assessment of these outputs has not been supplied."), "",
    ]
    (ROOT / "README.md").write_text("\n".join(lines))
    print(json.dumps({"completed_pairs": completed_pairs, "retrieval": language_metrics, "paired": aggregates}, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
