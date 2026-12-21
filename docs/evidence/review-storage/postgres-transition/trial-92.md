# Trial 92 · PostgreSQL v5 · HOLD

On 21 December 2026 the standard gate
exited 1 in 3,730.300 s
against the 18,000 s deadline. The isolated receipt
records passing behavior, installation, normalization, recovery and load.
The terminal decision has one
blocking reason, `execution_trace_incomplete`. Production eligibility
is false. The operating store and authorization remain unchanged.

| Binding | SHA-256 or ID |
| --- | --- |
| Registration | `021ce0b396cc481ea567a291d7b74f58` |
| Source tree | `9a5a372958fad8c3b9bc7309abcb60b88fa895198982a813560da080ec34e2c1` |
| Signed daemon | `04b9aa987a9554f8a9da506ff5771e0251fd728ff654411a2dd5e547fd94c11f` |
| [Declaration](../../rollout-contract/review-storage/rollout-contract.json) | `d85e2e5b85fcb3f6dd9c3d78e175aa638bf23f421275edd9fae23583637f471d` |
| [PostgreSQL reference](postgresql-reference-v1.json) | `dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267` |
| Receipt | `c4ed6da7106768ca76dddc42c336cb85b7265c0151e8974556da2822721e285f` |

## Publication, commands and ownership

All 20 windows ran on
distinct disposable PostgreSQL servers. The ten windows at ten runs
preceded the ten at one run. Each used the registered seed, 20 waves,
20 approvals, 20 retries and a 25 ms effect poll interval.
Owner verification
confirmed 4,400 publications and 4,400 direct settlements. All 800
commands had exactly one corresponding effect. The matrix replay
found no regressions, missing measurements or runtime failures.

Values are p95 / p99 in ms at ranks 190 and 198 of 200 per command and
profile. All eight required effect comparisons passed. All eight diagnostic
response comparisons also fell within the preregistered limits. The
numerical readback includes raw precision and the
per-request time until both response and effect.

| Runs | Command | Response | Response comparison | Effect | Effect limit |
| ---: | --- | ---: | ---: | ---: | ---: |
| 10 | approve | 200.681 / 261.266 | 325.402 / 395.737 | 547.579 / 623.681 | 754.364 / 1,052.107 |
| 10 | retry | 204.356 / 260.704 | 316.216 / 571.855 | 353.646 / 411.805 | 533.786 / 753.097 |
| 1 | approve | 46.221 / 55.574 | 115.747 / 139.040 | 159.268 / 167.963 | 244.455 / 302.319 |
| 1 | retry | 47.357 / 56.478 | 79.719 / 168.977 | 113.133 / 123.734 | 178.698 / 235.758 |

### Worst per-window p95 in ms

| Runs | Retry reply | Approve reply | runs.list | Queue | Lock | Global lock | Fresh publication |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 272.178 | 261.266 | 394.111 | 119 | 66 | 26 | 434 |
| 1 | 50.269 | 51.202 | 132.240 | 5 | 21 | 13 | 164 |

Every command response p95 stayed below 2,000 ms and every list,
queue and lock p95 below 500 ms. Two ten-run windows reached the
350 ms list warning and three reached the 100 ms queue warning. All
1,503 global writer health samples were collected. Peak retained WAL
was 89,513,664 and 26,156,224 bytes respectively against the
134,217,728 byte limit. The servers wrote 845,754,573 and 200,409,927
WAL bytes across the respective profiles.

At ten runs the publication p95 values in order were
417, 414, 434, 380, 383, 408, 381, 422, 393 and 411 ms. Each was strictly
below 439 ms. The worst window had 5 ms of margin. The pooled p95 of
403 ms is diagnostic. The change after trial 91
moved run-scoped staging ahead of global allocation while keeping one
commit and rechecking the lease, payload and attempt. The contention
tests independently demonstrate
concurrent staging, rollback and refusal after a lost commit reply.

### Where time was spent

Selected stage p95 values in ms come from the request-correlated
intervals. Each stage has its own distribution. The full breakdown
includes request preflight, RPC decoding, tool policy, journal checks,
progress permit, transaction before ordering and commit return.

| Runs | Command | Inbound | Handler | Bearer | Preparation | Scheduler | Order wait | Transaction after order | COMMIT | Reply preparation | Outbound |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | approve | 2.317 | 0.125 | 0.115 | 18.159 | 70.560 | 0.010 | 47.320 | 16.417 | 1.412 | 0.900 |
| 10 | retry | 1.676 | 0.116 | 0.091 | 22.768 | 66.884 | 0.012 | 38.953 | 16.178 | 1.620 | 1.331 |
| 1 | approve | 1.268 | 0.086 | 0.057 | 9.030 | 0.002 | 0.009 | 12.704 | 4.806 | 0.936 | 0.606 |
| 1 | retry | 1.932 | 0.077 | 0.055 | 9.161 | 0.004 | 0.008 | 9.518 | 4.503 | 0.896 | 0.572 |

The ten-run profile retained 713 list requests. Of those, 626 started
after the last command effect and 645 overlapped publication. Two requests
reached 500 ms, both during publication and one after the last effect.
The p95 values for waiting on projection, reading it, applying policy,
preparing the list, preparing the reply and transmitting the reply
were 2.638, 17.165, 298.490, 1.574, 10.899 and 4.817 ms respectively.
The one-run profile retained all 790 reads, with no request at 500 ms.

### When all eight AdvanceRun workers were occupied

AdvanceRun replay matched all five ownership events
per claim, including setup and drain. The reader keeps
daemon lifetimes separate. A slot is occupied between claim return and
attempt settlement. The command interval starts at client send and ends
at the later of reply and observed effect. Concurrent command intervals
are counted once.

| Runs | Claims | Full occupancy, ms | Command union, ms | Overlap, ms |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 7,410 | 727.978 | 47,760.865 | 24.867 |
| 1 | 1,470 | 541.119 | 38,503.943 | 0 |

Only 10-8-P had
overlap. The 198.936 worker-ms during that interval comprised 74.601
after agent invocation, 74.601 from committed workflow transitions and
24.867 each from approval and retry. Processing accounted for 130.523
worker-ms, settlement for 56.115, dispatch for 11.828 and child drain for
0.470. Most full occupancy across the entire profile involved work from
`work_queue.enqueue` outside command intervals. The observed overlap
cannot explain the profile-wide command latency. This diagnostic uses
daemon records. It cannot certify operating-system trace coverage.

## Recovery, installation and access

The managed dependency graph
contains no executable SQLite dependency. A second source copy built
the daemon using locked offline managed Cargo without historical SQL,
databases, comparators or previous gate directories. Its source fingerprint
matched the registration. The archive-free method
also describes the prior build that exposed the historic SQL dependency.

The receipt counts 870 passing Rust executions in 123 groups. The
normalization record
binds the PostgreSQL list, lifecycle, assignment references and storage
tests. The execution isolation receipt
covers 97 checks in ten groups. The credential boundary
verified the signed daemon, TLS, SCRAM and provider denial of both
Keychain and PostgreSQL access. The temporary credential proof carries
no authority to enable production.

Installation passed
13 checks in 15 launches of the signed daemon with the packaged PostgreSQL
18.7 component in an isolated home and Keychain. The load servers used the
registered PostgreSQL 17 image. Tests included simultaneous starts, a
foreign listener, a damaged binding, insufficient disk space, interrupted
setup and upgrade, missing storage and a damaged backup. An independently
verified physical copy restored the database, objects and execution
archive. The original API write, read and repeated command agreed on the
same durable state.

This exercise used packaged mode and a clean process environment.
It simulated restart after reboot. It did not install a system LaunchAgent
or reboot macOS. The upgrade changed the application version with the
same daemon CodeDirectory hash. A different daemon identity requires
trusted rebinding. Major-version conversion and automatic replacement
of live data remain unverified.

All 60 recorded daemon stops had no blocking runtime entries. Each
window shutdown
interrupted active work. All 200 ten-run items and 20 one-run items
resumed with a new attempt and a matching receipt. The checks counted
7,260 advances including 330 new advances. No lost work, duplicate
effect or unresolved outcome was recorded.

Cold recovery
to an empty target took 4.470 s. Repair of 18 missing candidates took
4.312 s. Offline and pending AdvanceRun recovery
took 15.343 s and 5.525 s against the 120 s recovery limit.
The backup check
measured a 234.499 ms pause and a 60 ms archive loss interval against
limits of 60 s each. Both the previous verified backup and revocation
after the backup survived recovery.

## Search measurements for P119

The fixed corpus
retained 12/12 top-three matches and 12/12 verified citations in each
language. There were no lost mandatory IDs, Cyrillic losses or source
authorization leaks. Search admission is separate. Values below are
diagnostic p95 / p99 in ms, using all observations from the
numerical readback.

| Runs | Search | Samples | Mandatory list | Samples | Projection lag | Outputs |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 741.268 / 895.214 | 912 | 185.179 / 250.443 | 703 | 13,199 / 17,000 | 4,000 |
| 1 | 257.735 / 288.918 | 830 | 54.045 / 74.452 | 780 | 844 / 1,335 | 400 |

## Why the gate failed

Independent replay reproduced the
execution decision.
The 28 product recordings contain 15,801,198 records, 49,614 process
lifetimes, 19,921 descendants and 4,844 independently witnessed peer PIDs.
There were 1,372 missing sequence numbers in range, 195 while a tracked
process was live. A start, exec or exit was missing in 23 scopes. Three
packaged scopes recorded unclassified database filenames. All 28 lacked
an authenticated independent stream of calls including memory-only and
pre-VFS attempts. No prohibited attempt was seen in the retained records.
The replay keeps `execution_trace_incomplete` independent of
`sqlite_execution_dependency`. It cannot establish complete absence.

The denial control
used inert entry points without loading SQLite. All five file probes
were seen. The API probes were not independently observed.
Loss testing removed one open from a copy of the
actual 1-1-P observation in memory. The missing count rose from 51 to
52. Omitting a witnessed ACP child also produced `missing_acp_child`
and `acp_image_mismatch`. The unmodified baseline was already incomplete.
A positive complete recording of the signed process tree is still required.

From last event to collection close the ten-run recordings took
34.600 s in total, including 34.546 s of drain time. Verification took
another 0.871 s. At one run the corresponding sums were 2.461, 2.432
and 0.750 s. The recorder overlaps later work. These are elapsed intervals
per recording summed over a profile.

## Replay on the registered source and host

These commands read the retained evidence. They start no workload and do
not alter the reference or grant admission. The full replay
checks the retained source fingerprint and verifies refusal of the
isolated receipt. The numeric reader, the phase
reader and loss control
can be compared byte for byte with the retained results.

```sh
set -e -o pipefail
evidence=docs/evidence/review-storage
facts="$evidence/postgres-transition"
trial="$evidence/postgres-advance/gate-92"
receipt=c4ed6da7106768ca76dddc42c336cb85b7265c0151e8974556da2822721e285f
python3 -B "$facts/replay_trial_v5.py" "$trial" "$receipt" | cmp - "$facts/replay-92.json"
python3 -B "$facts/readback_v5.py" "$trial" "$facts/postgresql-reference-v1.json" | cmp - "$facts/numeric-92.json"
python3 -B "$facts/publication_phases_v5.py" "$trial" | cmp - "$facts/phases-92.json"
python3 -B "$facts/trace_loss_v5.py" "$trial" "$receipt" | cmp - "$facts/trace-loss-92.json"
python3 -B "$facts/advance_v5.py" "$trial" | cmp - "$facts/advance-92.json"
```
