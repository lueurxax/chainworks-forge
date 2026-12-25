# P117 operator response times after the post-approval change

12 December 2026 · [P117](../../proposals/117-versioned-forge-api-without-intermediate-files.md) · [Test gates](../../reference/test-gates.md) · [Previous trial](../2026-12-12-p117-r2/README.md)

**Full cutover remains on hold.** The behavioral gate passed. The separate registered trial returned 1. The driver recorded 22 expected observations, including negative controls, and 6 failures. Open obligations are E1, E2, E3, E4, DB1, profile_matrix, remote_ui. The previous trial had 9 relative DB1 misses out of 24. This trial had **13 out of 24**. Both use the same release, search and workload drivers, with fresh matched file controls in each trial.

## Scope and reproducibility

The [input manifest](source-manifest.json) has digest `aebe4223a59fc7eb1a2d53441b25cb0a8363ff37267d0ed8edf0524ddab7dee3` under the repository algorithm. Compared with the [earlier manifest](../2026-12-12-p117-r2/source-manifest.json), the only changed inputs are [command_handler.rs](../../../control-plane/crates/engine/src/command_handler.rs) and [p117-gate.py](../../../scripts/p117-gate.py). The [test gate reference](../../reference/test-gates.md) also documents the behavior. The [build record](acceptance/trial-provenance.json) binds the isolated executable `0e1fe22b69907ca3da26098d91ae88d8111bde34eae8db4f330586273d7cb0d8` to the [behavior report](native/report.json) and actual command arguments.

The `PostApprovalIndex` change is local to the P117 worktree. The separate compiler cache tested by P115 is absent from this tree. The behavioral run used `./scripts/test-gate.sh proposal-117`. After the Swift checks and the behavioral gate, the acceptance build used the same managed Cargo dev profile as the prior trial with `CARGO_PROFILE_DEV_DEBUG=1`, `CARGO_INCREMENTAL=0` and two build jobs. The isolated window covered the separate invocation of `scripts/p117_acceptance.py` with that pinned build and the original archives. The driver also runs under `./scripts/test-gate.sh proposal-117 --acceptance-trials --out <empty-destination> --archives <original-inputs>`. Set `CHAINWORKS_P117_DB2_DOCKER=1` with the P115 fixture image in the local Docker cache.

P115 confirmed its pause and the pause of its three agents. The earlier proposed window was canceled before it began. The driver started at 12:05:48 UTC, registered at 12:05:50 and completed all work at 12:13:15. DB3 was recorded at 12:07:05 and the load reports at 12:10:40 and 12:11:09. P115 relayed the P116 log reporting a forced stop at 12:07:22. No independent inventory of remaining children was available. Overlap was possible during delivery, DB3 and the first one-run pair. Operator traffic in that pair spanned 12:07:08.123–12:07:12.814 (files) and 12:07:20.815–12:07:25.495 (API). The following ten-run window began sending at 12:07:33.685. All 13 above-ceiling API observations occurred after the reported stop. This does not establish host isolation or exclude effects on the file ceiling. No results were dropped or adjusted.

See the [registration](acceptance/registration.json), [profile matrix](acceptance/p117-profiles.json), [summary](acceptance/summary.json), [independent recalculation](acceptance/recheck.json) and [verification record](verification.json). Run `shasum -a 256 -c SHA256SUMS` in this directory. The digests of the original logs and load windows apply to their uncompressed contents. Raw user archives, databases, binary builds, authentication data and provider homes are excluded.

## Behavior

- An initial toolchain attempt failed on the sccache socket path. The managed retry disabled sccache. [Two tests](native/diagnostics/red-2.log.gz) failed through a forwarding wrapper over the unoptimized lookup. [Three focused tests](native/diagnostics/green-1.log.gz) passed with the index. They cover the exact stage and both verified hashes, the release tasks, malformed and incomplete inputs, snapshotless YAML, contention and eviction.
- The [11 additional integration tests](native/diagnostics/approval-integration.log.gz) passed separately. They exercise manual gates, post-approval enqueuing, replay, rollback, fresh approval and release reconciliation. The verification record identifies both Rust targets and their selectors.
- The [native checks](native/logs/) passed 165 Rust tests and 36 Python tests. The gate matched 70 named predicates across 10 of 12 groups. Timing and search use separate trials. The four P114 skips remain outside these pass counts.
- Guardrails, fast (157 tests across 13 suites) and proposal-117-swift (23 tests) passed. Their populations may overlap. The approved remote Mac refused the SSH connection. No local UI tests ran.
- [Delivery](acceptance/release.json) met all 12 conditions with one Git ref update and one upload per branch. [Restart under load](acceptance/loaded-restart.json) met all 13 conditions. These are isolated receiver trials. Full routes are reported below.

## DB1 comparison

All 480 commands reached their bound outcomes. No operator errors, timeouts or busy failures occurred. Response time starts at the actual send. Each cell represents a per-window percentile of 20 commands. The nearest-rank p99 is the maximum. The ceiling is the largest of the three matching file percentiles. The highest p95 at 20 agents was 14.023 ms. All times are milliseconds.

| Runs | Command | Rank | Files 1 / 2 / 3 | API 1 / 2 / 3 | Ceiling | API repeats above ceiling |
|---|---|---|---|---|---|---|
| 1 | approve | p95 | 10.017 / 8.520 / 8.466 | 9.058 / 10.397 / 9.995 | 10.017 | 2 |
| 1 | approve | p99 | 12.772 / 9.269 / 13.360 | 12.212 / 13.447 / 12.810 | 13.360 | 2 |
| 1 | retry | p95 | 8.240 / 8.571 / 8.515 | 8.104 / 8.396 / 8.636 | 8.571 | 3 |
| 1 | retry | p99 | 8.579 / 9.504 / 9.515 | 8.896 / 8.506 / 9.249 | 9.515 | none |
| 10 | approve | p95 | 10.791 / 8.995 / 9.886 | 9.581 / 11.947 / 14.023 | 10.791 | 2, 3 |
| 10 | approve | p99 | 13.843 / 9.128 / 15.242 | 14.809 / 19.387 / 15.394 | 15.242 | 2, 3 |
| 10 | retry | p95 | 8.148 / 8.507 / 8.462 | 9.503 / 8.787 / 9.730 | 8.507 | 1, 2, 3 |
| 10 | retry | p99 | 9.996 / 9.064 / 9.474 | 11.774 / 12.120 / 10.962 | 9.996 | 1, 2, 3 |

### Response phases

Descriptive medians below pool 60 commands per row for each trial. The left column in each pair is the earlier trial. The right column is the current one. The writer queue is part of the interval before writer execution. SQLite lock acquisition is part of the write. Phase timestamps use a wall-clock join for diagnosis. The acceptance durations use a monotonic clock. The medians cannot be added to reconstruct a response percentile. [Request IDs and phase distributions](acceptance/response-phases.json) include p50, p95 and p99 in that order. Distinct test windows and concurrent work can affect the measurements.

| Runs | Mode | Command | Before writer, prior | Before writer, current | Write, prior | Write, current | After commit, prior | After commit, current | Response, prior | Response, current |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | files | approve | 4.352 | 2.923 | 3.308 | 3.534 | 0.671 | 0.683 | 8.425 | 7.202 |
| 1 | API | approve | 4.821 | 2.932 | 3.272 | 3.551 | 0.636 | 0.705 | 8.623 | 7.099 |
| 1 | files | retry | 2.136 | 2.260 | 5.026 | 3.947 | 0.623 | 0.634 | 7.709 | 7.029 |
| 1 | API | retry | 2.321 | 2.354 | 5.820 | 4.127 | 0.652 | 0.672 | 8.893 | 7.206 |
| 10 | files | approve | 3.404 | 2.358 | 3.533 | 3.682 | 0.598 | 0.592 | 7.581 | 6.645 |
| 10 | API | approve | 3.677 | 2.605 | 3.527 | 3.815 | 0.599 | 0.632 | 7.632 | 7.891 |
| 10 | files | retry | 1.960 | 1.958 | 5.491 | 4.535 | 0.595 | 0.611 | 8.156 | 7.274 |
| 10 | API | retry | 1.876 | 1.912 | 5.659 | 4.408 | 0.559 | 0.573 | 8.461 | 6.957 |

At ten concurrent runs, the API median before writer execution for `approve` fell from 3.677 to 2.605 ms. The median inside the writer for `retry` fell from 5.659 to 4.408 ms. The same phases improved in the file control. Median end-to-end response for `approve` on the API rose from 7.632 to 7.891 ms. The largest DB1 excess was 4.145 ms for `approve` p99 in the second ten-run API window. That request took 19.387 ms against a ceiling of 15.242 ms, including 13.206 ms inside the writer. Both measured waits rounded to zero. See `operator_intervals` in [verification.json](verification.json) for the observation times.

### Per-window timing

The endpoint is the first read-only poll that observed the committed journal and exact terminal state or replacement approval. The polling interval was 25 ms. Each task wait runs from durable scheduling to claim. The second task applies only to approvals.

| Runs | Mode | Repeat | Command | Response p95 | Response p99 | Outcome p95 | Outcome p99 | Writer queue p95 | Lock p95 | First task p95 | Second task p95 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | files | 1 | approve | 10.017 | 12.772 | 60.050 | 62.026 | 0.000 | 0.000 | 8.106 | 5.968 |
| 1 | files | 1 | retry | 8.240 | 8.579 | 41.693 | 42.620 | 0.000 | 0.000 | 6.126 | — |
| 1 | api | 1 | approve | 9.058 | 12.212 | 55.086 | 57.893 | 0.000 | 0.000 | 6.948 | 7.652 |
| 1 | api | 1 | retry | 8.104 | 8.896 | 41.702 | 41.918 | 0.000 | 0.000 | 6.045 | — |
| 1 | api | 2 | approve | 10.397 | 13.447 | 59.675 | 64.263 | 0.000 | 0.000 | 8.399 | 5.594 |
| 1 | api | 2 | retry | 8.396 | 8.506 | 43.663 | 44.580 | 0.000 | 0.000 | 6.633 | — |
| 1 | files | 2 | approve | 8.520 | 9.269 | 60.755 | 70.984 | 0.000 | 0.000 | 6.411 | 4.883 |
| 1 | files | 2 | retry | 8.571 | 9.504 | 41.568 | 42.976 | 0.000 | 0.000 | 7.333 | — |
| 1 | files | 3 | approve | 8.466 | 13.360 | 59.753 | 71.233 | 0.000 | 0.000 | 6.371 | 5.296 |
| 1 | files | 3 | retry | 8.515 | 9.515 | 39.550 | 40.467 | 0.000 | 0.000 | 6.858 | — |
| 1 | api | 3 | approve | 9.995 | 12.810 | 59.753 | 60.782 | 0.000 | 0.000 | 8.735 | 4.659 |
| 1 | api | 3 | retry | 8.636 | 9.249 | 38.372 | 42.188 | 0.000 | 0.000 | 6.626 | — |
| 10 | api | 1 | approve | 9.581 | 14.809 | 63.658 | 67.375 | 1.000 | 0.000 | 10.248 | 10.206 |
| 10 | api | 1 | retry | 9.503 | 11.774 | 41.639 | 44.004 | 2.000 | 0.000 | 9.445 | — |
| 10 | files | 1 | approve | 10.791 | 13.843 | 57.714 | 57.931 | 1.000 | 0.000 | 10.524 | 9.845 |
| 10 | files | 1 | retry | 8.148 | 9.996 | 40.717 | 42.111 | 0.000 | 0.000 | 7.976 | — |
| 10 | files | 2 | approve | 8.995 | 9.128 | 62.013 | 67.891 | 1.000 | 0.000 | 7.419 | 11.873 |
| 10 | files | 2 | retry | 8.507 | 9.064 | 41.467 | 42.094 | 0.000 | 0.000 | 6.753 | — |
| 10 | api | 2 | approve | 11.947 | 19.387 | 58.563 | 68.801 | 0.000 | 0.000 | 15.273 | 9.072 |
| 10 | api | 2 | retry | 8.787 | 12.120 | 36.847 | 53.697 | 0.000 | 0.000 | 9.192 | — |
| 10 | api | 3 | approve | 14.023 | 15.394 | 63.171 | 65.330 | 1.000 | 0.000 | 14.236 | 13.468 |
| 10 | api | 3 | retry | 9.730 | 10.962 | 42.125 | 46.050 | 0.000 | 0.000 | 9.722 | — |
| 10 | files | 3 | approve | 9.886 | 15.242 | 51.294 | 69.101 | 0.000 | 0.000 | 8.068 | 5.925 |
| 10 | files | 3 | retry | 8.462 | 9.474 | 42.096 | 43.071 | 0.000 | 0.000 | 6.962 | — |

### SQLite and search

[One run](acceptance/verify-load-1.json) · [Ten runs](acceptance/verify-load-10.json) · [Source windows, one](acceptance/load-1/) · [Source windows, ten](acceptance/load-10/)

| Runs | File WAL MiB | API WAL MiB | Search WAL MiB | Queued at release | Last pending reply ms | Search visibility ms |
|---|---|---|---|---|---|---|
| 1 | 16.81 | 16.55 | 4.04 | 4 | 103.750 | 280.969 |
| 10 | 26.64 | 25.62 | 11.24 | 4 | 146.707 | 529.177 |

The search checks include two misses around an exact read and visibility during continued publication. PostgreSQL provides the local P115 fixture. P115 owns separate cost and cold recovery verification on its integrated revision.

## Stock routes and remaining limits

| Case | Last state | Status | Stop condition |
|---|---|---|---|
| stock-p070-r14 | state_7_implementation_started | blocked | stock workflow blocked (xcode_mcp_broker_disabled × 3) |
| stock-p070-r4 | state_7_implementation_started | blocked | stock workflow blocked (xcode_mcp_broker_disabled × 3) |
| stock-p106-r4 | state_5_proposal_refined | blocked | stock workflow blocked |
| stock-p106-r5 | state_5_proposal_refined | running | source decomposition returned to refinement; no subsequent historical repair in this pass |

[Archived paths](acceptance/archives.json) retain the final attempts and the shorter polling trace. The [isolated harness](../2026-12-08-p117/native-cutover/common.py) disables the host Xcode broker. [Filesystem calibration](acceptance/filesystem-calibration.json) does not certify continuous process-tree observation. The paired end-to-end route, both precise crash boundaries, blind provider comparison, all supported recovery branches and remote UI remain open.
