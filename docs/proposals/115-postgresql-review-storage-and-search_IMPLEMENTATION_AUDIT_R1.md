# P115 implementation audit R1

10 December 2026. **PostgreSQL admission: HOLD.** The current immutable qualification is [run-06](../evidence/review-storage/native-matrix-2026-12-10/run-06/source-snapshot.json), including the P113 security corrections. Its 163 selected native tests, signed synthetic credential checks and local recovery checks passed; the complete twelve-window placement load is **RUNNING**. Credential proof retains `production_eligible: false`. The active proposal remains open pending complete placement and eligible production evidence.

The canonical behavior is described in [review storage](../reference/review-storage.md). The approved [local trial budgets](../evidence/review-storage/trial-budgets.json) are RPO 60 s, RTO 120 s, backup pause 60 s, minimum free disk 10 GiB and no new paid service. The proposal remains 152 physical lines, below the specification scope limit.

## Current qualification

| Field | Recorded run-06 result |
|---|---|
| Candidate | [Immutable source snapshot](../evidence/review-storage/native-matrix-2026-12-10/run-06/source-snapshot.json) and [build receipt](../evidence/review-storage/native-matrix-2026-12-10/run-06/build-receipt.json) |
| Source SHA-256 | `2cd7868565b60c8c79cb4f9a4226bea59283dd0a859de7e112f0d3c0cfeade2f` |
| Executable SHA-256 | `5990c0d4c4a0b620f0455959e3f60221a888e350fe410af428673a0cff79d6d9` |
| Selected native behavior | **163 passed**, bound to this source and executable by the [stage summary](../evidence/review-storage/native-matrix-2026-12-10/run-06/native-stage-summary.json) |
| Credential boundary | Signed synthetic Keychain/provider-denial, TLS/SCRAM role and native backup export/restore checks passed; [proof](../evidence/review-storage/native-matrix-2026-12-10/run-06/credential-boundary.json) retains `production_eligible: false` |
| Recovery | Local budgets passed; [measured values](../evidence/review-storage/native-matrix-2026-12-10/run-06/recovery-measurements.json) are detailed below |
| Placement load | **RUNNING** — the complete twelve-window protocol is recorded in the [registration](../evidence/review-storage/native-matrix-2026-12-10/run-06/load/registration.json); [execution log](../evidence/review-storage/native-matrix-2026-12-10/run-06/load.log) |

The 163 passing tests cover the selected native slices of this frozen candidate; they are not a whole-workspace gate. Earlier candidates are retained only as diagnostic history below.

## Requirement mapping

The nine findings addressed in the [specification review](115-postgresql-review-storage-and-search.review/proposal-readiness-review.md) now map to native implementation and executable checks:

| Finding / contract | Implemented owner | Focused proof |
|---|---|---|
| F1: complete acceptance, independent siblings and original receipt | [Candidate preparation](../../control-plane/crates/db/src/review_storage/candidates.rs), [workflow output acceptance](../../control-plane/crates/db/src/repos/workflow_outputs.rs), native engine settlement | [Storage tests](../../control-plane/crates/db/tests/review_storage.rs): sibling/conflict, rollback, concurrent duplicate, offline/reopened original receipt; [full native review flow](../../control-plane/crates/engine/tests/review_context.rs) |
| F2: repair and remote reads outside SQLite writer | [Verified cache](../../control-plane/crates/db/src/review_storage/body_cache.rs), [bounded prefetch](../../control-plane/crates/db/src/review_storage/validation_prefetch.rs), metadata-only internal readers | Storage cache-miss test verifies no transaction disk read; poisoned-queue test verifies later chunks and independent runs progress; [normative outage case](../../control-plane/crates/engine/tests/review_storage_normative_cases.rs) |
| F3: source-authorized matching, ranking, snippets and pagination | [Search](../../control-plane/crates/db/src/review_storage/search.rs), shared [review-context source-policy boundary](../reference/review-context.md#delivery-boundary) | [Lifecycle tests](../../control-plane/crates/db/tests/review_storage_lifecycle.rs): multi-source intersection, frozen cursor, revocation and forbidden-corpus ranking; normative mixed-source cases |
| F4: verified recovery point and explicit later gap | [Backup/archive/restore](../../control-plane/crates/db/src/review_storage/recovery.rs), dedicated native backup-role loader | Lifecycle A/B/archive/gap and last-good-backup cases, native logical-export binary/Cyrillic round trip without live source schema, signed backup credential proof |
| F5: fenced route transfer and preserved history | [Routes](../../control-plane/crates/db/src/review_storage/routes.rs), recovery transfer, [legacy backfill](../../control-plane/crates/db/src/review_storage/legacy.rs) | Pre-upgrade transfer; original receipts, producing/snapshot generations, historical approvals, optional absences, source policy and stale-candidate tests |
| F6: full publication endpoint and matched native comparison | [HTTP arrival](../../control-plane/crates/mcp-server/src/http.rs), native post-commit acceptance trace, [load harness](../../scripts/review-storage-load.py) | Registered submit-tool timing regression; load protocol targets three balanced pairs at each of one and ten runs, with exact accepted hashes and command/domain outcomes |
| F7: executable rollout and guarded enrollment | [Declaration](../evidence/rollout-contract/review-storage/rollout-contract.json), [semantic gate](../../scripts/review-storage-gate.py), [engine admission](../../control-plane/crates/engine/src/review_storage_activation.rs) | Static declaration lint, native preflight and four-lane readback cases; missing/stale/fixture proof and budget rejection; separate placement/search admission |
| F8: contiguous projection and authorized completeness | Search projector and SQLite journal; source-bound opaque search snapshots | Delayed/duplicate event and restart checkpoint; irrelevant-route stream acknowledgment; empty target restore/transfer reprojection; zero-hit lagging four-lane readback |
| F9: daemon-only credential and provider exclusion | [Native Keychain/TLS loader](../../control-plane/crates/daemon/src/review_storage.rs), [ACP environment boundary](../../control-plane/crates/acp/src/storage_credentials.rs), separate database roles | Runtime/backup descriptor checks, native signed-self versus ad-hoc-provider denial, TLS/SCRAM role checks, capability-probe and execution canaries |

SQLite migrations [116](../../control-plane/crates/db/migrations/116_review_storage.sql), [117](../../control-plane/crates/db/migrations/117_review_storage_lifecycle.sql) and [118](../../control-plane/crates/db/migrations/118_review_storage_admission.sql) retain public acceptance, route, lifecycle and admission authority locally. New writer operations are registered in the [DbWriter registry](../../control-plane/crates/db/write-operation-registry.toml). PostgreSQL preparation does not consume a public generation.

The [scoped body adapter](../../control-plane/crates/db/src/review_storage/bodies.rs) verifies original bytes, length and SHA-256, with fsync and atomic placement. Equal bytes in distinct source scopes retain independent lifetimes. Remote review placement leaves unrelated workflow outputs on their existing local path; embedded decisions use immutable source-qualified fragments.

The system approval seam uses [migration 119](../../control-plane/crates/db/migrations/119_workflow_output_approval_link_intents.sql) and a [private approval intent](../../control-plane/crates/db/src/repos/workflow_outputs/approval_link.rs). It preserves the original random identity, request time, frontier and exact source basis across rollback, restart and concurrent calls. Visible approval and output publication still commit atomically. The current [system approval regression](../evidence/review-storage/native-matrix-2026-12-10/run-06/system-approval-link.log) and [storage slice](../evidence/review-storage/native-matrix-2026-12-10/run-06/storage.log) cover these cases.

## Native behavior

The registered entry point is `./scripts/test-gate.sh review-storage`; it has no numbered proposal alias. Native MCP controls, GraphQL read queries and report readback share the implemented source-policy and operator boundary. Global checkpoint, backup and admission details remain restricted to unscoped operators.

The [physical crash matrix](../../control-plane/crates/db/src/repos/workflow_outputs/crash_tests.rs) kills an owned publisher subprocess at six boundaries: private reservation, durable scoped bodies, PostgreSQL commit, the prepared marker, uncommitted SQLite settlement, and SQLite commit before reply. The current [six-cut record](../evidence/review-storage/native-matrix-2026-12-10/run-06/process-crash-matrix.json) and [test log](../evidence/review-storage/native-matrix-2026-12-10/run-06/process-crash.log) passed. Reopening storage verifies the old or fully accepted frontier, absence of partial public versions, durable bytes and exact hashes, immutable candidate/receipt reuse, conflicting-byte rejection, and original replay after a later generation with PostgreSQL offline. Production has no test failpoints.

The [accepted-attempt completion helper](../../control-plane/crates/db/src/repos/work_items/accepted_output_completion.rs) verifies the exact current claim and accepted generation/candidate/receipt before and inside the existing completion writer. It preserves local SHA/scope checks, requires locators only for remote outputs, uses the existing completion CAS and deterministic advance, and performs no PostgreSQL or filesystem body reads. An already-completed terminal-sweep interleave is an idempotent no-op.

The [shared result boundary](../../control-plane/crates/engine/src/executor/accepted_output_result.rs) runs before error classification for both processing results and normal completion errors in `process_next_item` and the real concurrent `run_loop`. A proved accepted result completes the original attempt without another provider call. If completion bookkeeping itself fails after the initial strict accepted check, the typed deferred result leaves the attempt for existing terminal recovery instead of marking it failed. Unaccepted, stale, replaced, missing-claim and host-owned attempts retain their existing guards.

Ordinary read-only Forge API invocations resume their own exact durable draft under its original key and candidate; partial or corrupt drafts fail closed. New typed storage-unavailable and queued-writer deadlines retry only a verified captured/current ordinary read-only invocation. Write-enabled, P114 and host-owned attempts receive a nonretryable reconciliation error through the existing durable failure CAS, including when submission failed before draft insertion. All **six prepared-invocation recovery tests** passed in the current [prepared replay slice](../evidence/review-storage/native-matrix-2026-12-10/run-06/prepared-invocation-replay.log), including startup requeue/claim exclusion after external work.

All **five executor recovery tests** passed in the current [accepted-invocation replay slice](../evidence/review-storage/native-matrix-2026-12-10/run-06/accepted-invocation-replay.log). They cover post-accept requeue after sibling progress, the terminal-sweep interleave, an unclassified post-commit error, deferred completion followed by native terminal recovery, and rejected unaccepted or changed sources. The deferred test blocks queue completion with a fixture trigger, verifies retained ownership and unchanged receipt/generation/execution identity, removes the trigger, and observes one canonical advance. The meaningful [RED](../evidence/review-storage/diagnostics/post-accept-result-boundary-2026-12-10/red.log) and [GREEN](../evidence/review-storage/diagnostics/post-accept-result-boundary-2026-12-10/green.log) are retained.

The [four-specialist proposal-readiness review](115-postgresql-review-storage-and-search.review/proposal-readiness-review.md) is **Ready**, with no P0–P3 findings, for draft MD5 `4dd952baa6f2acf18859ef423c9a7b29`. The proposal specifies `native_logical_v1` inside the signed daemon. Production admission continues to require the separate native qualification evidence.

## Load

**RUNNING — placement is not yet qualified.** Run-06 is collecting the complete twelve-window comparison on the current source and executable. Its final paired comparison and qualification receipt are pending; earlier candidates' windows do not qualify this run.

The registration requires three balanced pairs per tier on this one executable, with tier order ten then one and arm order `SP`, `PS`, `SP`. Each review run has twenty publication waves. Every window includes forty timed approve/retry commands, held-reader contention, accepted-history hash/source checks and durable command results. The saturated tier uses twenty native ACP peer processes: ten Codex, eight Claude and two Gemini.

The primary interval starts at native HTTP handler entry and ends after durable SQLite acceptance and receipt readiness. Command response and durable effect p95/p99, writer queue/lock waits, required-list latency, search visibility during continued publications, SQLite WAL/checkpoint, PostgreSQL WAL/dead rows/vacuum, CPU, RSS and disk are recorded separately. New failed native work items fail collection and retain a diagnostic database.

Collection permits 1800 seconds per window, a four-hour load driver and a five-hour server-attestation cap. Qualification still applies the registered full-publication p95 control comparison at ten runs, command response/effect p95/p99 control bounds, command p95 below 2 s, DB2 within 30 s, writer/list p95 below 500 ms and SQLite WAL below 128 MiB. Any failed qualification condition retains SQLite admission.

## Recovery

**Local recovery budgets passed on run-06.** The [measured record](../evidence/review-storage/native-matrix-2026-12-10/run-06/recovery-measurements.json) reports:

| Observation | Measured | Approved budget |
|---|---:|---:|
| Backup pause | 498.252917 ms | 60,000 ms |
| Restore with archive | 160.614917 ms | 120,000 ms |
| Restore without the later archive | 167.217666 ms | 120,000 ms |
| Archive lag | 11 ms | RPO 60,000 ms |
| Available disk | 105,799,786,496 bytes | At least 10 GiB |
| New paid services | 0 | 0 |

The fixture captures A, accepts and archives B, restores independently, then proves a specific held gap at generation 3 after loss of later unarchived C. The record confirms preservation of the prior verified backup and post-backup source revocation. The capture is 3,091,917 bytes; these observations describe the small local trial and do not establish production-scale RPO/RTO.

Production export is `native_logical_v1`, executed by SQLx inside the signed daemon with the separately protected read-only backup identity. Production credentials stay out of `pg_dump`, subprocess arguments and temporary secret files. Legacy dump and trust-pool tests are fixture paths. Missing backup provisioning rejects backup rather than falling back to the runtime role.

## Diagnostic history

These earlier results belong to their recorded candidates and do not qualify run-06.

| Date | Recorded failure and resulting correction | Evidence |
|---|---|---|
| 2026-12-10 | Signed backup probe rejected post-read ACL verification using the runtime descriptor. The selected role descriptor now survives both checks. | [Native signoff failure](../evidence/review-storage/native-signoff-2026-12-10/failure.json) |
| 2026-12-10 | Saturated load exposed already accepted invocations requeued after projection timeout, then rejected by closed-claim recovery. Exact accepted-attempt completion was added. | [Failed native-measured receipt](../evidence/review-storage/native-measured-2026-12-10/receipt.json), [saved identities and trace](../evidence/review-storage/diagnostics/native-scope-failure-2026-12-10/failed-work-items.json) |
| 2026-12-10 | Matrix run-02 exposed a post-accept `projection.invalidation.mark_consumed` timeout whose wording bypassed the transient classifier. Shared result-boundary reconciliation and typed deferred completion now precede classification. | [Run-02 native failure](../evidence/review-storage/native-matrix-2026-12-10/run-02/load/10-1-S/native-failure.json), [boundary regression evidence](../evidence/review-storage/diagnostics/post-accept-result-boundary-2026-12-10/source-record.json) |
| 2026-12-10 | Run-04 passed 155 selected native tests and recovery, then failed load during `10-2-P` after two completed windows: 800 accepted publications, 80 commands and 80 verified durable effects. Pre-accept storage-unavailable and queued-writer failures drove the prepared-invocation recovery correction; later log events are not a final durable failure count. | [Failed gate receipt](../evidence/review-storage/native-matrix-2026-12-10/run-04/receipt.json), [failure assessment](../evidence/review-storage/native-matrix-2026-12-10/run-04/load-failure-assessment.json), [completed-window comparison](../evidence/review-storage/native-matrix-2026-12-10/run-04/load/comparison.json) |
| 2026-12-10 | Run-05 passed 163 selected native tests but was superseded with zero completed load windows after P113 source-authorization/security and MCP/GraphQL dependencies changed. It provides no placement qualification. | [Native summary](../evidence/review-storage/native-matrix-2026-12-10/run-05/native-stage-summary.json), [superseded record](../evidence/review-storage/native-matrix-2026-12-10/run-05/superseded.json) |

## Admission and remaining work

New runs retain `sqlite_indexed_v1`. Admission requires current source and compiled-source agreement, the exact executable hash, registered budgets, passed behavior/load/recovery, a verified production backend and eligible native credential proof. Private signed synthetic Keychain overrides remain production-ineligible. Search quality and user-facing search admission remain separate decisions.

The completing owner must record run-06's exact-source qualification receipt and complete paired comparison. **HOLD** remains in force while the complete placement comparison is pending and production eligibility is false. PostgreSQL selection, default enrollment, `Implemented/Ready` and proposal retirement remain withheld.
