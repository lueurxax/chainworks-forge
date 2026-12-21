# Trial 94 · PostgreSQL v6 · HOLD

On 21 December 2026 the standard gate
exited 1 after 4,025.605 seconds.
The isolated receipt records
passing behavior, installation, normalization and recovery. The terminal
failure was
`placement_metric_regression`. Six fresh-publication p95 values exceeded
the strict limit. [Replay](replay-94.json) independently reproduced the
decision before the source changed. Production eligibility stayed false.

| Binding | ID or SHA-256 |
| --- | --- |
| Registration | `b5ca84558a7d4fb687cfe70cf941baca` |
| Source tree | `58a34b9eff50ef7d207ffe45502541b5f986d6fdba05f29ed88f16e4d2da86cd` |
| Signed daemon | `1b47060f4c352242d3d4b3ff30fe0d457b0a0ede314f744f166953dde4b30e3a` |
| [Declaration](../../rollout-contract/review-storage/rollout-contract.json) | `9f6665c255ae849311a583b929cdc9fe819bd23a07dff34a080a72b6a0bf3adb` |
| [Frozen PostgreSQL reference](postgresql-reference-v1.json) | `dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267` |
| Receipt | `e9c4c7d51b631da408a17eb167d7ac6646fbf0ed487b11ea0d34627320a8fccc` |

## Measurements

The [independent readback](numeric-94.json) links 800 commands to 800
effects, 4,400 publications and all 220 resumed receipts. Each row has
200 values for each interval. Quantiles are the 190th and 198th sorted
values in milliseconds. All eight required effect comparisons passed.
Four relative response comparisons exceeded their diagnostic limits.

| Runs | Command | Response p95 / p99 | Effect p95 / p99 | Effect limits |
| ---: | --- | ---: | ---: | ---: |
| 10 | approve | 341.859 / 510.852 | 679.807 / 976.388 | 754.364 / 1,052.107 |
| 10 | retry | 318.712 / 512.240 | 502.628 / 628.948 | 533.786 / 753.097 |
| 1 | approve | 70.313 / 149.578 | 231.358 / 301.953 | 244.455 / 302.319 |
| 1 | retry | 71.891 / 89.900 | 159.195 / 204.099 | 178.698 / 235.758 |

Worst per-window p95 in milliseconds and WAL bytes by profile follow.

| Runs | Retry | Approve | runs.list | Queue | Lock | Global lock | Fresh | WAL peak | WAL written |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 549.292 | 647.660 | 495.499 | 441 | 92 | 30 | 553 | 89,773,296 | 876,445,282 |
| 1 | 86.410 | 127.886 | 166.010 | 5 | 40 | 13 | 219 | 26,157,576 | 207,299,347 |

The ten-run [publication p95 values](phases-94.json) were 467, 411, 448,
434, 397, 448, 460, 431, 524 and 553 ms. Windows 1, 3, 6, 7, 9 and 10
missed the strict 439 ms limit. The pooled p95 from the ACP reply through
acceptance was 313.821 ms. Nine of 667 list requests took at least 500 ms.
All nine overlapped publication and seven began after the last effect.
The [AdvanceRun reconstruction](advance-94.json) found 700.518 ms at
eight occupied slots, with 65.318 ms of command overlap across the
ten-run profile. At one run overlap was zero.

## Recovery, search and execution

All 872 Rust test executions passed. Both P113 history controls
passed after [trial 93](trial-93.md). The managed installation
covered 13 checks and 15 launches. Reboot simulation and same-daemon
upgrade leave the [machine and identity changes](../../../proposals/119-postgresql-execution-admission.md#перезагрузка-macos-и-смена-подписи-daemon)
open. Operator recovery
repaired 18 candidates in 4.407 seconds. The outage and pending-work drills
took 15.472 and 5.145 seconds against 120 seconds each. Archive recovery
preserved revocation and the prior verified backup. RU/EN checks
retained all top-three hits and citations. Search p95 was 807.98 ms
at ten runs and 298.10 ms at one. Search speed belongs to P119.

The execution check
reported zero observed attempts and no proof errors. There were 1,374
missing sequence numbers across 15,964,047 recorded events in product
scopes. Coverage of library calls was incomplete. Under v6 this is
`execution_trace_incomplete` in diagnostics. It does not certify that
every possible call has been excluded. The isolated receipt was refused
for production.

## Follow-up

A regression test injected one extra
body in an AFTER trigger. The old reader verified every expected row but
ignored the extra one. The [physical writer](../../../../control-plane/crates/db/src/review_storage/publication/rows.rs)
now batches inserts and uses a separate database read to verify the exact
manifest, body set, decision fragments, metadata and bytes. A mismatch
rolls back the physical write. The durable reservation survives for retry.
The test also covers re-delivery without a second public generation.
Five tests passed, including a 501-output batch and cancellation during
server COMMIT. The separate reservation, physical commit, preparation
and authorization boundaries remain in place.

The ten-run windows recorded 13,381,467 events. From trial 95, the
[fixed window subscription](../../../reference/review-storage.md#postgresql-qualification-under-v6)
omits five high-volume event types from timing. The registered observer
records that limitation. Installation, outage, operator and control
retain the wider subscription. A change in latency between these trials
includes the changed instrumentation and host load.
