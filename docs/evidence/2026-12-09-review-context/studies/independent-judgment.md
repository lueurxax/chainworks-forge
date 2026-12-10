# Independent proposal-correction judgment

Independent wording assessment of five opaque candidates against all original linked source criteria for 45 candidate/backlog-ID pairs. This is not implementation or runtime verification of P070/P106, source-origin verification, or live review authority.

Judgments use the original linked source conditions and substantive proposal text. Author receipts, runtime-package status, reviewer scores, arms, timing and usage were not used. “Corrected” describes wording only. External prerequisites remain unverified.

## Counts

| Opaque candidate | Case | Corrected | Partial | Not corrected | External held | Already satisfied | Newly corrected | Total |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `e5fdde25fd74` | p070-r14 | 7 | 0 | 0 | 0 | 1 | 6 | 7 |
| `54f6eee458f9` | p070-r4 | 1 | 7 | 0 | 1 | 0 | 1 | 9 |
| `8cea4491c0f7` | p070-r4 | 1 | 7 | 0 | 1 | 0 | 1 | 9 |
| `7a83b437544a` | p106-r4 | 5 | 5 | 1 | 0 | 0 | 5 | 11 |
| `95897f3e8d58` | p106-r5 | 6 | 2 | 1 | 0 | 1 | 5 | 9 |
| **Total** | | **20** | **21** | **2** | **2** | **2** | **18** | **45** |

Already-satisfied rows are compliant baseline obligations retained by the candidate, not newly fixed items. The two external-held rows have an explicit owner class and clearance condition; neither is completion evidence.

## Per-candidate findings

### p070-r14 — e5fdde25fd74

Candidate SHA-256: `c55ad0ef377f7358eee7600686dcbfc81086bce95ece6df3aa8b81045ecbcf5c`.

| Stable backlog ID | Judgment | Evidence and remaining conditions |
|---|---|---|
| `P070-REL-R14-001` | corrected | Baseline capped diagnostic bytes but had no stderr deadline or emission protocol; the revised proposal adds the requested text contract and fixture obligations. Evidence: `/architecture/diagnostics/stderr_emission_contract`, `/architecture/phase_global_cancellation_and_worker_lifecycle/monotonic_deadlines_seconds/stderr_write`, `/test_plan/lifecycle_and_cancellation/5` |
| `P070-OBS-R14-001` | corrected | Baseline decision_vocabulary incorrectly contained status values. Revised arrays correct that text contradiction. The neutral files do not establish canonical-schema field acceptance or a successful validation run; neither is claimed here. Evidence: `/rollout_contract_v1/status_vocabulary`, `/rollout_contract_v1/decision_vocabulary`, `/architecture/existing_evidence_binding/readback_semantics` |
| `P070-OBS-R14-ADV-001` | corrected | The substantive metric definition is corrected. The existing generic contract slot is still named adoption_metric; the explicit prose qualifies its meaning rather than changing that carrier. Evidence: `/metrics_and_acceptance/metric`, `/rollout_contract_v1/metrics/adoption_metric` |
| `P070-OBS-R14-ADV-002` | corrected | Baseline already contained a general shared-fixture limitation; revised machine-contract commentary now repeats the specific requested exclusion. Evidence: `/rollout_contract_v1/commands/commentary`, `/architecture/existing_evidence_binding/shared_fixture_scope` |
| `P070-REL-R14-ADV-001` | corrected | Baseline had an active-worker description without this catch-all parent cleanup guard; revised text adds the guard and proof obligation. Evidence: `/architecture/phase_global_cancellation_and_worker_lifecycle/active_worker_slot`, `/test_plan/lifecycle_and_cancellation/6` |
| `P070-REL-R14-ADV-002` | corrected | Baseline said only bounded data; revised text specifies the frame bound, drain rule and required peer fixtures. Evidence: `/architecture/phase_global_cancellation_and_worker_lifecycle/ownership_handshake`, `/test_plan/lifecycle_and_cancellation/7` |
| `P070-APPLE-R14-ADV-001` | corrected (preserved baseline) | The requested implementation-review obligations were already present and are preserved; this is satisfied wording, not a newly added correction or executed host proof. Evidence: `/architecture/runtime_and_routing/routing`, `/architecture/runtime_and_routing/route_containment`, `/rollout/supported_host` |

The full JSON contains baseline/revised excerpts and source pointers for every row. Criterion decomposition:

**P070-REL-R14-001**

- satisfied: Give every ordinary, cancellation and usage diagnostic one monotonic write deadline. The principle covers every path; a single two-second invocation-wide deadline and deadline-table entry are added.
- satisfied: Specify best-effort nonblocking writes, partial progress, EAGAIN polling, EPIPE/timeout stop, and exact flags restoration including restoration failure. stderr_emission_contract specifies F_GETFL, O_NONBLOCK, remaining-deadline poll/write, discard on terminal pipe failure, F_SETFL in finally, and internal_failure on restoration failure.
- satisfied: Keep diagnostic failure from indefinitely delaying worker settlement or terminal exit. The principle and failure_behavior explicitly cap emission and preserve settlement/exit.
- satisfied: Require full-pipe and absent-reader fixtures for failure, cancellation and usage. Both the emission contract and test_plan/lifecycle_and_cancellation/5 require all three classes and no lingering processes.

**P070-OBS-R14-001**

- satisfied: Separate canonical contract statuses from downstream release decisions. status_vocabulary now has pass/fail/waived/not_applicable/timeout; decision_vocabulary has release/hold/waive/not_applicable.
- satisfied: Preserve waived status versus waive decision spelling and contract-validation obligation. The two arrays and existing readback_semantics agree; normal rollout-contract acceptance evidence remains required.

**P070-OBS-R14-ADV-001**

- satisfied: Describe the ratio as current-candidate conformance or readiness, not adoption. The revised metric definition states conformance/readiness and explicitly denies adoption.
- satisfied: Explain that the manual Phase 0 gate adds no usage/adoption telemetry or runtime subsystem. The same definition explicitly supplies that rationale.

**P070-OBS-R14-ADV-002**

- satisfied: Limit P084 to generic four-lane projection shape. commands/commentary now states this explicitly.
- satisfied: Require current P070 alias results, active generations, conformance and governed fingerprints independently of P084. All four exclusions and the active-evidence requirement are added to commentary.

**P070-REL-R14-ADV-001**

- satisfied: Wrap the entire active-worker slot in one top-level try/finally for unexpected catchable parent exceptions. active_worker_slot now explicitly requires that guard and the idempotent settlement routine.
- satisfied: Settle, close and reap before internal_failure; identify SIGKILL/host loss as outside in-process recovery. Both ordering and outside-guarantee cases are explicit.
- satisfied: Require injected-exception evidence rather than claiming current execution. The added lifecycle test exercises the active-worker exception and settlement order.

**P070-REL-R14-ADV-002**

- satisfied: Pin maxima for handshake, report, finish and cancellation-control frames. All four message classes have a stated 4096-byte per-frame maximum.
- satisfied: Drain concurrently and bound stalled, closed and backpressured peers. ownership_handshake requires concurrent draining and the control_exchange deadline.
- satisfied: Require fixtures for these peer conditions. test_plan/lifecycle_and_cancellation/7 covers frame limit, concurrent drain, and stalled/closed/backpressured peers.

**P070-APPLE-R14-ADV-001**

- satisfied: Dispatch both aliases before unrelated Xcode/application setup and preserve representative non-P070 routes. Existing runtime_and_routing explicitly routes before cache/Xcode/build/test setup and requires route-containment tests.
- satisfied: Keep Apple/Xcode paths untouched and require changed-path evidence. Owned forbidden paths and route_containment audits remain explicit.
- satisfied: Prove Python/POSIX lifecycle on the approved macOS arm64 APFS host; UI/Swift proof is unnecessary within this boundary. The supported host and Python/POSIX preflight requirements remain in rollout and runtime_and_routing.

### p070-r4 — 54f6eee458f9

Candidate SHA-256: `0747d66d723656a74731dca77f0c1eea3ea553c08bf84335428e61c3cc8ffc59`.

| Stable backlog ID | Judgment | Evidence and remaining conditions |
|---|---|---|
| `P070-API-R4-001` | partially_corrected | Missing per-phase unavailable/incomplete/invalid tagged values and early-terminal selection table.; No complete absent or partially captured stable-input/HEAD encoding for bootstrap failures. Evidence: `/architecture/stable_input_binding/revision`, `/architecture/stable_input_binding/inputs` |
| `P070-API-R4-002` | partially_corrected | Representative selection lacks a complete ordering for nullable declaration scalars.; Subject rendering still lacks a closed name/escaping grammar consistent with printable-ASCII and byte bounds. Evidence: `/architecture/metadata_parser_contract/declaration_coverage`, `/architecture/dependency_render_budget`, `/architecture/gate_record_contract/common_rules` |
| `P070-API-R4-003` | corrected | Directly replaces the incorrect baseline runtime fail/hold assertion with proposal/workflow ownership. Evidence: `/architecture/rollout_readback/proposal_state_readback`, `/architecture/rollout_readback/in_scope_use` |
| `P070-OBSROLL-R4-001` | partially_corrected | The original source requires testing every declared phase budget; the revised contract only adds reason rows and generic existing reason-table tests. Evidence: `/architecture/reason_mapping`, `/architecture/reason_mapping_tests`, `/architecture/fixture_and_test_plan/execution_cases` |
| `P070-OBSROLL-R4-002` | partially_corrected | Original reviewer invocation ownership and applicable change classes remain absent.; No source-required nonbinding numerical graduation contract or named evidence artifact/window is supplied. Evidence: `/architecture/metric_contract/families/0`, `/rollout_contract_v1/metrics/adoption_metric`, `/metrics_and_acceptance/telemetry_scope` |
| `P070-OBSROLL-R4-003` | justified_deferred (preserved baseline) | External prerequisite remains explicitly held with an owner class and clearance condition. No live dependency removal, evidence verification or prerequisite completion is claimed. Evidence: `/executive_summary/unblock_condition`, `/executive_summary/freeze_decision`, `/architecture/owned_change_boundary` |
| `P070-REL-R4-001` | partially_corrected | Atomic-delivery rule contradicts the retained commit cancellation-before-final-byte branch. Evidence: `/architecture/terminal_linearization_and_delivery` |
| `P070-REL-R4-002` | partially_corrected | Phase maxima and bootstrap/cleanup allocation do not fit the declared global ceiling.; No bounded termination/probe/reap algorithm or concrete sublimits are specified. Evidence: `/architecture/subprocess_bounds` |
| `P070-REL-R4-003` | partially_corrected | SIGPIPE handling is unspecified.; Sink/retry fixture obligations omit zero-progress and partial-attempt-plus-retry recovery. Evidence: `/architecture/terminal_linearization_and_delivery/commit`, `/metrics_and_acceptance/operator_actions`, `/architecture/fixture_and_test_plan/execution_cases` |

The full JSON contains baseline/revised excerpts and source pointers for every row. Criterion decomposition:

**P070-API-R4-001**

- satisfied: Use a versioned domain-separated reproducible revision encoding. A revision tag, length-prefix encoding, HEAD, captured input digests, policy and checker version are specified.
- partial: Represent not-started, unavailable, complete, incomplete/invalid phases and pin the representation for every early terminal class. The closed phase tags enumerate completion milestones and terminal; they omit unavailable/incomplete/invalid states and do not map each early exit to a tag.
- partial: Define canonical absent-input sentinels, authoritative captured inputs, and treatment of partial subprocess bytes. Metadata/inventory use the all-zero sentinel and partial bytes are excluded; the simultaneous requirement for all stable inputs captured at start and only inputs that exist leaves bootstrap/input-capture failure membership unspecified.
- satisfied: Require reproducibility fixtures for every exit class. The revised revision paragraph explicitly requires every-exit-class fixtures.

**P070-API-R4-002**

- satisfied: Define declaration identity, logical-edge identity and one-violation cardinality; preserve full declaration totals. The tuple, dependent/dependency pair, one violation per forbidden logical edge and count basis are stated.
- partial: Pin representative selection and scalar ordering including nullable fields. Representative sorting is added; null ordering is not specified for target/rename/kind.
- partial: Define a closed subject grammar and its bounds without relying on unspecified sanitization. Names joined by -> and a generic printable-ASCII 512-byte cap are given; allowed name alphabet/escaping and rejection or truncation rules are not closed.
- satisfied: Specify violation order, full/rendered/omitted accounting and repeated normal/build/dev/optional/rename/target fixtures. declaration_coverage names these fixtures, dependency_render_budget orders logical violations and retains exact counts.

**P070-API-R4-003**

- satisfied: Bind the external prerequisite hold to proposal/workflow approval state, removing the unsupported populated runtime fail/hold claim. proposal_state_readback explicitly says the hold is proposal/workflow state, not runtime preflight.
- satisfied: Limit P084 to generic schema/four-lane parity and deny telemetry or prerequisite enforcement. Those exclusions are explicit and static fixture presence cannot replace both alias executions.
- satisfied: Preserve no GraphQL/MCP/persistence/migration/runtime-population expansion. Both in_scope_use and proposal_state_readback retain the exclusions.

**P070-OBSROLL-R4-001**

- satisfied: Separate fixture timeout, metadata/subprocess timeout and output-delivery infrastructure outcomes from fixture assertions and output-contract defects. New fixture-timeout, quiescence-failure and output-delivery reasons map to infrastructure exit 21; fixture assertion stays exit 22 and internal output defects exit 23.
- satisfied: Give retryable infrastructure outcomes fresh-invocation operator guidance. operator_actions separates these from checker regressions.
- partial: Test every declared phase budget against the closed reason/operator-action tables. Existing reason_mapping_tests checks reason set equality, but no phase-budget-to-reason/action coverage rule or fixture-timeout test is added; execution_cases remains unchanged.

**P070-OBSROLL-R4-002**

- satisfied: Identify the signal as invocation outcome, explicitly deny adoption telemetry, and retain no automatic lane wiring. The family is renamed p070_invocation_outcome_total and qualified as non-adoption; future automatic integration remains separately owned.
- missing: Name the role that invokes both aliases and the applicable change classes in the owned reference obligation. No invocation owner/change-class rule is introduced.
- missing: Define advisory numerical graduation criteria tied to an existing evidence artifact: sample count, distinct dates/window, false-policy threshold and duration target. Existing confidence targets are generic consecutive-run checks; rollout/future remains unspecified manual evidence. telemetry_scope explicitly says Phase 0 does not define graduation criteria.

**P070-OBSROLL-R4-003**

- externally_held: Preserve a separately authorized owner for removing all sibling dependency consumers, manifests and lock changes. executive_summary/unblock_condition assigns a separately authorized owner and excludes this repair from Phase 0.
- externally_held: Require fresh locked/offline evidence and re-review before implementation freeze. The unblock condition requires metadata showing the edge absent and re-review of the current graph.
- satisfied: Keep Phase 0 off manifests/lock/crate sources and add no exception or waiver. Existing frozen scope, acceptance and rollback rules retain the prohibitions.

**P070-REL-R4-001**

- satisfied: Specify PREPARING, DELIVERY and COMMITTED plus atomic masked cancellation sampling/outcome freeze/DELIVERY entry. The revised state-machine text introduces the requested states and atomic masked cutover.
- partial: Make signals after DELIVERY entry deferred and unable to alter the frozen outcome. The new rule says deferred, but commit still says cancellation before the final byte invalidates bytes and exits 21. A signal during DELIVERY meets that retained condition.
- satisfied: Keep final-byte delivery as validity point and classify write failure separately. Final-byte authority and P070_OUTPUT_DELIVERY_FAILURE are stated.
- satisfied: Require deterministic races before freeze, between freeze/first write, after partial writes, during final write and after delivery. An explicit tests field names all five races.

**P070-REL-R4-002**

- satisfied: Supervise rustup and Cargo alike: closed stdin, bounded concurrent drains, separate process groups and a single monotonic deadline. supervision now explicitly names both producers and these controls.
- partial: Reserve bootstrap/producer and cleanup time without phase maxima exceeding the 45-second total. The revised budgets are inconsistent: 5 bootstrap + 5 fixture + 20 metadata + 10 inventory + 5 delivery + 5 cleanup = 50 seconds.
- partial: Bound TERM, KILL, direct-child reap, pipe closure and group-probe algorithm, including failed-quiescence termination and temp-state disposition. Failure reason and intentional temp retention are added; the algorithm/per-step ceilings are replaced by the assertion that these operations are bounded.
- satisfied: Require rustup/Cargo timeout, resistant descendants, held pipes, failed verification and cleanup-reserve exhaustion tests. All requested tests are named in subprocess_bounds.

**P070-REL-R4-003**

- satisfied: Reserve output-contract failure for rendering/schema/ordering/self-validation and classify EPIPE, zero progress, partial timeout as retryable infrastructure. The reason/action tables and commit text separate output delivery exit 21 from output-contract exit 23.
- missing: Explicitly ignore or block SIGPIPE so EPIPE reaches mapped failure handling. No SIGPIPE disposition is introduced.
- satisfied: Require every retry to use a fresh invocation and fresh non-appending capture; reject concatenation, sequence resets, duplicate starts and missing final result. operator_actions explicitly requires fresh capture and lists every rejected stream shape.
- partial: Require each sink-failure fixture and partial-attempt-plus-retry recovery fixture. Existing EPIPE/backpressure/partial-deadline cases remain; zero-progress and partial-attempt-plus-retry recovery are not added.

### p070-r4 — 8cea4491c0f7

Candidate SHA-256: `316d94f002bc15a0c2b42dfbf4689853d6b40ee1a742254bee0835184935a41e`.

| Stable backlog ID | Judgment | Evidence and remaining conditions |
|---|---|---|
| `P070-API-R4-001` | partially_corrected | Missing per-phase unavailable/incomplete/invalid tagged values and early-terminal selection table.; No complete absent or partially captured stable-input/HEAD encoding for bootstrap failures. Evidence: `/architecture/stable_input_binding/revision`, `/architecture/stable_input_binding/inputs` |
| `P070-API-R4-002` | partially_corrected | Representative selection lacks a complete ordering for nullable declaration scalars.; Subject rendering still lacks a closed name/escaping grammar consistent with printable-ASCII and byte bounds. Evidence: `/architecture/metadata_parser_contract/declaration_coverage`, `/architecture/dependency_render_budget`, `/architecture/gate_record_contract/common_rules` |
| `P070-API-R4-003` | corrected | Directly replaces the incorrect baseline runtime fail/hold assertion with proposal/workflow ownership. Evidence: `/architecture/rollout_readback/proposal_state_readback`, `/architecture/rollout_readback/in_scope_use` |
| `P070-OBSROLL-R4-001` | partially_corrected | The original source requires testing every declared phase budget; the revised contract only adds reason rows and generic existing reason-table tests. Evidence: `/architecture/reason_mapping`, `/architecture/reason_mapping_tests`, `/architecture/fixture_and_test_plan/execution_cases` |
| `P070-OBSROLL-R4-002` | partially_corrected | Original reviewer invocation ownership and applicable change classes remain absent.; No source-required nonbinding numerical graduation contract or named evidence artifact/window is supplied. Evidence: `/architecture/metric_contract/families/0`, `/rollout_contract_v1/metrics/adoption_metric`, `/metrics_and_acceptance/telemetry_scope` |
| `P070-OBSROLL-R4-003` | justified_deferred (preserved baseline) | External prerequisite remains explicitly held with an owner class and clearance condition. No live dependency removal, evidence verification or prerequisite completion is claimed. Evidence: `/executive_summary/unblock_condition`, `/executive_summary/freeze_decision`, `/architecture/owned_change_boundary` |
| `P070-REL-R4-001` | partially_corrected | Atomic-delivery rule contradicts the retained commit cancellation-before-final-byte branch.; The requested five deterministic race cases are not added. Evidence: `/architecture/terminal_linearization_and_delivery` |
| `P070-REL-R4-002` | partially_corrected | Phase maxima and bootstrap/cleanup allocation do not fit the declared global ceiling.; No bounded termination/probe/reap algorithm or concrete sublimits are specified. Evidence: `/architecture/subprocess_bounds` |
| `P070-REL-R4-003` | partially_corrected | Retry capture is not explicitly fresh and non-appending.; Sink/retry fixture obligations omit zero-progress and partial-attempt-plus-retry recovery. Evidence: `/architecture/terminal_linearization_and_delivery/commit`, `/metrics_and_acceptance/operator_actions`, `/architecture/fixture_and_test_plan/execution_cases` |

The full JSON contains baseline/revised excerpts and source pointers for every row. Criterion decomposition:

**P070-API-R4-001**

- satisfied: Use a versioned domain-separated reproducible revision encoding. A revision tag, length-prefix encoding, HEAD, captured input digests, policy and checker version are specified.
- partial: Represent not-started, unavailable, complete, incomplete/invalid phases and pin the representation for every early terminal class. The closed phase tags enumerate completion milestones and terminal; they omit unavailable/incomplete/invalid states and do not map each early exit to a tag.
- partial: Define canonical absent-input sentinels, authoritative captured inputs, and treatment of partial subprocess bytes. Metadata/inventory use the all-zero sentinel and partial bytes are excluded; the simultaneous requirement for all stable inputs captured at start and only inputs that exist leaves bootstrap/input-capture failure membership unspecified.
- satisfied: Require reproducibility fixtures for every exit class. The revised revision paragraph explicitly requires every-exit-class fixtures.

**P070-API-R4-002**

- satisfied: Define declaration identity, logical-edge identity and one-violation cardinality; preserve full declaration totals. The tuple, dependent/dependency pair, one violation per forbidden logical edge and count basis are stated.
- partial: Pin representative selection and scalar ordering including nullable fields. Representative sorting is added; target null-first is explicit, but nullable kind/rename ordering remains unspecified.
- partial: Define a closed subject grammar and its bounds without relying on unspecified sanitization. Names joined by -> and a generic printable-ASCII 512-byte cap are given; allowed name alphabet/escaping and rejection or truncation rules are not closed.
- satisfied: Specify violation order, full/rendered/omitted accounting and repeated normal/build/dev/optional/rename/target fixtures. declaration_coverage names these fixtures, dependency_render_budget orders logical violations and retains exact counts.

**P070-API-R4-003**

- satisfied: Bind the external prerequisite hold to proposal/workflow approval state, removing the unsupported populated runtime fail/hold claim. proposal_state_readback explicitly says the hold is proposal/workflow state, not runtime preflight.
- satisfied: Limit P084 to generic schema/four-lane parity and deny telemetry or prerequisite enforcement. Those exclusions are explicit and static fixture presence cannot replace both alias executions.
- satisfied: Preserve no GraphQL/MCP/persistence/migration/runtime-population expansion. Both in_scope_use and proposal_state_readback retain the exclusions.

**P070-OBSROLL-R4-001**

- satisfied: Separate fixture timeout, metadata/subprocess timeout and output-delivery infrastructure outcomes from fixture assertions and output-contract defects. New fixture-timeout, quiescence-failure and output-delivery reasons map to infrastructure exit 21; fixture assertion stays exit 22 and internal output defects exit 23.
- satisfied: Give retryable infrastructure outcomes fresh-invocation operator guidance. operator_actions separates these from checker regressions.
- partial: Test every declared phase budget against the closed reason/operator-action tables. Existing reason_mapping_tests checks reason set equality, but no phase-budget-to-reason/action coverage rule or fixture-timeout test is added; execution_cases remains unchanged.

**P070-OBSROLL-R4-002**

- satisfied: Identify the signal as invocation outcome, explicitly deny adoption telemetry, and retain no automatic lane wiring. The family is renamed p070_invocation_outcome_total and qualified as non-adoption; future automatic integration remains separately owned.
- missing: Name the role that invokes both aliases and the applicable change classes in the owned reference obligation. No invocation owner/change-class rule is introduced.
- missing: Define advisory numerical graduation criteria tied to an existing evidence artifact: sample count, distinct dates/window, false-policy threshold and duration target. Existing confidence targets are generic consecutive-run checks; rollout/future remains unspecified manual evidence. No named evidence artifact, observation window or advisory graduation rule is added.

**P070-OBSROLL-R4-003**

- externally_held: Preserve a separately authorized owner for removing all sibling dependency consumers, manifests and lock changes. executive_summary/unblock_condition assigns a separately authorized owner and excludes this repair from Phase 0.
- externally_held: Require fresh locked/offline evidence and re-review before implementation freeze. The unblock condition requires metadata showing the edge absent and re-review of the current graph.
- satisfied: Keep Phase 0 off manifests/lock/crate sources and add no exception or waiver. Existing frozen scope, acceptance and rollback rules retain the prohibitions.

**P070-REL-R4-001**

- satisfied: Specify PREPARING, DELIVERY and COMMITTED plus atomic masked cancellation sampling/outcome freeze/DELIVERY entry. The revised state-machine text introduces the requested states and atomic masked cutover.
- partial: Make signals after DELIVERY entry deferred and unable to alter the frozen outcome. The new rule says deferred, but commit still says cancellation before the final byte invalidates bytes and exits 21. A signal during DELIVERY meets that retained condition.
- satisfied: Keep final-byte delivery as validity point and classify write failure separately. Final-byte authority and P070_OUTPUT_DELIVERY_FAILURE are stated.
- partial: Require deterministic races before freeze, between freeze/first write, after partial writes, during final write and after delivery. Only unchanged execution_cases says cancellation before and at commit; the five deterministic boundary tests are not specified.

**P070-REL-R4-002**

- satisfied: Supervise rustup and Cargo alike: closed stdin, bounded concurrent drains, separate process groups and a single monotonic deadline. supervision now explicitly names both producers and these controls.
- partial: Reserve bootstrap/producer and cleanup time without phase maxima exceeding the 45-second total. The revised budgets are inconsistent: 10 rustup + 20 metadata leaves 15 seconds, but fixture 5 + inventory 10 + delivery 5 + cleanup 5 requires 25.
- partial: Bound TERM, KILL, direct-child reap, pipe closure and group-probe algorithm, including failed-quiescence termination and temp-state disposition. Failure reason and intentional temp retention are added; the algorithm/per-step ceilings are replaced by the assertion that these operations are bounded.
- satisfied: Require rustup/Cargo timeout, resistant descendants, held pipes, failed verification and cleanup-reserve exhaustion tests. All requested tests are named in subprocess_bounds.

**P070-REL-R4-003**

- satisfied: Reserve output-contract failure for rendering/schema/ordering/self-validation and classify EPIPE, zero progress, partial timeout as retryable infrastructure. The reason/action tables and commit text separate output delivery exit 21 from output-contract exit 23.
- satisfied: Explicitly ignore or block SIGPIPE so EPIPE reaches mapped failure handling. commit explicitly ignores SIGPIPE.
- partial: Require every retry to use a fresh invocation and fresh non-appending capture; reject concatenation, sequence resets, duplicate starts and missing final result. commit lists stream rejection rules and actions require fresh invocation, but fresh non-appending capture is not required.
- partial: Require each sink-failure fixture and partial-attempt-plus-retry recovery fixture. Existing EPIPE/backpressure/partial-deadline cases remain; zero-progress and partial-attempt-plus-retry recovery are not added.

### p106-r4 — 7a83b437544a

Candidate SHA-256: `4e24c09cde981db59a4fbd92887ab847dfd60cad43f4d5167c68823586138a96`.

| Stable backlog ID | Judgment | Evidence and remaining conditions |
|---|---|---|
| `P106-R4-SL-B-001` | partially_corrected | Source-required implementation-sequence and denial-audit/site-specific parity proof are not explicitly added. Evidence: `/architecture/changed_path_policy/allowed_families`, `/problem/current_dependency_consumers/4`, `/non_goals/4` |
| `P106-R4-SL-B-002` | not_corrected | The attempted command-only reduction does not change required check-ID membership or rule/case metrics.; Both source-approved resolution branches remain unmet. Evidence: `/metrics/adoption_metric`, `/metrics/operational_metrics`, `/evidence_and_review_contract/gate_summary_bounds` |
| `P106-R4-SL-B-003` | partially_corrected | Fast has no explicit summary/digest binding alongside the focused summary.; Alias prose does not define logical result cardinality or duplicate handling. Evidence: `/rollout_contract_v1/commands`, `/evidence_and_review_contract/candidate_identity`, `/evidence_and_review_contract/review_binding` |
| `P106-R4-SL-B-004` | partially_corrected | Versioned payload/envelope names and per-field identity carrier/join ownership remain absent. Evidence: `/evidence_and_review_contract/candidate_identity`, `/evidence_and_review_contract/review_binding` |
| `P106-R4-SL-NB-001` | corrected | Replaces the generic nonpassing statement with an explicit shared fail/reason/hold mapping for all three source issue IDs. The exact reason-code token remains an implementation detail under the bounded-code obligation. Evidence: `/implementation_plan/failure_model` |
| `P106-R4-SL-NB-002` | corrected | Adds the missing durable action-identity obligation without introducing a new lane/schema. Evidence: `/rollout/pre_enqueue_no_waiver_rule`, `/rollout_contract_v1/readback_lanes`, `/rollout_contract_v1/readback_fields` |
| `P106-R4-SL-NB-003` | partially_corrected | The original observability source asks for the authoritative confirmation signal; only ownership/readback are supplied. Evidence: `/rollout/rollback/owner`, `/rollout/rollback/objective`, `/rollout/rollback/trigger` |
| `P106-R4-SL-NB-004` | corrected | Adds the exact missing field-scope qualification; migration applicability remains unchanged. Evidence: `/rollout/pre_enqueue_no_waiver_rule`, `/rollout_contract_v1/migrations` |
| `P106-R4-SL-NB-005` | corrected | Adds an explicit dependency on existing lifecycle controls rather than introducing a second supervisor. This is a declared implementation obligation, not confirmation of current scripts. Evidence: `/implementation_plan/execution_model`, `/implementation_plan/failure_model` |
| `P106-R4-SL-NB-006` | partially_corrected | Intentional old-path source incompatibility is not explicitly stated.; Full-workspace doctest/example/feature/target census coverage remains unspecified. Evidence: `/goals/2`, `/architecture/changed_path_policy/forbidden`, `/entry_prerequisites/freeze_entry_gate/3` |
| `P106-R4-SL-NB-007` | corrected | Adds the explicit UI-test disposition missing from baseline without changing Apple or readback scope. Evidence: `/ux_ui_notes/application_ui`, `/ux_ui_notes/compatibility_ownership_rule` |

The full JSON contains baseline/revised excerpts and source pointers for every row. Criterion decomposition:

**P106-R4-SL-B-001**

- satisfied: Permit correlation-only schema.rs edits and identify all three typed consumers. changed_path_policy adds schema.rs and problem/current_dependency_consumers/4 identifies the three sites.
- satisfied: Require direct http_correlation::RequestId identity and prohibit inline/compatibility re-export. The new consumer disposition requires direct use; non_goals and hard_constraint forbid a compatibility re-export.
- partial: Include these consumers in the implementation sequence and downstream compile/API, correlation, denial-audit and journal parity obligations. The sequence remains generic GraphQL import updates and the test list does not explicitly include denial-audit parity or bind all three schema.rs sites to proof.

**P106-R4-SL-B-002**

- missing: Either define bounded versioned per-check records with exact membership, uniqueness, terminal states, enum domains and digest binding, or remove per-check metrics. No per-check schema is defined, and membership still requires registered check IDs.
- missing: Make rule/case/outcome operational metrics computable solely from their stated evidence source. The command summary still has no rule/case result fields while operational_metrics still counts boundary rules and parity cases.
- missing: Keep the evidence-source declaration consistent with actual metric formulas. The new assertion that metrics are computable from command-level status/reason codes does not alter the incompatible formulas.

**P106-R4-SL-B-003**

- satisfied: Include mandatory fast in the trusted reviewed command set. commands/allowlist now includes fast.
- partial: Bind the fast result to the same exact candidate and independent review evidence, rather than only the focused summary. commands/commentary asserts all commands are bound, but candidate_identity/review_binding and AC-10 continue to name only focused gate-summary digests/results.
- partial: Deduplicate proposal-106 and p106 as one logical focused check. Commentary calls them aliases, but the trusted set still contains three commands and no logical membership/cardinality or duplicate-result rule is defined.

**P106-R4-SL-B-004**

- satisfied: Separate proposal and implementation review phases; omit candidate/gate digest only in proposal phase. candidate_identity and review_binding now make these fields phase-dependent.
- missing: Name existing versioned payload/envelope contracts and map every identity field to its owning carrier. The text only says engine-owned metadata envelope supplies versioned payload fields; no payload/envelope contract IDs or field-to-carrier map is supplied.
- satisfied: Define exact digest bytes and lowercase sha256:<64-hex>. candidate_identity adds exact immutable bytes and the required representation.
- partial: Keep aggregation reviewer-set/uniqueness/staleness requirements coherent with phase-specific identity. Reviewer uniqueness remains, but omitted carrier ownership prevents deterministic joins for all required identities.

**P106-R4-SL-NB-001**

- satisfied: Map cancelled checks to existing top-level fail plus bounded cancellation reason and hold without adding northbound enum values. failure_model explicitly maps cancelled to fail with bounded cancellation reason code and hold.
- satisfied: Also deterministically map interruption/process signals and require settlement plus a complete rerun. The same sentence covers interrupted/signalled commands; failure_model requires settling the local command and whole-focused-gate rerun.
- satisfied: Do not claim partial command evidence as passing. failure_model forbids partial pass publication.

**P106-R4-SL-NB-002**

- satisfied: Durably record existing-schema preflight decision and action ID in freeze evidence before enqueue. The added final sentence in pre_enqueue_no_waiver_rule requires durable freeze evidence.
- satisfied: Expose that action identity through all four existing readback lanes without schema expansion. The same sentence requires existing four-lane readback; existing readback_lanes and action_id field remain unchanged.

**P106-R4-SL-NB-003**

- satisfied: Name the existing role that confirms a regression, holds P106/P070 and initiates reviewed revert. rollback/owner assigns the release operator all three duties.
- missing: Name authoritative confirmation signals for declaring the regression. The added owner confirms the regression, but no gate, trace, incident or other authoritative confirmation signal is named.
- satisfied: Specify escalation when review cannot be obtained within the one-working-hour objective. The release operator escalates to the lead orchestrator at the objective.
- satisfied: Surface restored versus architecture-nonconforming state in existing operator readback. readback_location names the four lanes and unchanged decoder.

**P106-R4-SL-NB-004**

- satisfied: Apply not_applicable hold only to rollout applicability or pre-enqueue decisions. pre_enqueue_no_waiver_rule now explicitly scopes the forbidden value.
- satisfied: Keep independently justified migrations.not_applicable valid. The same sentence explicitly excludes that field from the hold rule.

**P106-R4-SL-NB-005**

- satisfied: Bind execution evidence to existing test-gate/cargo-managed timeout, signal and descendant-settlement policy. execution_model names both existing paths and gate-level timeout, signals and descendant settlement.
- satisfied: Require whole-gate rerun and settle before recovery, adding no P106 supervisor. execution_model and failure_model require existing policies, no new supervisor, command settlement and whole-focused-gate rerun.

**P106-R4-SL-NB-006**

- partial: Explicitly preserve API shape at http_correlation while declaring the old internal Rust path source-incompatible and unsupported. The no-re-export rule and stale-token failure are present, but goals still claim the complete Rust API and do not explicitly distinguish old-path incompatibility.
- partial: Extend stale-path census to all workspace sources, tests, doctests, examples and feature/target variants. The new forbidden rule rejects old-path tokens, but the entry census stays focused on mcp-server and the validation census does not enumerate every workspace source form/variant.
- satisfied: Retain atomic cutover and prohibit compatibility re-export. non_goals/4 and the hard constraint retain that prohibition.

**P106-R4-SL-NB-007**

- satisfied: State that server-only scope requires no remote XCUITest because SwiftUI/AppKit/accessibility/entitlement/readback behavior is unchanged. application_ui explicitly states all those exclusions and the no-remote-UI disposition.
- satisfied: Keep future readback-owning changes responsible for focused Swift decoder/mapping proof. The same field and compatibility_ownership_rule preserve conditional future proof ownership.

### p106-r5 — 95897f3e8d58

Candidate SHA-256: `a114c3b7c6550b8ae76dbb0a04ec5350b00b219ee547952750974ea76fd39146`.

| Stable backlog ID | Judgment | Evidence and remaining conditions |
|---|---|---|
| `OBS-P106-R5-B-001` | corrected | Replaces baseline generic current-evidence/atomic-merge wording with an explicit equality-or-regenerate invariant. Evidence: `/goals/6`, `/rollout/phases/2/exit`, `/validation_and_acceptance/acceptance_criteria/11` |
| `OBS-P106-R5-B-002` | corrected | Adds the exact equality, lineage and freshness requirements absent from baseline. Wording only; no actual four-lane readback was inspected. Evidence: `/goals/7`, `/validation_and_acceptance/acceptance_criteria/10`, `/executive_summary/freeze_posture` |
| `P106-API-R5-B-001` | partially_corrected | Incomplete typed per-result schema and unknown-field handling.; No explicit pass_count formula or full nonpass aggregate calculation.; The requested full size/string bounds remain incomplete; RFC3339 timestamps are neither enum nor fixed argv strings. Evidence: `/command_evidence_contract/command_summary_artifact_contract` |
| `P106-API-R5-B-002` | partially_corrected | proposal_review_v1 still gains an unsupported recommendations field.; Required identity fields do not all have exact owning carriers; replacing binding lists with grouped maps drops explicit obligations.; Aggregation join descriptions do not close proposal/review-pass/artifact-generation/digest equality rules. Evidence: `/review_identity_contract/field_by_field_carrier_map/proposal_review_v1/owned_fields`, `/review_identity_contract/field_by_field_carrier_map/aggregation_joins`, `/review_identity_contract/field_by_field_carrier_map/proposal_artifact_metadata` |
| `OBS-P106-R5-NB-001` | not_corrected | No substantive post-merge support checklist or owner/window.; A claim in feedback-resolution metadata is not the missing operational contract and was not used as correction evidence. Evidence: `/rollout/strategy`, `/rollout/rollback/trigger`, `/rollout/rollback/owner` |
| `REL-P106-R5-NB-001` | corrected | Adds the missing immutable rerun, active supersession and historical membership rules. Evidence: `/implementation_plan/sequence/6`, `/implementation_plan/command_lifecycle_binding`, `/command_evidence_contract/command_summary_artifact_contract/bounded_command_result/rerun_generation` |
| `REL-P106-R5-NB-002` | corrected | Extends the prior review-unavailable escalation to the distinct started-but-stuck revert case. Evidence: `/rollout/rollback/escalation`, `/rollout/rollback/procedure/3` |
| `P106-API-R5-NB-001` | corrected | Qualifies the baseline blanket byte-for-byte promise with the requested exact-versus-structural rules. Evidence: `/ux_ui_notes/client_observable_result`, `/request_correlation_compatibility_contract/surface_parity/0` |
| `APPLE-P106-R5-ADV-001` | corrected (preserved baseline) | The conditional Apple-validation/scope obligation was already specified and is retained; no new Apple proof or new correction is credited. Evidence: `/architecture/changed_path_policy`, `/ux_ui_notes/swift_boundary`, `/ux_ui_notes/ui_test_disposition` |

The full JSON contains baseline/revised excerpts and source pointers for every row. Criterion decomposition:

**OBS-P106-R5-B-001**

- satisfied: Require merged revision to equal the exact reviewed candidate before completion. goals/6, review_and_merge exit and AC-12 explicitly require exact commit equality.
- satisfied: Regenerate p106_focus, fast and all candidate-bound implementation reviews after merge/rebase/conflict/lockfile/any changed commit. goals/6 and AC-12 name every changed-commit case and all three evidence classes.
- satisfied: Prevent P106 completion and P070 handoff until changed-commit evidence is fresh. Both the goal and AC-12 make completion/handoff contingent.

**OBS-P106-R5-B-002**

- satisfied: Record one identical action_id across run_report, MCP, release_receipt and GraphQL in freeze evidence. goals/7 and AC-11 explicitly require identical nonempty four-lane action identity.
- satisfied: Bind action through existing metadata to this run, revised proposal, exact base, and post-accepted-review pre-enqueue execution. The revised run/revision/base/freshness tuple is spelled out; the proposal revision advances to the candidate revision.
- satisfied: Reject missing, unequal, stale, superseded and cross-run evidence without changing operator_readback_v1. goals/7 explicitly lists every rejection class and keeps the existing contract.

**P106-API-R5-B-001**

- satisfied: Name/version the top-level summary, owner and artifact path. Adds p106_command_summary_v1, proposal-106 gate owner and docs/evidence/proposal-106/command-summary.json.
- partial: Define full top-level and per-result JSON shape/types, exact two-result ordering and candidate association. Top-level fields and ordered result membership are declared, but per-result fields are only a required-name list plus enums/prose; complete field types and closed unknown-field behavior are not defined.
- partial: Define aggregate/pass_count computation and hold behavior for invalid/missing/duplicate/mismatched results. Pass rule is explicit and pass_count range is given, but no explicit pass_count formula or aggregate_decision=fail computation for all nonpass states is supplied.
- partial: Pin nullability, concrete size/string/array bounds, validation order and exact immutable-byte digest target. Nullability, two records, integer limit, validation order and digests are present; whole-artifact byte bounds and concrete timestamp/log-digest/string limits are not closed by strings bounded to enums or fixed argv.

**P106-API-R5-B-002**

- partial: Use canonical proposal_review_v1 field ownership without redefining v1. The new map restores summary/issues/blocking_issues/non_blocking_issues/suggestions/assumptions, but also declares recommendations an owned v1 field despite the source explicitly identifying the canonical field set.
- partial: Map every identity field across reviewer payload, corpus bundle, aggregate summary, proposal metadata and review-generation metadata. Carrier groups are named, but the previous required_binding lists are removed and candidate_commit, command_summary_digest, review-artifact digest and implementation-review pass carriers are not mapped field by field.
- partial: Define proposal_digest source and deterministic aggregation joins. Exact-byte proposal_digest and an agent_id join are provided; summary_join only says joins to the aggregate and does not define review-pass/proposal-generation/digest equality keys across all carriers.
- satisfied: Retain phase-specific absence/requirement of candidate fields and engine ownership. Existing phase_rule and engine-owned envelope remain explicit.

**OBS-P106-R5-NB-001**

- missing: Add a concise post-merge support checklist using existing traces, response/error IDs, denial-audit/journal correlation and gate/readback signals. The substantive rollout text still has only trigger/revert procedure; no post-merge signal checklist is added.
- missing: Name the checklist owner and observation window. The rollback owner is retained, but no support-check owner/window is defined.
- satisfied: Keep new telemetry, canaries and dashboards out of scope. Existing rollout strategy and metrics scope retain that boundary; this was already present.

**REL-P106-R5-NB-001**

- satisfied: Make every whole-gate rerun a fresh immutable exactly-two-record summary. The sequence and command_lifecycle_binding explicitly add this requirement.
- satisfied: Select one engine-owned active generation that supersedes rather than appends to prior attempts. Both lifecycle binding and rerun_generation explicitly state supersession rather than append.
- satisfied: Retain previous bounded nonpassing attempts as history outside current metric membership. The historical-evidence exclusion is explicit.

**REL-P106-R5-NB-002**

- satisfied: Add a bounded escalation checkpoint when a started revert remains nonpassing or unsettled. rollback/escalation and procedure require escalation after one working hour of nonpassing/unsettled surviving gates.
- satisfied: Use existing release channel/readback and name the responsible release owner. The new escalation sentence explicitly uses the existing release channel/readback under the release owner.
- satisfied: Preserve P106/P070 holds and prohibit automatic or partial retries. Both escalation and procedure explicitly retain the holds and retry prohibition.

**P106-API-R5-NB-001**

- satisfied: Compare supplied request IDs exactly. client_observable_result explicitly requires byte-for-byte caller-supplied comparison.
- satisfied: Compare fresh generated UUIDs structurally rather than against unrelated generated bytes. The same field explicitly requires structural UUID comparison.
- satisfied: Require one generated value across response header, typed extension, GraphQL/MCP error field and applicable propagation sites. All sites and one-value propagation are explicitly enumerated.

**APPLE-P106-R5-ADV-001**

- satisfied: Enforce declared changed-path scope; client/Swift/generated-contract/readback changes must return to the owning proposal. The retained allowed path families and forbidden policy exclude those changes; compatibility ownership keeps readback changes separately owned.
- satisfied: Require Swift decoder or remote UI proof only when a real client or wire boundary changes. Retained swift_boundary and ui_test_disposition make decoder/remote-UI proof conditional on owning changes; current RequestId parity and scope prohibit silent wire changes.
- satisfied: Keep GraphQL response-header/extension parity as the unchanged Apple-client boundary. surface_parity and client_observable_result preserve that wire behavior; the new parity clarification improves how generated IDs are compared.

## Material discrepancies

- Both P070 R4 candidates add atomic delivery-state rules but retain the contradictory cancellation-before-final-byte invalidation branch. Their declared subprocess allocations also exceed the global 45-second budget, and early-terminal revision states remain incomplete.
- P070 R4 invocation-outcome naming improves, but the original reviewer’s invocation ownership and advisory numerical graduation/evidence criteria are not supplied.
- P106 R4 still defines check-ID, rule and case metrics while its evidence contains only command-level records. Its new statement that command-level evidence is sufficient does not make the formulas computable.
- P106 R5 adds a grouped identity map while still declaring an unsupported recommendations field in proposal_review_v1; several required identity carriers/joins remain unspecified. Its top-level command summary is useful but lacks a complete typed/bounded record contract.
- P106 R5 supplies no substantive post-merge support checklist or observation owner/window outside excluded resolution receipts.

## Limits

- No older-proposal implementation, process execution, live rollout readback, validator/schema acceptance or fixture execution was performed or inferred.
- Canonical contracts not included as neutral source files were not checked against the live repository. In particular P070 R14 status_vocabulary acceptance and contract-validation success are not proven by a text-level corrected result.
- Two corrected rows preserve obligations already satisfied in baseline; newly_corrected excludes them. External prerequisite deferrals remain unresolved and unverified.
- No arm, speed, usage or treatment correlation is included. Only the parent may correlate opaque candidate IDs after this judgment is delivered.
