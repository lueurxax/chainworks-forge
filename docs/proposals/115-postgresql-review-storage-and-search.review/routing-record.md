# P115 routing and synthesis record

Never dispatched. Router judgement only. 2026-12-10; proposal-readiness; reviewed md5 4dd952baa6f2acf18859ef423c9a7b29.

## Selected reviewers

| Reviewer ID | Evidence IDs | Reason | Agent / rubric |
|---|---|---|---|
| rust_arch_reviewer | DOC-02–06,MAP-01–06,DATA-01 | Native preparation/acceptance ownership, atomicity, scoped bodies, routes and recovery | Matching .codex role; rust-architecture-rubric |
| rust_security_reviewer | DOC-03–07,MAP-05,MAP-07–08 | Multi-source search privacy, restore revocation, signed-daemon/provider credential boundary | Matching .codex role; rust-security-rubric |
| api_contract_reviewer | DOC-02–04,DOC-06,DOC-10,MAP-02,MAP-07 | Original receipt, generation/snapshot semantics, typed failures and opaque pagination | Matching .codex role; api-contract-rubric |
| observability_rollout_reviewer | DOC-05–06,DOC-08–09,OPS-01–04 | Verified recovery point, placement thresholds, budgets, hold/readback and rollback | Matching .codex role; observability-rollout-rubric |

Four selected; target2–4, hard cap5. Config: built-in registry merged with .codex/reviewers/chainworks-execution-truth.yaml and .codex/review-router.yaml; no .claude fallback. Intake tree dirty; no source mutations or runtime commands by this review. Each reviewer receives the whole facts-only pack, exact proposal, one rubric and matching repo role. No reviewer receives this record, prior findings or other specialist outputs. Dispatch uses up to two concurrent child slots as they become available; each pass uses a fresh context. The first architecture/security pair overlaps, API then uses the released slot, and rollout runs when a slot is free.

## Routing rationale

The six built-in mandatory firings exceed the cap: Rust architecture, reliability, performance, security, API and observability/rollout. The minimum P0-capable set is four: durable two-store acceptance and recovery ownership (architecture); source/credential exposure (security); exact identity/version/replay contracts (API); last-good backup, migration/rollback and fail-closed admission (rollout). A fifth adds no uncovered P0-capable proposal surface. Security wins discipline overflow; the selected architecture and rollout rubrics also examine atomicity, async ownership, deterministic failure proof and operational thresholds.

| Reviewer ID | Why it fired | Reason | Surface left without a dedicated specialist |
|---|---|---|---|
| rust_reliability_reviewer | background-work,concurrency,idempotency,availability-sensitive (DOC-02–06) | cap overflow | Cancellation/backpressure/retry mechanics; atomicity and recovery contracts are examined by architecture/API/rollout |
| rust_performance_reviewer | performance-hot-path,latency-sensitive (DOC-08,OPS-02) | cap overflow | Rust allocation/serialization/streaming cost; matched endpoint/protocol/thresholds are examined by rollout |

| Reviewer ID | Why not selected | Evidence IDs |
|---|---|---|
| apple_arch_reviewer / macos_ui_reviewer | No Swift state/view/interaction change; macOS supplies host signing and operator shell | DOC-01,MAP-01,MAP-07 |
| chainworks_execution_truth_reviewer | Optional truth pass overlaps native architecture and exact API contract; no added cross-stack execution change | DOC-02,MAP-02,MAP-04,DATA-01 |
| python_reviewer | Python is present gate/load driver implementation, not a separately proposed service/language contract; native proof/admission protocol belongs to rollout | OPS-02 |
| product_reviewer | Operational placement thresholds rather than adoption/prioritization/product KPI; not explicitly requested | DOC-08–09 |

No P0-capable stated contract is left without a selected owner. The dedicated reliability/performance coverage gaps are retained explicitly and not represented as full specialist coverage.

## State and failure coverage matrix

| State / failure class | Proposal coverage | Evidence IDs | Gap / risk | Reviewer owner |
|---|---|---|---|---|
| Entry / setup | Ready: native owner, additive schema, default SQLite and explicit admission | DOC-01,DOC-06,DOC-09,MAP-01,DATA-01 | None for document | architecture,rollout |
| Happy path | Ready: private durable preparation and atomic public acceptance | DOC-02,MAP-02,MAP-04 | None for document | architecture,API |
| Loading / in-flight | Ready: candidate lease, reader/backup pins, lagging coverage and independent projector | DOC-03–05,MAP-03,MAP-05 | None for document | architecture,rollout |
| Timeout / cancellation | Ready:2s remote bound,60s lease and budgeted cancel/restart of backup | DOC-03,DOC-05,OPS-03 | No separate reliability specialist pass | architecture,rollout |
| Retry / replay / idempotency | Ready: original receipt before remote access, inside settlement, after later head/restart/outage | DOC-02,DOC-06,DOC-09,MAP-02 | None for document | API,architecture |
| Persistence / migration | Ready: local authority, scoped bodies, additive schema and compatibility refusal | DOC-02,DOC-05–06,MAP-03,DATA-01 | None for document | architecture,rollout |
| Auth / permission failure | Ready: every-source intersection, revocation, denied/absent parity, daemon credentials | DOC-03–07,DOC-10,MAP-07–08 | Actual same-UID local file isolation not established by this static pass | security,API |
| Dependency failure | Ready: lazy remote use, dependent hold and continuing SQLite/API service | DOC-03,MAP-03,MAP-06 | None for document | architecture,rollout |
| Rollback / recovery | Ready: independently verified A, separately archived B, explicit gap, route-epoch CAS | DOC-05–06,MAP-06 | None for document | architecture,rollout |
| Observability / support | Ready: safe error/request IDs, readback lanes, measured endpoints and admission reasons | DOC-03,DOC-08–09,MAP-07,OPS-01–03 | No separate Rust performance specialist pass | API,rollout |

## Proposal completeness matrix

| Dimension | Status | Evidence IDs | Notes |
|---|---|---|---|
| Problem and target user | Ready | DOC-01,DOC-08 | Operator needs concurrent review history; placement is a hypothesis requiring native evidence |
| Scope and non-goals | Ready | DOC-01,DOC-05–06,DOC-09 | Review data only; command/queue/public-generation authority stays SQLite; PITR is separate |
| Current-system fit | Ready | BASE-01,MAP-01–08 | Affected Rust/native API sources replace stale intake-baseline slice |
| Data / state model | Ready | DOC-02,DOC-05–06,DATA-01 | Candidate/public generation, scoped bodies, absences, routes and backup state have owners |
| API / contract compatibility | Ready | DOC-02–04,DOC-06,DOC-10 | Exact versus snapshot generations, stable receipt, typed errors and opaque cursors |
| Runtime / concurrency semantics | Ready | DOC-02–06 | Independent siblings, read/write set, writer boundary, renewable leases, asynchronous projection |
| Failure handling | Ready | DOC-03,DOC-05–06,DOC-09 | Outage, integrity, lost reply, crash, incomplete backup and archive gaps specified |
| Security / privacy / auth | Ready | DOC-03–07,DOC-10,MAP-07–08 | Current source policy and daemon-only credential contract; inherited review-context file-scope requirement |
| Migration / rollout / rollback | Ready | DOC-06,DOC-09,DATA-01,OPS-01–03 | Additive metadata, compatible registered route, transfer CAS and fail-closed admission |
| Observability / diagnostics | Ready | DOC-03,DOC-08–09,OPS-01–03 | Safe typed failures, request ID, operational metrics and four readback lanes |
| Test / proof gate | Ready | DOC-08–09,OPS-01–03 | Semantic review-storage gate, deterministic cases, paired native trial and predeclared budgets |
| Product metrics / decision checkpoint | Ready | DOC-08–09,OPS-03 | Product KPIs not applicable; operational placement/search checkpoints are explicit |

## Findings ledger

All four independent reviewers returned no P0–P3 findings on md54dd952baa6f2acf18859ef423c9a7b29. Ledger has zero surviving, merged or severity-adjusted findings. No findings were predicted before dispatch.

## Specialist disagreements

None. Architecture and rollout note missing proposal-local context/research artifacts, covered by the narrow source map. Security retains an implementation-evidence limit for local file isolation under the implemented [review-context delivery boundary](../../reference/review-context.md#delivery-boundary); it does not mark a P115 document defect. No tag was retro-promoted.
