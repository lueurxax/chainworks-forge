# MCP Northbound Control-Plane Server

Stable reference for bearer-auth, caller-scoped capability filtering, per-command audit journaling, and `journal_id` surfacing on the Rust control-plane daemon's northbound surfaces.

This document describes the implemented system. It is not a proposal or future-state design.

Related stable docs:

- [rust-control-plane.md](rust-control-plane.md)
- [run-control.md](run-control.md)
- [blocked-run-carry-forward.md](blocked-run-carry-forward.md)
- [failed-stage-evidence-delivery-preflight-and-mcp-resolution.md](failed-stage-evidence-delivery-preflight-and-mcp-resolution.md)
- [steward-analysis-system.md](steward-analysis-system.md)
- [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md)
- [test-gates.md](test-gates.md)
- [ui-action-boundary.md](ui-action-boundary.md)

## Purpose

The Rust control-plane daemon exposes two northbound surfaces on a single port (default `0.0.0.0:4000`):

- **MCP** — JSON-RPC over stdio and Streamable HTTP (`/mcp`). Serves tools and resources to agents, CLIs, and automations. `runs.get` includes execution-truth rollout readback such as `rollout_contract_rollback_disposition` (wrapped per `rollback_disposition_v1`) and `p083_shutdown_queue_rank`; the command tools (`provider_session.shutdown`, `provider_session.mark_process_absent`, `p083.rollback_execution`, `p083.set_enforcement_mode`, `runs.retry`, `side_effects.force_reconcile`) are registered for authorized operator callers, validate lowercase UUIDv4 `caller_request_id` values, require `decision_json` for `side_effects.force_reconcile`, and dispatch through durable command-idempotency handlers.
- **GraphQL** — HTTP POST `/graphql` and subscriptions over `/graphql/ws`. Serves read queries, approval-gate decisions, operator lifecycle mutations, and event streams to the macOS operator UI. Execution-truth readback includes `p083RolloutContractReadback` on `Run`, the `p083IdentityHoldSessions` read query, the `RollbackDispositionJSON` output scalar with resolver-side validation, and operator-only lifecycle mutations for provider shutdown, process-absent confirmation, rollback, enforcement-mode changes, and run retry.

MCP is the external control plane for operational commands. The governed macOS UI remains a GraphQL read/subscription surface plus the approval-only human-gate mutation path; it does not route execution-truth lifecycle mutations. Most non-approval operational commands such as run start, cancellation, stage retry, session reset, compaction, recovery, cloning, and experiment control are MCP-only. The governed UI action boundary is summarized in [ui-action-boundary.md](ui-action-boundary.md).

Both surfaces are authenticated with bearer tokens and filter their visible surface area by the caller's principal class. Ordinary command tools and GraphQL command mutations use `engine::command_handler::CommandHandler`; its executions write an auditable row to `command_journal` tagged with the caller's surface, principal id, principal class, and tool/mutation name. The six blocked-run carry-forward tools use the canonical `CarryForwardService`, with separate durable request/result binding and freshly authorized replay. A denied preparation can retain its audit receipt without creating a successor or ordinary dispatch. See [blocked-run-carry-forward.md](blocked-run-carry-forward.md#mcp-and-readback).

P081 adds the boundary-first authorization contract that supersedes static-only
principal-class filtering. The matrix, executable fixture, validator, audit-log
storage, `CallerClass` enum, and principal-table `schema_version 3` reader are
implemented. A daemon-injected `BoundaryPolicy` governs MCP `initialize`,
`tools/list`, and `tools/call` with mode-aware semantics (`shadow`, `enforce`,
`read_only_safe_mode`, `legacy_compat`). Known-but-denied tools return JSON-RPC
`-32004` with structured policy data, `initialize` advertises the
`boundary_policy` capability (`capability_schema_version: 1`), and
`command_journal.caller_class` is populated by the shared decision path. See
[boundary-first-api-auth-contract.md](boundary-first-api-auth-contract.md) for
the matrix, rollout modes, audit, idempotency, and readback contracts.

## Scope

This reference covers:

- the `auth` crate and principal table (bootstrap, fail-closed, file-mode)
- domain-owned typed capability identifiers
- bearer auth on MCP HTTP, MCP stdio (via `initialize`), GraphQL HTTP, and GraphQL WebSocket transports
- per-class capability filtering for MCP `tools/list`, `tools/call`, `resources/list`, `resources/read`
- the GraphQL approval mutation boundary, execution-truth operator lifecycle mutation surface, and legacy non-UI compatibility boundary
- `CommandHandler` caller-context propagation and `command_journal` audit row shape
- the `command_journal` redaction matrix
- `journal_id` surfacing on MCP command-tool responses and GraphQL command mutation payload wrappers
- the typed `DeliveryPreflight` object on blocked MCP `runs.start`
- the dogfood `.mcp.json` / `CLAUDE.md` contract
- the canonical `proposal-029-mcp` verification gate

It does not cover:

- southbound per-agent MCP policy (covered by [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md))
- token rotation, revocation, or delegation (daemon reads the principal table once at startup; changes require a restart)
- YAML-driven or per-subscription capability policy (first-wave uses static class tables)

## Crate graph

Auth lives in its own crate so that both northbound server crates can depend on it without creating a reverse edge:

```text
domain  <-  auth  <-  mcp-server
               <-  graphql-server
               <-  engine
```

- `domain` has no new dependencies; it owns `PrincipalClass`, `CallerSurface`, `CallerContext`, `CapabilityToolId`, and `ResourceTemplateId`.
- `auth` depends only on `domain`. It owns `Principal`, `PrincipalTable`, `AuthError`, `resolve_bearer`, `extract_bearer_token`, `filter_tools`, `filter_resources`, `match_resource_uri`, and the static class -> capability tables.
- `mcp-server` and `graphql-server` depend on `auth` and `engine`. Neither depends on the other.

Implementation: `control-plane/crates/domain/src/commands.rs` (`PrincipalClass`, `CallerSurface`, `CallerContext`), `control-plane/crates/domain/src/capabilities.rs` (`CapabilityToolId`, `ResourceTemplateId`), `control-plane/crates/auth/src/lib.rs` (principal types, token resolution, capability filtering).

## Typed capability and resource identifiers

`CapabilityToolId` and `ResourceTemplateId` are closed enums in `domain`. Adding a new MCP tool or resource template requires adding a variant here, which forces Rust's exhaustive-match checker to flag every policy table, filter, and converter that has not yet been updated.

### Registered tool capabilities

| `CapabilityToolId` variant | MCP tool name | Command tool? |
|---|---|---|
| `IdeasCreate` | `ideas.create` | no (direct) |
| `IdeasList` | `ideas.list` | no (direct) |
| `RunsStart` | `runs.start` | yes |
| `RunsList` | `runs.list` | no (direct) |
| `RunsGet` | `runs.get` | no (direct) |
| `RunsCancel` | `runs.cancel` | yes |
| `RunsContinuationPreview` | `runs.continuation_preview` | no (canonical service read) |
| `RunsContinueBlocked` | `runs.continue_blocked` | yes (canonical carry-forward service) |
| `RunsContinuationGet` | `runs.continuation_get` | no (canonical service read) |
| `RunsContinuationActivate` | `runs.continuation_activate` | yes (canonical carry-forward service) |
| `RunsContinuationReconcile` | `runs.continuation_reconcile` | yes (canonical carry-forward service) |
| `RunsContinuationAbort` | `runs.continuation_abort` | yes (canonical carry-forward service) |
| `ApprovalsList` | `approvals.list` | no (direct) |
| `ApprovalsResolve` | `approvals.resolve` | yes |
| `StagesRetry` | `stages.retry` | yes |
| `WorkflowConflictsResolve` | `workflow_conflicts.resolve` | yes |
| `LegacyDiscoveryOverrideCreate` | `legacy_discovery_override_create` | yes |
| `ReportsGet` | `reports.get` | no (direct) |
| `ArtifactsOverrideContract` | `artifacts.override_contract` | yes |
| `StewardRunAnalysis` | `steward.run_analysis` | yes |
| `StewardListAnalyses` | `steward.list_analyses` | no (direct) |
| `StewardGetAnalysis` | `steward.get_analysis` | no (direct) |
| `RunsMainSyncRequest` | `runs.main_sync.request` | yes |
| `RunsMainSyncRetry` | `runs.main_sync.retry` | yes |
| `RunsMainSyncSetOverride` | `runs.main_sync.set_override` | yes |
| `RunsMainSyncRepairState` | `runs.main_sync.repair_state` | yes |
| `RunsMainSyncRecordRecoveryDecision` | `runs.main_sync.record_recovery_decision` | yes |
| `RunsKnowledgeCapsuleIgnore` | `runs.knowledge_capsule.ignore` | yes |
| `ProposalGateSettle` | `runs.settle_proposal_gate` | yes |
| `EffectsList` | `effects.list` | no (direct) |
| `EffectsInspect` | `effects.inspect` | no (direct) |
| `EffectsReconcile` | `effects.reconcile` | no (direct) |
| `EffectsMarkUnrecoverable` | `effects.mark_unrecoverable` | no (direct) |
| `EffectsClearAfterManualVerification` | `effects.clear_after_manual_verification` | no (direct) |
| `AgentsContinuationStatus` | `agents.continuation_status` | no (direct) |
| `AgentsContinuationCandidates` | `agents.continuation_candidates` | no (direct) |
| `AgentsContinueWork` | `agents.continue_work` | no (direct) |
| `P080DiagnosticsGet` | `p080.diagnostics.get.v1` | no (direct) |
| `P080ReconcileRequest` | `p080.reconcile.request.v1` | no (direct) |
| `P080ClearPermanentHold` | `p080.clear_permanent_hold.v1` | no (direct) |
| `TempArtifactsInventoryPreview` | `temp_artifacts.inventory.preview` | no (direct) |

Command tools build a typed `Command` enum value and call `CommandHandler::handle`; they emit a `command_journal` row and return `journal_id`. Direct tools call repo functions directly and do not produce journal rows or `journal_id`.

The stale-execution reconciliation tools (`p080.diagnostics.get.v1`, `p080.reconcile.request.v1`, `p080.clear_permanent_hold.v1`) have typed `CapabilityToolId` variants (`P080DiagnosticsGet`, `P080ReconcileRequest`, `P080ClearPermanentHold`) so they participate in standard `tools/list` capability filtering. In the current slice `p080.diagnostics.get.v1` and `p080.reconcile.request.v1` are allowed for `Operator` and `ReadOnlyOperator`; `p080.clear_permanent_hold.v1` is `Operator`-only. The `p080.reconcile.request.v1` handler admits `ReadOnlyOperator` only for `requested_action=diagnose_only` and returns `unauthorized_missing_capability` for `repair_if_safe` or `hold`. `ArtifactEntity` and `ReportEntity` MCP resources are `Operator`-only; ReadOnlyOperator has no default MCP resource capabilities (SEC-P080-001). Per-run row scoping is enforced at the handler: `p080.diagnostics.get.v1` rejects ReadOnlyOperator (and Agent) callers unless `filter.run_id` is present and authorized by `run_scope`, surfacing `unauthorized_missing_capability` while the shared auth helper records whether the internal cause was `auth_scope_required` or `auth_scope_violation`. The tools are dispatched by prefix into a separate `tools::p080` namespace in `control-plane/crates/mcp-server/src/server.rs` and call repo functions directly without emitting `command_journal` rows. `p080.diagnostics.get.v1` requires the `detection_only` rollout-control row before reading existing projection rows. `repair_if_safe` is enabled for `acp_startup_stale` when that rollout row is enabled in Phase 2+, and for `scheduler_ownership_drift` when that rollout row is enabled in Phase 3+; it still refuses with typed rollout/class errors before mutation for disabled classes, unsupported classes, or phases that have not reached the class threshold. `hold` returns `action_disabled_in_phase`, and `p080.clear_permanent_hold.v1` returns `action_disabled_in_phase` until a later hold/clear proposal enables Phase 5 semantics. The live reconciliation loop records `diagnosed` / `diagnose_only` readback for unpromoted stale candidates and auto-repairs promoted `acp_startup_stale` and `scheduler_ownership_drift` candidates with `event_source=live_loop`. `acp_prompt_stale` is delegated to P037 prompt supervision with zero P080 mutations; helper reaping and side-effect-adjacent repair remain fail-closed until their owning safety contracts exist.

The retained P086 continuation tools (`agents.continue_work`, `agents.continuation_status`, `agents.continuation_candidates`) have typed `CapabilityToolId` variants (`AgentsContinueWork`, `AgentsContinuationStatus`, `AgentsContinuationCandidates`) so they participate in standard `tools/list` capability filtering. The read tools are exposed to `Operator` and `Observer` principals; `agents.continue_work` is exposed only to `Operator`. They are dispatched by prefix into a separate `tools::agents` namespace in `control-plane/crates/mcp-server/src/server.rs` rather than through `CommandHandler::handle`: `agents.continue_work` runs its own atomic admission transaction that persists a `command_journal_id` on the `agent_work_continuations` row alongside the canonical request fingerprint, while the read tools omit unauthorized rows without leaking existence. See [`agent-work-continuation.md`](agent-work-continuation.md) for the request/response schemas and admission semantics.

The `agents.attach_receipt.get` tool (fetches the `provider_session_attach_receipt_v2` body for a `provider_session_resurrection` continuation) is also dispatched through the same `agents.*` prefix route. It is advertised in `tools::agents::tool_specs()` but does not currently have a `CapabilityToolId` variant; its access matrix (Operator → raw, Observer → reviewer-redacted, Agent → minimal existence + `resurrection_phase`, wrong-run Operator → `auth_failure`) is enforced inside the handler. Every access path writes a row to `p086_receipt_access_audit`. See [`agent-work-continuation.md`](agent-work-continuation.md#resurrection-durable-state-and-readback-infrastructure) for the full principal access matrix and response shapes.

The P089 inventory tool (`temp_artifacts.inventory.preview`) has a typed `CapabilityToolId` variant (`TempArtifactsInventoryPreview`) so it participates in standard `tools/list` capability filtering. It is a read-only advisory preview restricted to `Operator` principals only — `Observer`, `Agent`, and `ReadOnlyOperator` are all denied because the preview exposes run-scoped metadata with cross-run disclosure risk (SEC-P089-HIGH-002) — and is dispatched directly without emitting `command_journal` rows. It returns disabled readback — with no filesystem access at all — when `CHAINWORKS_TEMP_ARTIFACT_INVENTORY_MODE=disabled` (the default), and performs bounded read-only scanning in `hidden_readback` and `operator_visible` modes. No mode deletes, mutates, or persists anything. See [`managed-temporary-artifact-inventory.md`](managed-temporary-artifact-inventory.md) for the canonical DTO contract, redaction, and scanner bounds.

### MCP tool payloads

#### `approvals.resolve`

The `approvals.resolve` tool supports additive evolution to handle both legacy stage approvals and new lead mediation confirmations.

**Stage approval (omit `subject_kind` or use `stage_approval`):**
- `approval_id` (preferred) or (`run_id` + `stage_id`)
- `resolution`: `"approve"` | `"reject"`
- `caller_request_id`: lowercase UUIDv4 (P083). Retry the complete original command with the same key.
- `comment`: String (optional). `reason` is an alias for stage approvals, at most 2,048 characters. Send only one of them.
- `request_version` and `bundle_sha256`: required for an [immutable approval](immutable-human-approval-presentations.md#decisions-and-retries), not allowed for a legacy one. `request_version` is a positive integer. `bundle_sha256` is 64 lowercase hexadecimal digits. Take both from the version that was opened and verified.

`approvals.list` shows which contract applies in `presentation_contract`. For an immutable approval that is `ready`, `readback_ref` names the manifest resource. The same complete command with the same `caller_request_id` returns success again without a second decision. A new ID for a decided immutable approval returns `APPROVAL_NOT_ACTIONABLE` (`-32009`). Unknown fields and wrong types return `APPROVAL_INVALID_PARAMS` (`-32602`) before any write.

**Lead Mediation Confirmation:**
- `subject_kind`: `"lead_mediation_confirmation"` (required)
- `subject_id`: UUID
- `decision`: `"confirm"` | `"manual_fallback"`
- `conflict_fingerprint`: String (must match current mediation truth)
- `idempotency_key`: UUIDv7 string (required; validated per P081 SEC-003)
- `comment`: String (optional)

MCP and GraphQL stage decisions use the same `ResolveApprovalCmd`. A mediation confirmation uses `ResolveLeadMediationConfirmationCmd` and its UUIDv7 key. The [input](mcp/p083/approvals.resolve.input.schema.json) and [output](mcp/p083/approvals.resolve.output.schema.json) schemas match the server's definitions, with a `$id` and `title` added. `tools/list` publishes only the input schema of this tool.

#### Side-effect refusals

When the side-effect ledger refuses a retry, a cancellation or an operator decision, the tool returns JSON-RPC `-32009` with the message `side_effect_not_reconcilable`. Nothing changes in the ledger. `data` holds `code`, `reason`, `effect_id`, `retry_forbidden` (always `true`), `recommended_mcp_tool` and `request_id`. The error text itself is not returned.

An `effects.*` decision that is refused after its checks, when it reaches the ledger, leaves a `failed` entry with the error text in `command_journal`. Repeating it with the same `idempotency_key` returns the same refusal, even if the effect could accept the decision by then. Send a new key to decide again. A decision refused before that, or by the receiver check of a versioned push or upload, is not journaled and does not use up its key.

| `reason` | Meaning | `recommended_mcp_tool` |
|---|---|---|
| `requires_effect_reconciliation` | The effect is unresolved. | `effects.reconcile` |
| `effect_must_not_run_again` | The commit or archive was resolved with a decision other than `not_performed`. | `runs.cancel` |
| `retry_whole_stage` | One agent of a versioned release stage cannot be retried alone. `effect_id` is null. | `stages.retry` |
| `invalid_disposition` | The decision does not fit this effect or this tool. | The tool to use instead |
| `invalid_status_transition` | The effect is resolved, its status rules out this decision, or a later decision replaced it. | `effects.inspect` |
| `disposition_payload_mismatch` | The ID was already used with a different decision. | `effects.inspect` |

If `effects.clear_after_manual_verification` cannot verify the receiver of a versioned push or upload, it returns `GIT_PUSH_RECONCILIATION_REQUIRED` or `CONNECT_UPLOAD_RECONCILIATION_REQUIRED` instead.

### Registered resource templates

| `ResourceTemplateId` variant | URI shape |
|---|---|
| `RunEntity` | `run://{run_id}` |
| `IdeaEntity` | `idea://{idea_id}` |
| `ArtifactEntity` | `artifact://{artifact_id}` |
| `ReportEntity` | `report://{run_id}` |
| `StewardAnalysisEntity` | `steward-analysis://{analysis_id}` |
| `ChainworksRuns` | `chainworks://runs` |
| `ChainworksIdeas` | `chainworks://ideas` |
| `ChainworksApprovalsInbox` | `chainworks://approvals/inbox` |
| `ChainworksRunStages` | `chainworks://runs/{run_id}/stages` |
| `ChainworksRunArtifacts` | `chainworks://runs/{run_id}/artifacts` |
| `ChainworksRunTempArtifactInventory` | `chainworks://runs/{run_id}/temp-artifact-inventory` (Operator-only; read-only advisory inventory, disabled by default — see [managed-temporary-artifact-inventory.md](managed-temporary-artifact-inventory.md)) |

The `RunEntity` capability also covers [saved approval material](immutable-human-approval-presentations.md#reads) at `run://{run_id}/human-files` and its manifest and chunk resources. These reads are for `Operator` principals and check run and source access each time.

### Execution-truth report readback

`reports.get` and `report://{run_id}` expose the same execution-truth report family.
For agent executions, the report includes runtime facts persisted by the Rust control
plane:

- `failure_kind`
- `failure_kind_raw_debug`
- `failure_kind_version`
- `failure_message_redacted`
- `failure_message_redaction_version`
- `retry_after`
- `operator_action_hint`
- `provider_exit_status`
- `transport_error_code`
- `supervision_classification`
- `output_settlement`
- `valid_required_outputs`
- `late_output_count`
- `ignored_late_output_count`
- `session_reuse_reason`
- `quota_ledger_id`
- timestamps and active session-generation matching fields

**Workflow Conflict:**
The report also includes the `workflow_conflict` object containing
current blocking conflicts, conflict history, and advisory rejection records.

Readback rules:
...
- operator principals may see raw debug failure-kind detail,
- observer and agent principals receive redacted/null raw debug fields,
- `reports.get` and `report://{run_id}` must stay in parity for the same run,
- missing runtime-facts rows use legacy-safe defaults rather than synthetic failure truth.

Implementation: `control-plane/crates/domain/src/capabilities.rs`, `control-plane/crates/mcp-server/src/tools/mod.rs` (`capability_id_for`, `mcp_tool_for`, `all_capability_tool_ids`), `control-plane/crates/mcp-server/src/server.rs` (`resource_template_id_for_uri`).

## Principal table

### File shape

```json
{
  "principals": [
    { "token": "<uuid>", "id": "<human-label>", "class": "operator" }
  ]
}
```

`class` is one of `operator`, `agent`, `observer`, or `read_only_operator`. The `read_only_operator` class was added with P080 to back diagnostics-only bearers: it is admitted to `p080.diagnostics.get.v1` and `p080.reconcile.request.v1` (only for `requested_action=diagnose_only`), carries no MCP resource capabilities, and is rejected from every mutating tool including `p080.clear_permanent_hold.v1`.

P081 added a `schema_version 3` reader path for boundary-aware caller and transport
policy. Existing files without a `schema_version` field (legacy v1) and explicit
`schema_version 2` files remain readable through the same loader. The bootstrap
writer now emits `schema_version 3`; existing v2 files are never silently rewritten.
See [boundary-first-api-auth-contract.md](boundary-first-api-auth-contract.md) for
the schema-version compatibility contract.

v3 principal entries accept the v2 `surface_policies` stanza and add three
optional time-and-state fields used by the boundary-aware loader:

- `expires_at_ms` (i64, optional): Unix epoch milliseconds after which the entry is rejected at resolution time. Absent means no expiry.
- `not_before_ms` (i64, optional): Unix epoch milliseconds before which the entry is rejected. Absent means no not-before constraint.
- `disabled` (bool, optional): When `true`, the entry is rejected without disclosing the disable reason. Absent or `false` means enabled.

P080 added one optional authorization-scope field used by `check_p080_run_scope` for restricted classes (`agent`, `read_only_operator`):

- `run_scope` (array of run_id strings, optional): When present and non-empty, the principal may only access P080 diagnostics for `filter.run_id` values that appear in the list; any other run is rejected fail-closed. When present and empty, every run is rejected. When absent on a restricted principal, every P080 call is rejected fail-closed (SEC-P080-001). Operator principals are never restricted by `run_scope`. The shared auth helper classifies these internal causes as `auth_scope_violation` or `auth_scope_required`; northbound P080 handlers surface the failure as `unauthorized_missing_capability`. The field is ignored on non-P080 surfaces.

v3 files reject unknown JSON fields at every level and require an explicit
`surface_policies` stanza for every principal (no implicit class-default fallback).
Bearer-token comparison is constant-time across all entries; `token_id` derivation
stays in-process and is never logged or emitted on the wire.

### Discovery and bootstrap

- **Env var:** `CHAINWORKS_AUTH_PRINCIPALS_PATH` names an absolute path to the principal table JSON. Relative paths are rejected; in packaged daemon modes the path must canonicalize within `~/.chainworks/auth/` so a config-injection attack cannot redirect auth loading to an arbitrary file.
- **Default:** `~/.chainworks/auth/principals.json`.
- **Empty env:** if `CHAINWORKS_AUTH_PRINCIPALS_PATH` is set to the empty string, the daemon refuses to start.
- **Missing file:** on first start the daemon generates a random UUID token, writes a single-entry table with `class = operator` and `id = default-operator` to the discovered path, and logs the path + token at `info` level exactly once.
- **File mode:** on Unix, bootstrap opens the file with `OpenOptions::mode(0o600)` before writing, so only the owning user can read it. On non-Unix platforms the mode is not enforced and the corresponding test is `cfg(unix)`-gated.
- **TOCTOU-safe read:** on Unix, `load_or_bootstrap` runs `symlink_metadata` first (rejecting symlinks), then opens the file once and verifies mode against the opened descriptor's `fstat`, closing the window between the symlink check and the read. Any mode other than `0o600` aborts startup.
- **Strict surface policies in `schema_version: 2`:** every entry — not only the default operator — must declare `surface_policies` explicitly. An entry that omits `surface_policies` is rejected at load time, so a misconfigured custom principal cannot silently inherit class-default MCP/resource access. When `surface_policies` is present, `Principal::from_entry` overrides both capability sets: an absent or empty `mcp.allowed_tools` stanza maps to an empty `tool_capabilities` set, and `resource_capabilities` is always zeroed (no v2 field yet allowlists MCP resources, so the v2 default is deny-all resources). The GraphQL surface follows the same fail-closed rule: when an entry carries `surface_policies` but omits the `graphql` stanza, `is_query_allowed_by_surface_policy` and `is_subscription_allowed_by_surface_policy` return `Some(false)` so queries and subscriptions are denied rather than falling through to class defaults.
- **Empty table:** if the file parses successfully but contains zero principals, the daemon refuses to start with `AuthError::TableLoadFailed("principal table contains zero entries")`. There is no silent auth-disabled mode.

### Token resolution

`auth::extract_bearer_token` parses `"Bearer <token>"` from an `Authorization` header value (trimming whitespace; rejecting an empty token with `AuthError::MalformedHeader`). `auth::resolve_bearer` looks the token up in the `PrincipalTable` and returns a fresh `Principal` built by `Principal::from_entry`. Without `surface_policies` (v1 entries), `tool_capabilities` and `resource_capabilities` come from the class default set. With `surface_policies` (v2 entries), the entry overrides both sets as described above; resource access is deny-all by default.

Token comparison is constant-time: `resolve_bearer` scans every entry without early exit and folds bytes with a non-short-circuiting XOR, so neither match position nor entry count leaks through timing.

### Rotation

Token rotation, revocation, and delegation are out of scope for the current implementation on MCP transports. The principal table consumed by MCP HTTP and stdio is loaded once at daemon startup; to rotate or revoke an MCP token, edit `principals.json` and restart the daemon.

P046 GraphQL session observability subscriptions are the exception: the daemon spawns a periodic `principals.json` reloader (default interval 2 s, override with `CHAINWORKS_PRINCIPALS_RELOAD_SECS`) that updates the dedicated P046 live auth source used by per-emission authorization recheck. A revocation written to the file is observed by `sessionStatusChanged` within roughly one reload interval and the affected stream terminates fail-closed; reload failures mark the source unavailable so subscriptions terminate with `authorization_recheck_failed` rather than continuing under stale grants. MCP token resolution is not affected by this reloader.

Bearer-token equality on every lookup uses a constant-time byte comparison so timing side channels cannot probe the principal table.

Implementation: `control-plane/crates/auth/src/lib.rs` (`PrincipalTable::load_or_bootstrap`, `resolve_bearer`, `extract_bearer_token`, `ct_eq_bytes`), `control-plane/crates/daemon/src/main.rs` (`principals_path_from_env`, P046 principals reload loop).

## Bearer auth on transports

### MCP HTTP (`POST /mcp`)

`handle_mcp_post` parses `Authorization: Bearer <token>` on every request, resolves it through `auth::resolve_bearer`, and returns a JSON-RPC error with `code = -32000` and `message = "unauthorized"` (HTTP 200 body) on any of: missing header, malformed header, unknown token. Valid requests carry the resolved `Principal` into `McpServer::handle_request`. `Mcp-Session-Id` correlation is preserved; the principal is re-resolved per request rather than cached by session.

Implementation: `control-plane/crates/mcp-server/src/http.rs`.

### MCP stdio (JSON-RPC `initialize`)

Authentication piggybacks on the MCP `initialize` method:

```json
{"jsonrpc":"2.0","id":1,"method":"initialize",
 "params":{"clientInfo":{"name":"...","version":"...","principal_token":"<token>"}}}
```

Contract (see `McpServer::run_stdio`):

1. Any first frame whose method is not `initialize` receives `-32002 "server not initialized"` and closes the session.
2. `initialize` without `params.clientInfo.principal_token` receives `-32000 "unauthorized: principal_token required on initialize"` and closes.
3. `initialize` with an unresolvable token receives `-32000 "unauthorized: unknown token"` and closes.
4. On success the `Principal` is bound to the stdio session for its lifetime.
5. A mid-session second `initialize` is rejected with `-32600 "Session already initialized"`; the bound principal is not replaced (session-lifetime immutability).

Implementation: `control-plane/crates/mcp-server/src/server.rs` (`run_stdio`), `control-plane/crates/mcp-server/src/protocol.rs`.

### GraphQL HTTP (`POST /graphql`)

The `/graphql` HTTP route is wrapped in an axum middleware (`auth_layer::require_auth`) that:

- parses `Authorization: Bearer <token>`,
- resolves through `auth::resolve_bearer`,
- on success inserts the `Principal` into the request's `http::Extensions` so `async_graphql::Context::data::<auth::Principal>()` can retrieve it in resolvers,
- on failure responds with HTTP 401 and a GraphQL-shaped error body: `{ "errors": [{ "message": "unauthorized", "extensions": { "code": "UNAUTHORIZED" } }] }`.

The GET playground is exempt from auth only when `CHAINWORKS_PLAYGROUND_AUTH=skip` is set at daemon startup.

Implementation: `control-plane/crates/graphql-server/src/auth_layer.rs`, `control-plane/crates/graphql-server/src/server.rs` (`build_router`).

### GraphQL WebSocket (`/graphql/ws`)

WebSocket subscriptions are mounted outside the HTTP auth middleware because the middleware cannot reject a WebSocket upgrade while still allowing a `connection_init` handshake to fire. P081 therefore pre-validates the first WebSocket frame before handing the socket to async-graphql:

- the `connection_init` payload must include `{ "Authorization": "Bearer <token>" }`,
- `connection_init_data` extracts the bearer token and calls `auth::resolve_bearer`,
- on success the resolved `Principal` is injected into the subscription's `async_graphql::Data` and subscription resolvers can read it,
- missing or unresolvable token closes the socket with `4401`,
- authenticated callers that are not allowed to use the UI GraphQL subscription surface close with `4403`,
- missing, malformed, delayed, or non-`connection_init` first frames close with `4408`,
- policy reload remains `4408` with reason `POLICY_RELOAD`; the Swift shell reconnects and restores operator window state.

Implementation: `control-plane/crates/graphql-server/src/server.rs` (`graphql_ws_handler`, `connection_init_data`).

## Per-class capability policy

The `auth::filter_tools` and `auth::filter_resources` functions combine two checks for every tool or resource template:

1. `tool_allowed_for_class` (or `resource_allowed_for_class`) — the static class -> capability policy table in `control-plane/crates/auth/src/lib.rs`.
2. Membership in the principal's own `tool_capabilities` / `resource_capabilities` set (populated from the class defaults at `Principal::new`).

Both checks are required, so a future change that wants to narrow a specific principal below the class default can do so by editing the set without also mutating the class table.

### MCP tool policy

| Tool | Operator | Agent | Observer |
|---|:-:|:-:|:-:|
| `ideas.create` | yes | yes | no |
| `ideas.list` | yes | yes | yes |
| `runs.start` | yes | no | no | (SEC-001: caller-supplied filesystem paths — Operator-only.) |
| `runs.list` | yes | yes | yes | (SEC-003: local filesystem path fields — `workspace_root`, `artifact_root`, `chainworks_meta_root` — are redacted from each projection row for non-Operator callers.) |
| `runs.get` | yes | yes | yes | (P058 Phase 1: operator-only snapshot fields (`workflow_snapshot_json`, `catalog_snapshot_json`, `delivery_*_json`, `drift_details_json`, and local filesystem paths) are stripped for non-Operator callers, and `escalation_readback` collapses to the summary projection (`chains_redacted: true`); see [escalation-policies.md](escalation-policies.md).) |
| `runs.cancel` | yes | no | no |
| `approvals.list` | yes | no | yes | (Mixed inbox: stage approvals + lead mediation confirmations) |
| `approvals.resolve` | yes | no | no | (Resolves stage approvals or lead mediation confirmations) |
| `stages.retry` | yes | no | no |
| `workflow_conflicts.resolve` | yes | no | no |
| `legacy_discovery_override_create` | yes | no | no |
| `reports.get` | yes | no | no | (SEC-HIGH-001: returns operator-grade evidence, rollout readback, and local `file_path` values — Operator-only, matches the `report://` resource boundary.) |
| `artifacts.override_contract` | yes | no | no |
| `steward.run_analysis` | yes | no | no |
| `steward.list_analyses` | yes | no | yes |
| `steward.get_analysis` | yes | no | yes |
| `runs.main_sync.*` | yes | no | no | (Includes request, retry, set_override, repair_state, record_recovery_decision) |
| `runs.knowledge_capsule.ignore` | yes | no | no |
| `runs.settle_proposal_gate` | yes | no | no |
| `effects.list` | yes | no | no |
| `effects.inspect` | yes | no | no |
| `effects.reconcile` | yes | no | no |
| `effects.mark_unrecoverable` | yes | no | no |
| `effects.clear_after_manual_verification` | yes | no | no |
| `agents.continuation_status` | yes | no | yes |
| `agents.continuation_candidates` | yes | no | yes |
| `agents.continue_work` | yes | no | no |

Rationale for the Steward trio: `run_analysis` queues compute work and drives the quality-gate pipeline, so only operators can trigger it. `list_analyses` and `get_analysis` are read-only over persisted analysis records and are visible to the operational/audit (observer) class. Agents are scoped to executing their own run and have no legitimate cross-cohort read surface, so they see none of the three.

### MCP resource policy

| Resource template | Operator | Agent | Observer |
|---|:-:|:-:|:-:|
| `run://{run_id}` | yes | yes | yes |
| `idea://{idea_id}` | yes | yes | yes |
| `artifact://{artifact_id}` | yes | no | no | (HIGH-001: exposes local `file_path` — Operator-only.) |
| `report://{run_id}` | yes | no | no | (HIGH-001: exposes execution evidence and artifact payloads — Operator-only.) |
| `steward-analysis://{analysis_id}` | yes | no | yes |
| `chainworks://runs` | yes | yes | yes |
| `chainworks://ideas` | yes | yes | yes |
| `chainworks://approvals/inbox` | yes | no | yes |
| `chainworks://runs/{run_id}/stages` | yes | no | yes |
| `chainworks://runs/{run_id}/artifacts` | yes | no | no | (SEC-HIGH-002: returns unredacted `file_path` and source generation metadata — Operator-only.) |

### GraphQL mutation boundary

GraphQL is not a general-purpose operator command bus. The macOS operator UI may use GraphQL mutations only to resolve human approval gates:

| Mutation | `CapabilityToolId` | Operator | Agent | Observer |
|---|---|:-:|:-:|:-:|
| `approveApproval` | `ApprovalsResolve` | yes | no | no |
| `rejectApproval` | `ApprovalsResolve` | yes | no | no |

`approveApproval` and `rejectApproval` share the same capability because they differ only by `ApprovalDecision`; the surface policy allowlist distinguishes them from all non-approval command mutations. A mutation invoked by a principal whose class or surface policy is not permitted returns `async_graphql::Error("forbidden")` and writes no `command_journal` row.

The daemon also exposes an operator-only GraphQL lifecycle surface for non-UI callers that are explicitly authorized by capability/surface policy. Each mutation validates a lowercase UUIDv4 `callerRequestId`, builds a `CallerContext::graphql(...)`, dispatches through `CommandHandler`, and returns a `journalId`/`requestId` pair:

| Mutation | `CapabilityToolId` | Effect |
|---|---|---|
| `providerSessionShutdown` | `ProviderSessionShutdown` | Records provider-cancellation intent and planned shutdown signal rows, or returns `manual_process_identity_check` when identity is ambiguous. |
| `p083MarkProviderSessionProcessAbsent` | `ProviderSessionMarkProcessAbsent` | Confirms an identity-ambiguous provider process is absent and re-opens the held cancellation intent. |
| `p083RollbackExecution` | `P083RollbackExecution` | Moves enforcement mode to an explicit `targetEnforcementMode` of `permissive` or `disabled` and writes rollback audit/idempotency rows. |
| `p083SetEnforcementMode` | `P083SetEnforcementMode` | Changes enforcement mode with transition journal, audit, and idempotency rows. |
| `runsRetry` | `RetryRun` | Re-queues `AdvanceRun` for a stalled or failed run. |

The following operations are MCP-only for agents, CLIs, automations, and operator diagnostics:

| Operation | MCP tool | SwiftUI via GraphQL |
|---|---|---|
| Create idea | `ideas.create` | no |
| Start run | `runs.start` | no |
| Cancel run | `runs.cancel` | no |
| Retry stage | `stages.retry` | no |
| Resolve workflow conflict | `workflow_conflicts.resolve` | no |
| Override legacy discovery policy | `legacy_discovery_override_create` | no |
| Override artifact contract | `artifacts.override_contract` | no |
| Force-reconcile side effect | `side_effects.force_reconcile` | no |
| Run Steward analysis | `steward.run_analysis` | no |

Current Rust schema compatibility note: older non-approval GraphQL mutation resolver names may remain in the compiled schema while downstream tests are retired, but production/default UI principals fail closed for those fields. They are not current SwiftUI action-routing API. SwiftUI must not call them, and new UI work must not add call sites for them unless a later approved write-transport proposal changes the governed UI boundary.

### Enforcement points

- `McpServer::handle_request` filters `tools/list` through `visible_tool_specs` (which calls `auth::filter_tools`), evaluates the injected P081 `BoundaryPolicy` for known `tools/call` requests, and then applies the caller token capability set. Unknown tools and feature-gated tools return `-32601 "Method not found: <name>"`; known-but-denied tools return `-32004 "tool denied"` with `error.data.reason_code`, `caller_class`, `row_id`, and `boundary_policy_version`. Storage diagnostics tools keep their typed success-envelope error protocol after the required deny audit row commits.
- `resources/list` is filtered by `auth::filter_resources` over `auth::all_resource_templates()`.
- `resources/read` parses the concrete URI into a `ResourceTemplateId` via `resource_template_id_for_uri`, then calls `auth::match_resource_uri`. A denied read returns `-32002 "Resource not found"`.
- GraphQL approval mutation resolvers read `Principal` from `async_graphql::Context`, evaluate the same injected `BoundaryPolicy`, and return the P081 denial envelope before command side effects on denial.

Implementation: `control-plane/crates/auth/src/lib.rs` (`filter_tools`, `filter_resources`, `match_resource_uri`, `tool_allowed_for_class`, `resource_allowed_for_class`), `control-plane/crates/mcp-server/src/server.rs` (`handle_request`, `visible_tool_specs`), `control-plane/crates/graphql-server/src/schema.rs` (approval mutation resolvers, execution-truth operator lifecycle mutation resolvers, and explicitly quarantined legacy compatibility resolvers).

## Caller context and command journal audit

### `CallerContext`

Every command invocation carries a `CallerContext` from `domain::commands`:

```rust
pub struct CallerContext {
    pub surface: CallerSurface,      // Mcp | Graphql
    pub principal_id: String,
    pub principal_class: PrincipalClass,
    pub caller_tool: String,         // MCP tool name or GraphQL command mutation name
}
```

P081 Phase 2 added a separate `auth::CallerContext` that carries
`principal_id`, `principal_class`, `caller_class`, `transport`, `token_id`, and
`request_id` for boundary-policy evaluation. Phase 3 added a `caller_class:
Option<String>` field to `domain::commands::CallerContext` (populated via
`CallerContext::with_caller_class(...)`) so the boundary-derived caller class
flows through `CommandHandler` to `command_journal`. The two structs remain
distinct types; future phases may converge them further.

Constructors:

- `CallerContext::mcp(principal_id, &principal_class, tool_name)` — built at every MCP command-tool entry point.
- `CallerContext::graphql(principal_id, &principal_class, mutation_name)` — built inside GraphQL command mutation resolvers after the capability check. Execution-truth operator lifecycle mutations also require a lowercase UUIDv4 `callerRequestId` and dispatch through the same durable command-idempotency handlers as their MCP counterparts. Legacy non-approval GraphQL mutation rows may still appear only through explicit compatibility fixtures while those resolvers remain compiled.
- `CallerContext::test_fixture()` — plain `pub fn` (not `cfg(test)`) so that integration tests in `engine/tests/`, `graphql-server/tests/`, `mcp-server/src/` and `daemon/tests/` can construct a well-formed context without touching auth. Rows tagged with this constructor show `caller_surface = "mcp"`, `principal_id = "test-operator"`, `principal_class = "operator"`, `caller_tool = "test"`.

No `Internal` variant is defined. Extending `CallerSurface` to cover internal callers (executor, recovery) happens only when a future slice routes those callers through `CommandHandler`.

### `CommandHandler::handle` signature

```rust
pub async fn handle(&self, cmd: Command, caller: CallerContext) -> Result<Commanded>;

pub struct Commanded {
    pub result: CommandResult,
    pub journal_id: String,
}
```

The handler:

1. Mints a fresh UUID `journal_id`.
2. Serializes the typed `Command` to JSON.
3. Passes the raw JSON to `engine::command_journal_redact::redact_for_journal` (see the matrix below).
4. Inserts one row into `command_journal` with the redacted payload, the caller's surface / principal id / principal class / tool name, and (when the command carries one) the associated `run_id`. The insert is mandatory; a failed insert fails the command.
5. Executes the command.
6. On success, calls `command_journal::complete_entry`. On failure, calls `command_journal::fail_entry` with the error message. Completion and failure writes are best-effort and log their own errors.
7. On success returns `Commanded { result, journal_id }`; on failure returns the underlying error.

### `command_journal` schema

Migration `011_auth_tracking.sql` adds four nullable TEXT columns to the existing `command_journal` table (schema in `control-plane/crates/db/migrations/001_initial.sql`):

| Column | Value |
|---|---|
| `caller_surface` | `"mcp"` or `"graphql"` (serde `snake_case`) |
| `caller_principal_id` | principal id from the auth table (e.g. `default-operator`, `observer`, `test-operator`) |
| `caller_principal_class` | `"operator"`, `"agent"`, `"observer"`, or `"read_only_operator"` (added with P080) |
| `caller_tool` | MCP tool name (e.g. `runs.start`) or approval GraphQL mutation name (e.g. `approveApproval`) |

Columns are nullable so pre-P029 rows remain readable. Post-P029 rows written through `CommandHandler::handle` always populate all four.

P081 migration `070_p081_caller_class.sql` adds a nullable `caller_class` TEXT
column to `command_journal`. Phase 3 wires population through
`CommandHandler::handle`, which copies `CallerContext.caller_class` (set by
GraphQL and MCP entry points via `auth::derive_caller_class_*` helpers and
`CallerContext::with_caller_class(...)`) into the journal row. Pre-P081 rows
remain NULL. See
[boundary-first-api-auth-contract.md](boundary-first-api-auth-contract.md).

Implementation: `control-plane/crates/db/migrations/011_auth_tracking.sql`, `control-plane/crates/engine/src/command_handler.rs` (`handle`, `Commanded`), `control-plane/crates/domain/src/commands.rs` (`CallerContext`, `CallerSurface`, `PrincipalClass`).

## Redaction matrix

`engine::command_journal_redact::redact_for_journal` applies a per-variant matrix to the serialized `Command` before `command_journal::record` writes the row. The function matches exhaustively on the `Command` enum; adding a new variant forces a compile error here until the author records an explicit decision.

Each decision is one of:

- **`preserve`** — keep the field value verbatim.
- **`redact`** — replace the value with the string `"[REDACTED]"` while preserving key presence and type shape. Null values stay null so audit readers can distinguish "genuinely absent" from "hidden".
- **`omit`** — drop the field from the serialized JSON entirely.

| Command variant | Field | Decision | Rationale |
|---|---|---|---|
| `StartRun` | `idea_id` | preserve | Audit: which idea triggered the run. |
| `StartRun` | `workflow_id`, `workflow_title` | preserve | Audit: which workflow fired. |
| `StartRun` | `workspace_root`, `artifact_root` | preserve | Audit: where artifacts land. |
| `StartRun` | `workflow_yaml_path`, `agent_catalog_yaml_path` | preserve | Audit: config provenance (paths, not contents). |
| `StartRun` | `delivery_configuration_json` | **redact** | Contains repo identifier, repo root, and target branch; must not sit in operator-readable audit logs. Presence is preserved via `"[REDACTED]"`. |
| `ApproveStage` | `run_id`, `stage_id` | preserve | Audit: which approval was granted. |
| `ApproveStage` | `comment` | **redact** | Free-form operator text may carry credentials, incident detail, or personal notes. |
| `RejectStage` | `run_id`, `stage_id` | preserve | Audit: which approval was rejected. |
| `RejectStage` | `comment` | **redact** | Same rationale as `ApproveStage.comment`. |
| `RetryStage` | all fields | preserve | No sensitive payload. |
| `ResolveWorkflowConflictTransition` | all fields | preserve | Operator selections are audit material. |
| `OverrideLegacyDiscoveryPolicy` | all fields | preserve | Typed override fields are audit material. |
| `CancelRun` | all fields | preserve | No sensitive payload. |
| `ResetSession` | all fields | preserve | No sensitive payload. |
| `RunStewardAnalysis` | `reason`, `artifact_base` | preserve | Operator label + optional output path override. |
| `OverrideArtifactContract` | all fields | preserve | Typed override fields are audit material. |
| `ResolveLeadMediationConfirmation` | `comment` | **redact** | Redact operator-submitted text. |

Variants with no sensitive fields (`RetryStage`, `CancelRun`, `ResetSession`, `RunStewardAnalysis`) correctly preserve every field — the contract does not require every variant to hide something.

Implementation: `control-plane/crates/engine/src/command_journal_redact.rs` (both the function and the focused-test module that pins every decision).

## `journal_id` wire contract

### MCP command tools

The result of a command tool is stringified JSON in `result.content[0].text`. `runs.start`, `runs.cancel`, `steward.run_analysis` and a mediation decision include `journal_id` beside their other fields:

```json
{
  "jsonrpc": "2.0",
  "id": 42,
  "result": {
    "content": [
      { "type": "text",
        "text": "{\"run_id\":\"...\",\"journal_id\":\"...\"}" }
    ]
  }
}
```

The server currently advertises `protocolVersion: "2024-11-05"`, which predates MCP's `structuredContent` typed-output channel; `journal_id` therefore flows only inside `content[0].text`.

### MCP direct tools

The eight direct tools (`ideas.create`, `ideas.list`, `runs.list`, `runs.get`, `approvals.list`, `reports.get`, `steward.list_analyses`, `steward.get_analysis`) call repo functions directly and bypass `CommandHandler`. They write no `command_journal` row and their response JSON does not include `journal_id`.

### GraphQL command mutation payload wrappers

Command mutations return dedicated payload objects so that `journalId` lives on the mutation result and does not pollute shared entity types (`Approval`, `Run`, or provider-session readback rows) that read queries also return.

| Mutation | Return type |
|---|---|
| `approveApproval` | `ApproveApprovalPayload { approval: Approval!, journalId: ID! }` |
| `rejectApproval` | `RejectApprovalPayload { approval: Approval!, journalId: ID! }` |
| `providerSessionShutdown` | `GqlP083ProviderSessionShutdownPayload { scheduled: Boolean!, providerSessionId: String!, cancellationEpoch: Int!, journalId: String!, requestId: String!, operatorNextStepCode: String }` |
| `p083MarkProviderSessionProcessAbsent` | `GqlP083MarkProcessAbsentPayload { markedAbsent: Boolean!, providerSessionId: String!, cancellationEpoch: Int!, journalId: String!, requestId: String! }` |
| `p083RollbackExecution` | `GqlP083RollbackExecutionPayload { committed: Boolean!, targetEnforcementMode: String!, journalId: String!, requestId: String! }` |
| `p083SetEnforcementMode` | `GqlP083SetEnforcementModePayload { committed: Boolean!, enforcementMode: String!, journalId: String!, requestId: String! }` |
| `runsRetry` | `GqlRetryRunPayload { queued: Boolean!, runId: String!, journalId: String!, requestId: String! }` |

Clients select the field in the payload. This example decides an immutable approval. For a legacy approval, leave out the version and the digest. Send the same variables again on retry.

```graphql
mutation ApproveSavedMaterial($id: ID!, $key: String!, $version: Int!, $digest: String!) {
  approveApproval(approvalId: $id, requestId: $key, requestVersion: $version, bundleSha256: $digest) {
    approval { id decision decidedAt }
    journalId
    conflictResultCode
  }
}
```

### Blocked `runs.start` preflight

MCP `runs.start` returns a typed blocked delivery-preflight payload when repo-backed run creation is rejected before a run row exists. The payload includes `passed` and individual `checks`; callers must not parse generic error strings to determine preflight status.

Compatibility note: the compiled schema may still contain older `startRun`-family fields for historical tests, but production/default UI principals fail closed for non-approval GraphQL command mutations. The typed `DeliveryPreflight` wrapper is not part of the SwiftUI target contract; use MCP `runs.start` for run creation.

### Absent `journal_id`

A command that fails before `CommandHandler::handle` (capability denial, argument validation) returns only the error. It has no `journal_id`, because no `command_journal` row was written.

A successful `stages.retry` or stage decision through [`approvals.resolve`](#approvalsresolve) does have a journal row, but its response does not name it. The response is `p083_lifecycle_response_v1` with `status` and the caller's `request_id`. Use that ID to find the result or to retry. For a stage decision, GraphQL returns the journal ID.

Implementation: `control-plane/crates/mcp-server/src/tools/runs.rs` and sibling tool modules (journal-id insertion inside `content[0].text`), `control-plane/crates/graphql-server/src/schema.rs` (approval payload wrapper types and explicitly quarantined legacy compatibility resolvers).

## Dogfood configuration

The repo-root `.mcp.json` registers this daemon as an MCP server for Claude Code:

```json
{
  "mcpServers": {
    "chainworks-control-plane": {
      "type": "http",
      "url": "http://127.0.0.1:4000/mcp",
      "headers": {
        "Authorization": "Bearer ${CHAINWORKS_MCP_TOKEN}"
      }
    }
  }
}
```

The header references `CHAINWORKS_MCP_TOKEN`, which operators set in their shell. After first-start bootstrap the operator reads the token from `~/.chainworks/auth/principals.json` (or copies it from the one-time bootstrap log line) and exports it.

`CLAUDE.md` documents the same URL, the `Authorization: Bearer` contract, and the env var name. The two files are kept in sync by focused tests that live alongside the daemon and fail the `proposal-029-mcp` gate on drift.

Implementation: `.mcp.json` at repo root, `CLAUDE.md` operator guidance, `control-plane/crates/daemon/tests/dogfood_config.rs`.

## Verification

The canonical verification command is:

```bash
./scripts/test-gate.sh proposal-029-mcp
```

The gate enumerates a fixed inventory of focused tests covering:

- principal-table bootstrap (0o600 file mode, one-time token log, empty-file fail-closed),
- transport auth for MCP HTTP, MCP stdio, GraphQL HTTP, GraphQL WebSocket,
- capability filtering for tool lists, tool calls, resource lists, and resource reads (including the Steward trio and the `steward-analysis://` resource),
- command-journal caller-metadata rows (per surface, per class),
- the §8.1 redaction matrix (one test per decision),
- `journal_id` surfacing on MCP command tools and GraphQL command mutation payload wrappers,
- the typed `DeliveryPreflight` object on blocked MCP `runs.start`,
- the UI action boundary: governed SwiftUI uses GraphQL read/subscription plus approval-only mutations; MCP owns non-approval operational commands for the governed UI while execution-truth operator GraphQL lifecycle mutations remain non-UI command surface,
- dogfood `.mcp.json` and `CLAUDE.md` consistency.

For each test in the inventory the gate runs `cargo test -p <crate> <name> -- --nocapture` and post-checks the output for a matching `test <name>` line, so a rename, typo, or deletion fails the gate independently of the test body. After every focused test passes, the gate runs `cargo test --workspace` as a final regression step.

Gate ownership and the inventory source of truth are documented in [test-gates.md](test-gates.md). The [recorded 2026-04-18 gate result](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/029-mcp-northbound-control-plane-server/README.md#gate-run) links to the original passing log.

## Non-goals

The following items are explicitly out of scope for this reference:

- **Southbound per-agent MCP policy.** Covered by [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md). Northbound and southbound are different layers and do not share code.
- **Token rotation, revocation, delegation.** The table is read once at startup; editing requires a restart. A future auth-lifecycle slice owns rotation.
- **YAML-driven capability policy.** First-wave uses static class tables in `auth::tool_allowed_for_class` and `auth::resource_allowed_for_class`.
- **Per-subscription capability filtering.** All authenticated principals can subscribe to all subscriptions; narrowing is a future slice.
- **Internal `CallerSurface` variant.** Executor and recovery do not route through `CommandHandler` today. The internal-caller audit lane is reserved for a future command-path consolidation slice.
- **MCP `structuredContent` typed-output channel.** The server advertises `protocolVersion: "2024-11-05"`; a future protocol-uplift slice adds the typed `structuredContent.journal_id` mirror.
- **Immediate physical deletion of legacy non-approval GraphQL mutation resolvers.** Legacy resolvers remain compatibility surface only, not a product or SwiftUI action-routing contract. Execution-truth operator lifecycle mutations are the current explicit non-approval GraphQL command surface, but governed SwiftUI must still stay within the read/subscription plus approval-only boundary.
