# Trial 99 · PostgreSQL v6 · PASS

On 21 December 2026 the standard review-storage gate ran on commit `31b8f9e9ac2e745118c6cb8910144a0845a11151`
for 3,693.700 seconds against the 18,000 s limit. The registered candidate passed the isolated v6 gate and the independent replay.
The activation verifier rejected the isolated receipt. Production admission remains closed.

| Binding | ID or SHA-256 |
| --- | --- |
| Registration | `fb2ce0d37ebb49b4a13345241f1aae2e` |
| Sources | `5956e486961f907c5360f1bd9f00dc339633cdba1186141e06b3c3ae8684faa7` |
| Signed daemon | `6b2c71d7e1324ff4a0314c6c800afd46d81d24ee299cca2b3d545f2dfe5c75d2` |
| Peer | `b4b13df3bf37309f1dc0dfe4346c83bd213dfe7e79fb6206f674688d67cb3bc7` |
| Declaration | `9f6665c255ae849311a583b929cdc9fe819bd23a07dff34a080a72b6a0bf3adb` |
| Frozen reference | `dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267` |
| Receipt | `e472f1e116017ba0fd01f257fddb91015ca7a0d92ba23c9b034c4ed47b1d3424` |

## Load and command reconciliation

[Replay](replay-99.json) checked all 20 new windows in registration order.
The [numeric report](numeric-99.json) accounts for 4,400 publications and 800 command results.
Each row contains 200 observations. The comparisons use unrounded durations in milliseconds.

| Runs | Command | Response p95 | Response p99 | Effect p95 / limit | Effect p99 / limit |
| ---: | --- | ---: | ---: | ---: | ---: |
| 10 | retry | 214.958 | 304.356 | 435.993 / 533.786 | 497.183 / 753.097 |
| 10 | approve | 214.520 | 266.546 | 630.048 / 754.364 | 713.374 / 1052.107 |
| 1 | retry | 48.025 | 55.441 | 113.989 / 178.698 | 121.223 / 235.758 |
| 1 | approve | 51.398 | 56.967 | 164.861 / 244.455 | 184.415 / 302.319 |

All eight effect comparisons and all eight diagnostic response comparisons
were within their respective limits. Every window met its absolute limits.

| Runs | Retry p95 | Approve p95 | List p95 | Queue p95 | Lock p95 | Fresh publication p95 | Peak WAL bytes | WAL bytes written |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 266.996 | 260.753 | 407.099 | 120.000 | 82.000 | 415.000 | 90,305,000 | 866,644,809 |
| 1 | 51.913 | 55.787 | 130.143 | 3.000 | 23.000 | 171.000 | 26,404,144 | 200,067,811 |

The second table gives the largest window p95 in milliseconds, the largest WAL peak and total WAL written.
The strict per-window limits were 2,000 ms for each command response, 500 ms for the list, queue and lock, and 439 ms for publication at ten runs.
[Publication phases](phases-99.json) and [list intervals](list-99.json) retain the separate timing boundaries.

## Worker occupancy and restart

With concurrency 10, 7,410 AdvanceRun claims reached a peak of 8 occupied slots. All eight were occupied for 702.860 ms, including 10.461 ms during commands.
With concurrency 1, 1,470 AdvanceRun claims reached a peak of 8 occupied slots. All eight were occupied for 561.079 ms, including 0.000 ms during commands.

The [worker timeline](advance-99.json) counts overlapping commands once.
The shutdown exercises interrupted 220 in-flight attempts. All 220 resumed receipts reconciled after restart.
The gate checked the original work, attempts and effects for loss, duplicates and unresolved outcomes.

## Installation, recovery and access

The [verification summary](checks-99.json) records 874 PostgreSQL tests, 97 isolation tests, a signed source check and 13 installation checks over 15 launches.
Installation used a clean test profile. The reboot simulation and same-daemon upgrade leave the physical reboot and replacement signature checks to [P119](../../../proposals/119-postgresql-execution-admission.md).

Public restore into an empty target took 4.518 s.
Offline recovery took 15.365 s and recovery of pending AdvanceRun took 5.275 s.
Backup paused writes for 224.284 ms. The archive loss interval was 57 ms.
Recovery preserved the previous verified backup and the access revocation.

The RU and EN checks each returned all 12 top-three hits with 12 verified citations. No source authorization leaks, mandatory ID losses or Cyrillic losses were recorded. Search performance and production admission remain separate decisions.

The observer recorded zero forbidden product attempts. The replay reported
668 missing events in range, including 182 while live. Three product scopes
had unclassified database files. The [coverage report](replay-99.json)
lists the affected scopes and diagnostic gaps.

Raw recordings and the retained signed executable stay on the test host. The summary contains only measurements, outcomes and hashes.

## Findings

The list path now resolves scoped continuation links for a page in one
owner snapshot. At ten runs, reply preparation p95 stayed between
19.8 and 30.0 ms across windows. Trial 98 recorded 270.0 to 443.5 ms.
The continuation lookup itself took 13.014 ms at p95 across 686 requests.
Two responses reached 500 ms during publication. Neither occurred after
the last command effect. Each window passed its p95 requirement.

All eight AdvanceRun slots overlapped a command for 10.461 ms across
the ten high-concurrency windows. The worker trace attributes 52.963
worker-ms to processing, 29.706 to settlement and 1.019 to dispatch
and child draining in those intervals. The aggregate publication p95
was 392 ms for 4,000 high-concurrency acceptances. The per-window
maximum was 415 ms.

The replay checks the exact observer subscription for the timed windows
and the full subscription for controls. The signed executable and dependency
checks passed. The observer missed events and did not verify coverage of
in-memory calls or failures before VFS. Under v6 these gaps are diagnostic.
A detected SQLite dependency remains blocking.

## Implementation closeout

**Implemented/Ready** applies to the isolated implementation. Production
admission remains on hold. [Storage ownership, installation and recovery](../../../reference/review-storage.md)
are maintained in the reference. The proposal and its review records
remain in the history of the candidate commit above.

After updating the documentation, a second replay reproduced the same
numeric report, three timing reports and replay decision byte for byte.
The 14 original report hashes in the [verification summary](checks-99.json)
were checked against the retained files. The source fingerprint matched
the registered candidate. The execution isolation build inputs were unchanged.

The rollout declaration lint passed. The repository link checker found five
pre-existing broken links, three to the missing human approval proposal
and two to local files. No new links failed. The strict documentation
sweep flagged 26 historical mentions in 16 unchanged evidence files,
review records and plans. All active proposal and reference links to the
retired documents were removed or redirected.
