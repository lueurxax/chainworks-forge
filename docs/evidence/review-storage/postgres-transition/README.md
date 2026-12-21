# PostgreSQL execution and recovery

**Implemented/Ready · 21 December 2026.** [Trial 99](trial-99.md)
passed the isolated v6 gate and the independent replay on `31b8f9e9a`.
The [implementation reference](../../../reference/review-storage.md) describes
the PostgreSQL owner for commands, approvals, sessions, work dispatch, progress,
publication, authorized search and cold recovery.

**Production admission remains on HOLD.** The activation verifier rejected
the isolated receipt. The result applies to the recorded sources and signed
executable. Deployment requires separate evidence for the provisioned instance.

The [v6 contract](../../rollout-contract/review-storage/rollout-contract.json)
requires 10 windows at concurrency 10 followed by 10 at concurrency 1, each
with 20 retries and 20 approvals. The [frozen reference](postgresql-reference-v1.json)
contains PostgreSQL measurements only. The offline provenance script needs
the original measurements. The gate uses the committed reference directly.

## P115 acceptance history

| Candidate | Result | Scope |
| --- | --- | --- |
| [99](trial-99.md) | PASS | Isolated v6 acceptance, all 20 windows and independent replay. All eight effect comparisons and every absolute limit passed. |
| [98](trial-98.md) | HOLD | All windows collected. Subscription mismatch interrupted verification. Independent replay found list, publication and effect regressions. |
| [97](trial-97.md) | HOLD | Eight behavior groups failed after integration. Load did not start. |
| [96](trial-96.md) | Stopped | 875 passing test executions. Installation, normalization and both recovery checks passed. The owner stopped the pre-merge load before the first window completed. |
| [95](trial-95.md) | HOLD | Stopped on the bounded read check before load. Follow-up changed the lease lookup and tested store isolation. |
| [94](trial-94.md) | HOLD | All 20 windows, 4,400 publications, 800 command effects and two recovery cases. Six windows missed the strict 439 ms publication limit. |
| [93](trial-93.md) | HOLD | First v6 attempt |
| [92](trial-92.md) | HOLD | Last v5 trial |
| [84](trial-84.md) | HOLD | Historical v4 comparison |

The [numeric report](numeric-99.json), [owner and command replay](replay-99.json),
[checks](checks-99.json), [publication phases](phases-99.json),
[list timing](list-99.json) and [worker occupancy](advance-99.json) describe
the same registration. The [list timing reader](list_phases_v6.py) checks
the daemon log and interval hashes before attributing request spans.

The [trial 94 values](numeric-94.json),
[phase breakdown](phases-94.json), [queue measurements](advance-94.json)
and [replay](replay-94.json) are historical diagnostics. Raw logs, paths,
credentials and local database contents stay outside this evidence pack.

The gate checks for a SQLite execution dependency. Incomplete OS tracing is
diagnostic under v6. The absence of observed calls cannot establish complete
process coverage. The [P119 follow-up](../../../proposals/119-postgresql-execution-admission.md)
includes a real OS reboot and replacement of a signed daemon.

## Documentation verification

After the reference update in `a5585302d`, the trial 99 replay and four
measurement reports matched the recorded files byte for byte. The verifier
checked the storage source fingerprint, daemon hash and 14 original report
hashes. The [boundary matrix](../../../reference/boundary-first-api-auth-contract.json)
matches all 11 embedded policy rows. The rollout declaration lint, boundary
canaries and `guardrails` passed.

The update resolved three missing links. The repository checks still report
two unrelated machine-local paths and 26 historical mentions in 16 unchanged
files. All 68 local links added by the reference update resolved, including
16 section links.

This replay checks the original registration. The separate
[review-context build fingerprint](../../../../control-plane/crates/db/src/review_context_fingerprint.rs)
includes `docs/reference`. A rebuilt daemon requires its own evidence.
