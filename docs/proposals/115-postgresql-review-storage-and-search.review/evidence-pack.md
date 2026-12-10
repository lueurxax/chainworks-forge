# P115 proposal evidence pack

Facts only. Router judgement and findings belong in the routing record, never in this dispatched pack.

Proposal: `docs/proposals/115-postgresql-review-storage-and-search.md`  
Proposal md5: `4dd952baa6f2acf18859ef423c9a7b29`  
Proposal SHA-256: `b457998dd9c9c80f7e8f64ca4e0e2db407e394bdfbd3ace6df457d666dae1d25`  
Mode: `proposal-readiness`  
Verified on: 2026-12-10  
Working tree: dirty, with concurrent unrelated Swift and Rust work. This review reads the current proposal and narrowly mapped sources; it runs no builds, services or load. The proposal has 152 physical lines.

## A. Proposal and adjacent contracts

| ID | Source | Observed statement |
|---|---|---|
| DOC-01 | [P115 scope](../115-postgresql-review-storage-and-search.md#выбор-хранилища) | PostgreSQL is a candidate for review history and text; SQLite keeps command/queue/public-generation acceptance. The control is SQLite with one writer and a separate rebuildable search index. Placement requires the prescribed comparison. |
| DOC-02 | [Preparation](../115-postgresql-review-storage-and-search.md#подготовка-и-атомарное-принятие), lines 25–35 | A private candidate and renewable lease precede remote durability. SQLite settlement rechecks original receipt, read/write set, source policy, execution, lease and route epoch; it allocates the public generation and commits the full accepted bundle, metadata, explicit absences, event and original receipt atomically. Independent siblings may share a base. |
| DOC-03 | [Reads and repair](../115-postgresql-review-storage-and-search.md#точное-чтение-ремонт-и-недоступность), lines 37–51 | Exact URI uses producing generation; snapshot generation is distinct. Required remote bytes are verified outside the writer. Two-second dependency bound; distinct unavailable/missing/integrity errors; denied and absent look identical. Dependency startup failure preserves SQLite/API service. |
| DOC-04 | [Search](../115-postgresql-review-storage-and-search.md#поиск-и-права-источников), lines 53–63 | Authorization for every contributing source precedes matching/rank/snippet/count/pages. Checkpoint is contiguous, opaque cursor freezes permitted applied results and expires in ten minutes or on revocation. Public coverage is authorized-snapshot complete or lagging; global checkpoint is privileged. |
| DOC-05 | [Cleanup and recovery](../115-postgresql-review-storage-and-search.md#защита-подготовки-и-уборка), lines 65–83 | Renewable preparation lease60s and reader/approval/backup protection fence cleanup. Durable backup barrier freezes remote preparation/acceptance/transfers/cleanup while accepted reads and unrelated SQLite work continue. SQLite online backup, deterministic native_logical_v1 export inside signed daemon through backup role, scoped body archive and independent restore verification precede last-good promotion. Later archive loss gives explicit gap/hold; current source revocations apply. |
| DOC-06 | [Route transfer](../115-postgresql-review-storage-and-search.md#маршрут-запуска-и-обратный-перенос), lines 85–93 | SQLite stores backend/epoch/admission. Transfer freezes and increments epoch, fences old candidates, verifies generations/receipts/absences/permissions/approvals and commits route by CAS. Defaults stay SQLite; compatible old-route reading survives disable; downgrade requires verified transfer and schema compatibility. |
| DOC-07 | [Credential boundary](../115-postgresql-review-storage-and-search.md#доступ-daemon-к-postgresql), lines 95–99 | Signed hardened daemon alone reads protected Keychain credentials. Runtime, migration and backup roles differ. Provider probes/executions use an environment allowlist. Synthetic Keychain and connection denial are admission obligations. |
| DOC-08 | [Native trial](../115-postgresql-review-storage-and-search.md#проверка-вернётся-ли-проблема-с-базой), lines 101–123 | One exact daemon, same transport/scheduler/data/DbWriter, at least3 balanced pairs at1and10runs/20ACP peers. Primary full-publication endpoint is API arrival→durable SQLite acceptance/receipt. Separate command response/effect p95/p99, DB2 visibility/queued commands≤30s under continued writes, writer/list health and WAL criteria, recovery budgets, RU/EN top3/citation control and source integrity. |
| DOC-09 | [Acceptance and rollout](../115-postgresql-review-storage-and-search.md#детерминированная-приёмка), lines 125–152 | Deterministic sibling/replay/outage/policy/backup/transfer/projection/secret/binary cases. Sidecar on approved payload top level. Semantic gate is review-storage. Declaration lint is structural only; PostgreSQL needs behavior/load/recovery/budgets; user-facing search admission is separate. |
| DOC-10 | [Review context](../../reference/review-context.md), [P117](../117-versioned-forge-api-without-intermediate-files.md), [P116](../116-immutable-human-approval-presentations.md) | The implemented review-context contract owns accepted review identities, source permissions and exact fragments. P117 owns versioned API transport, original command replay, pinned accepted inputs and native DB1–DB3 obligations. P116 pins exact approved parts and requires current access when opening them. |

## B. Baseline

| ID | Source | Status and observed scope |
|---|---|---|
| BASE-01 | [Intake baseline](../../../.review-baselines/current-system-baseline.md), [current inventory](../../reference/current-system-baseline.md), [storage reference](../../reference/review-storage.md) | Partially refreshed. Intake's Goose-era runtime paragraph is stale for this slice. Current inventory and Rust sources identify native ACP daemon, DbWriter, SQLite and scoped review-storage ownership. No unrelated Swift baseline refresh was performed. |

## C. Prior artifacts

| ID | Artifact | Status |
|---|---|---|
| ART-01 | [Previous review](proposal-readiness-review-2026-12-09.md), [previous evidence](evidence-pack-2026-12-09.md) | Superseded for current source/draft. They reviewed md5 ed398687be61f0ab749c5ddf201629f4. Current md5 differs. Prior findings F1–F9 and their document resolutions are preserved there. |
| ART-02 | Intake integration context/research pack | Missing: no proposal integration-context.md or research-pack.md. Narrow current source ownership is available below. No new external research question is required for this pass. |

## D. Current static code map

| ID | Source | Observed owner |
|---|---|---|
| MAP-01 | [Cargo manifest](../../../control-plane/Cargo.toml), [DbWriter](../../../control-plane/crates/db/src/writer.rs), [registry](../../../control-plane/crates/db/write-operation-registry.toml) | Nine-crate Rust/Tokio daemon workspace. SQLx enables SQLite, PostgreSQL and Rustls. Registered writer owns SQLite mutations. |
| MAP-02 | [workflow_outputs](../../../control-plane/crates/db/src/repos/workflow_outputs.rs), [candidates](../../../control-plane/crates/db/src/review_storage/candidates.rs) | Native prepare/reserve/publish_postgres/mark_prepared precede commit_prepared_tx. Receipt lookup precedes remote work and repeats in acceptance. Remote body preparation occurs outside writer. |
| MAP-03 | [bodies](../../../control-plane/crates/db/src/review_storage/bodies.rs), [cache](../../../control-plane/crates/db/src/review_storage/body_cache.rs), [prefetch](../../../control-plane/crates/db/src/review_storage/validation_prefetch.rs) | Scope-qualified raw bytes; verified memory-only transaction cache; bounded independent prefetch. Existing UTF-8 output adapter remains separately available. |
| MAP-04 | [review collector](../../../control-plane/crates/engine/src/orchestrator/versioned_review.rs), [workflow records](../../../control-plane/crates/engine/src/workflow_records.rs), [executor](../../../control-plane/crates/engine/src/executor.rs) | Existing engine producers and settlement own accepted review bundles; they call the common prepared workflow-output path. |
| MAP-05 | [Search](../../../control-plane/crates/db/src/review_storage/search.rs), [source policy](../../../control-plane/crates/db/src/repos/review_source_access.rs) | Shared source-authorized search implementation, accepted-event projector, per-origin index identity and cursor snapshots. MCP/GraphQL share this owner. |
| MAP-06 | [Routes](../../../control-plane/crates/db/src/review_storage/routes.rs), [recovery](../../../control-plane/crates/db/src/review_storage/recovery.rs), [legacy](../../../control-plane/crates/db/src/review_storage/legacy.rs) | Route CAS, legacy backfill, coordinated recovery and independent logical verification exist in current working tree. NativeLogicalExport declares native_logical_v1; external pg_dump remains a fixture/legacy path. |
| MAP-07 | [MCP tools](../../../control-plane/crates/mcp-server/src/tools/review_storage.rs), [GraphQL readers](../../../control-plane/crates/graphql-server/src/review_context.rs) | Native search/read/route/transfer/backup/admission tools and read-only queries are present. Management is restricted to global operators; scoped readback excludes global diagnostics. |
| MAP-08 | [Daemon loader](../../../control-plane/crates/daemon/src/review_storage.rs), [ACP environment](../../../control-plane/crates/acp/src/storage_credentials.rs), [launch/probe](../../../control-plane/crates/acp/src/adapters/mod.rs) | Native signature/ACL/protected TLS binding; fixed runtime/migration/backup identities. Both child launch and capability probe call env_clear plus provider_environment; explicit PG/storage overrides are rejected. |
| DATA-01 | SQLite migrations [116](../../../control-plane/crates/db/migrations/116_review_storage.sql), [117](../../../control-plane/crates/db/migrations/117_review_storage_lifecycle.sql), [118](../../../control-plane/crates/db/migrations/118_review_storage_admission.sql), [119](../../../control-plane/crates/db/migrations/119_workflow_output_approval_link_intents.sql) | Additive route/candidate/acceptance/search/lifecycle/admission metadata and private system approval intent. Public generation authority stays local. |

## E. Operational artifacts

| ID | Source | Observed contract |
|---|---|---|
| OPS-01 | [Declaration](../../evidence/rollout-contract/review-storage/rollout-contract.json), [design fixtures](../../evidence/rollout-contract/review-storage/README.md) | review_storage_v1 declaration names review-storage gate, metrics, readback lanes, holds and rollback. Design fixtures declare expected outcomes, not observed runtime success. |
| OPS-02 | [Gate registration](../../../scripts/test-gate.sh), [native driver](../../../scripts/review-storage-gate.py), [paired load](../../../scripts/review-storage-load.py), [gate reference](../../reference/test-gates.md#review-storage) | Semantic gate is registered. Driver uses managed Cargo and isolated pinned PostgreSQL17; it records source/build/budget binding and dispatches native behavior, SIGKILL matrix, bilingual, recovery, native credentials and paired loads. Harness compares native placements with actual ACP peers and operator APIs. Python here is gate-driver implementation evidence; the proposed service contract belongs to Rust. |
| OPS-03 | [Approved budgets](../../evidence/review-storage/trial-budgets.json), [engine admission](../../../control-plane/crates/engine/src/review_storage_activation.rs) | Approved local tuple: RPO60s, RTO120s, backup pause60s,10GiB minimum free disk,no new paid service. Engine executes fixed server-owned gate, verifies source/executable/production eligibility and separates placement/search targets; caller success/report flags are not accepted. |
| OPS-04 | [Acceptance index](../../evidence/review-storage/README.md), [current candidate](../../evidence/review-storage/native-measured-2026-12-10/source-snapshot.json) | Native implementation qualification is ongoing separately on a frozen candidate. This static proposal review records no build/run rows and makes no runtime success or production-enable claim. |

## F. Fingerprint

| Type | Tags | Evidence IDs | Confidence | Observation |
|---|---|---|---|---|
| Stack | rust-backend, shared-api | DOC-01–03,DOC-09–10,MAP-01,MAP-07 | High | Rust daemon owns acceptance and shared MCP/GraphQL contracts. |
| Surface | architecture,persistence,state-management,concurrency | DOC-02,DOC-05–06,MAP-02–04,DATA-01 | High | Private preparation and local public settlement cross two databases and scoped bodies. |
| Surface | api-contract,auth,security-boundary | DOC-03–04,DOC-07,MAP-07–08 | High | Reads/search carry exact generation/source access and service-only credentials. |
| Surface | background-work,performance-hot-path,telemetry | DOC-03–04,DOC-08,MAP-05,OPS-02 | High | Independent bounded projector, native full-publication and command-effect measurement. |
| Surface | migration,rollout,rollback | DOC-05–06,DOC-09,DATA-01,OPS-01–03 | High | Additive local metadata, frozen transfer, verified restore and guarded enrollment. |
| Risk | idempotency,data-loss,availability-sensitive | DOC-02–03,DOC-05–06 | High | Original replay, crash boundaries, physical loss, archive gaps and dependency hold are specified. |
| Risk | privacy-sensitive,security-sensitive,backward-compatibility | DOC-03–07,DOC-10,MAP-07–08 | High | Source intersections, credential exclusion and stable historical references are specified. |
| Risk | latency-sensitive,operability-sensitive | DOC-08–09,OPS-01–03 | High | Placement depends on native full-publication latency, commands, recovery and budgets. |

## G. Evidence gaps

No static ownership gap blocks routing. Missing proposal-local integration context is covered narrowly by MAP-01–08. The separate ongoing runtime trial is not a proposal-readiness evidence requirement. No build, service, benchmark or load command was run for this review.
