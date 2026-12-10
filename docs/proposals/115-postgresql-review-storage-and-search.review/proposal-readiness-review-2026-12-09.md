# P115 proposal-readiness review

**Verdict — Ready.** The updated proposal resolves the nine findings in the previous review. Four fresh specialist passes found no remaining P0–P3 proposal defects. PostgreSQL admission depends on the specified native acceptance gate, placement experiment and operating budgets.

Reviewed proposal md5: ed398687be61f0ab749c5ddf201629f4

| Review field | Result |
|---|---|
| Proposal | [P115. PostgreSQL for review history and search](../115-postgresql-review-storage-and-search.md), 152 physical lines |
| Mode and date | `proposal-readiness`, 2026-12-09 |
| Confidence | High for the proposal contracts and current source ownership |
| Evidence completeness | Complete for the proposal-readiness gate |
| Baseline status | Partially refreshed from the affected Rust sources, the implemented review-context contract and current P117 contract and the cited historical experiments |
| Evidence pack | [Facts, source map and fingerprint](evidence-pack.md) |
| Research pack | None. The PostgreSQL 17 durability and recovery documentation was checked for the backup decisions. |
| Config layer used | Built-in registry plus [.codex/reviewers/chainworks-execution-truth.yaml](../../../.codex/reviewers/chainworks-execution-truth.yaml) and [.codex/review-router.yaml](../../../.codex/review-router.yaml) |
| Leading and guardrail product metrics | N/A. The proposal's decision is operational. |
| Decision checkpoint | At least three balanced native paired trials per concurrency tier. The primary endpoint runs from fresh publication arrival through durable SQLite acceptance and receipt. PostgreSQL must satisfy the registered full-publication rule at ten runs, P117 DB1/DB2, command-effect bounds, history/restore parity and predeclared budgets. User-facing bilingual search has its own quality decision. [Placement criteria](../115-postgresql-review-storage-and-search.md#проверка-вернётся-ли-проблема-с-базой) |

## Findings

No P0–P3 findings remain on the reviewed draft. This verdict covers specification readiness. The native handlers, registered behavioral gate, load comparison and operating-budget values are assigned to the implementation and admission stages in the proposal.

## Resolution of the previous nine findings

The previous report reviewed md5 `11758cdff4d3d9d9da032e57ca0cd888`. These rows record the document changes and their specified acceptance cases.

| Previous finding | Status | Revised contract and proof obligation |
|---|---|---|
| F1 · P1 · Complete review-pass acceptance | Addressed | Private candidate ID, public generation allocated at settlement, read/write-set conflict rules, source-policy check, and receipt lookup before PostgreSQL and inside SQLite acceptance. Fixtures cover siblings, conflicts, three-source pass rollback and replay during a PostgreSQL outage. [Acceptance](../115-postgresql-review-storage-and-search.md#подготовка-и-атомарное-принятие) |
| F2 · P1 · Repair outside the writer | Addressed | Local indexing fields and precomputed contract fields stay available. Repair prefetches outside the writer and rechecks the pinned route/version before mutation. Typed failures preserve service for unrelated SQLite runs. [Reading and repair](../115-postgresql-review-storage-and-search.md#точное-чтение-ремонт-и-недоступность) |
| F3 · P1 · Search source permissions | Addressed | Each segment inherits all contributing source permissions. Authorization precedes matching, ranking, excerpts, totals and pages. Revocation invalidates caches and cursors. [Search](../115-postgresql-review-storage-and-search.md#поиск-и-права-источников) |
| F4 · P1 · Verified recovery point | Addressed | A durable backup barrier protects PostgreSQL publications and cleanup. Coordinated logical capture, independent restore and full reference verification precede the last-good marker. Later recovery uses a separately verified application archive. [Recovery](../115-postgresql-review-storage-and-search.md#резервная-точка-и-восстановление) |
| F5 · P1 · Route transfer | Addressed | SQLite owns the route and epoch. Freezing increments the epoch and fences old candidates. Verification includes all generations, receipts, optional absences, effective source rights and approval pins before route CAS. [Transfer](../115-postgresql-review-storage-and-search.md#маршрут-запуска-и-обратный-перенос) |
| F6 · P1 · Placement latency endpoint | Addressed | Full fresh-publication time determines placement. Replay, metadata, command response, command effect and search freshness are separate measurements. The same native API build and writer serve both arms. [Comparison](../115-postgresql-review-storage-and-search.md#проверка-вернётся-ли-проблема-с-базой) |
| F7 · P1 · Executable rollout declaration | Addressed | The proposal links its sidecar at the approved payload's top level. The declaration provides gate, metrics, hold conditions, readback and rollback. Static lint returned PASS. [Declaration](../../evidence/rollout-contract/review-storage/rollout-contract.json) |
| F8 · P2 · Contiguous search progress | Addressed | Internal progress covers a contiguous applied prefix. Public completeness is scoped to the authorized snapshot. Opaque policy-bound cursors freeze results and expire. Delayed/duplicate events and restart have explicit expected outcomes. [Search progress](../115-postgresql-review-storage-and-search.md#поиск-и-права-источников) |
| F9 · P2 · Service credential boundary | Addressed | The draft requires signed-daemon Keychain access, distinct database roles, provider environment allowlisting and synthetic-secret denial probes. Admission holds if this boundary cannot be enforced. [Service access](../115-postgresql-review-storage-and-search.md#доступ-daemon-к-postgresql) |

## Selected reviewers

Each reviewer received the full facts-only pack, the proposal, one discipline rubric and the matching repository role. Fresh contexts used the same proposal hash. Dispatch followed available concurrency slots. Specialist reasoning was shared only during router synthesis.

| Reviewer ID | Why selected | Evidence IDs |
|---|---|---|
| `rust_arch_reviewer` | Candidate preparation, local acceptance, repair, object ownership and storage routes | DOC-02–03, DOC-07, DATA-01, DATA-03, DATA-05, MAP-01–04 |
| `rust_security_reviewer` | Source-dependent search, restore authorization and daemon/provider credential isolation | DOC-04, DOC-08, AUTH-01–03 |
| `api_contract_reviewer` | Stable receipts, generation semantics, typed failures, search pagination and historical references | DOC-02, DOC-04–05, DOC-07–08, MAP-03, DATA-02 |
| `observability_rollout_reviewer` | Backup windows, failure radius, placement decision, budgets and admission declaration | DOC-03, OPS-01–10 |

| Rejected close alternative | Why not selected | Evidence IDs |
|---|---|---|
| `apple_arch_reviewer` | The operator shell supplies benchmark commands. The changed storage behavior belongs to the Rust service. | DOC-01, MAP-01 |
| `python_reviewer` | Python files record historical experimental drivers. The target handler is native Rust. | OPS-02–03, DOC-03 |
| `product_reviewer` | Operational placement and search-quality gates define the decision. There is no adoption or prioritization claim. | DOC-01, OPS-08 |

The local target is three reviewers and the hard cap is five. Seven mandatory disciplines matched. The smallest selected set covering accepted-data integrity, observable version compatibility, restricted-source disclosure and recovery is four. The overlapping mandatory disciplines below have no dedicated pass.

| Mandatory reviewer not dispatched | Why it fired | Reason | Surface left without a dedicated pass |
|---|---|---|---|
| `rust_reliability_reviewer` | Concurrency, replay, projection worker and outage, DOC-02–03, DOC-08 | `cap overflow` | Worker shutdown and queue fairness in depth. Architecture and API examined acceptance/replay and rollout examined outage isolation. |
| `rust_performance_reviewer` | Hot write path, WAL and latency, DOC-01, OPS-01–04 | `cap overflow` | Native query-plan and resource tuning. Rollout examined the timing endpoint, paired controls and decision rule. |
| `chainworks_execution_truth_reviewer` | Artifact, approval, recovery and projection authority, DOC-02–06, DATA-01–02 | `cap overflow` | Workflow-wide parity beyond this storage slice. Architecture and API examined review-pass acceptance and historical pins. |

## Fingerprint

All tags were supported at Medium confidence or higher before dispatch. Current Rust source supplies the implementation owners and the revised proposal supplies its target surfaces.

| Tag type | Tags | Evidence IDs |
|---|---|---|
| Stack | `rust-backend`, `shared-api` | DOC-01, DOC-05, MAP-01–03 |
| Surface | `architecture`, `persistence`, `state-management`, `concurrency`, `api-contract`, `auth`, `security-boundary`, `background-work`, `performance-hot-path`, `telemetry`, `migration`, `rollout`, `rollback` | DOC-01–03, DOC-07–08, DATA-01, DATA-05, AUTH-03, OPS-08–09 |
| Risk | `idempotency`, `data-loss`, `availability-sensitive`, `privacy-sensitive`, `security-sensitive`, `backward-compatibility`, `latency-sensitive`, `operability-sensitive` | DOC-02–06, DOC-07–08, DATA-01–02, AUTH-01–03, OPS-01–09 |

## Evidence gaps

There is no gap blocking a static readiness judgment. The items below are explicitly scheduled implementation obligations.

| Gap | Why it matters | Next artifact |
|---|---|---|
| GAP-01 · Native placement and restore proof | The historical PostgreSQL prototype and native SQLite experiment measure different systems. | Same-build native result for both storage placements and an independent restore receipt. The proposal specifies their decision rules. |
| GAP-02 · Native enforcement | P115 handlers, gate registration, credential enforcement and negative probes are prospective. | Implement and register `proposal-115`, compare handler outputs against the declared cases, and record operating budgets before the paired trial. |

## State and failure coverage

| State or failure class | Proposal coverage | Evidence IDs | Owner |
|---|---|---|---|
| Entry / setup | Legacy route defaults, contract version, lazy PostgreSQL connection and gated new admission | DOC-03, MAP-01, DATA-05, AUTH-03 | Architecture, rollout |
| Happy path | Scoped raw bytes, immutable candidate, full native settlement, pinned exact read | DOC-02, DOC-07, DATA-05 | Architecture, API |
| Loading / in-flight | Candidate leases, deletion protection, route freeze and policy-bound search snapshot | DOC-02–03, DOC-08, DATA-05 | Architecture, API, security |
| Timeout / cancellation | Two-second remote deadline, expired candidate rejection, unknown commit reconciliation and stable accepted receipt | DOC-02, DOC-07, DATA-05 | Architecture, API |
| Retry / replay / idempotency | Per-run operation fingerprint, early and transactional receipt checks, duplicate events and cursor expiration | DOC-02, DOC-08, DATA-01 | API, architecture |
| Persistence / migration | Additive local metadata, explicit absences, body scope, route epoch and version refusal | DOC-03, DATA-02, DATA-05 | Architecture, API, rollout |
| Auth / permission failure | Source intersection before search, delivery policy revision, revocation and indistinguishable denied/absent reads | DOC-04, DOC-07–08, AUTH-01–03 | Security, API |
| Dependency failure | Typed unavailable/missing/corrupt results, affected-step hold and independent SQLite service | DOC-07, DATA-03 | Architecture, API, rollout |
| Rollback / recovery | Durable capture barrier, verification before marker, archive gap hold, fenced route CAS and retained approval bytes | DOC-03, DATA-02, OPS-09 | Rollout, architecture, security |
| Observability / support | Fresh-publication endpoint, command effects, source-safe completeness, operating budgets and four-lane readback | DOC-07–08, OPS-08–10 | Rollout, API |

## Proposal completeness

| Dimension | Status | Notes |
|---|---|---|
| Problem and target user | Ready | Concurrent review history, retrieval and responsive operator commands are explicit. DOC-01 |
| Scope and non-goals | Ready | Review storage and search change. Queue, commands and acceptance authority stay with Forge. Other table moves are outside scope. DOC-01 |
| Current-system fit | Ready | Current P117 acceptance, artifact index and repair callers are identified and prospective changes assigned. MAP-01–04, DATA-01–03, DOC-02, DOC-07 |
| Data / state model | Ready | Candidate/public generation split, scoped bodies, source bindings, leases, receipts and route ownership are defined. DOC-02, DATA-05 |
| API / contract compatibility | Ready | The implemented [review-context generation rules](../../reference/review-context.md#read-interfaces), P117 generation rules and original receipts are preserved. Error and pagination results are explicit. DOC-04–05, DOC-07–08 |
| Runtime / concurrency semantics | Ready | Native settlement, read/write-set conflict checks, policy/route admission, repair prefetch and deletion fences have acceptance cases. DOC-02, DOC-07, DATA-05 |
| Failure handling | Ready | Unknown commits, outage, corruption, missing accepted data, interrupted backup and old-route candidates have named outcomes. DOC-02–03, DOC-07 |
| Security / privacy / auth | Ready | Segment permissions, revocation, source-safe search metadata, restore rights and service credentials are covered. DOC-04, DOC-08, AUTH-03 |
| Migration / rollout / rollback | Ready | Sidecar declaration, default SQLite, fenced transfer and compatibility refusal specify the implementation and admission stages. DOC-03, OPS-09 |
| Observability / diagnostics | Ready | Public read codes, operator context, timing endpoints, coverage and readback parity are defined. DOC-07–08, OPS-08–10 |
| Test / proof gate | Ready | The future native gate has owners and deterministic cases. Static declaration lint and fixture consistency checks passed. OPS-09–10 |
| Product metrics / decision checkpoint | Ready | Full-publication decision rule, P117 guardrails, bilingual quality and pretrial operating budgets define admission. OPS-08–09 |

## Findings ledger

| Reviewer | Result | Merged into |
|---|---|---|
| `rust_arch_reviewer` | No P0–P3 findings | No new findings |
| `rust_security_reviewer` | No P0–P3 findings | No new findings |
| `api_contract_reviewer` | No P0–P3 findings | No new findings |
| `observability_rollout_reviewer` | No P0–P3 findings | No new findings |

No specialist disagreements required adjudication. The resolution table above records changes to the earlier draft. It is separate from the fresh reviewers' findings.

## Notes on validation

The static rollout linter returned PASS. Additional structural checks verified JSON, unique case IDs, coverage of F1–F9, all 33 readback fields across four lanes with GraphQL key normalization, rollback parity and disabled admission defaults. Both fixture files declare `design_expectation`.

The chosen design uses coordinated logical backups with a verified application archive for later data, route epochs to reject old writers, and signed-daemon Keychain access. The draft sets a two-second remote-call deadline, a renewable sixty-second preparation lease and a ten-minute search cursor lifetime. These choices remain subject to the specified implementation proofs. PostgreSQL's [durability settings](https://www.postgresql.org/docs/17/runtime-config-wal.html) and [recovery contract](https://www.postgresql.org/docs/17/continuous-archiving.html) support the stated durability and backup distinction.
