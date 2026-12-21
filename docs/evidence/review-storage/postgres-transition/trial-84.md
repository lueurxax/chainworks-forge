# Trial 84 · HOLD · 20 December 2026

The isolated gate exited 1 after
9,167.348 seconds.
The v4 receipt records behavior
and recovery as passed, load as failed, and production eligibility as false.
The registration binds source
`a6bac7b8272b3915151c8b860a1dd583c8293bd3066c8378c55d834641b94df4`
and signed binary
`284382c22cf9843d7548cc95c094c0f865673c6aca6b2892b193b3ede032117f`.
The behavior counters sum to 397 historical and 862 PostgreSQL test executions,
apart from the dedicated seed and preparatory steps.

## Recorded limits

Recovery recorded
a 64 ms archive gap, a 256.691 ms backup pause and 207.590 ms for the
restore with the archive. The independent outage exercise restored into
an empty store in 5.137 s, repaired in 4.359 s and resumed pending work
in 5.412 s after 15.313 s offline. The six crash cuts
were checked separately.

The window census found 48 complete windows on distinct
servers. Twelve A/B windows finished and 36 S/S windows finished. Logs
include 5 and 96 blocking lines, respectively, including the incomplete
window. The failed control reached 15 approval and
17 retry journals out of 20 each. Five approval targets stayed waiting
and three retry targets stayed blocked. Seven outcomes were reported
unknown and four requests timed out during admission. The log does not
identify a unique failed request for each missing effect. The collector
exceeded 240 seconds in 1-9-L. Ownership reconciliation of the incomplete
set failed. There was no calibration freeze or S/P result.

The 20 completed ten-run S/S recordings contained 32,209,000 events.
Last event to delivery took 340.62 seconds in total. Verification after
writing took 1.94 seconds. The execution boundary
still lacks complete process sequences and independent API observation.
In the loss controls deleting a real open increased
missing events from 31 to 32. Omitting a real peer added a missing-child
finding. Neither original stream was complete.

## Extra PostgreSQL diagnostics

The diagnostic replay checks the same signed executable
and a separately generated seed from the same fixture. These windows were
outside the registration. The ten-run window failed after measurement,
without a final owner snapshot. The table shows observed milliseconds.

| Runs | Command | Response p95 / p99 | Effect p95 / p99 |
|---:|---|---:|---:|
| 10 | retry | 1149.328 / 1202.204 | 1341.893 / 1422.070 |
| 10 | approve | 1081.832 / 1172.998 | 1381.556 / 1466.158 |
| 1 | retry | 156.246 / 185.253 | 319.661 / 330.079 |
| 1 | approve | 167.155 / 184.147 | 559.716 / 598.073 |

| Runs | List p95 | Queue p95 | Lock p95 | WAL peak / growth in bytes | Resumed receipts | Advances |
|---:|---:|---:|---:|---:|---:|---:|
| 10 | 362.669 | **1009** | 176 | 92875128 / 76497744 | 19/20 | 679 |
| 1 | 316.493 | 38 | 41 | 32463984 / 18066368 | 2/2 | 68 |

The failed restart
retained 400 publications and found one lost item and two unresolved
outcomes on one blocked run. No duplicate was observed. For
`p058-invoke:d70af445-2896-4859-819f-e5856ab7c407:1` the resumed agent
completed on attempt 2. A terminal sweep required a publication after
the agent commit and before the worker recorded completion. The frozen
task explicitly produced no outputs. The one-run restart
retained 40 publications with no reconciliation findings. An earlier
ten-run preparation failed server readiness before launch.

The regression reproduced the scope error by
sweeping between those operations. The executor now commits the empty
discovery, current attempt, receipt and continuation together after
checking its active claim and pinned generation. Thirteen isolated
checks passed including stale attempts, changed
generation, duplicate delivery, and rejection of missing publication
evidence for a nonempty task. The change postdates this receipt. Live
restart and latency must be measured again on the next candidate.
