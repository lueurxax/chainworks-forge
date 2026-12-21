# Queue, publication and search ownership

[P115](../115-postgresql-review-storage-and-search.md) requires PostgreSQL as the only execution database for every production workflow, from first boot through shutdown and cold restore. Execution must make zero SQLite calls, including opening or probing a database, in-memory use, migrations, background writes, mirrors and read models. This covers the daemon, workers, authorization, operator commands, reporting, search, backup and recovery. No storage selector, fallback, rollback switch or historical import is allowed. Forge builds, tests and qualification use PostgreSQL without an archived engine, driver or database snapshot. Forge owns [installation and maintenance](../115-postgresql-review-storage-and-search.md#автоматическая-установка-и-обслуживание-postgresql). Application preferences unrelated to workflow execution are outside this decision.

**21 December 2026 · HOLD.** [The evidence register](../../evidence/review-storage/postgres-transition/README.md)
records the measured builds and outstanding qualification. Historical
receipts cannot authorize a different source or executable.

## Commit and visibility

1. Use the existing immutable session store identity and bind every new row, key, counter and request to it. Reject a missing or different owner. A successful native initialization requires synchronous commits, the existing service identity and the approved schema.
2. PostgreSQL selects and conditionally claims eligible work against the exact attempt, payload, dependencies, owner, lease, concurrency budget and deterministic order. Apply identical checks to retry, cancellation and completion. A local queue cannot grant or veto dispatch.
3. Persist private submissions, input provenance, explicit absences, candidate leases, proof references and prepared object identities before acceptance. Validate all required bytes outside the acceptance transaction. Keep provider calls, object transfer and search indexing out of that transaction.
4. Serialize acceptance with source revocation and changes to the declared inputs, destinations and attempt. In one synchronous PostgreSQL transaction publish the complete generation, advance its pointers, complete the attempt, record the immutable receipt and event, and schedule the authorized continuation or record the pending gate. A stale input or failed check publishes none of them. The winner of a concurrent replay owns the unique operation key. After current authorization, the same request returns that receipt and a different fingerprint conflicts.
5. Keep authoritative policy versions, source links, assignments, execution claims, revocations and release receipts in the same store. Preserve the [P113 delivery boundary](../../reference/review-context.md#delivery-boundary) for every page, exact read, replay and provider handoff. Recheck every source under the same serialization rule as revocation immediately before release. Missing, stale or revoked authority blocks delivery. Server checks cannot trust a client cache.
6. Retain search snapshots, quota accounting, expiry and continuations in PostgreSQL. Rebuild derived views from committed state without a local database. Bind every page to the store, run, recipient, policy version, route epoch and exact corpus. Invalidate disposable cursors on cold restore.

## Operator and recovery boundary

A P116 decision or retry has its own transaction. Check authorization, request identity and the expected state. Commit the command result with the exact decision or retry attempt and its durable continuation. An acknowledgement confirms this commit. Progress, user interface refresh and delivery to an external system have separate observable outcomes.

On connection loss, look up the original request in the same store before retrying. Until the outcome is known, retain the original client command and block duplicate dispatch. Do not retry an uncertain provider call, Git push or Connect delivery on the strength of a missing local receipt. Reconcile with the named receiver or hold for verification under [P117](../117-versioned-forge-api-without-intermediate-files.md#критерии-приёмки-сквозной-прогон-с-повтором-и-восстановлением).

Cold restore needs a verified PostgreSQL snapshot, its pinned object set and the contiguous verified archive. Check the store, generations, dependencies, receipts and current policy before serving protected work. Refuse a conflicting target. Derived views can start empty and rebuild from committed records.

## Failure and proof

Start from an empty profile without SQLite. Bind the declaration, source, executable, launch records, process identities, command effects and recovery evidence to one registration. Inspect the dependency graph, signature and every Mach-O slice. Exercise the denial-only control without installing or loading SQLite. Cover the packaged launch, operator route, all 20 PostgreSQL windows, interruption, restart, backup and cold restore.

The operator check verifies its own evidence. The final check reconstructs the operator result and the full workload independently. Keep the system trace separate from mandatory launch records and peer witnesses. Report the last event and drain time when available, process exit, end of collection, verification and elapsed time. The [attestation owner](../../../scripts/review-storage-attestation.py) and [activation job](../../../control-plane/crates/engine/src/review_storage_activation.rs) retain the five-hour deadline.

| Finding | v6 decision |
|---|---|
| SQLite dependency or observed attempt, including denied opens, memory or background use | Hold with `sqlite_execution_dependency`, including when the observation is incomplete. Treat residual uses found later as bugs. |
| Missing system observer, API coverage, event or child in the capture | Report `execution_trace_incomplete` and `trace_complete=false`. A separate signed SQLite observer is optional. This finding alone does not block acceptance. |
| Changed recording, different executable, missing mandatory control or launch witness, conflicting exit, unverified restore or unknown evidence error | Hold with `native_behavioral_proof_missing`. |
| Complete capture, intact evidence and no attempts | Report `trace_complete=true`. All independent requirements still apply. |

Replay a complete sample, a captured gap, an omitted child and a witnessed attempt. Distinguish loss at capture from tampering with retained bytes. Check that the [coverage diagnostics](../../../scripts/review-storage-coverage-gaps.json) are identical at collection, replay and activation. An unobserved call cannot be ruled out from filenames alone.

Stop projection consumers. Exercise exact reads, P113 revocation, P114 repair, approval, retry, continuation and P117 delivery. Kill the process before commit and after commit before reply. Reconcile the original request, then count decisions, attempts, continuations and external actions independently. Restore into an empty installation without any SQLite snapshot. Restart consumers and compare regenerated views to committed facts.

Exercise shutdown with work in flight. Reconcile the shutdown diagnostics from trial 76 by work item and attempt. On a fresh restart verify each accepted item completes exactly once, including resumed attempts. A rejection before acceptance must have no effect. Report missing evidence, unresolved operations, duplicate effects and lost work separately. Each blocks admission even if all timed commands passed.

Run `./scripts/test-gate.sh review-storage` under [P115 v6](../115-postgresql-review-storage-and-search.md#приёмка-p115-v6). Test clean provision, upgrade, interruption, recovery and protection of an unrelated installation. Use the pinned [PostgreSQL reference](../../evidence/review-storage/postgres-transition/postgresql-reference-v1.json) and ten new windows per profile (10 runs, then 1). Require all eight effect comparisons and report all eight relative reply comparisons. Apply the absolute reply, list and writer limits to every window and the publication limit to each ten-run window. Reconcile every operator effect with the committed owner. Missing measurements, errors and timeouts block admission.

Stop the isolated server, verify zero offline dispatch, and check startup with missing and invalid bindings after installation. Recover without duplication and verify new work after recovery. Keep synchronous durability, source authorization, the local RPO of 60 seconds, RTO of 120 seconds, backup pause of 60 seconds, at least 10 GiB free disk and no new paid service. A failed mandatory check keeps admission closed.

The 14 December 2026 results cover ordinary publication, replay, projection lag and restart. Both latency comparisons failed. The remaining proof must also cover pending control changes and an explicit P113 source graph while SQLite is unavailable. Roll back a policy change to a PostgreSQL savepoint and commit the outer transaction. A discarded change must neither hold up publication nor conceal a subsequent committed revocation. A missing or revoked source must still prevent delivery.
