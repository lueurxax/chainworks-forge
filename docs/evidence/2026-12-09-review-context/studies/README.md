# P113 local acceptance studies, 9 December 2026

These are fresh calls to the installed local Ollama models. The paired refinement probes use the exported Forge package bodies, but run in a standalone editor controller. They do not execute ACP, change a live run, or enable admission.

Across four complete pairs, files produced 3/4 accepted submissions and 29/36 accepted author answer IDs; records produced 2/4 and 16/36. Both arms retained all seven required input bodies. Lower elapsed time with fewer accepted results is not evidence of faster successful refinement. Independent correction quality is reported separately from these model receipts.

The blind proposal-text assessment found **18 newly corrected** item/candidate pairs: 11 for files and 7 for records. Two further fully corrected rows preserve wording already compliant in baseline. Detailed criteria and the differing assessed case mixes are reported below.

## Bilingual archive retrieval

Frozen corpus: 311 findings from 30 backlog files. Twelve previously authored English/Russian question pairs target the same twelve historical findings. Sources and SHA-256 values are retained in `retrieval-source-manifest.json`; raw responses, rankings and timings are in `results/retrieval.json`.

| Language | FTS top-3 | Dense top-3 | RRF top-3 | Correct source and verifiable quote | Median search + answer |
|---|---:|---:|---:|---:|---:|
| EN | 11/12 | 11/12 | 12/12 | 9/12 | 1.798 s |
| RU | 2/12 | 8/12 | 8/12 | 6/12 | 1.824 s |

The quote check requires the gold run and finding ID plus 4–12 consecutive source words after whitespace normalization. It checks lexical support; semantic entailment and alternative relevant sources were not independently adjudicated. The fixed, manually selected question set is not a held-out sample. The English source corpus favors English lexical search.

## Paired refinement probes

Completed pairs: 4/4. Both arms retain seven input bodies with matching SHA-256 values. The files arm wraps raw text in named blocks; the records arm uses ACP-style JSON record blocks. Both have the same controlled exact-evidence reader and editor validator. Arm order alternates by case; temperature is zero with seed 20261209. The four-turn ceiling includes evidence reads and rejected submissions.

| Aggregate over all four cases, including failures | Files | Records |
|---|---:|---:|
| Initial input bytes | 326597 | 341014 |
| Initial input tokens | 81596 | 85290 |
| All-call prefill | 355.31 s | 327.06 s |
| All-call generation | 1005.80 s | 845.86 s |
| Successful exact fragments | 49 | 37 |
| Local exact-read time | 24.63 ms | 12.70 ms |
| Complete editor stage, including failures | 1361.79 s | 1173.52 s |

| Case | Arm | Runtime package status | Input bytes | First input tokens | Prefill | Generation | Exact fragments | Exact read time | Total | Accepted answer IDs |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| p070-r14 | files | hold_ambiguous_historical_origin | 74427 | 17932 | 72.24 s | 175.42 s | 12 | 4.88 ms | 247.82 s | 0/7 |
| p070-r14 | records | hold_ambiguous_historical_origin | 77085 | 18584 | 63.95 s | 149.57 s | 12 | 1.97 ms | 213.73 s | 7/7 |
| p070-r4 | files | hold_legacy_aggregation_source_coverage | 81638 | 20314 | 100.53 s | 273.13 s | 11 | 4.97 ms | 373.82 s | 9/9 |
| p070-r4 | records | hold_legacy_aggregation_source_coverage | 85483 | 21074 | 98.82 s | 215.56 s | 11 | 5.63 ms | 314.50 s | 9/9 |
| p106-r4 | files | verified | 90268 | 22989 | 109.88 s | 278.24 s | 14 | 5.72 ms | 388.29 s | 11/11 |
| p106-r4 | records | verified | 94659 | 24553 | 110.43 s | 262.04 s | 14 | 5.10 ms | 372.60 s | 0/11 |
| p106-r5 | files | hold_legacy_empty_source_identity | 80264 | 20361 | 72.67 s | 279.02 s | 12 | 9.06 ms | 351.86 s | 9/9 |
| p106-r5 | records | hold_legacy_empty_source_identity | 83787 | 21079 | 53.87 s | 218.68 s | 0 | 0.00 ms | 272.69 s | 0/9 |

Per-ID author dispositions, applicability checks, model stop reasons and all-call token counts are in each `results/paired/<case>/<arm>/metrics.json`. Raw attempts and accepted proposals/patches are retained beside them. A coverage receipt is an author statement; the independent text assessment below is a separate outcome. Failed submissions and their time remain in the measurements. Exact-fragment counts include successful reads; rejected read actions remain in call errors and complete stage time. Isolated rejected-reader validation time was not measured.

The measured runtime snapshot has these outcomes:

- `p070-r14`: `hold_ambiguous_historical_origin`.
- `p070-r4`: `hold_legacy_aggregation_source_coverage`.
- `p106-r5`: `hold_legacy_empty_source_identity`.
- `p106-r4`: `verified`.

Held historical cases are model probes over retained legacy inputs, not evidence that v1 dispatch was admitted. Missing historical source identity was not invented to turn a hold into a pass.

The accompanying engine export verified 48 original source hashes. Its 60 package checks had p95 12.015 ms. This measures in-memory SQLite input verification and reconstruction checks; it excludes recipient authorization, ACP, filesystem projection and provider latency. The sample count and outcomes belong to the frozen export, not any later regenerated report.

## Independent proposal-text correction assessment

The blind judge assessed five opaque accepted candidates before the arm key was opened. Proposal/baseline hashes and all 45 stable candidate/backlog-ID pairs were checked during correlation. The original [JSON](independent-judgment.json) and [wording report](independent-judgment.md) retain source criteria, proposal pointers, baseline comparisons and remaining gaps. Author receipts and arm/timing data were excluded from the judgment. Original metric logs retain the `not_measured` status recorded before independent review; this later assessment is joined by proposal hash in the summary.

Of 45 assessed item/candidate pairs, 20 satisfy every source-required proposal-text condition; 2 already satisfied those conditions in baseline, leaving **18 newly corrected**. Another 21 are partial, 2 are not corrected, and 2 are justified external deferrals. This is wording assessment, not implementation execution, source-origin verification, schema-validation success, or live review authority.

| Arm | Assessed accepted IDs | Fully corrected text | Already compliant baseline | Newly corrected | Partial | Not corrected | External deferral | IDs without accepted submission |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| files | 29 | 12 | 1 | 11 | 14 | 2 | 1 | 7 |
| records | 16 | 8 | 1 | 7 | 7 | 0 | 1 | 20 |

| Case | Arm | Fully corrected (new) | Partial | Not corrected | External deferral |
|---|---|---:|---:|---:|---:|
| p070-r14 | records | 7 (6) | 0 | 0 | 0 |
| p070-r4 | files | 1 (1) | 7 | 0 | 1 |
| p070-r4 | records | 1 (1) | 7 | 0 | 1 |
| p106-r4 | files | 5 (5) | 5 | 1 | 0 |
| p106-r5 | files | 6 (5) | 2 | 1 | 0 |

A fully corrected item requires a corrected verdict, every decomposed source criterion satisfied, and no material gap. Satisfied subcriteria inside partial items do not close the item. Existing compliant wording earns no new-correction credit; justified external prerequisites remain held and unverified. Invalid arms retain zero accepted receipts and receive no correction credit from rejected or last-applicable drafts.

The per-arm quality totals contain different case mixes because only accepted candidates were judged. P070-R4 is the only case with both arms accepted: each has one newly corrected item, seven partial items and one justified external deferral. These counts do not establish a causal treatment effect. No live `verified_item_count` or other runtime decision was written or inferred.

## Reproduction and limits

Use Python 3.11+ with SQLite FTS5 and the already installed models recorded in `model-environment.json`. No downloads are required. The host was an Apple M5 Pro, 48 GiB, macOS 27.2.1. Models, parameter limits, harness digests and package snapshot digest are in `protocol.json`.

Copy this directory to a fresh location and remove only the copied `results/` directory before rerunning, because the paired runner deliberately skips completed trials. Also remove the copied `independent-judgment.json` and `.md` for a fresh model run: their assessments bind the old candidate hashes and must not be reused for new outputs. The existing evidence can be checked offline with `audit.py` and `summarize.py` without deleting anything. From the repository root:

```sh
python3 /path/to/fresh/studies/audit.py
python3 /path/to/fresh/studies/study.py retrieval
python3 /path/to/fresh/studies/study.py paired --runtime-report /path/to/fresh/studies/runtime-package-snapshot.json
python3 /path/to/fresh/studies/summarize.py
```

The exact reader resolves JSON token spans from frozen original bytes, checks the source SHA-256 and 64 KiB limit, and returns raw fragment bytes/hash plus readable text. This reader is part of the standalone harness; its timings are not MCP round-trip timings. The copied archived harnesses supply the edit/coverage validator and fixed retrieval questions; their digests are recorded. Current wrappers retain all seven inputs and do not reuse the earlier two-input reduced arm.

Four selected refinement cases and one run per arm do not establish p95 refinement latency or a causal performance or correction-quality improvement. Prompt representation, repeated validation, prefix caching, local system load and decoding variance can affect timing. No reduction in required context is claimed. The independent assessment establishes proposal-text dispositions for the five hash-bound accepted candidates, not execution or rollout success.
