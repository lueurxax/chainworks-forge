# Trial 98 · PostgreSQL v6 · HOLD

Commit `8f1ae76f8` ran the isolated gate on 21 December 2026 in 3,700.394 s.
The process exited 1. The original receipt records passing behavior, installation,
normalization and recovery. Load failed. Production eligibility is false.

| Binding | SHA-256 or identifier |
| --- | --- |
| Registration | `bf0a308a6ec44c7883b9a5642132096c` |
| Source | `6fdcdc06d638bc208f0fdefb1faddd46f4f8fd9a34c83c01e271c444efc42ff8` |
| Binary | `b7df5df3eb58970fbea5bba584c2d0ed1794ecad075943e239fdd83ab270796b` |
| Receipt | `a934f72f07ce0dfb38c8ee1a0416ae05814090af7632e15422a83184f4f3ccee` |
| Ownership | `57a16715bf5dbc7f4150dd824456af4f35f2d2ddb2aef1ccbb44ceaefa124229` |

The gate recorded 874 passing test executions in 123 PostgreSQL groups.
Search returned 12/12 for each language with authorized citations.
Command replay after loss of PostgreSQL took 15.55 s and recovery of a pending
advance took 5.16 s against 120 s. Ownership readback verified all 4,400
publications and their direct settlements across 20 windows.

The matrix verifier applied the control subscription to timed windows.
It rejected the first recorded subscription after all windows had finished.
There is no official comparison. Final verification reports
`native_behavioral_proof_missing` because load, matrix replay and the final
identity stream were unverified. OS tracing was incomplete.

## Diagnostic reconstruction

A separate read-only replay used the exact subscription registered for each
scope, preserved the original receipt and verified all 20 recorded windows.
It still found these failures.

* At ten runs, list p95 reached 500 ms or more in windows 2, 5, 6, 8, 9 and 10
  (maximum 747.3 ms). Reply preparation alone reached p95 443.5 ms.
  Each result row incurred a separate authenticated continuation lookup.
* Publication p95 in windows 8, 9 and 10 was 484, 528 and 525 ms.
  Each must be below 439 ms.
* At one run, all four effect comparisons exceeded the frozen limits.
  The table reports 200 observations per command per profile in ms.

| Runs | Command | Response p95 / p99 | Effect p95 / p99 | Effect limits p95 / p99 |
| ---: | --- | ---: | ---: | ---: |
| 10 | retry | 202.9 / 239.2 | 359.7 / 429.1 | 533.8 / 753.1 |
| 10 | approve | 175.0 / 234.9 | 552.3 / 632.1 | 754.4 / 1052.1 |
| 1 | retry | 83.9 / 145.5 | 189.2 / 250.9 | 178.7 / 235.8 |
| 1 | approve | 87.7 / 199.1 | 296.9 / 415.0 | 244.5 / 302.3 |

Maximum per-window writer queue and lock p95 were 100 and 76 ms.
WAL peaked at 90,960,976 bytes with maximum growth of 74,252,880 bytes
and maximum PostgreSQL WAL delta of 88,309,738 bytes.
The shutdown checks reconciled 220 interrupted advances with 220 resumed
receipts. All windows remain in the diagnostic calculation.
