# PostgreSQL execution and recovery

**21 December 2026 · HOLD.** Forge runs commands, approvals, sessions, work
dispatch, progress, publication and recovery on PostgreSQL. The integration
with main includes carry-forward fencing and Xcode authority recovery on the
same store. It has a different source fingerprint from the measured builds.
Production admission remains closed.

The [v6 contract](../../rollout-contract/review-storage/rollout-contract.json)
requires 10 windows at concurrency 10 followed by 10 at concurrency 1, each
with 20 retries and 20 approvals. The [frozen reference](postgresql-reference-v1.json)
contains PostgreSQL measurements only. The offline provenance script needs
the original measurements. The gate uses the committed reference directly.

| Candidate | Result | Scope |
| --- | --- | --- |
| [84](trial-84.md) | HOLD | Historical v4 comparison |
| [92](trial-92.md) | HOLD | Last v5 trial |
| [93](trial-93.md) | HOLD | First v6 attempt |
| [94](trial-94.md) | HOLD | All 20 windows, 4,400 publications, 800 command effects and two recovery cases. Six windows missed the strict 439 ms publication limit. |
| [95](trial-95.md) | HOLD | Stopped on the bounded read check before load. Follow-up changed the lease lookup and tested store isolation. |
| [96](trial-96.md) | Stopped | 875 passing test executions. Installation, normalization and both recovery checks passed. The owner stopped the pre-merge load before the first window completed. |
| [97](trial-97.md) | HOLD | Eight behavior groups failed after integration. Load did not start. |
| [98](trial-98.md) | HOLD | All windows collected. Subscription mismatch interrupted verification. Independent replay found list, publication and effect regressions. |

The [trial 94 values](numeric-94.json),
[phase breakdown](phases-94.json), [queue measurements](advance-94.json)
and [replay](replay-94.json) are historical diagnostics. Raw logs, paths,
credentials and local database contents stay outside this evidence pack.

The gate checks for a SQLite execution dependency. Incomplete OS tracing is
diagnostic under v6. The absence of observed calls cannot establish complete
process coverage. The [P119 follow-up](../../../proposals/119-postgresql-execution-admission.md)
includes a real OS reboot and replacement of a signed daemon.
