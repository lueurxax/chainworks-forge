# Review storage and authorized history search

| Field | Current state |
|---|---|
| Contract | `review_storage_v1` |
| Implementation | Opt-in Rust control-plane storage, search, recovery, and operator controls |
| Default | `sqlite_indexed_v1`; new PostgreSQL admission is closed |
| PostgreSQL acceptance | Pending current-source, current-binary behavior, load, recovery, and credential proof |
| Search quality acceptance | Fixed RU/EN corpus proof passed; user-facing admission remains a separate decision |
| Gate | `./scripts/test-gate.sh review-storage` |

This document describes implemented behavior. It does not declare PostgreSQL the selected default, attest the final native load comparison, or close [P115](../proposals/115-postgresql-review-storage-and-search.md). An unsigned candidate cannot enable production admission; signing a disposable proof copy also leaves production admission closed. The active design and its remaining acceptance work stay in the proposal.

## Storage ownership and placement

SQLite remains the authority for public generations, accepted manifests, original idempotency receipts, route epochs, policy, and the acceptance event journal. PostgreSQL stores immutable prepared review history. A successful PostgreSQL preparation does not make a generation public.

Each run has a route with `backend`, `epoch`, and `state`. Existing and new runs start on `sqlite_indexed_v1`, at epoch 1, unless current native admission authorizes a new-run PostgreSQL route. The other backend is `postgresql_v1`.

The route applies to review history, rather than all workflow data. Eligible output names are `proposal_review_*`, `review_item_decision*`, `review_decision_*`, `review_corpus_bundle_v2`, `score_lift_backlog`, `reviewer_scope_plan`, `proposal_fact_digest`, and `review_item_decisions`. Embedded `review_item_decisions` are extracted as independent immutable fragments, including their selector, decision identity, source hash, and scoped body reference. A containing proposal document keeps its ordinary workflow-output placement. Unrelated documents, approvals, and release receipts keep their existing storage contracts.

Raw review bodies are addressed by access scope and SHA-256, with length and MIME metadata. Equal bytes in different scopes have independent lifetimes. The filesystem store is adjacent to a file-backed SQLite database at `<database-file>.review-bodies`; PostgreSQL also retains immutable payload records used for verification and recovery. The body layer bounds a body at 64 MiB and verifies streamed length and hash. These helpers do not introduce a general media-upload API.

## Publication and replay

Publication uses the existing versioned workflow-output API and native settlement path:

1. After authorization, SQLite checks the original receipt before checking current task liveness, route, or PostgreSQL availability. An identical request returns its original generation; reuse of the key for different bytes is an idempotency conflict.
2. A short `DbWriter` command reserves a private `candidate_id` and a 60-second lease. It records the route epoch, expected generation, declared inputs, explicit absences, source generations/hashes, and the complete output manifest. Reserving a candidate does not consume a public generation.
3. Outside the writer transaction, the service makes required bodies durable and prepares immutable PostgreSQL output and decision records. PostgreSQL operations have a two-second bound. Preparation requires durable PostgreSQL settings, including `fsync=on` and `synchronous_commit=on`.
4. SQLite settlement rechecks the lease, route, task/run state, source basis, read/write set, and optional absences. One writer transaction assigns the public generation and commits the accepted manifest, original receipt, acceptance event, and domain settlement.
5. A separate bounded projector applies accepted generations to the search index. Run advancement does not wait for index catch-up.

Internal remote-source validation uses a verified memory cache, limited to 256 MiB and 1,024 entries. A transaction cache miss returns `storage_unavailable` and queues prefetch; it never falls back to filesystem or PostgreSQL I/O while holding the writer. The background loader processes at most 16 bodies, four at once, with a two-second batch bound and one-second polling. A backend replacement cancels the previous loader. Public exact reads continue to verify PostgreSQL even when validation bytes are cached.

System approval publication first elects a private random approval identity and request time for the exact accepted source basis. The original identity and frontier survive rollback, restart and concurrent calls. The visible approval, linked request and stage/run changes still commit together; a changed source basis conflicts. This prevents a retry from manufacturing a different output under a durable preparation key.

Processing and final completion errors after commit pass through a shared result boundary before error classification in both `run_loop` and `process_next_item` (four call sites). For stage invocations, it verifies the captured current claim and accepted generation/candidate/manifest identity, repeats the proof inside the registered completion writer, and uses the existing completion CAS. The original receipt, generation and provider execution are preserved; an already completed attempt is an idempotent no-op. Stale, superseded, unaccepted and changed-source attempts retain their guards. A bookkeeping error after the initial strict proof of acceptance produces `accepted_output_completion_pending` and defers completion to the existing terminal sweep. An unfinished work item remains `running`; recovery completes the original attempt and enqueues its canonical advance once. Reconciliation reads only SQLite metadata.

Before acceptance, an ordinary read-only Forge API invocation can resume its own durable draft without dispatching the provider again. It retains the execution, original idempotency key, bytes and prepared candidate. Current delivery, claim, frozen task/input basis, submission origin and source authority are checked before and after the body read outside the writer. An incomplete or corrupt current draft fails closed. Automatic retry of typed storage-unavailable and queued-writer deadlines requires the captured and current ordinary read-only invocation to match. Write-enabled, P114 and host-owned invocations instead enter the existing durable failure path with `restore_requires_provider_reconciliation`, including when the draft was never inserted. They cannot be automatically reclaimed after restart. Accepted-result reconciliation still runs first.

PostgreSQL work and review-body preparation occur outside `DbWriter`. A PostgreSQL outage cannot invalidate an already accepted receipt. Missing accepted data returns `accepted_data_missing`; hash disagreement returns `integrity_mismatch`. `storage_unavailable` is retryable. Route changes and expired candidates have explicit `review_storage_route_changed` and `review_storage_candidate_expired` codes. MCP error envelopes include a safe request ID rather than raw SQL, connection settings, or document bodies.

## Authorized search

`review_history.search.v1` searches accepted review versions and extracted decision fragments. Prepared or abandoned candidates are excluded. The shared implementation backs MCP and the read-only GraphQL `reviewHistorySearch` query.

The authenticated recipient and source policy are checked before body loading, text matching, ranking, snippets, or counts. A segment with several source references requires access to every source. A final release check also covers zero-hit responses. Callers cannot turn hidden sources into an existence or count probe.

Requests contain `run_id`, `query`, `language`, `limit`, and optional `review_pass_id` and `cursor`. Query length is limited to 4,096 bytes; page size is 1–100. `language` accepts `ru`, `en`, and `auto`. PostgreSQL uses a GIN-backed `simple` text-search vector and `plainto_tsquery`; the SQLite control uses a separate FTS5 index with `unicode61`. SQLite ranking uses permitted-document term frequency rather than global corpus statistics. These are lexical indexes, not a proven language-specific or semantic retrieval system.

The snapshot generation is the authorized corpus frontier, so a denied-only publication does not change hit metadata. Results contain the run, review pass, item identity/revision, producing and snapshot generations, exact source references, rank, a snippet of up to 320 characters, and a `chainworks://runs/.../workflow-outputs/...` URI. The page carries authorized `total`, opaque `position`, `coverage` (`complete` or `lagging`), and an optional next cursor.

Cursors live for ten minutes and bind the recipient, request, index version, policy version, and frozen applied corpus. They reauthorize sources before returning another page. Expiry, changed request/recipient, or policy replacement yields `search_snapshot_expired`; later index progress does not silently change a cached result set.

The projector records each applied event and advances only a contiguous processed prefix. A later event does not close an earlier gap. PostgreSQL projection identity includes the originating SQLite database identity. Startup runs the projector independently of workflow advancement, and shutdown signals it through the daemon's watch channel.

Storage correctness, authorization, projection recovery, and load proof are distinct from user-facing search quality. A fixed corpus of 12 source-verified [review-context findings](review-context.md) has a native bilingual comparison with 12 English and 12 Russian questions, top-three retrieval, exact citations, mandatory IDs, Cyrillic preservation and source revocation checks. The final source-bound gate records the measured result. User-facing search admission remains a separate explicit decision; passing a retrieval study does not enable it.

## Routes, backup, and recovery

Direct route selection is allowed only before the run has accepted any output. The operator supplies the expected epoch. Existing history must use the idempotent transfer protocol: freeze and increment the route epoch, expire old preparation leases, copy the complete accepted history and decision fragments, verify bodies and logical state, then compare the acceptance frontier and policy again before committing the new route. Failed or stale work cannot silently become the active route.

The production backup is an application-level `native_logical_v1` capture. It combines a SQLite online backup, a deterministic native SQLx export of the three immutable PostgreSQL history tables, server/schema/WAL-position metadata, and required scoped bodies with a hashed recovery manifest. Independent verification restores exported rows into temporary tables and checks their exact values and accepted references. PostgreSQL credentials stay inside the signed daemon. This is separate from physical PostgreSQL backup, WAL archive and PITR. External `pg_dump` is retained only for unverified fixture diagnostics and legacy dump verification; it receives no production credential.

A durable `backup_freezing` window fences PostgreSQL preparations, acceptance, transfers, and cleanup. Existing accepted reads and independent SQLite runs remain available. The current backup window is bounded at 60 seconds and requires at least 10 GiB of free space. Existing windows resume under their original deadline. Failure, cancellation, or timeout leaves the previous verified recovery point intact. The last-good pointer is promoted only after independent restore verification of the captured data and references.

PostgreSQL restoration uses the verified backup frontier and surviving SQLite acceptance journal. Later accepted records require separately verified application archives. Missing or corrupt later archives produce explicit generation gaps and hold dependent PostgreSQL routes; the service does not substitute an older accepted result. Recovered generations are checked against the journal, and current source revocations remain in force. `archive_verified_frontier` describes the contiguous verified archive prefix.

The restore and archive functions are Rust administrative APIs (`recovery::restore_postgresql` and `recovery::archive_event`), not additional public MCP restore/upload commands. Restoring PostgreSQL does not by itself prove full recovery from simultaneous loss of the live SQLite journal and its later policy changes.

Cleanup is restartable and scope-qualified. It can retire expired, unaccepted candidates only after checking route state, live readers, and backup barriers. Shared bodies stay live while another candidate references them. Accepted history is retained; no automatic accepted-history retention policy is implied.

## Native configuration and credentials

Without review-storage configuration, the daemon serves SQLite and does not open PostgreSQL. `CHAINWORKS_REVIEW_STORAGE_CONFIG` points to a non-secret JSON file. The file must be regular, owned by the daemon user, not group/world writable, and at most 8 KiB; the final path component cannot be a symlink. Unknown fields, including passwords and DSNs, are rejected.

```json
{
  "contract_version": "review_storage_v1",
  "enabled": true,
  "fixture": false,
  "host": "127.0.0.1",
  "port": 5432,
  "database": "review_storage",
  "username": "review_storage_runtime"
}
```

`enabled` requests optional backend initialization; it does not authorize PostgreSQL enrollment. Production initialization requires a packaged daemon and a literal loopback IP (`127.0.0.1` or `::1`). A background worker performs bounded connection/schema checks without holding `DbWriter` or preventing SQLite/API startup, and retries unavailable storage separately.

The runtime checks native macOS code signing before Keychain access: identifier `chainworks-forge-daemon`, team `R859U8DTY9`, a valid Apple-anchored signature, hardened runtime, no active debugger, and no debug or permissive runtime entitlements accepted by the loader. An ad-hoc/debug candidate is not a credential proof.

Provision two generic-password items under Keychain service `com.chainworks.forge.review-storage`:

| Account | Protected data |
|---|---|
| `review_storage_runtime` | Non-empty UTF-8 runtime password, at most 4,096 bytes |
| `review_storage_runtime_connection` | The connection-binding JSON below |

Both items require descriptor `Chainworks Forge review-storage runtime`, an exact trusted signed-daemon reader ACL, and an equally restricted ACL owner. A broad reader or same-user unrestricted ACL owner is rejected. The loader compares complete native ACL subjects, including their code requirement, rather than treating an executable path as identity. The repository does not ship a Keychain provisioning/rotation command; a generic `security ... -T` recipe is not documented as sufficient for this owner ACL.

```json
{
  "contract_version": "review_storage_v1",
  "host": "127.0.0.1",
  "port": 5432,
  "database": "review_storage",
  "username": "review_storage_runtime",
  "tls_root_certificate_pem": "-----BEGIN CERTIFICATE-----\n...\n-----END CERTIFICATE-----"
}
```

The binding is limited to 64 KiB, with a PEM root of at most 32 KiB. It is non-secret but integrity-protected by Keychain. Every endpoint field must match the ordinary configuration before a password is loaded. The client forces `VerifyFull` with the protected PEM; the server certificate must validate for the literal loopback IP. SQLx also retains its compiled WebPKI anchors, so the supplied root is not represented as a replacement for every compiled trust anchor. Old password-only provisioning and plaintext or mismatched endpoints fail closed.

The password is passed directly to native database options, never to workflow snapshots, environment variables, argv, or provider launch specifications. Both ACP capability probes and executions start with a closed environment allowlist. Explicit `PG*`, review-storage, and database credential injection is rejected; inherited service variables are excluded. Normal backend initialization also refuses ambient `PG*` defaults and does not load `pgpass`.

### Schema and role preparation

Schema preparation is an administrative operation. The implemented Rust entry point is `db::review_storage::initialize_backend(&PgPool)`; it creates the immutable storage/decision tables and search schema. Normal production initialization calls the read-only `verify_backend` path and does not run schema creation.

The runtime identity is fixed to `review_storage_runtime`. It must have no superuser, role/database creation, replication, or bypass-RLS attributes; no role memberships; no create privilege in application schemas; and no table/column access to unrelated application relations. Required grants must cover the implemented `public.review_storage_*` operations. The loader verifies these restrictions rather than accepting a privileged login under a different name.

`review_storage_migration` and `review_storage_backup` are separate administrative identities. The schema/role provisioning helpers and three-role privilege checks live in `db::review_storage::backend`. Runtime initialization creates no schema and loads no migration password.

Explicit backup operations use a separate native loader and a short-lived `review_storage_backup` SQLx pool. Provision Keychain accounts `review_storage_backup` (password) and `review_storage_backup_connection` (the same protected connection JSON shape, with the backup username), both under service `com.chainworks.forge.review-storage` and descriptor `Chainworks Forge review-storage backup`, with the signed daemon reader/owner ACL. The loader requires TLS `VerifyFull` and verifies the backup role can read the immutable history tables and cannot mutate them. Missing backup provisioning rejects the backup operation; production never falls back to the runtime pool. No password is written to a temporary file or passed to a subprocess. Unverified fixture pools retain an explicitly separate test path.

### Isolated fixtures and credential proof

`MODE=test` may use `CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG` instead of the normal config. The JSON must use `fixture: true`, `enabled: false`, a literal loopback IP, database `review_storage`, and username `postgres`. It has no password or DSN field. This explicit harness-owned trust path can prepare its isolated schema and enroll trial runs, but it installs an unverified backend and cannot authorize production admission. Supplying both configuration paths is invalid.

The current candidate executable implements `--review-storage-credential-probe`. It returns safe JSON observations. A valid positive path checks the real runtime item's ACL metadata without reading its password, creates a disposable synthetic Keychain item, verifies signed-self access and denial to an ad-hoc provider identity, attempts a provider-side PostgreSQL connection without a password using the protected binding, and verifies self access still works afterward. Missing storage, a locked Keychain, or a failed network connection is not counted as authentication denial.

A development candidate can be built and inspected through the managed Cargo policy:

```bash
source scripts/cargo-cache-env.sh
./scripts/cargo-managed build --manifest-path control-plane/Cargo.toml -p daemon --bin control-plane
"$CARGO_TARGET_DIR/debug/control-plane" --review-storage-credential-probe
```

The ordinary development build is unsigned/ad-hoc and must report ineligible. This command does not sign, install, or enable a production helper.

The narrow `--review-storage-provider-keychain-probe` and `--review-storage-provider-connection-probe` flags are internal child-probe interfaces. They return booleans/static codes, never credential bytes. They are not provisioning commands or caller-supplied admission attestations.

## Operator surfaces and admission

| Surface | Operation |
|---|---|
| MCP `review_history.search.v1` | Source-authorized accepted-history search |
| MCP `review_storage.get.v1` | Source-authorized route and recovery readback |
| GraphQL `reviewHistorySearch`, `reviewStorage` | Read-only equivalents for operator readers |
| MCP `review_storage.route.v1` | Select initial placement using `expected_epoch` |
| MCP `review_storage.transfer.v1` | Transfer accepted history using `idempotency_key` |
| MCP `review_storage.backup.v1` | Resume/create verified backup at a daemon-owned destination; no caller path |
| MCP `review_storage.admission.get.v1` | Read current revision and effective admission |
| MCP `review_storage.admission.attest.v1` | Execute the fixed native gate with `expected_revision` and operating budgets |
| MCP `review_storage.admission.disable.v1` | Revision-fenced closure of new PostgreSQL enrollment |

Management operations require a global operator with `ReviewStorageManage`; a run-scoped operator or provider principal cannot perform them. Read/search still require the appropriate capability, run access, and source policy. There are no matching GraphQL management mutations or new dedicated macOS management screens.

`admission.attest.v1` runs the server-owned gate against the current executable and source tree. It does not accept a caller success flag or evidence path. Enablement requires a verified native backend, unchanged compiled/current source fingerprint, exact binary hash, matching registered budgets, passed behavior/load/recovery, and a positive credential-boundary result. A stale stored success is ineffective. The gate currently requires the matching source checkout; an unavailable or different checkout cannot be treated as proof for a packaged binary.

Disabling admission sends future runs to SQLite. Existing routes, accepted versions, and original receipts remain registered. Moving an existing run requires verified transfer. Downgrade to a build that cannot understand the SQLite schema/routes is not a rollback procedure.

## Gate and remaining acceptance

Run the semantic gate through the repository entry point:

```bash
./scripts/test-gate.sh review-storage
```

The gate validates the [rollout declaration](../evidence/rollout-contract/review-storage/rollout-contract.json), runs native storage/lifecycle/settlement/API/credential regressions, checks recovery measurements, and compares PostgreSQL with the SQLite indexed control through real daemon/ACP publication and operator flows. Selected filters must execute tests. It uses isolated, cached, unpaid PostgreSQL 17 infrastructure, and binds receipts to source, binary, budgets, and evidence directory.

The registered [trial budget](../evidence/review-storage/trial-budgets.json) is RPO 60 seconds, RTO 120 seconds, backup pause 60 seconds, minimum free space 10 GiB, and no new paid services. The paired comparison checks fresh-publication p95, retry/approve response and durable-effect p95/p99, writer/lock pressure, listing latency, and post-release search/command catch-up. User-facing search relevance is a separate acceptance gate.

Evidence includes `receipt.json`, `build-receipt.json`, `credential-boundary.json`, `recovery-measurements.json`, per-stage logs, and `load/comparison.json` under the gate report directory. Passing a behavior slice, a trust-only fixture, or even a gate run with `production_eligible: false` is not production enablement. The current executed evidence is indexed in [native acceptance](../evidence/review-storage/README.md). A placement verdict requires all paired windows and the native receipt; the reference document does not substitute for them.

Implementation owners: [storage](../../control-plane/crates/db/src/review_storage.rs), [publication](../../control-plane/crates/db/src/repos/workflow_outputs.rs), [search/recovery](../../control-plane/crates/db/src/review_storage), [native credentials](../../control-plane/crates/daemon/src/review_storage.rs), [admission](../../control-plane/crates/engine/src/review_storage_activation.rs), and [MCP controls](../../control-plane/crates/mcp-server/src/tools/review_storage.rs).
