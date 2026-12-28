# Domain model

The daemon owns run state in the [PostgreSQL execution store](review-storage.md#storage-ownership-and-placement).
The macOS operator app reads projections and submits commands. See the
[domain types](../../control-plane/crates/domain/src) for serialized fields and
status values, the [execution catalog](../../control-plane/crates/db/src/session_store/relational/catalog.json)
for logical fields and constraints, and the [PostgreSQL schema](../../control-plane/crates/db/src/session_store/postgres.sql)
for the storage tables.

## Models

| Record | Relationship and authority |
| --- | --- |
| [Idea](../../control-plane/crates/domain/src/idea.rs) | Operator request and project identity. A run references its source idea. |
| [Run](../../control-plane/crates/domain/src/run.rs) | Frozen plan, workspace and execution cursor. Its status distinguishes an outstanding cancellation from a settled one. |
| [Stage](../../control-plane/crates/domain/src/stage.rs) | A stage execution belongs to a run and records progress through the compiled graph. |
| [Agent execution](../../control-plane/crates/domain/src/agent.rs) | Records an individual attempt, provider evidence, timing and costs when available. |
| [Approval](../../control-plane/crates/domain/src/approval.rs) | Operator decision associated with a run and stage. |
| [Artifact](../../control-plane/crates/domain/src/artifact.rs) | Metadata identifying output content, its path and provenance. |

## Provenance and drift detection

The [workflow compiler](../../control-plane/crates/workflow/src/compiler.rs) stores the compiled run inputs at creation. Recovery reads the frozen plan. Consult [execution truth and recovery](execution-truth-and-recovery.md) for drift, retries, missing data and the handling of older runs.

## Control-Plane Only Models (Rust)

The [domain crate](../../control-plane/crates/domain/src) defines mediation, routing, retry instructions and durable side effects. The API exposes selected fields through projections.

### `LeadConflictMediationRecord`

Tracks the lifecycle of a system-lead mediation for a workflow conflict.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `runID` | `String` | Run being mediated |
| `conflictID` | `String` | Original blocking conflict identifier |
| `conflictFingerprint`| `String` | Deterministic fingerprint for the conflict |
| `status` | `LeadMediationStatus` | `pending` · `queued` · `running` · `awaiting_output_validation` · `operator_confirmation_required` · `settled` · `terminal_unverifiable` · `canceled` · `superseded` |
| `leadAgentID` | `String` | System lead agent chosen for mediation |
| `chosenAction` | `String?` | Action chosen by the lead |
| `chosenNextStateID`| `String?` | Target next state ID |
| `operatorRationale` | `String?` | Sanitized plain-text rationale for the operator |
| `sanitizedProgress` | `String?` | Non-empty progress string for pending/queued states |
| `validationErrors` | `String?` | JSON-serialized validation errors |
| `settlementResult`| `String?` | Result classification (e.g., `rejected_clone_manual`) |
| `confirmationSubjectID`| `String?` | Link to the operator confirmation item |
| `costSummaryJSON` | `String?` | Structured cents-based cost data |

### `LeadMediationConfirmation`

A separate store for operator sign-off on mediation outcomes. These are unioned with stage approvals in the `approvals.list` MCP tool.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `mediationRecordID`| `String` | Linked mediation record |
| `runID` | `String` | Run ID |
| `conflictID` | `String` | Conflict ID |
| `conflictFingerprint`| `String` | Fingerprint to validate against stale outcomes |
| `status` | `ConfirmationStatus` | `pending` · `resolved` · `superseded` · `expired` · `canceled` |
| `suggestedAction` | The lead's recommendation for the operator |
| `requestedAt` | `Date` | When the confirmation was requested |
| `deadlineAt` | `Date?` | Expiration window; engine-owned watchdog settles fail-closed on expiry |
| `readbackRef` | `String?` | Reference for report or GraphQL awareness navigation |
| `idempotencyScopeKey`| `String?` | Prevents duplicate resolutions |
| `resolvedAt` | `Date?` | Resolution timestamp |
| `resolvedByPrincipalID`| `String?` | Identity of the resolving operator |

### `SystemExecution` (Rust-only)

The lifecycle record for a first-class `SystemTask` (e.g., `system.routing`).

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `runID` | `String` | Run ID |
| `stageID` | `String` | Stage ID |
| `attemptID` | `Int` | Attempt number |
| `taskID` | `String` | Task identifier |
| `taskType` | `String` | `proposal_review_router` |
| `status` | `SystemStatus` | `queued` · `running` · `succeeded` · `blocked` · `failed` |
| `startedAt` | `Date` | When the task started |
| `completedAt` | `Date?` | When the task finished |
| `receiptID` | `String?` | Linked `RoutingReceipt` ID |
| `planHash` | `String?` | Hash of the resulting `AgentSelectionPlanV1` |
| `failureKind` | `String?` | e.g., `mandatory_overflow` |

### `RoutingReceipt` (Rust-only)

The authoritative result of a deterministic routing attempt.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `runID` | `String` | Run ID |
| `stageID` | `String` | Stage ID |
| `attemptID` | `Int` | Attempt number |
| `systemExecutionID` | `String` | Linked `SystemExecution` ID |
| `status` | `String` | `succeeded` · `failed` · `under_specified` |
| `failureKind` | `String?` | e.g., `mandatory_overflow`, `invalid_override` |
| `planHash` | `String?` | Hash of the resulting plan |
| `inputSnapshotHashes`| `String` | JSON hashes of proposal, catalog, and rules |
| `operatorActions` | `String?` | Overrides applied by the operator |
| `createdAt` | `Date` | Creation timestamp |

### `DynamicMaterializationRecord` (Rust-only)

Tracks the materialization of selected agents in a `dynamic_parallel` block.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `runID` | `String` | Run ID |
| `stageID` | `String` | Stage ID |
| `attemptID` | `Int` | Attempt number |
| `phaseID` | `String` | Workflow phase ID |
| `planHash` | `String` | Linked `AgentSelectionPlanV1` hash |
| `bindingID` | `String` | Selected agent binding ID |
| `agentExecutionID` | `String` | Created `AgentExecution` ID |
| `idempotencyKey` | `String` | Prevents duplicate materialization |

### `RetryOperatorInstructionBinding` (Rust-only)

Durable parent binding for operator-guided retries (P065).

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `journalID` | `String` | Linked command journal ID |
| `runID` | `String` | Run ID |
| `stageID` | `String` | Stage ID |
| `sourceStageExecutionID`| `String` | Original failed/blocked attempt |
| `retryStageExecutionID` | `String` | The new retry attempt |
| `retryAttemptNumber` | `Int` | Incrementing attempt |
| `targetAgentExecutionID`| `String?` | Null for full-stage retry |
| `scopeKind` | `String` | `full_stage_retry` · `targeted_retry` · `targeted_retry_fallback_full_stage` |
| `instructionText` | `String` | The 1-2000 character instruction |
| `instructionSHA256` | `String` | Content hash for fingerprinting |
| `createdAt` | `Date` | Creation timestamp |
| `createdByPrincipalID` | `String` | Identity of the operator |
| `createdByPrincipalClass`| `String` | Principal class (operator) |

### `RetryOperatorInstructionDelivery`

Per-work-item delivery record for retry instructions (P065).

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `bindingID` | `String` | Linked parent binding |
| `workItemID` | `String?` | Linked InvokeAgent work item |
| `agentExecutionID` | `String?` | Linked agent execution |
| `status` | `String` | `pending` · `delivered` · `failed` |
| `failureReason` | `String?` | e.g. `no_invoke_agent_work_items` |
| `createdAt` | `Date` | Creation timestamp |
| `updatedAt` | `Date` | Last update |
| `deliveredAt` | `Date?` | When prompt augmentation succeeded |


### `SideEffect` (Rust-only)

The durable record for an irreversible or externally visible release operation.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `runID` | `String` | Run ID |
| `stageExecutionID` | `String` | Stage execution ID |
| `agentExecutionID` | `String?` | Agent execution ID (optional) |
| `effectKind` | `EffectKind` | `git_commit` · `git_push` · `build_archive` · `connect_upload` · `tag_create` · `artifact_publish` |
| `targetKey` | `String` | Target identifier (e.g. branch, repo, file path) |
| `idempotencyKey` | `String` | Deterministic key for external idempotency |
| `idempotencyKeyVersion`| `Int` | Version for idempotency key derivation |
| `requestFingerprint` | `String` | Content-based fingerprint of the request |
| `requestFingerprintVersion`| `Int` | Version for fingerprinting logic |
| `status` | `SideEffectStatus` | `prepared` · `executing` · `externally_observed` · `needs_reconciliation` · `settled` · `reconciled` · `conflict` · `unrecoverable` |
| `ownerInstanceID` | `String?` | Identity of the executing daemon instance |
| `leaseAcquiredAt` | `Date?` | When the lease was acquired |
| `leaseRenewedAt` | `Date?` | When the lease was last renewed |
| `leaseExpiresAt` | `Date?` | When the lease expires |
| `deadlineAt` | `Date?` | Hard deadline for completion |
| `externalWriteStartedAt`| `Date?` | When the external operation actually started |
| `externalWriteAttempted`| `Bool` | Whether an external write was actually started |
| `attemptBudgetRemaining`| `Int` | Number of retries allowed (fail-closed) |
| `expectedEvidenceJSON` | `String?` | Expected evidence for settlement |
| `observedEvidenceSummaryJSON`| `String?` | Summary of evidence observed so far |
| `evidenceRoot` | `String?` | Root path for evidence files |
| `lastErrorKind` | `String?` | e.g. `transport_error`, `deadline_exceeded` |
| `lastError` | `String?` | Detailed error message |
| `settlementTxnID` | `String?` | DB transaction ID that settled the effect |
| `createdAt` | `Date` | Creation timestamp |
| `updatedAt` | `Date` | Last update |

### `SideEffectAttempt` (Rust-only)

Individual attempt record for a side effect.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `sideEffectID` | `String` | Parent side effect ID |
| `attemptNumber` | `Int` | Attempt counter |
| `attemptKind` | `String` | `external_write` · `readback_reconciliation` |
| `ownerInstanceID` | `String` | Identity of the executing daemon instance |
| `startedAt` | `Date` | When the attempt started |
| `completedAt` | `Date?` | When the attempt finished |
| `deadlineAt` | `Date?` | Attempt-specific deadline |
| `exitStatus` | `String?` | Process exit status or transport code |
| `stdoutPath` | `String?` | Path to spooled stdout |
| `stderrPath` | `String?` | Path to spooled stderr |
| `tracePath` | `String?` | Path to spooled trace/logs |
| `observedEvidenceSummaryJSON`| `String?` | Evidence observed during this attempt |
| `errorKind` | `String?` | Stable error category |
| `error` | `String?` | Detailed error message |

### `SideEffectSettlement` (Rust-only)

The authoritative settlement or reconciliation record for a side effect.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique identifier (UUID) |
| `sideEffectID` | `String` | Parent side effect ID |
| `settlementStatus` | `SideEffectStatus` | Resulting terminal status |
| `settlementSource` | `String` | `executor` · `mcp_operator` · `startup_recovery` · `watchdog`. Every operator decision uses `mcp_operator`; the command journal names the command |
| `receiptArtifactID`| `String?` | Link to external receipt artifact |
| `reconciliationReportArtifactID`| `String?` | Link to operator-visible report |
| `appliedAt` | `Date` | When the settlement was applied |
| `appliedBy` | `String?` | Identity of the operator or service |
| `dispositionID` | `String?` | Idempotency key for operator dispositions |
| `settlementAttemptID`| `String?` | The attempt that led to this settlement |
| `decisionJSON` | `String?` | Rationale for manual reconciliation |
| `decisionJSONHash` | `String?` | Payload hash for disposition idempotency |

## Escalation Models (Rust-owned Projections)

Escalation state is owned by the Rust control plane. The macOS app reads these as DTOs via GraphQL. All enum-like fields use authoritative raw strings for forward compatibility; unknown future values must round-trip unchanged.

### `EscalationChainStateDTO`

Represents one active or historical escalation chain for a specific agent execution.

| Field | Type | Notes |
|---|---|---|
| `id` | `String` | Unique ledger identifier |
| `runId` | `String` | Target run ID |
| `stageId` | `String` | Originating stage ID |
| `agentId` | `String` | Originating agent ID |
| `policyId` | `String` | Resolved `escalation_policy_v1` ID |
| `policyHash` | `String` | Hash of the frozen policy used at chain start |
| `statusRaw` | `String` | `active` · `paused` · `exhausted` · `cancelled` |
| `currentTierId` | `String?` | ID of the currently active tier |
| `currentTierKindRaw` | `String?` | `same_backend_retry` · `backend_profile` · `lead_mediation` · `pause` |
| `chainAttemptIndex` | `Int` | 0-based index of the attempt in the overall chain |
| `triggerRaw` | `String?` | Raw trigger code (e.g. `repeated_same_blocker_digest`, `transport_failure`) |
| `pauseReasonRaw` | `String?` | Raw pause reason code (e.g. `capacity_probe_failed`, `escalation_policy_drift`) |
| `operatorActionHint` | `String?` | Human-readable server-owned hint for the operator |
| `runbookAnchor` | `String?` | Slug for runbook lookup in `docs/runbooks/escalation` |
| `createdAt` | `String` | RFC3339 timestamp |
| `updatedAt` | `String` | RFC3339 timestamp |

### `EscalationSnapshot`

An immutable presentation snapshot produced by `EscalationReadAdapter`. Consumed by SwiftUI views to render the escalation UI.

| Field | Type | Notes |
|---|---|---|
| `runId` | `String` | Target run ID |
| `activeChains` | `[EscalationChainStateDTO]` | All escalation chains for the run |
| `pauseReasonRaw` | `String?` | Dominant pause reason from the first paused chain |
| `isKillSwitchEngaged` | `Bool` | `true` if any chain is paused with `escalation_kill_switch_engaged` |
| `isPolicyDrift` | `Bool` | `true` if any chain is paused with `escalation_policy_drift` |
| `hasActiveEscalation` | `Bool` | `true` if there are any chains (active or paused) |
| `pausedChainCount` | `Int` | Count of chains in `paused` or `exhausted` state |

[Historical SwiftData schema, run repository and cost model](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/domain-model.md).
