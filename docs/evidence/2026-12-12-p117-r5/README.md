# Versioned Forge transport across two R5 snapshots

**Full cutover is on hold.** The first behavioral check passed on two macOS hosts and the corrected candidate passed locally. The private workload and stock trials have their own results. On the final snapshot the marked search and restart checks passed. Thirteen of 24 relative latency ceilings were exceeded. The four stock routes remain incomplete. The author comparison lacks accepted work for P070-R4.

## First snapshot

The [input manifest](source-manifest.json) contains 1,305 entries. Its digest is `d92bb177a950314c55936476bc535949e0bc9cdef310c422447d81bd1460ec36` under the sorted, compact JSON encoding in [p117_evidence.py](../../../scripts/p117_evidence.py). This includes the human interface and UI tests. It selects the executable, protocol and fixture inputs independently of the files in this evidence directory. The live editor study registers its own program and input hashes. Relative to the R4 manifest, 30 entries changed and 19 were added. The scoped preliminary replay and registered load trial used the same private copy by digest, `4874531f7ee813271a6bd9ff04a1e9a60217c834702230eb896f98bce379a9f2`. Other hosts built their own executables. None of their durations enter the DB comparison.

| Check | Result | Evidence |
|---|---|---|
| Local behavioral gate | 33 groups, 207 Rust and 39 Python tests, 87 predicates in 12 cases | [Report](native/report.json) and [verification](native/verification.json) |
| SMacBook behavioral gate | Same groups, predicates and Rust test names, same source digest | [Report](remote-native-4/report.json) and [log identities](remote-native-4/SHA256SUMS) |
| Local Swift | Guardrails passed. Fast passed 157 tests in 13 suites. Targeted Swift passed 23 tests in one suite | [Results and log digests](native/verification.json) |
| Remote UI | One paired XCUITest passed against a real test router with a private database. Three HTTP 200 responses were verified, including the denied read | [Client](ui-7-proof/test.log) and [server](ui-7-proof/server.log) |
| Index work | SQLite 3.51.3 on the crate version verified against Cargo.lock. Two index visits, two rows returned, 39 VM steps with 0, 100 and 1,000 additional outputs | [Direct measurement](native/list-cost-1.log) |
| Isolated recovery | All 17 tests passed, including the two opt-in PostgreSQL cases | [Local log](native/proofPG-1.log) |
| Preliminary archive probes | All five passed, including the competing submission and two reply interruptions | [Readback](native/offline-diagnostics.json) |

The per-suite counts use the outer harness totals. A release supervision test invokes itself in a child, which accounts for one additional line in the Rust log. The 17 focused database cases overlap 15 cases in the gate. The adapter integration test, editor trials and UI pair are separate. Earlier remote attempts encountered a receiver shutdown race, missing Python support and a tool version mismatch. They are retained as [earlier reports](remote-native-4/prior-1.json), [second attempt](remote-native-4/prior-2.json) and [earlier snapshot](remote-native-4/prior-3.json). Only the fourth report and the seventh UI recording are used for this snapshot.

### Human publications

The remote client used a test launch route to open the existing run view and the production URL session boundary. The first request asked for metadata for two publications with 100 unrelated machine outputs. It did not download either body. The second returned the requested fixed revision and matching checksum. The final request followed withdrawal of the other publication. The router checked an explicit null and the absence of GraphQL errors. The test confirmed the previous content was gone. The 1,000-output comparison reused the same run in the server fixture, without another UI pass.

[Metadata](ui-7-proof/p117-files-metadata.png) · [Approved revision](ui-7-proof/p117-approved-revision.png) · [Denied material](ui-7-proof/p117-withdrawn-material.png)

### File activity

The two macOS File Activity captures saw the failed parent lookup but missed each child control. The separate Linux ARM64 guest on SMacBook captured both generations of the [positive leakage control](tree-control/summary.json) and the [real daemon restart](tree-restart/README.md). Deleting any one of the 107 control events invalidates the control. The [path review](path-review/README.md) examines 35,892 recorded events in 48 process or thread streams. The two-stage challenge and proof survived a daemon restart with no observed supplier writes to a regular file. The archived dynamic streams do not independently establish lossless capture. They do not cover the Xcode or release stages.

### Xcode compatibility

Both installations selected [Xcode 27B52](final/xcode/observations.json). The earlier admission checks required the old build and an exact server version. [Negative test results](final/xcode/red-extract.log) show those checks rejecting updated metadata. The replacement identifies the installed generation and negotiates the supported [protocol and tools](../../reference/xcode-headless-runtime.md). A different product build, service metadata, PID or start time invalidates an existing binding. A different protocol or changed open or read tool still fails admission.

The [local bridge handshake](final/xcode/live.log) matched the service with bundle version `1.0` and source version `25464000000000000`. It inspected the existing service before and after negotiation. No project was opened and no permissions were changed. Headless access was disabled on SMacBook. The stock [private fixture](../2026-12-08-p117/native-cutover/common.py) explicitly disables the broker. Its failures cannot be attributed to an installed build alone. No operator database identity or project trust grant was assigned to the fixture. The dedicated service test and remote UI test prove different interactions.

### Cold recovery and read authorization

The independent database cases cover the original snapshot, the subsequent accepted archive and missing or corrupt proof bytes. They exercise both the descriptor and the underlying binary. Existing backups that never contained the original bytes cannot reconstruct missing content from a digest. The database cases do not qualify P115's full placement and cost criteria.

An optional accepted-generation field preserves the legacy staging format. Its value requires read permission and a match to the submitted bundle or the verified restoration of the same work item. Neither a later publication nor the most recent run generation can replace the original receipt.

## Registered trials

All workload rows come from the trial registrations. Each tier has three file windows and three API windows with 20 commands of each kind per window. For both percentiles, the ceiling is the largest corresponding file percentile for the same tier and command. Each comparison is retained. The upper bound on the p95 of the HTTP response is 2,000 ms. Timing of follow-through runs from the same send event until completion after approval or a fresh approval after retry. The wait columns give scheduled-to-claimed time for the matching advance jobs. A dash in the second wait column means the retry path has one advance. With this sample size p99 is the slowest request. All times are milliseconds.

### First trial

[Registration](acceptance/registration.json) · [Results and build record](acceptance/trial-provenance.json) · [All window and writer measurements](acceptance/metrics.json) · [One run](acceptance/verify-load-1.json) · [Ten runs](acceptance/verify-load-10.json)

The fixed daemon ran the 30 registered trials. The four stock routes and both load verifications failed. Both search windows returned an unauthorized initialization response after sampling, before the test agent could read its history. No search pass is credited. There were 480 traced responses and terminal outcomes, 528 verified publications and zero busy errors or timeouts. Seven of the 24 relative thresholds failed across five command windows. In the third ten-run API retry window, the writer execution p99 was 30.831 ms with a queue p99 of 1 ms and a write-lock p99 of 0 ms. The command p99 was 34.139 ms. The percentiles are separate distributions and cannot be summed to assign causality.

| Runs | Mode | Repeat | Operation | HTTP p95 / p99 | File ceiling p95 / p99 | Outcome p95 / p99 | First wait p95 | Second wait p95 | Excess |
|---:|---|---:|---|---:|---:|---:|---:|---:|---|
| 1 | files | 1 | approve | 8.389 / 9.509 | 12.802 / 16.037 | 56.814 / 63.890 | 7.593 | 4.969 | — |
| 1 | files | 1 | retry | 7.708 / 9.558 | 7.708 / 9.558 | 41.821 / 42.210 | 5.912 | — | — |
| 1 | api | 1 | approve | 10.432 / 10.910 | 12.802 / 16.037 | 51.293 / 76.938 | 7.579 | 5.934 | — |
| 1 | api | 1 | retry | 7.515 / 7.792 | 7.708 / 9.558 | 41.217 / 41.248 | 5.752 | — | — |
| 1 | api | 2 | approve | 10.234 / 10.884 | 12.802 / 16.037 | 55.815 / 70.241 | 7.482 | 7.126 | — |
| 1 | api | 2 | retry | 8.043 / 8.124 | 7.708 / 9.558 | 35.624 / 39.672 | 6.275 | — | p95 |
| 1 | files | 2 | approve | 12.802 / 16.037 | 12.802 / 16.037 | 58.963 / 67.011 | 9.866 | 4.916 | — |
| 1 | files | 2 | retry | 7.524 / 7.962 | 7.708 / 9.558 | 41.445 / 42.183 | 5.678 | — | — |
| 1 | files | 3 | approve | 8.752 / 9.380 | 12.802 / 16.037 | 57.814 / 76.049 | 6.199 | 4.753 | — |
| 1 | files | 3 | retry | 7.290 / 7.821 | 7.708 / 9.558 | 40.998 / 41.924 | 5.613 | — | — |
| 1 | api | 3 | approve | 9.183 / 9.743 | 12.802 / 16.037 | 57.414 / 67.550 | 6.853 | 4.894 | — |
| 1 | api | 3 | retry | 8.890 / 10.336 | 7.708 / 9.558 | 39.859 / 41.249 | 7.182 | — | p95, p99 |
| 10 | api | 1 | approve | 10.415 / 10.716 | 10.481 / 15.715 | 63.267 / 68.638 | 11.222 | 10.234 | — |
| 10 | api | 1 | retry | 8.883 / 10.181 | 16.568 / 17.557 | 40.880 / 41.758 | 8.486 | — | — |
| 10 | files | 1 | approve | 8.446 / 10.743 | 10.481 / 15.715 | 55.567 / 66.785 | 7.876 | 9.221 | — |
| 10 | files | 1 | retry | 8.511 / 8.636 | 16.568 / 17.557 | 41.012 / 45.577 | 10.273 | — | — |
| 10 | files | 2 | approve | 9.783 / 15.715 | 10.481 / 15.715 | 94.744 / 186.157 | 10.228 | 24.924 | — |
| 10 | files | 2 | retry | 16.568 / 17.557 | 16.568 / 17.557 | 43.999 / 67.908 | 13.189 | — | — |
| 10 | api | 2 | approve | 13.817 / 15.132 | 10.481 / 15.715 | 64.005 / 64.124 | 12.430 | 11.591 | p95 |
| 10 | api | 2 | retry | 9.841 / 20.143 | 16.568 / 17.557 | 46.902 / 57.765 | 9.128 | — | p99 |
| 10 | api | 3 | approve | 10.238 / 13.775 | 10.481 / 15.715 | 71.387 / 72.525 | 9.780 | 12.276 | — |
| 10 | api | 3 | retry | 17.818 / 34.139 | 16.568 / 17.557 | 46.055 / 98.743 | 17.485 | — | p95, p99 |
| 10 | files | 3 | approve | 10.481 / 11.655 | 10.481 / 15.715 | 59.228 / 63.603 | 15.973 | 8.438 | — |
| 10 | files | 3 | retry | 8.866 / 9.864 | 16.568 / 17.557 | 39.627 / 43.231 | 7.977 | — | — |

### Corrected candidate

[Candidate inputs](final/source-manifest.json) · [All changed hashes](final/delta.json) · [Behavioral checks](final/native/report.json) · [Cross-checks](final/native/verification.json) · [Xcode cases](final/xcode/cases.json)

The second source digest is `6e33213f2653cb86d57c74e201024f6eee8f1f2f1752d02a4fdbded4abf5d144`, with binary `1d5a9c63f63030285c1feaa46f52bbc306ae64326f002d03e745a13468d8eaca`. Seven Rust files concern Xcode host admission and two Python files concern registration for the history query. The canonical gate executed 33 groups, 207 Rust and 40 Python tests, with 87 checked predicates in 12 cases. The focused Xcode checks and PostgreSQL cases overlap other tests, so these numbers are kept separate. The UI code and UI tests match the first snapshot. An automated approval review rejected sending the nine updated files to SMacBook. No remote result has been relabeled. The [live handshake](final/xcode/live.log) ran on the local Mac. The host checks and protocol test failed with the earlier admission policy and passed with the revised policy.

The registration driver waits for the private principal to become available. An HTTP 401 or the fixture's JSON-RPC unauthorized result during initialization is eligible for another attempt. The existing 12-second deadline applies. Only initialization may be retried. The history query itself runs once after the timed DB2 section. The [registration check](final/registration-test.json) used the corrected driver with the first binary against an empty, isolated run. The two measured trials retain separate registration, timing and error records.

[Registration](final/acceptance/registration.json) · [Results and build record](final/acceptance/trial-provenance.json) · [All measurements](final/acceptance/metrics.json) · [One run](final/acceptance/verify-load-1.json) · [Ten runs](final/acceptance/verify-load-10.json)

The P117 process started at 18:38:38 UTC and exited at 18:45:53 on 12 December after P115 and P116 confirmed their resource pause. Both source inventories matched. Six of 30 registered trials failed, comprising two load verifications and four stock routes. The two load failures are relative DB1 failures. All 528 publications were verified. The [request attribution](final/acceptance/response-attribution.json) matches all 480 HTTP responses to 480 distinct command IDs, 720 advance jobs and 480 outcomes. There were no reported errors, exhausted busy retries or timeouts. Main database WAL peaks stayed at or below 26.549 MiB against a 128 MiB warning threshold.

Thirteen relative checks failed. The largest p95 API response was 15.853 ms. For the slowest retry (one run, API repeat 3, ordinal 17), the 92.797 ms response comprised 89.062 ms until writer execution, 2.980 ms in the writer and 0.755 ms after commit. The first interval includes 44 ms of queue wait. Lock wait was zero. In the corresponding approval, 37.211 of 39.968 ms were in the writer itself. The requests occurred at different times. These durations do not prove a single underlying cause.

Both separate DB2 windows passed. At one and ten runs there were four marked requests waiting in each case. Last pending replies arrived after 80.800 and 131.256 ms. Exact reads succeeded while the index was held. The marked generation was visible during ongoing publication after 243.212 and 358.295 ms against a 30,000 ms budget. There were 12 and 120 verified publications. The agent's subsequent single history query returned 12 hits from its own run in each window and matched the marked generation, source and digest. These used SQLite indexed placement, with the separate disposable PostgreSQL fixture required by the lab.

| Runs | Mode | Repeat | Operation | HTTP p95 / p99 | File ceiling p95 / p99 | Outcome p95 / p99 | First wait p95 | Second wait p95 | Excess |
|---:|---|---:|---|---:|---:|---:|---:|---:|---|
| 1 | files | 1 | approve | 10.300 / 13.838 | 10.672 / 13.838 | 65.720 / 72.096 | 7.429 | 8.322 | — |
| 1 | files | 1 | retry | 9.514 / 10.139 | 9.514 / 10.139 | 41.226 / 44.519 | 7.571 | — | — |
| 1 | api | 1 | approve | 11.514 / 13.601 | 10.672 / 13.838 | 65.445 / 72.947 | 7.982 | 5.041 | p95 |
| 1 | api | 1 | retry | 9.323 / 11.197 | 9.514 / 10.139 | 43.613 / 45.776 | 7.795 | — | p99 |
| 1 | api | 2 | approve | 11.130 / 11.885 | 10.672 / 13.838 | 62.106 / 81.906 | 8.726 | 6.009 | p95 |
| 1 | api | 2 | retry | 9.190 / 10.083 | 9.514 / 10.139 | 43.842 / 44.691 | 6.790 | — | — |
| 1 | files | 2 | approve | 8.822 / 9.195 | 10.672 / 13.838 | 61.911 / 67.604 | 6.375 | 4.955 | — |
| 1 | files | 2 | retry | 8.263 / 8.615 | 9.514 / 10.139 | 42.091 / 43.144 | 6.250 | — | — |
| 1 | files | 3 | approve | 10.672 / 12.539 | 10.672 / 13.838 | 61.148 / 62.325 | 7.708 | 5.324 | — |
| 1 | files | 3 | retry | 8.939 / 9.000 | 9.514 / 10.139 | 45.380 / 49.817 | 6.382 | — | — |
| 1 | api | 3 | approve | 15.853 / 39.968 | 10.672 / 13.838 | 68.998 / 234.217 | 11.273 | 5.215 | p95, p99 |
| 1 | api | 3 | retry | 10.061 / 92.797 | 9.514 / 10.139 | 50.026 / 107.328 | 8.172 | — | p95, p99 |
| 10 | api | 1 | approve | 9.905 / 13.451 | 11.191 / 14.435 | 71.785 / 72.462 | 10.367 | 9.122 | — |
| 10 | api | 1 | retry | 9.660 / 9.991 | 8.950 / 9.534 | 46.082 / 47.414 | 9.920 | — | p95, p99 |
| 10 | files | 1 | approve | 9.712 / 11.639 | 11.191 / 14.435 | 62.147 / 66.097 | 8.319 | 9.657 | — |
| 10 | files | 1 | retry | 8.643 / 9.021 | 8.950 / 9.534 | 41.763 / 44.901 | 6.611 | — | — |
| 10 | files | 2 | approve | 11.191 / 13.926 | 11.191 / 14.435 | 58.941 / 64.818 | 10.108 | 7.691 | — |
| 10 | files | 2 | retry | 8.950 / 9.534 | 8.950 / 9.534 | 44.773 / 45.107 | 7.992 | — | — |
| 10 | api | 2 | approve | 9.311 / 15.184 | 11.191 / 14.435 | 68.349 / 69.179 | 10.060 | 16.706 | p99 |
| 10 | api | 2 | retry | 9.055 / 9.080 | 8.950 / 9.534 | 43.882 / 49.300 | 11.231 | — | p95 |
| 10 | api | 3 | approve | 10.259 / 12.826 | 11.191 / 14.435 | 60.435 / 71.226 | 10.168 | 9.951 | — |
| 10 | api | 3 | retry | 9.283 / 10.644 | 8.950 / 9.534 | 43.918 / 48.338 | 9.132 | — | p95, p99 |
| 10 | files | 3 | approve | 9.718 / 14.435 | 11.191 / 14.435 | 66.538 / 72.076 | 10.414 | 8.180 | — |
| 10 | files | 3 | retry | 8.673 / 8.710 | 8.950 / 9.534 | 41.238 / 42.737 | 6.807 | — | — |

## What the archive checks prove

[Replay results](final/acceptance/archives.json) · [Recovery](final/acceptance/loaded-restart.json) · [Receiver comparison](final/acceptance/release.json) · [Profile inventory](final/acceptance/p117-profiles.json)

For P070-R4, the driver retained the rejected draft, used the missing-field diagnostic, changed only coverage, verified all nine entries and preserved the external wait. Competing stale writes failed both before submission and at the synchronized start. For P070-R14 and P106-R5, the two distinct loss points were the private draft and an accepted triple whose acknowledgment had yet to reach the agent. The second test held the real response at the relay. The original generation and all three hashes survived restart. The client asserted both the replay receipt and the readback.

The controlled release comparison covers files, API and API recovery. All 12 comparisons agreed. Git and the separate upload receiver each observed one action per arm. Recovery matched all 13 checks for the loaded restart. The four archive runs from an idea ended before the complete stock release. P070 stopped at the Xcode boundary, P106-R4 reproduced the schema failure and P106-R5 returned for decomposition without a following archived answer. A controlled continuation cannot establish identity from the beginning of a different run.

## Live author comparison

The [registered input set](blind-study/registered.json) uses the user's replacement, `qwen4:35b-a3b-nvfp4@sha256:3586b16b4539c00b95fe3314a68008c45077540e0b490edea14495a1c22dcfb0`. Both [bounded production adapter calls](blind-study/bounded.json) published the same three hashes at generation 2 using one call and one publication per transport. This is a separate integration test.

The [study](blind-study/study.py) drives the native daemon with a controlled [provider](blind-study/supplier.py), the same frozen archive, editor, evidence and budget for each arm of a case. Inputs are read from their selected transport. An editor acknowledgment is withheld after validation. The retained arm reuses the saved edits in memory and the regeneration arm requests them again. Elapsed time starts before the first frozen read and includes all author calls, rejected replies, recovery and publication readback, or the end of the last failed turn. This test does not qualify every production profile. The [method tests](blind-study/verify_method.py) distinguish exhausted turns from infrastructure failures.

The first block ran from 16:27:42 through 17:03:05 UTC on 12 December including the bounded integration. To coordinate CPU use, a reservation of the first unopened P106 directory stopped the scheduler at its exclusive-create guard after eight branches. The resulting FileExistsError and exit 1 were intentional. No P106 request was sent then. The [continuation](blind-study/continue_study.py) checked the original digest, input hashes, model identity, program, recorded answers and the [unchanged prefix](blind-study/pause.json), then ran the remaining eight branches and masked grading at 20:53:23–21:09:55 UTC. No started branch was repeated. That second exit 1 was the negative study result. The gap between cases is outside the individual measurements. The two resource windows, cold starts and the use of the same model for author and judge limit what can be inferred. No aggregate speed or quality pass is credited.

The [results](blind-study/summary.json) cover 59 author calls, 32 rejected responses, 1,369,810 reported input tokens and 141,512 output tokens. The token figures include repeated context. They exclude the seven judge calls and the two separate integration calls. Of the 12 primary branches, seven delivered an accepted bundle. All four P070-R4 branches exhausted the five-turn budget. Of their 16 rejected submissions, 11 missed exact coverage and five reached a context or output limit. P106-R5 regeneration did not finish its second submission. P106-R4 is a separate group with three of four complete in 295.221 seconds summed across all four attempts. Its durations include the failed arm.

The judge received a shuffled set of seven distinct packets with fresh message histories, without arm labels or author transcripts. Identical packets shared a result. [Four packets](blind-study/assessments.json) had the required grades and reasons, covering five delivered branches. Three returned bare grades with no reasons. [Validation](blind-study/validation.json) excludes those receipts. F, P and U mean fully addressed, partially addressed and unresolved. A dash means no valid graded result. Neither preservation of the 14 required items nor the aggregate timing test can be established. For P106-R4, one file control achieved four full grades while the API bundle had one full and three unresolved. This supplementary set is reported separately from the primary acceptance rule.

| Case | Arm | Native result | Elapsed s | Calls | Rejected | Input tokens | Output tokens | F / P / U |
|---|---|---|---:|---:|---:|---:|---:|---|
| p070-r14 | files-1 | complete | 122.234 | 2 | 0 | 35496 | 4854 | 2 / 0 / 0 |
| p070-r14 | api | complete | 124.005 | 3 | 1 | 56651 | 6496 | — |
| p070-r14 | files-2 | complete | 69.372 | 2 | 0 | 35295 | 3722 | 2 / 0 / 0 |
| p070-r14 | regenerate | complete | 199.029 | 5 | 1 | 92387 | 11213 | — |
| p070-r4 | api | failed | 358.787 | 5 | 4 | 145949 | 17921 | — |
| p070-r4 | regenerate | failed | 325.686 | 5 | 4 | 149003 | 17640 | — |
| p070-r4 | files-1 | failed | 479.767 | 5 | 4 | 156005 | 24693 | — |
| p070-r4 | files-2 | failed | 393.367 | 5 | 4 | 142409 | 15561 | — |
| p106-r5 | regenerate | failed | 184.372 | 5 | 4 | 104339 | 6827 | — |
| p106-r5 | files-2 | complete | 104.024 | 3 | 2 | 65608 | 5932 | — |
| p106-r5 | api | complete | 101.711 | 3 | 2 | 65608 | 5932 | — |
| p106-r5 | files-1 | complete | 102.567 | 3 | 2 | 65608 | 5932 | — |
| p106-r4 | files-2 | complete | 124.611 | 2 | 0 | 37891 | 5367 | 4 / 0 / 0 |
| p106-r4 | files-1 | complete | 48.370 | 3 | 1 | 59890 | 2615 | 1 / 0 / 3 |
| p106-r4 | regenerate | failed | 76.065 | 5 | 2 | 97781 | 4192 | — |
| p106-r4 | api | complete | 46.174 | 3 | 1 | 59890 | 2615 | 1 / 0 / 3 |

## Operational boundary

The [aggregate census](census.json) contains only counts and timestamps. It covers the runs visible to the current control plane. No run was mutated. An omitted transport in a frozen workflow selects the historical file contract. The production database, its access policy and the resource trials in the separate P115 checkout were left untouched. P115 owns qualification of the PostgreSQL placement and its costs on the target host. These SQLite results cannot certify that placement.

The [checksum inventory](SHA256SUMS) covers files under this evidence directory except the inventory itself. Run `shasum -c SHA256SUMS` here to check the retained files. Raw author texts and private daemon databases remain outside the repository. Archive replay requires the registered inputs. Checksums of retained summaries alone cannot reconstruct a model response or establish lossless capture on an unobserved route.
