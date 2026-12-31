# Execution Truth and Recovery

Stable reference for the execution-truth, settlement, and recovery contract.

[Blocked-run carry-forward](blocked-run-carry-forward.md) creates a separately
reviewed successor while preserving the source as fenced historical truth. It
does not grant retry/resume authority to the source or inherit its approvals.

P058 layers a chain-level escalation contract on top of agent-level execution truth: tier advancement, trigger classification, ledger persistence, and recovery semantics are owned by the Rust control plane. See [escalation-policies.md](escalation-policies.md) for policy schema, pause-reason catalog, and rollout phasing. The escalation-specific invariants relevant to recovery readers are pinned in *Escalation chain invariants* below.

## Purpose

The runtime must be able to say, once and only once, what actually happened in an agent attempt after output, timeout, cancellation, limit exhaustion, relaunch, and recovery. The execution-truth model pins durable shutdown state, command-idempotency storage, bounded metric labels, rollout-contract readback, manual identity verification, and additive migration proof to persisted control-plane records.

This document is the stable contract for:

- canonical terminal outcomes on `AgentExecution`,
- stage-level settlement and recovery evidence on `StageExecution`,
- approval restoration and resume behavior,
- frozen-vs-runtime binding truth in reports,
- and recovery/report readers that must prefer persisted truth over heuristic reconstruction.

## Scope

This reference covers:

- agent-level terminal outcome classification,
- persisted truth columns versus supporting diagnostic envelopes,
- stage-level failure and recovery evidence,
- resume / approval-restore behavior after interruption,
- runtime binding truth as read by reports and operator surfaces,
- and the current proof-owning test suites for this slice.

It does not replace:

- the broader engine topology in [workflow-execution-engine.md](workflow-execution-engine.md),
- frozen run snapshots in [runtime-contract.md](runtime-contract.md),
- provider setup/platform behavior in [provider-platform.md](provider-platform.md),
- or operator-shell interaction rules in [operator-experience.md](operator-experience.md).

## Core Rules

### One canonical terminal outcome per agent attempt

Every settled `AgentExecution` uses exactly one canonical terminal outcome:

- `completed`
- `completed_with_transport_error`
- `failed_before_output`
- `failed_after_output_validation`
- `timed_out_before_output`
- `timed_out_after_output`
- `cancelled_before_output`
- `cancelled_after_output`
- `limit_exhausted_before_output`
- `limit_exhausted_after_output`

These values are the reference-owned terminal-outcome vocabulary and are persisted on `AgentExecution.canonicalOutcome` where legacy Swift records expose that field.

### Neutral finish markers are not success on their own

Transport finish markers such as `stop` or `session_closed` describe how streaming ended.
They do not by themselves prove successful completion.

Current classification rules in `RuntimeAgentExecutor` therefore require more than a neutral finish marker:

- durable output plus later transport failure becomes `completed_with_transport_error`,
- timeout before output becomes `timed_out_before_output`,
- timeout after output becomes `timed_out_after_output`,
- provider/app limit exhaustion becomes one of the explicit `limit_exhausted_*` outcomes,
- neutral stop with no durable output remains failure, not silent success.

### Flattened persisted columns outrank envelopes and receipts

The primary persisted execution-truth columns on `AgentExecution` are:

- `canonicalOutcome`
- `supervisionClassification`
- `transportErrorKind`
- `providerStopReason`
- `outputPresence`
- `settledAt`
- `runtimeProvider`
- `runtimeModel`

`outcomeEnvelopeJSON` is supporting diagnostic evidence.
It exists to explain the settled outcome, not to compete with it.

Readers must use this precedence:

1.  flattened persisted execution-truth columns,
2.  supporting evidence such as `outcomeEnvelopeJSON`, `providerReceiptJSON`, and validation payloads,
3.  coarse legacy fields like `AgentStatus` only when canonical columns are absent.

**Data authority**. The [PostgreSQL execution store](review-storage.md#storage-ownership-and-placement) holds the committed outcome. GraphQL, MCP, filesystem artifacts, report JSON and SwiftData projections provide readback and evidence.

Raw receipts or transcripts must never silently override canonical persisted outcome truth.

## Durable Execution-Truth Ownership

The Rust control plane owns lifecycle truth for runs, stages, agents, approvals,
artifacts, side effects, provider sessions, command idempotency, shutdown
receipts, rollout state, and operator readback. Northbound payloads and the
macOS app render or request that truth; they do not become alternative sources
of authority.

Durable ownership rules:

- Lifecycle commands require a lowercase UUIDv4 `caller_request_id` /
  `callerRequestId` and execute through command-idempotency rows.
- Caller intent is hashed from the command's semantic fields only. Diagnostic
  text, timestamps, display names, and caller request ids are excluded from the
  intent hash.
- `side_effects.force_reconcile` includes the canonical
  `decision_json_digest` in the intent hash because the operator decision is
  part of command intent.
- `provider_session.mark_process_absent` binds the authoritative provider
  session id and cancellation epoch before clearing an identity-ambiguous hold.
- Rollback requires an explicit target enforcement mode (`permissive` or
  `disabled`) and persists audit/idempotency rows before readback changes.
- JSON contracts that expose `schema_version` follow the append-only policy in
  [p083/schema-version-evolution-policy.md](p083/schema-version-evolution-policy.md).

### Command idempotency

`command_idempotency` and `command_request_aliases` are the durable authority
for replay, in-flight detection, same-intent aliasing, and request-intent
mismatch denial. The current lifecycle command set is:

- `runs.cancel`
- `runs.retry`
- `stages.retry`
- `approvals.resolve`
- `side_effects.force_reconcile`
- `provider_session.shutdown`
- `provider_session.mark_process_absent`
- `p083.rollback_execution`
- `p083.set_enforcement_mode`

Each command has a per-command TTL policy and failed-terminal retry policy in
the domain command contract. Failed terminal retry policy is command-specific:
one-way transitions such as approval resolution are not automatically retried,
while safe retry/requeue or identity-recovery commands use bounded retry or
cooldown behavior.

### Agent process end

`provider_sessions` stores the number and the start time of the agent process
before each prompt. One supervisor per process follows it from the opened session
until the process and its process group are gone, whatever ended the session, and
then sets `process_fate='absent_verified'` and one lifecycle state:

| Lifecycle state | What happened |
|---|---|
| `terminated_graceful` | The agent left after the daemon closed its session |
| `terminated_by_kill` | The daemon killed it: it did not leave in 5 seconds, or its prompt or close was abandoned |
| `self_exit_observed` | It left without a request |
| `orphan_settled` | An earlier daemon started it, and this daemon found it gone |

A command that the agent left in its process group delays the record until it
ends. [Closing the session](acp-runtime-transport.md#closing-a-session) ends such
commands too. The first record stands, a record from another run or process is
ignored, and `identity_ambiguous` is never overwritten.

At startup the daemon lists the processes still recorded as running and repeats
the check, at most a minute apart, until all of them are gone. A process number
that now belongs to a process with another start time counts as gone.

Limits: a record without a stored process number is never settled this way. A
command that detached itself into its own process group is not observed.

### Shutdown and manual identity recovery

Provider shutdown persists cancellation intent and planned signal side-effect
rows before signal dispatch. Recovery scans unresolved signal side effects and
identity-ambiguous provider sessions at daemon startup. If process identity
cannot be proven, the intent moves to a held state with
`process_fate='identity_ambiguous'`.

The macOS app renders `ManualProcessIdentityCheckBanner` from backend readback.
The banner can trigger a read-only identity probe and copy diagnostics. Clearing
the hold requires the operator command `provider_session.mark_process_absent`,
which confirms the process is absent, writes durable idempotency/journal rows,
sets `process_fate='absent_verified'`, and re-opens settlement.

### Late output and durable time

Late provider output after cancellation is latched into
`cancel_late_output_overflow` by normalized scope, run id, provider session id,
cancellation epoch, and overflow kind. Concurrent writers accumulate counters on
one latch row and leave active projection mutation blocked.

Shutdown and cancellation deadline rows store `baseline_sample_id` when a
durable monotonic clock sample is available. Readers use the stored baseline, or
the nearest at-or-before fallback for legacy rows, rather than reconstructing
deadlines from current wall-clock state.

### Rollout readback

`Run.p083RolloutContractReadback` and MCP `runs.get` expose rollout-contract
status, enforcement mode, hold conditions, rollback disposition, and related
diagnostics. Rollback disposition values are resolver-validated against
`rollback_disposition_v1` before serialization.

The historical gate aliases `proposal-083` and `p083` are retained as stable
proof commands. They validate stable reference/evidence files rather than a
proposal document.

### Watchdog-specific truth refines, but does not replace, canonical outcome

`supervisionClassification` is the durable refinement field for watchdog-specific execution truth.

The stable contract is:

- `canonicalOutcome` remains the terminal execution state,
- `supervisionClassification` carries watchdog-specific or integrity-specific refinement such as:
  - `idleHangBeforeFirstProgress`
  - `idleHangAfterProgress`
  - `idleHangReadLoop`
  - `idleHangAfterFirstEdit`
  - `mutationSideEffectMissing`
- `transportErrorKind` and `providerStopReason` remain orthogonal transport/provider evidence,
- `outcomeEnvelopeJSON` and receipts explain the settled truth but do not redefine it.

Readers must therefore interpret agent-level execution truth in this order:

1. `canonicalOutcome` for terminal state,
2. `supervisionClassification` for watchdog-specific refinement,
3. `transportErrorKind` and `providerStopReason` for transport/provider context,
4. evidence payloads only as supporting detail.

### Escalation chain invariants

Two escalation invariants directly affect recovery readers:

- **Overlap-free tier**: `escalation.tier_advanced` is emitted only after the previous tier reaches a settled terminal outcome, and no ledger holds more than one active tier. Force-detach windows therefore cannot double-charge provider quota.
- **Single scheduler transaction**: settlement, trigger selection, digest calculation, frozen policy lookup, readiness/capacity validation, and all `escalation_ledger` / `escalation_events` / `escalation_execution_metadata` updates commit in one PostgreSQL transaction. Provider launch occurs only after commit.

Full policy schema, pause-reason catalog, and Phase 2+ recovery contracts (force-detach replay, shutdown drain, bounded write admission) live in [escalation-policies.md](escalation-policies.md).

### Rust ACP runtime facts are durable execution truth

The Rust control plane persists provider-independent runtime facts for every ACP-backed
agent execution that reaches the engine-owned execution path. These facts are not log
parsing and are not reconstructed from transcripts during readback.

#### AgentExecution Owner Model

To support lead-mediated conflicts without synthetic stage states, `AgentExecution` 
uses a general owner model (ARCH-037). 
- **owner_kind**: `stage_execution` or `lead_conflict_mediation`.
- **owner_id**: References either `stage_execution_id` or `mediation_record_id`.
- **stage_execution_id**: Becomes nullable; required for `stage_execution` owners 
  and null for `lead_conflict_mediation`.

This allows mediation-owned executions to reuse the same retry, quota, 
artifact, and cost infrastructure as stage-owned executions.

`agent_execution_runtime_facts` is the durable execution-facts row keyed by
`agent_execution_id`. It records:

- `failure_kind` as a stable `AgentFailureKind`,
- `failure_kind_raw_debug` for future or provider-specific raw values,
- `failure_message_redacted` and its redaction version,
- `retry_after` and `operator_action_hint`,
- provider process / transport diagnostics such as exit status, transport code, and
  supervision classification,
- `output_settlement`,
- required-output validity and late-output counters,
- session reuse reason,
- `quota_ledger_id`,
- creation and update timestamps.

`escalation_ledger`, `escalation_execution_metadata`, and `escalation_events` are the durable chain-level companions to `agent_execution_runtime_facts`: tier advancements, chain exhaustion, and pause reasons are recorded there. Schema details live in [escalation-policies.md](escalation-policies.md).

`agent_execution_discovery_diagnostics` is a related durable table that owns detailed discovery pipeline execution decisions (exact paths, provider envelopes, meta-root bounding). `agent_execution_runtime_facts` projects those decisions into scalar `output_settlement` truth but does not store the full payload.
Current `AgentFailureKind` values include:

- `provider_quota`
- `provider_permission_required`
- `provider_permission_rejected`
- `provider_timeout`
- `provider_internal_error`
- `transport_epipe`
- `transport_protocol_error`
- `transport_closed`
- `mcp_startup_timeout`
- `mcp_permission_modal_stall`
- `xcode_host_environment_error`
- `missing_required_outputs`
- `invalid_output_contract`
- `cancelled_by_operator`
- `superseded_by_retry`
- `host_interruption`
- `tool_output_budget_preflight_denied`
- `tool_output_budget_exceeded`
- `unknown`

Rules:

- unknown stored failure kinds map to public `unknown` while preserving the raw value
  in operator-only debug readback,
- non-operator GraphQL/MCP readers must receive `null` or omitted raw debug detail,
- `quota_ledger_id` references the durable provider-quota retry ledger,
- runtime facts are the preferred source for recovery action hints and report summaries,
- output-settlement truth stays separate from failure-kind truth.

`AgentOutputSettlement` captures what happened to declared outputs independently of
why the provider finished:

- `none`
- `valid_outputs_from_completed_execution`
- `valid_outputs_from_failed_execution`
- `missing_required_outputs`
- `invalid_required_outputs`
- `ignored_late_outputs`

`ignored_late_outputs` is settlement truth, not an `AgentFailureKind`.

## Stage Truth and Recovery Evidence

### `StageExecution` is the stage-level owner

Stage-level truth remains anchored on `StageExecution`.
The current persisted stage fields for this slice are:

- `lineageID`
- `settlementKind`
- `settledAt`
- `activeOwnerToken`
- `validationFailureJSON`
- `evidencePacketJSON`
- `recoverySnapshotJSON`

The important contract is ownership, not file shape:

- stage terminality belongs to the stage record,
- failed-stage evidence belongs to the stage record,
- recovery recommendations belong to the stage record,
- reports and recovery surfaces read the stage record first instead of inferring truth from loose artifact scans.

`recoverySnapshotJSON` is stage-owned next-action truth, not agent-level execution truth.
It may narrow the operator action after a watchdog failure or exhausted retry, but it must not override the settled `AgentExecution` truth described above.

### Durable Side-Effect Ledger and Reconciliation

For irreversible or externally visible operations (e.g., `git_push`, `connect_upload`), success is not just about the agent finishing. The system must ensure that the side effect is durable and reconcilable if a crash occurs mid-execution. The `command_idempotency_contract_v1`, `shutdown_signal_side_effect_contract_v1`, and `provider_cancellation_intent_contract_v1` define these behaviors.

**Durability Rules:**
- **Durable Intent**: The control plane persists a `SideEffect` record with status `prepared` before the external operation begins.
- **Fail-Closed Retry**: If a run or stage has unresolved side effects (status `prepared`, `executing`, `externally_observed`, `needs_reconciliation`, `conflict`, or `unrecoverable`), the engine **blocks retry, cancellation, scheduler advancement, and recovery mutations** for that run/stage with `requires_effect_reconciliation`.
- **At-Most-Once Write**: The engine guarantees at most one external-write attempt per `side_effect` row. If an attempt fails or is ambiguous, the record moves to `needs_reconciliation` rather than auto-retrying. A versioned release effect that was never dispatched can be [released](#never-dispatched-release-effects) for a later attempt.
- **Idempotency**: Every side effect uses a deterministic `idempotency_key` (derived from run/stage/agent/target) to help external systems (like GitHub or App Store Connect) detect duplicate requests.
- **Readback Circuit Breaker**: Repeated ledger readback failures for the same call site open a fail-closed circuit breaker; fallback heuristics may describe risk but cannot permit mutation while the circuit is open.
- **Evidence Integrity**: Release evidence is file-spooled and checked through a manifest. Missing, partial, checksum, or size failures transition affected records to reconciliation-oriented readback instead of silently settling release truth.

**Side-Effect Statuses:**
- `prepared`: Intent recorded, operation not yet started.
- `executing`: Operation started, outcome unknown.
- `externally_observed`: Evidence suggests the side effect happened, but it's not yet settled.
- `needs_reconciliation`: Ambiguous outcome requiring operator or startup repair.
- `settled`: Side effect confirmed successful and linked to canonical state.
- `reconciled`: An operator resolved an ambiguous outcome, or recovery released an effect that was never dispatched.
- `conflict`: Idempotency conflict detected.
- `unrecoverable`: Side effect failed and cannot be safely retried.

**Reconciliation Paths:**
- **Ledger Recovery**: The daemon checks the ledger at launch, before interrupted work resumes, and every 15 seconds while it runs. `executing` effects that outlived their lease or deadline move to `needs_reconciliation`, as do `prepared` and `externally_observed` effects past their deadline. The check repeats because a daemon that restarts within the 30 or 60 second lease finds nothing expired at launch.
- **Settled-Evidence Audit**: `ResetSession` queues a `StartupRepair` work item. It runs the same recovery, then verifies the evidence of every settled effect. An effect whose evidence cannot prove the settled state moves to `needs_reconciliation`. Launch and the periodic check do not run this audit.
- **MCP Operator Tools**: Operators use `effects.list`, `inspect`, and `reconcile` to review unresolved effects and apply dispositions such as `mark_conflict`, `mark_unrecoverable`, or `clear_after_manual_verification`.
- **Retry After a Decision**: A versioned `git_commit` or `build_archive` that was dispatched and has no confirmed result runs again only if the operator decided `not_performed`. That decision releases the effect's idempotency key, and `stages.retry` then starts a new attempt that needs its own approval. Every other decision keeps the key. See [Retrying a versioned commit or archive](release-gate.md#retrying-a-versioned-commit-or-archive).
- **Read-Only Clients**: GraphQL, run reports, release receipts, and SwiftUI expose side-effect readback and recommended MCP next actions. They do not provide side-effect mutation affordances.

#### Never-dispatched release effects

A versioned release commits its lease first and records the dispatch in a second transaction. The Git commit, push, build or upload starts only after that second commit. If the daemon stops or the transaction fails in between, the row keeps `external_write_attempted=0`, which proves that nothing was sent.

Ledger recovery releases such an effect once its lease has expired. An effect that never got a lease is released after its deadline. The row becomes `reconciled` with `last_error_kind=released_before_dispatch`, its attempt closes as `aborted`, and the settlement source is `watchdog`. The row gives up its idempotency key by storing it as `released:<effect id>:<key>`, so a later attempt of the stage records a new effect under the original key. Rows that an earlier daemon already moved to `needs_reconciliation` are released the same way.

The status change fences the previous owner. Its dispatch requires `executing`, and PostgreSQL commits either the dispatch or the release. Recovery only frees the key and stops the effect from blocking the run. `stages.retry` can then start [a new attempt](release-gate.md#retrying-a-versioned-commit-or-archive) of the stage, which needs its own approval before it dispatches the operation. No operator decision on the effect is needed. An effect with `external_write_attempted=1` is never released.

### Workflow Conflict Recovery

When declarative graph authority fails to select a valid next state, the run
blocks with a `WorkflowConflictRecord`.

System routing is expected to produce a bounded reviewer set. If more than five
reviewers match mandatory routing rules, the router deterministically keeps the
five strongest reviewers, records `mandatory_overflow_pruned` in the
`AgentSelectionPlanV1` warnings, and records each pruned reviewer as a rejected
alternative with reason `mandatory_overflow_pruned`. Invalid overrides or
unverifiable routing inputs still fail closed.

**Conflict Classification:**
- `unresolved`: Initial state requiring attention.
- `routing_conflict`: Specifically for deterministic routing failures.
- `lead_mediation_pending`: Escalated to a system lead for same-run resolution.
- `operator_confirmation_required`: Lead produced a resolution that requires 
  manual approval.
- `resolved`: Successfully settled back into graph authority.
- `superseded`: A newer conflict fingerprint arrived before resolution.
- `terminal_unverifiable`: Irrecoverable conflict requiring manual resolution 
  (e.g., clone or manual edit).

**Advisory Rejection Truth:**
If the graph advances legally despite agent hints that would have caused a 
conflict, the runtime persists a `WorkflowAdvisoryRejectionRecord`. These are 
not blocking and appear in run reports and history as non-critical evidence of 
graph authority.

### Transition Cursor Authority

Transition completion and cursor update are one atomic settlement unit.
The run-level transition cursor is the authoritative continuation signal:

- `currentStageID` resolution is cursor-first.
- If a blocking `WorkflowConflictRecord` is current, the cursor remains anchored 
  at the current state with `resume_policy=await_conflict_resolution`.
- Transition settlement cannot be inferred from partial stage snapshots alone.

### Implementation Handoff Status

Runs entering implementation use `ImplementationHandoffStatus` to
track engine-owned handoff truth (ARCH-038):
- **Engine-Owned Handoff**: The engine owns the deterministic `approved_proposal`
  snapshot and handoff artifacts.
- **Durable Readback**: `code_writer_start_status` remains `not_queued` until an
  execution is actually claimed. `implementation_handoff_status` distinguishes
  between `ready`, `blocked_before_code`, and `running`.
- **Failure Handling**: Implementation-entry planning timeouts block with
  `implementation_handoff_unavailable` without losing the deterministic approved
  proposal. Retry resumes from the handoff/planning boundary.

### Recovery uses the narrowest valid next action

`StageRetryCoordinator` persists and rebuilds `RecoveryActionSnapshot` values that describe the narrowest valid next step:

- retry failed agent,
- retry failed stage,
- operator inspection first,
- clone run from frozen snapshot,
- clone run from current config.

`RunReportBuilder` and `RecoveryCoordinator` consume these snapshots directly when present and synthesize them from stage evidence only as a fallback.

### Provider quota recovery uses a durable ledger

Provider quota failures are classified as `provider_quota`, may persist `retry_after`,
and are linked to `agent_retry_budget_ledger` through
`agent_execution_runtime_facts.quota_ledger_id`.

The retry ledger is idempotent per execution and records whether a retry waited for
the provider reset window or explicitly consumed normal retry budget early. Stage
retry handling must consult this ledger before resetting execution state so operators
cannot accidentally hide quota exhaustion as an ordinary retry.

A persistence-contention requeue may retain a terminal `p058_claimed` execution.
The executor processes that replay only through existing queue completion checks;
it does not reopen a provider session or overwrite the execution's runtime facts.
Completion still requires same-owner valid-output evidence. A failed attempt
without that evidence follows normal work-item failure and stage settlement.
Session-reuse metadata updates change only the reuse reason, preserving failure,
quota, and output-settlement evidence.

Historical records whose failure facts were already cleared remain excluded from
automatic quota retry. An operator can request an ordinary stage retry after
independently verifying the original provider receipt's reset time and the normal
run/stage safety prerequisites. This creates a fresh attempt without reconstructing
the historical facts; an elapsed fallback ledger timestamp alone is not evidence
that the provider's actual reset has occurred.

Recovery snapshots should prefer runtime facts when selecting the next action:

- `provider_quota` -> wait for `retry_after` or explicitly consume budget,
- `provider_permission_required` -> provider authorization,
- `mcp_permission_modal_stall` -> Xcode/MCP authorization,
- `missing_required_outputs` -> inspect outputs then retry,
- `invalid_required_outputs` -> inspect contract then retry,
- `valid_outputs_from_failed_execution` -> accept degraded outputs or retry,
- `host_interruption` -> automated jittered retry under capacity caps.

### Host Interruption

`host_interruption` is a neutral or cautionary failure kind, not a critical provider
failure. It is detected by comparing monotonic and wall-clock timestamps or via macOS
system hooks.

Rules:
- Only executions running across the detected epoch are eligible for host interruption
  classification.
- Host-interrupted executions terminate ACP sessions and provider process groups
  before retry.
- Retries are exempt from provider quota retry budget but still count against
  active execution capacity.
- Before requesting runtime close, a writer transaction freezes the exact affected
  execution set and commits `cleanup_pending` evidence. This durable fence revokes
  old-worker settlement authority while executions remain `running` for capacity
  accounting. Cleanup runs outside the writer transaction; a second transaction
  cancels and settles those exact executions without reselecting only running rows.
  This also avoids reentrant writer waits from Xcode lease-release observations.
- Cleanup, retry evidence and source-claim supersession are matched to the exact
  execution, not every invocation in its stage. A sibling whose cleanup failed
  is not requeued by another sibling's successful cleanup.
- The closed session generation is invalidated in the host recovery transaction
  before its retry becomes claimable. A late `active_prompt_transport_closed`
  result from the superseded execution preserves the host retry and its evidence,
  even if the replacement is already running/completed or the old invocation
  reached its ordinary auto-requeue limit.
- Worker completion, failure and transient-persistence requeue are fenced by the
  claimed `agent_execution_id` and execution cancellation in the write
  transaction. A stale worker cannot finalize a replacement or enqueue its
  failure advance. When cleanup fails, cancellation keeps the old worker from
  bypassing the cleanup hold, even if its work item retains the running preclaim
  or host-evidence diagnostics fail. General queue APIs keep their intentional
  pending-item settlement semantics.
- The worker repeats every settlement step that PostgreSQL left unanswered: the
  accepted-output check, retry eligibility, the check for a release held by the
  operator, completion, requeue, failure and closing the execution. Until the next startup nothing else returns such an
  item to the queue, and a check that got no answer proves nothing about the
  result. Repeats back off to five seconds and use the claimed `attempt_count`
  as well, because a requeued invocation keeps its `agent_execution_id`. An
  item that has already moved to another attempt is left alone.
- An answer ends the repeats, including `publication_outcome_unknown` after a
  COMMIT without a reply. That fence still needs a restart. A stop also ends
  the wait and leaves the item `running` with its active claim for startup
  recovery. See the
  [settlement source](../../control-plane/crates/engine/src/executor/attempt_settlement.rs).
- No-op captured-attempt finalizers explicitly finish their queued transaction;
  they do not report dropped-transaction failures to the writer.
- If recovery is interrupted between phases, the existing startup requeue path
  retires the old generation and resolves its pending fence in the same transaction
  as a successful requeue, including journal-backed crash replay. Evidence records
  `retry_recovered_on_startup` and `unknown_after_restart`, not cleanup success.
  Existing startup retry budgets and exhaustion holds are unchanged.
- Successful provider results also check durable host ownership before output
  discovery, repair or persistence. Artifact import rechecks durable host ownership
  in its writer transaction before inserting artifacts, activating generations or
  closing claims; completed cleanup does not restore an old attempt's authority.
  Accepted output and terminal agent status commit together, so host recovery cannot
  capture an execution between artifact acceptance and completion. Mediation-owned
  completion uses the same host fence in its settlement transaction.
- A host-fenced late result leaves retry/cleanup hold, source claim, agent and stage
  truth untouched and cannot enqueue advance. Non-host P082 cancelled-late-output
  quarantine retains its existing claim-CAS settlement semantics.

Provider-free regression proof:
[host recovery and late ACP finalization](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/host-interruption-active-prompt-finalization-2026-09-07.md).

### Startup Recovery

Startup recovery repair is the first phase of daemon execution. It reconciles
stale running work from a previous process crash or hard shutdown.

Rules:
- **Capacity-Aware Requeue**: Recovered work is requeued through the same capacity
  gates as ordinary work. It does not bypass global, provider, or per-run caps.
- **Durable Readback**: Startup recovery progress is persisted in the
  `startup_recovery_readbacks` table and exposed via GraphQL/MCP so operators
  can see the recovery backlog during initialization.
- **Stale Repair**: A terminal, skipped, or superseded stage must not own a
  running agent execution after startup repair completes.
- **Idempotency**: Repeated startup repair cycles converge to the same truth
  without duplicating work items.

## Resume and Approval Restore

### Atomic transition settlement and cursor authority

Transition completion and cursor update are one settlement unit in the execution-persistence flow. Recovery never infers continuation from partial stage snapshots alone.

The run-level transition cursor is the authoritative continuation signal:

- `currentStageID` resolution is cursor-first — if cursor metadata is present, projection and UI-facing stage state follow it; `stageExecutions` order is a compatibility fallback only.
- Interrupted transition paths keep intermediate marker state so the system can surface exact interruption and continue deterministically.
- Workflow-map projection and report/recovery builders derive continuation from cursor data before stage aggregate views.

Invariants:

1. no UI-facing stage claims resumable state without matching cursor continuity,
2. repeated projection/recovery cycles converge to the same cursor-derived stage,
3. resumed runs never lose transition intent when partial transition state is present.

Implementation owners: `Run` cursor metadata and derived-stage helpers, `WorkflowMapProjectionService`, `RunReportBuilder`, `RecoveryCoordinator`.

### Resume is fail-closed

`ResumeManager` does not blindly restart work.
It classifies interrupted runs as:

- resumable,
- needing operator decision,
- or not resumable.

That classification already considers:

- compiler-version mismatches,
- frozen snapshot rebuild failure,
- workflow or catalog drift,
- side-effect-stage interruption,
- and frozen workspace-path validity.

### Approval restore preserves operator context

Approval-bound runs are allowed to restore visible pending approval context after relaunch.
The contract is:

- approval gates restore the same operator decision point (read-only/diagnostic in P031) when the persisted state still supports it,
- drift can be surfaced as context without silently discarding the approval state,
- recovery or report readers must not invent a new approval truth that was not persisted.

`Approval.lineageID` and `Approval.repairedAt` exist as persisted approval-truth fields for this slice; consumers should treat them as the canonical lineage metadata when present.

## Runtime Binding Truth

Execution truth is not only about success or failure.
Reports also need to say what provider/model actually ran.

The current read path combines:

- run-level frozen intent and trust metadata on `Run`,
- frozen provenance in `bindingProvenanceJSON`,
- and runtime provider/model evidence persisted per `AgentExecution`.

Rules:

1. frozen binding intent remains historical context, not reconstructed guesswork,
2. runtime provider/model evidence should be shown when present,
3. weak or contradictory runtime evidence should downgrade trust instead of manufacturing certainty.

The narrower binding contract is documented in [provider-binding-truth.md](provider-binding-truth.md).

## Recovery and Report Read Order

Current report/recovery readers should prefer:

1.  `AgentExecution` execution-truth columns,
2.  `command_idempotency` and `shutdown_interrupted_receipts` as durable command and shutdown state,
3.  Rust `agent_execution_runtime_facts` when present,
4.  `StageExecution` failure and recovery payloads,
5.  run-level trust / provenance metadata,
6.  coarse legacy statuses only as compatibility fallback.

This keeps report timelines, failed-step summaries, retry hints, and resume guidance tied to persisted truth rather than heuristic rescans of historical artifacts.

## Verification and Proof Owners

This slice is currently proved primarily through current-head non-UI test suites rather than a dedicated standalone wrapper gate.

High-signal proof owners include:

-   `RuntimeAgentExecutorTests` for transport-outcome classification and limit exhaustion,
-   `OrchestratorTests` for persistence of canonical outcome, provider/model truth, and validation-after-output settlement,
-   `ResumeManagerTests` for interrupted-run classification and approval restore behavior,
-   `RecoveryCoordinatorTests` for narrow recovery action ownership,
-   failed-stage evidence and report/recovery fallback suites,
-   `control-plane/crates/db/tests/proposal_083_migrations.rs` for execution schema invariants and historical migration descriptors,
-   historical P083 closeout fixtures (retained in Git history) for command idempotency, shutdown, cancellation, late output, UI, metrics, and macOS behavior,
-   `./scripts/test-gate.sh proposal-083` / `./scripts/test-gate.sh p083` for the retained execution-truth ownership proof gate,
-   `./scripts/test-gate.sh proposal-058` for Rust ACP runtime facts, claim/start ownership,
    source-generation artifact ownership, GraphQL/MCP readback parity, and provider-quota
    retry ledger behavior.

## Adjacent References

Use:

- [runtime-contract.md](runtime-contract.md) for frozen snapshots and artifact boundaries,
- [workflow-execution-engine.md](workflow-execution-engine.md) for orchestrator topology,
- [run-control.md](run-control.md) for cancellation settlement and operator-visible cancel truth,
- [provider-binding-truth.md](provider-binding-truth.md) for historical binding provenance,
- [operator-experience.md](operator-experience.md) for shell/report/recovery presentation contracts.
