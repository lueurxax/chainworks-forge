# P115 proposal-readiness review

Proposal: [PostgreSQL for review history and search](../115-postgresql-review-storage-and-search.md)  
Reviewed proposal md5: 4dd952baa6f2acf18859ef423c9a7b29  
Reviewed proposal SHA-256: b457998dd9c9c80f7e8f64ca4e0e2db407e394bdfbd3ace6df457d666dae1d25  
Mode: proposal-readiness  
Date: 2026-12-10  
Verdict: **Ready**  
Confidence: High for documented contracts and current source ownership  
Evidence completeness: Complete for the proposal-readiness gate

Four fresh independent specialists found no P0–P3 defects in the exact current draft. The document defines local acceptance authority, source-authorized reading/search, native logical recovery, fenced transfer, daemon credentials and measurable conditions for PostgreSQL selection. This is specification readiness: production admission still requires the separate executed behavior/load/recovery, credential and source/build proofs.

The proposal is 152 physical lines. This pass replaces the prior reviewed md5 ed398687be61f0ab749c5ddf201629f4. The [previous report](proposal-readiness-review-2026-12-09.md) and [previous facts](evidence-pack-2026-12-09.md) are preserved as historical artifacts. The current draft uses the semantic review-storage gate and aligns logical backup with native_logical_v1 through a separate backup identity inside the signed daemon.

## Selected reviewers

| Reviewer ID | Why selected | Evidence IDs |
|---|---|---|
| rust_arch_reviewer | Private preparation/local acceptance, raw bytes, storage/recovery and crate ownership | DOC-02–06,MAP-01–06,DATA-01 |
| rust_security_reviewer | Multi-source privacy, restore revocation, signed-daemon/provider credential boundary | DOC-03–07,MAP-05,MAP-07–08 |
| api_contract_reviewer | Original receipt, generation/snapshot semantics, typed failures and opaque pagination | DOC-02–04,DOC-06,DOC-10,MAP-02,MAP-07 |
| observability_rollout_reviewer | Verified recovery point, placement thresholds, budgets, hold/readback and rollback | DOC-05–06,DOC-08–09,OPS-01–04 |

Each fresh context received the whole facts-only pack, exact proposal, one rubric and matching .codex role. Dispatch used up to two concurrent available child slots; architecture/security overlapped, then available slots served API and rollout. No specialist received router judgement, previous findings or another specialist's output. All four confirmed the current MD5 and returned zero P0–P3 findings.

## Rejected close alternatives

| Reviewer ID | Why not selected | Evidence IDs |
|---|---|---|
| apple_arch_reviewer / macos_ui_reviewer | No Swift state/view/interaction change; macOS supplies host signing and operator shell | DOC-01,MAP-01,MAP-07 |
| chainworks_execution_truth_reviewer | Optional truth pass overlaps native architecture and exact API contract; no added cross-stack execution change | DOC-02,MAP-02,MAP-04,DATA-01 |
| python_reviewer | Python is present gate/load driver implementation, not a separately proposed service/language contract; native proof/admission protocol belongs to rollout | OPS-02 |
| product_reviewer | Operational placement thresholds rather than adoption/prioritization/product KPI; not explicitly requested | DOC-08–09 |

## Mandatory reviewers not dispatched

Six built-in reviewers fire; cap-overflow selection uses the minimum set covering the stated P0-capable surfaces. Atomicity/restore ownership, exact public identity, source/credential confidentiality and fail-closed migration/admission each have a selected owner. A fifth reviewer adds no uncovered P0-capable proposal contract.

| Reviewer ID | Why it fired | Reason | Surface left without a dedicated specialist |
|---|---|---|---|
| rust_reliability_reviewer | background-work,concurrency,idempotency,availability-sensitive (DOC-02–06) | cap overflow | Cancellation/backpressure/retry mechanics; atomicity and recovery contracts are examined by architecture/API/rollout |
| rust_performance_reviewer | performance-hot-path,latency-sensitive (DOC-08,OPS-02) | cap overflow | Rust allocation/serialization/streaming cost; matched endpoint/protocol/thresholds are examined by rollout |

## Fingerprint

| Tag type | Tags | Evidence IDs |
|---|---|---|
| Stack | rust-backend,shared-api | DOC-01–03,DOC-09–10,MAP-01,MAP-07 |
| Surface | architecture,persistence,state-management,concurrency | DOC-02,DOC-05–06,MAP-02–04,DATA-01 |
| Surface | api-contract,auth,security-boundary | DOC-03–04,DOC-07,MAP-07–08 |
| Surface | background-work,performance-hot-path,telemetry | DOC-03–04,DOC-08,MAP-05,OPS-02 |
| Surface | migration,rollout,rollback | DOC-05–06,DOC-09,DATA-01,OPS-01–03 |
| Risk | idempotency,data-loss,availability-sensitive | DOC-02–03,DOC-05–06 |
| Risk | privacy-sensitive,security-sensitive,backward-compatibility | DOC-03–07,DOC-10,MAP-07–08 |
| Risk | latency-sensitive,operability-sensitive | DOC-08–09,OPS-01–03 |

All recorded tags have High confidence from quoted document contracts and mapped source owners. No reduced-confidence trigger was used.

Baseline status: Partially refreshed; stale Goose-era intake paragraph replaced narrowly with current Rust/native storage sources.  
Evidence pack: [Facts-only evidence pack](evidence-pack.md)  
Routing record: [Selections, coverage and synthesis](routing-record.md)  
Research pack: Not used; no unresolved external question needed for this pass.  
Config layer used: Built-in registry plus .codex/reviewers/chainworks-execution-truth.yaml and .codex/review-router.yaml; no .claude fallback.  
Leading metric / guardrail product metric: N/A; operational rather than product decision.  
Decision checkpoint: The proposal requires at least three balanced native paired trials per concurrency tier on one exact daemon, full-publication p95 win at ten runs, command response/effect bounds, DB2 visibility/pending-command bounds, accepted-history/recovery parity and predeclared operating budgets. RU/EN top3 and verifiable-citation comparison controls a separate search admission decision. Current approved local budgets are RPO 60 s, RTO 120 s, backup pause 60 s, minimum 10 GiB and no new paid service.

## Findings

No P0–P3 findings remain on the reviewed draft. No findings were merged or re-rated, and the specialists had no cross-discipline disagreement.

## Previous nine findings

| Previous finding | Current document resolution |
|---|---|
| F1: complete review-pass acceptance | Private candidate, read/write-set check, atomic SQLite acceptance, original receipt before remote access and inside settlement |
| F2: repair outside writer | Local metadata/verified contract fields; bounded prefetch and recheck before mutation; unrelated SQLite service preserved |
| F3: source-authorized search | Every contributing source authorized before matching/ranking/snippets/count/pages; revocation/cursor invalidation |
| F4: verified recovery point | Durable barrier, native logical export, independent restore/reference verification, later verified application archive and explicit gap |
| F5: fenced route transfer | SQLite epoch/freezing/CAS, exact history/receipt/absence/source-right/approval verification and restart semantics |
| F6: complete placement endpoint | Same-build native full arrival→accepted receipt measurement; separate replay/response/effect/freshness metrics and matched control |
| F7: executable rollout declaration | Top-level sidecar, semantic review-storage gate, metrics/holds/readback/rollback and fail-closed admission |
| F8: contiguous search progress | Contiguous applied prefix, authorized completeness and opaque policy-bound frozen cursor |
| F9: service credentials | Signed-daemon Keychain, protected role-specific connection binding, separate roles, provider environment allowlist and negative probes |

## Evidence gaps and limits

| Gap / limit | Effect | Next artifact |
|---|---|---|
| Proposal-local integration-context.md and research-pack.md absent (ART-02) | Not a static routing blocker: MAP-01–08 supply the affected ownership; no external research question remains | Refresh context only if affected ownership changes |
| Full same-UID ACP isolation for scoped local bodies, archives and temporary restore not traced by this pack | Security reviewer confirms the implemented [delivery boundary](../../reference/review-context.md#delivery-boundary) requires equivalent file-scope rights and hold when unavailable (DOC-10). This review confirms that contract, not its complete enforcement | Implementation security evidence for the inherited file-scope boundary; retain hold if unavailable |
| Native qualification still separate (OPS-04) | Does not block proposal-readiness and is not certified here; no implementation/production-ready claim | [Executed acceptance receipts](../../evidence/review-storage/README.md) |

## State and failure coverage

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

## Proposal completeness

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

## Notes on validation

This proposal-readiness review ran no build, daemon, benchmark, load, simulator or fuzz command. Those proofs belong to the separate semantic native gate required by the proposal. This Ready verdict does not enable PostgreSQL or search, attest runtime parity, retire P115, or replace its implementation audit.
