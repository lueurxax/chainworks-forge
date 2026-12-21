# Session ownership in PostgreSQL

Part of [P115](../115-postgresql-review-storage-and-search.md). PostgreSQL owns every session from first launch through cold recovery. Use distinct disposable PostgreSQL stores for qualification. Production admission stays closed until every parent criterion passes.

The historical 13 December verification passed outage recovery and failed the response and publication latency criteria. Production admission remains closed.

## Commit and ownership

[Managed setup](../115-postgresql-review-storage-and-search.md#автоматическая-установка-и-обслуживание-postgresql) establishes the store and protected connection profile. The daemon verifies the same owner for session transactions, dispatch and acceptance. No session selector, import from a different engine or local session journal is permitted. A fixture identity works only in test mode.

Preserve lineage records, generations, token and cost counters, events, provider registrations including process identity and fate, and cancellation intents across a schema upgrade. Compare the full inventory and binding before accepting new work. An interrupted upgrade must preserve recoverable state and emit no synthetic lifecycle events.

PostgreSQL transactions own generation activation, provider binding before prompt delivery, usage and close. A replay of an already charged turn cannot increment counters twice. The exact source release immediately before handoff remains mandatory. The [publication contract](execution-authority.md#commit-and-visibility) applies to session changes coupled to acceptance. Verify the same store and session generation in the acceptance transaction. Session registration, release and completion must make zero SQLite calls, including asynchronous projection updates.

An unknown commit blocks duplicate delivery. Resolve the original intent against its receipt on the same owner. Reconcile in-flight provider registrations and durable cancellation intents on restart. A missing, conflicting or stale generation, a sequence gap or revoked authorization blocks release.

## Qualification

Run `./scripts/test-gate.sh review-storage` with real PostgreSQL integration and backup tests and the [P115 v6 measurements](../115-postgresql-review-storage-and-search.md#приёмка-p115-v6). Use the pinned PostgreSQL numbers and 20 new windows with distinct store identities. Verify exact source coverage and pending work after shutdown. An incomplete or failed mandatory check keeps admission closed.

Stop the owned test server, reject new provider delivery, prove there is no SQLite session fallback and restart with the same database. Verify the public session graph and exact accepted sources after recovery. Restore a cold backup into an independent cluster and reject a wrong binding, an incomplete archive, a divergent live namespace or an unresolved session outcome. The recovery point budget is 60 seconds, recovery time is 120 seconds and backup pause is 60 seconds. Keep 10 GiB free with no new paid service. A review route change leaves session ownership unchanged.
