# Trial 93 · PostgreSQL v6 · HOLD

The gate stopped after
1,508.985 seconds. The
receipt has no signed binary,
installation, normalization, workload or recovery result. Of the 871 Rust
test executions, 870 passed. Preflight,
activation and normative
cases passed. The sole
failing group
measured work during P113 history reads.

## Why the history test failed

The list control
returned the same authorized content and 1,027 sources on three restored
stores. With 1,000 unrelated versions, scans and tuples for the human file
list rose from 37,163 to 247,148. The order of the measurements made no
difference. SQL statement counts alone would have missed it.

Isolated reproductions separate two effects. Refreshing
planner statistics on just the largest store changed repeated lookups into
sequential scans of the stage and agent records in `publication_guards`.
The original trial did not log its query plans. With fresh statistics in
all three databases, the accepted list also read one extra tuple and the
human list five extra tuples for every unrelated version. Counting prior
versions visited unrelated rows. Even an ordered query with a fixed limit
could choose a scan and sort.

## Changes after the hold

The [receipt validation](../../../../control-plane/crates/db/src/repos/review_source_access/system_delivery.rs)
now derives the required prefix from the number of edges in the same SQL
statement. Two siblings suffice to reject a non-exclusive receipt.
[The transactional reader](../../../../control-plane/crates/db/src/repos/review_source_access/local_generation.rs)
fetches up to 128 consecutive names from one generation, bounded by 32 KiB
of names for speculative reads. It only reuses immutable system output
metadata within the same authorization walk. It still checks each hash and
every transitive permission in order. A new authorization reads the current
policy again.

The [cost test](../../../../control-plane/crates/db/tests/source_history_work.rs)
refreshes planner statistics on each isolated store before its idle control.
It retains the original zero-growth requirement on all tables combined and
checks the version and guard counters separately. It also checks a forged
hash at the end of one batch and a denied source in the next. Denial hides
the integrity error and removes the file from the list.

| Focused run after the fix | Queries | Reads with 0 unrelated versions | 100 | 1,000 |
|---|---:|---:|---:|---:|
| Human files | 52 | 23,682 | 23,682 | 23,682 |
| Accepted items | 18 | 7,021 | 7,021 | 7,021 |

Both measurement orders matched. The focused run used disposable PostgreSQL
stores. Trial 93 remains a failed registration.
