# Workflow execution engine

The Rust engine advances runs through a frozen graph. The macOS app reads projections and submits operator commands. For field definitions and wire values, use the [domain model](domain-model.md).

| Operation | Implementation | Contract |
| --- | --- | --- |
| Compile a new run | [Workflow compiler](../../control-plane/crates/workflow/src/compiler.rs) | `compile_for_new_run_v1` freezes workflow and catalog inputs. `compile_from_snapshot_json` reads persisted inputs. |
| Accept an operator command | [Command handler](../../control-plane/crates/engine/src/command_handler.rs) | Validate and journal the command, then persist the state change. |
| Select work and transitions | [Orchestrator](../../control-plane/crates/engine/src/orchestrator.rs) | Evaluate the compiled graph against approvals, artifacts and recorded evidence. |
| Dispatch an agent | [Background executor](../../control-plane/crates/engine/src/executor.rs) | Claim queued work, build the invocation from frozen inputs and collect attempt evidence. |
| Recover interrupted work | [Recovery service](../../control-plane/crates/engine/src/recovery.rs) | Reconcile durable execution and queue state before continuing. |

The [ACP transport](acp-runtime-transport.md) defines bounded input handoff, session capture and provider limits. Required outputs normally arrive in `CHAINWORKS_OUTPUT`. The engine validates the envelope and materializes the accepted content. Bounded exact-path discovery supports compatible file-based outputs. See the [output and recovery contract](output-contracts-failure-evidence-and-recovery.md) for missing, rejected and partially produced evidence.

### System tasks and deterministic proposal review routing

The engine supports first-class `SystemTask` types that execute without provider
invocation. The `proposal_review_router` uses `executor_mode: system.routing` to
perform deterministic reviewer selection over proposal evidence and catalog
metadata.

**Deterministic Routing (P060):**
Replaces fixed proposal-review fan-out with a scoring-based model that selects
2-5 specialists from an expanded catalog.
- **Scoring**: Based on force-includes, stack/surface/risk matches, strong keywords,
  repo signals, and cross-stack dependencies, with an overlap penalty.
- **Specialists**: Launches with seven core specialists (macOS, Apple architecture,
  Rust architecture, reliability, security, API contract, and observability/rollout)
  while cataloging others as disabled until a golden-output gate is passed.
- **Determinism**: The same inputs must produce identical selected order, evidence
  IDs, and plan hashes on replay.

**Key Artifacts:**
- **`AgentSelectionPlanV1`** -- the authoritative plan for selected reviewers,
  referencing compiler-owned materialization bindings.
- **`RoutingReceipt`** -- the terminal receipt for every routing outcome, including
  rationale, status, and input snapshot hashes.
- **`SystemExecution`** -- the lifecycle record for the system task, owning the
  task status and timestamps.

**Routing Conflicts and Fallbacks:**
- **Under-specified Selection**: If no specialists qualify, falls back to
  `product_owner` plus `architect` with a caution warning.
- **Mandatory Overflow**: If more than 5 mandatory reviewers match, blocks with a
  `Routing conflict` and requires operator intervention (e.g., cloning with
  overrides).

**Approval flow**: When a state has `approval: required`, the orchestrator pauses,
creates an `Approval` record, and publishes an `ApprovalRequest`. On resolution:
granted resumes execution (including any `runAfterApproval` block); rejected typically
cancels the run, but some workflows define explicit loopback transitions for
`approval.rejected == true` (e.g., looping back to proposal refinement).

**Cancellation**: The engine records the cancellation request and settles outstanding work. The [run status](../../control-plane/crates/domain/src/run.rs) distinguishes `cancelling` from `cancelled`.

**Retry profile authority (Rust control plane)**: V1 copied invocation payloads
retain their frozen mission, permissions and output contract. A sanctioned
`targeted_retry.provider_fallback` may select a different backend profile only
when it matches the frozen catalog and escalation tier/fallback route, durable
retry authority, source work item and source execution. P058 validation uses the
immutable tier recorded for the execution, because the mutable ledger may already
point to the next tier when failure settlement runs. Provider aliases are
normalized; omitted nullable profile settings clear the prior profile's values.
An incompatible retry payload at failed-stage scheduling is persisted as
`retry_payload_authority_invalid` and settles the stage failed/run blocked
atomically, rather than leaving a running stage with an exhausted queue.

### Durable Side Effects and Release Settlement

To handle irreversible or externally visible operations (release stages), the engine implements a durable side-effect ledger.
- **Durable Intent**: persists a `SideEffect` record before any external write attempt.
- **At-Most-Once Write**: allows at most one external-write attempt per `side_effect` row.
- **Fail-Closed Retry**: blocks retry, cancellation, scheduler advancement, and recovery mutations when unresolved side effects exist for the run or stage.
- **Operator Reconciliation**: routes ambiguous outcomes, conflicts, and unrecoverable effects to MCP `effects.*` tooling.
- **Wired Operations**: supports `git_commit`, `git_push`, `build_archive`, and `connect_upload`; `tag_create` and `artifact_publish` remain schema-supported deferred kinds.

### Worktree Mutation Barrier (P064)

To protect worktrees during orchestrated mutations (like main-sync), the engine uses an exclusive mutation barrier.
- **Barrier Acquisition**: Active sync or repair tasks request an exclusive barrier.
- **Consumer Blocking**: The scheduler prevents new read/write work items from being claimed while the barrier is active for a worktree.
- **Read-only Reviewers**: Review agents that read directly from the implementation worktree must declare `read` access and are subject to barrier blocking.

### Transition evaluator

Stateless evaluator for transition `when` clauses (ARCH-031). Supports only
canonical patterns:

| Pattern | Example |
|---|---|
| Always | `when: 'true'` |
| Artifact exists | `when: exists('proposal_review_summary')` |
| Approval granted | `when: approval.granted == true` |
| Approval rejected | `when: approval.rejected == true` |
| Comparison | `when: review.score >= vars.min_score` |
| Connectives | `expr and expr`, `expr or expr` |

Value resolution supports `vars.*` (runtime variables), `artifact.field` (artifact
metadata), and literals (int, double, bool, quoted string). Comparison operators:
`==`, `>`, `>=`, `!=`. Unrecognized expressions fail closed (return false).

### Transition authority resolver

The Transition Authority Resolver (ARCH-032) enforces the compiled workflow graph
as the sole authority for stage progression.

**Authority Rules:**
- The compiled workflow graph is the only authority for legal next state selection.
- Agent-authored `next_stage`, `next_action`, `run_state.json`, and narrative
  transition hints are treated as **advisory evidence only**.
- A legal declarative transition always takes precedence over a conflicting
  advisory hint.
- An advisory `next_stage` absent from the graph never creates a synthetic state.
- Multiple matched declarative transitions without a tie-break result in a
  blocking conflict.
- Unknown catalog artifact references (`exists(unknown_artifact)`) never evaluate
  to true; they are classified as `invalid_expression` (undeclared) or
  `missing_input` (declared but absent).

### Aggregate Artifact Field Authority

To ensure deterministic evaluation, aggregate artifact fields are classified by
authority (ARCH-035). For example, in `proposal_review_summary_v1`:

- **Transition Authoritative**: `pass`, `blocker_count`, `blocking_issues`,
  `required_changes`. These drive graph transitions.
- **Advisory Only**: `next_action`, `next_stage`. These are recorded as
  advisory evidence but cannot select a graph transition alone.
- **Contradiction Bearing**: `decision`. Used to detect internal aggregate
  inconsistency.

### Candidate Transition Evaluation

Every transition evaluation produces a `CandidateTransitionEvaluation` record
detailing why a transition matched or failed (ARCH-033).

Results include:
- `matched`
- `not_matched`
- `missing_input` (declared artifact absent)
- `invalid_expression` (undeclared artifact or invalid field)
- `evaluation_error`

### Transition Input Dependency Classification

Fail-closed behavior applies to all transition inputs (ARCH-036):
- If a referenced artifact is not declared by the workflow/catalog contract,
  it is `invalid_expression`.
- If declared but absent, it is `missing_input`.
- `exists(unknown_artifact)` never returns true in graph-authoritative evaluation.

#### Workflow Conflict and Advisory Rejection

If graph authority cannot determine a single valid next state, the engine persists
a `WorkflowConflictRecord`:
- `no_declarative_transition_matched`
- `multiple_declarative_transitions_matched_without_tie_break`
- `required_artifact_or_field_missing_for_transition`
- `aggregate_transition_truth_conflicted`
- `workflow_conflict_unverifiable`
- `implementation_handoff_unavailable`

If the graph advances legally despite a conflicting agent hint, the hint is
persisted as a `WorkflowAdvisoryRejectionRecord` for historical truth.

#### Lead Conflict Mediation

The engine provides automated conflict resolution through **Lead Conflict Mediation**.
Eligible conflicts are routed to a system lead for same-run resolution before
falling back to manual intervention.

**Mediation Lifecycle:**
1. **Detection**: A blocking conflict is detected and persisted.
2. **Escalation**: If mediation is enabled and a system lead is resolvable via
   `PhaseBLeadResolver`, the engine creates a `LeadConflictMediationRecord`.
3. **Execution**: The system lead is invoked with the conflict context. The
   execution is owned by the mediation record (`owner_kind: lead_conflict_mediation`).
4. **Settlement**: Lead output must satisfy the lead agent's
   `LeadResolutionContract`; malformed or absent output moves the mediation and
   conflict to `terminal_unverifiable`.
5. **Confirmation**: If the resolution requires operator sign-off, a
   `lead_mediation_confirmation` is created in the separate mediation confirmation
   store and appears in the mixed `approvals.list` inbox.
6. **Resolution**: Once confirmed or auto-settled, the mediation outcome resolves
    the conflict, enabling the orchestrator to advance the transition cursor.

**Compatibility Lead Resolver:**
Lead resolution uses a **versioned JSON compatibility map** (`docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json`) as the sole machine-authoritative source for lead selection until static catalog validation fully owns every executable workflow/catalog pair. This map defines exact matches between workflow/catalog pairs and their designated system lead. Fail-closed rules apply if no match or multiple matches exist.

**Validation and Preflight**:
Mandatory static validation and runtime preflight ensure exactly-one lead
resolution and `LeadResolutionContract` coverage. Failure to resolve a valid
lead results in a `terminal_unverifiable` conflict.

**Observability**:
Workflow-conflict rollout metrics are recorded in durable
`workflow_conflict_metric_events` rows. Lead-validation rollout adds
`phase_c_validation_outcome_total` for lead validation outcomes
(`static_fail`, `preflight_fail`, `legacy_catalog_warning`, `pass`), while
conflict resolution records `workflow_conflict_time_to_resolution_seconds`,
`conflict_reason_to_action_outcome_total`, and
`recovery_action_chosen_total`.

#### Status-based implementation handoff transitions


The implementation completeness and handoff contract uses status-based
transitions for the implementation loop. The `code_writer` exits the implementation
loop when the self-assessment status is `complete`, `handoff_required`, or `blocked`.

#### Implementation closeout readiness transitions

Implementation closeout readiness adds a stricter transition guard for the
implementation review stage (`state_9_implementation_reviewed`). A run may
enter manual release (`state_11_manual_release`) only when
`implementation_closeout_readiness_v1.decision == 'enter_manual_release'`.

This guard replaces the simpler `implementation_self_assessment_v2.complete == true`
check. It ensures that proposal-specific gates and implementation audits are satisfied
before a run is presented as release-ready.

If the closeout decision is `return_to_code_refine`, the run moves to
`state_10_implementation_refined`, provided the refine budget is not exhausted.
If the budget is exhausted or a non-code decision is required, the run routes to
`await_operator_decision` or `await_non_code_handoff`.

#### Quality-gate blocker boundary transitions

The full-MVP workflow contains a workflow-owned quality-gate blocker boundary
between implementation review and release. After `quality_gate_blocker_assessment`
exists, the orchestrator enters an in-process system task:
`task_type: quality_gate_boundary_evaluator` with
`executor_mode: system.quality_gate_boundary`. This task evaluates canonical
artifact-contract truth and writes `blocker_boundary_status_v1`; it does not call
a provider.

The compiled graph owns every route from that status:

| `blocker_boundary_status.status` | Workflow route |
|---|---|
| `output_settlement_required` | output-settlement recovery |
| `side_effect_reconciliation_required` | side-effect reconciliation |
| `runtime_recovery_required` | runtime recovery |
| `review_refresh_required` | implementation review refresh |
| `local_code_tail_present` | implementation refinement |
| `invalid_claim` | implementation review refresh |
| `blocked_no_progress` | manual boundary approval |
| `awaiting_human_boundary_approval` | manual boundary approval |
| `pass` | manual release |

Lower-layer recovery wins before boundary approval. The evaluator routes
unsettled outputs, unresolved side effects, and runtime recovery to their
dedicated states before a human can accept a blocker boundary. Stale, unknown,
or proposal-owned review evidence routes to review refresh. Fresh
code-writer-owned work routes back to implementation refinement. Unknown enum
values, missing required fields, or locally solvable blocker claims fail closed
as invalid claims.

The no-progress route is server-owned. A blocker may reach
`blocked_no_progress` only when the engine can match it to prior boundary truth
and a verified repeated no-progress signature; an agent-authored flag alone is
not enough.

The manual boundary gate preserves the normal approval model:
`approval.granted == true` enters the boundary-accepted state and
`approval.rejected == true` returns to implementation review refresh. The human
decision records accept/reject of the server-evaluated boundary only. It cannot
choose the next route.

After an accepted boundary, the workflow still owns the tail:
`followup_proposal_required` creates a follow-up proposal seed,
release-blocking external evidence enters an external evidence hold, and the
absence of release-blocking external blockers enters manual release.

### Transition Cursor Authority

Transition completion and cursor update are one atomic settlement unit (ARCH-034).
The run-level transition cursor is the authoritative continuation signal,
anchoring the run at the current state when a blocking conflict exists.

[Historical Swift orchestration, file map and architectural invariants](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/workflow-execution-engine.md).
