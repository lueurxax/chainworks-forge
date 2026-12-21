# Run progress and work completion

The [execution contract](execution-authority.md#commit-and-visibility) governs [P115](../115-postgresql-review-storage-and-search.md) production publication. A successful attempt, its accepted outputs, completion receipt and next eligible work commit together in PostgreSQL. Progress revisions are ordered per run. A delayed acknowledgement of an older revision cannot hide a later one. Operator views consume committed progress asynchronously from PostgreSQL. Publication, background processing and replay must never open a SQLite connection. Required human exports are explicit workflow outputs with their own status. Machine progress requires no file export.

A lost reply is resolved against the original attempt and receipt. Preserve failed, cancelled and successful outcomes separately. Do not retry an accepted provider call. The [required tests](execution-authority.md#failure-and-proof) include startup, command recovery and reconstruction of derived views without SQLite.

The historical 13 December verification passed outage recovery and failed both latency comparisons. Production admission remains closed.

## Authority and migration

Forge provisions its own store under [P115](../115-postgresql-review-storage-and-search.md#автоматическая-установка-и-обслуживание-postgresql). A new installation starts with an empty PostgreSQL schema. A schema upgrade preserves the store ID, leases, work and attempt identities, original timestamps, accepted generations, receipts, pending gates and progress cursors. Verify the backup and the full inventory before switching readers. Refuse mismatches and recover an interrupted upgrade without discarding the last verified state.

Serialize publications for the same run across source checks and commit. PostgreSQL owns the queue, claims, attempts, command journal, policy and release checks. Record successful completion with its immutable receipt and authorized continuation in that transaction. A missing reply cannot release a second invocation. A replay must match every field, including the execution identity.

Projections acknowledge committed revisions independently. Coalesce ordinary invalidations while preserving capacity and quarantine checks. Waiting for approval, blocked, failed, cancelled and completed runs remain readable directly from the owner while consumers are stopped. On restart resume from a verified cursor or rebuild. Never wait for projection replay to advance a run.

## Outage and proof

If PostgreSQL is unreachable, hold new work and acknowledgements. On restart, resolve the original command and attempt against the verified owner. Reconcile an unknown external effect with its receiver before a retry. Require one completion, one eligible continuation and the original approval decision. A missing binding or failed policy check blocks release.

Restore a verified PostgreSQL backup and pinned objects into an empty installation. Compare the inventory, progress, receipts and pending work. Reject an inconsistent archive, another store or an unverified policy. Confirm that delayed acknowledgement of an older revision cannot conceal the current one.

Run `./scripts/test-gate.sh review-storage` under [P115 v6](../115-postgresql-review-storage-and-search.md#приёмка-p115-v6). Use the pinned numeric PostgreSQL reference and all 20 new windows. Reconcile every timed command with its durable transition, shutdown work after restart and exact reads with projections stopped. Test server outage, lost acknowledgement, a missing or invalid binding and new provider work after recovery in isolated stores. A failed mandatory check keeps admission closed.
