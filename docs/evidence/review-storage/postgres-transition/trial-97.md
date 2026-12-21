# Trial 97 · PostgreSQL v6 · HOLD

This post-merge check ran on the integration at `697216432` with local
compatibility fixes. It used the standard isolated review-storage gate
on 21 December 2026. The gate exited 1 after 2,026.961 seconds.
Across 123 PostgreSQL groups, 858 test executions passed and 12 failed.
Four HTTP tests were missing from the test binary. The gate detected
the missing group by its exact execution count.

| Check | Observation |
| --- | --- |
| Approval and replay | Both selections included fixtures using obsolete trigger syntax. |
| Checkpoint and native continuation | Run guards waited for a connection while the test held every ordinary reader. An advance recorded a pool timeout. |
| Operator readback | The assertion tried to open retired P083 migration files. |
| Run advancement | An optional run ID comparison used invalid SQL. |
| Admission | Cancellation of the public wrapper did not finish within the deadline. |
| Human files | The GraphQL test module was present on disk but absent from the module tree. |

Installation, normalization, outage recovery and load were not run.
There is no candidate binary hash or measured window for this trial.
The isolated receipt cannot open production admission.

| Binding | SHA-256 |
| --- | --- |
| Source tree | `f29cb7966de81fcae1831d6819502851a60b249d63d5b67b04be6a04f3a719e9` |
| Declaration | `9f6665c255ae849311a583b929cdc9fe819bd23a07dff34a080a72b6a0bf3adb` |
| Failure list | `b48ef3aaf16bcea533d1ad713fff4138f43c6336cc978c0140ffc11b798c5ee7` |
| Receipt | `b96971729457f99ad1098dc50521f8b05fdb3855d3bfba6011d11be189d08e03` |
