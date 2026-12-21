# Trial 95 · PostgreSQL v6 · HOLD

The gate stopped after
1,485.051 seconds.
The receipt binds source
`bdb6261b3529289deaae5dda415a9626be34242d950b5ee3c2e3c390552a119c`.
Its SHA-256 is `0ab37cf4f228f64ee10a64bc5ae31c5a0ef1d9c105af3abc556b15454bac7dda`.
Of 873 Rust test executions 872 passed, including the new physical
readback cases.
The storage group had one failure.
There is no signed load candidate, installation, recovery, normalization
or window measurement for this trial. Production eligibility stayed false.

## Candidate work

The fresh preparation test measured PostgreSQL scans and tuples across
all public tables. At 1,000 unrelated versions it exceeded twice the
empty-store total, 1,770. The physical manifest, output and decision
tables had identical counts across the three tiers.

| Versions | All scans and tuples | publication_candidates | Physical manifest / outputs / decisions |
| ---: | ---: | ---: | ---: |
| 0 | 885 | 5 | 5 / 3 / 1 |
| 300 | 853 | 5 | 5 / 3 / 1 |
| 1,000 | 1,905 | 1,005 | 5 / 3 / 1 |

The original trial recorded counters, without plans. A separate
controlled reproduction ran the actual
lease and preparation SQL under EXPLAIN ANALYZE. It used the gate's
disposable PostgreSQL schema. Each case created 171 stores, put 0, 4,
50, 300 or 1,300 prior candidates through reservation and acceptance
in a second store, and created 1,000 accepted keys followed by one
live key in a new store. Each case rolled back. The candidate table was
analyzed before the new store was populated, after its 1,000 keys were
accepted, or left without an explicit statistics refresh.

With the pre-population statistics and at least 50 previous candidates,
both original statements used only the store prefix of the idempotency
index. Each filtered out 1,000 rows. In all 15 cases after the
[query change](../../../../control-plane/crates/db/src/review_storage/candidates/postgres.rs),
both statements used `publication_active_lease`, returned one row and
discarded zero. The same candidate selection applies to renewal.
The store and run are still checked on every active lookup. The accepted
replay branch keeps both primary key fields. No planner settings changed.

## Follow-up

The [gate test](../../../../control-plane/crates/db/tests/review_storage/prefetch_cost.rs)
still counts all scans and tuples with the same ceiling. It also checks
the candidate table independently. A [second-store control](../../../../control-plane/crates/db/src/review_storage/candidates/postgres_tests.rs)
creates a valid lease on an identical private candidate in another
namespace. The expired owner cannot publish, renew or mark it prepared.

The focused run passed four candidate cases, the cost test and five
physical ownership cases. In a separate fresh cluster all 23 storage tests
passed. Total reads were 215, 198 and 190. Candidate reads were five at
each tier in both runs. These are isolated regressions. The registered
result above stays HOLD.
