# Boundary-First API and Auth Contract Matrix

**Status**: Implemented as repository truth for the P081 boundary contract. The matrix doc, executable fixture, validator, embedded last-known-good fallback, `audit_log` storage, `CallerClass` enum, `CallerContext.caller_class`, and principal-table `schema_version 3` reader have landed. The daemon-injected shared `BoundaryPolicy` is wired into the `CommandHandler`, GraphQL query/subscription/mutation paths, and the MCP `initialize`/`tools/list`/`tools/call` paths with mode-aware semantics (`shadow`, `enforce`, `read_only_safe_mode`, `legacy_compat`). The [approval retry contract](#approval-mutation-idempotency-contract) covers legacy and immutable approvals. The `mcp_command_idempotency` table plus dispatcher enforcement is wired for state-changing MCP tools and linked to `command_journal` before successful idempotency commits. GraphQL WebSocket pre-auth rejects with P081 close codes (`4401`, `4403`, `4408`), GraphQL denial responses include bounded `extensions.redactions`, and bounded operator diagnostics expose `boundaryRuntime`/`operatorAlerts` through GraphQL and MCP without raw audit rows. Swift readback preserves redaction accessibility metadata and native-alert lifecycle fields.
**Proposal**: P081-v6 (retired into this reference doc after the R8 Implemented/Ready audit; git history retains the proposal and audit trail)
**Matrix ID**: `p081-boundary-matrix-v1`
**Machine-readable fixture**: [`boundary-first-api-auth-contract.json`](boundary-first-api-auth-contract.json)

---

## Overview

This document is the authoritative boundary contract for the Chainworks Forge control plane.
It defines which callers may reach which surfaces, what the authoritative record is for each
action, how denied calls behave, and what redaction applies.

The governed macOS UI remains a **GraphQL read/subscription** surface with `approveApproval`
and `rejectApproval` as the only allowed UI mutations. All non-approval operator control
remains **MCP-owned** for operators, agents, and automations.

[Immutable approvals](immutable-human-approval-presentations.md) use the same boundary rows. The `approval_resolved` audit row is saved in the same transaction as the decision and the journal entry. If the audit row cannot be saved, the decision is rolled back. GraphQL, HTTP and MCP reads of saved material check run and source access each time.

Request paths never read this file or the JSON fixture directly. Only daemon startup validation
uses these artifacts. Live requests consume only the injected in-memory policy instance.

---

## BoundaryPolicy Service Ownership

The boundary decision service lives in `control-plane/crates/auth/src/boundary/`
(`auth::boundary`). The daemon constructs exactly one immutable `BoundaryPolicy`
instance at startup from the validated fixture (or the embedded last-known-good
fallback) and injects it into the GraphQL server, the MCP server, and approval
actionability resolution. Per-request evaluation is pure and in-memory: no I/O,
no fixture reads, no database lookups. If no matrix row matches a request, the
decision fails closed with `MATRIX_NO_ROW`; evaluation errors increment
`boundary_policy_evaluation_error_total` and also fail closed.

Principal-table parsing, token hygiene, and transport security hardening are
owned by the MCP northbound server contract — see
[mcp-northbound-control-plane-server.md](mcp-northbound-control-plane-server.md).

---

## Caller Classes

| CallerClass | Description |
|---|---|
| `ui_operator` | macOS SwiftUI operator app authenticated with the `default-operator` bearer token via GraphQL. |
| `agent_operator` | Agent runtime (Claude Code, Codex) authenticated via MCP with operator-class surface policies. |
| `automation` | Scripted or CI caller authenticated via MCP with constrained automation capabilities. |
| `observer` | Read-only principal with opt-in GraphQL fields or compact MCP diagnostics; actionability forced false. |
| `developer_break_glass` | Engineering access to diagnostic preflight; disabled unless env gate set and durable audit row commits. |

CallerClass is server-derived from `PrincipalClass`, transport, matched token, and resolved surface policy.
It is never written back to `principals.json` as a persisted identity field.

---

## Boundary Matrix

| Caller | Transport | Row ID | Allowed Actions | Authoritative Record | Deny Behavior | Required Tests |
|---|---|---|---|---|---|---|
| `ui_operator` | `graphql_query` | `p081.ui_operator.graphql_query.read` | `runs.get`, `approvals.get`, `artifacts.get`, operator-scoped read fields | `projection_read_model` | UNAUTHENTICATED, AMBIGUOUS_CALLER, CAPABILITY_OUT_OF_SCOPE, or field redaction | `query_allow`, `redaction_parity`, `graphql_extensions_casing` |
| `ui_operator` | `graphql_subscription` | `p081.ui_operator.graphql_subscription.subscribe` | `runs.subscribe`, `approvals.subscribe`, `artifacts.subscribe` | `projection_read_model` | connection_init denial or subscribe-start error with no events | `subscription_allow`, `subscription_denied_at_subscribe_start`, `subscription_policy_reload_reconnect` |
| `ui_operator` | `graphql_mutation` | `p081.ui_operator.graphql_mutation.approval_action` | `approveApproval`, `rejectApproval` | `approval_record` | FORBIDDEN with NON_APPROVAL_MUTATION or APPROVAL_NOT_ACTIONABLE | `allowed_approval`, `denied_non_approval`, `no_journal_write_on_deny`, `approval_idempotency` |
| `agent_operator` | `mcp_initialize` | `p081.agent_operator.mcp_initialize.capability` | `initialize` | `none` | auth failure without capability inventory | `mcp_initialize_boundary_policy_capability` |
| `agent_operator` | `mcp_tools_list` | `p081.agent_operator.mcp_tools_list.discovery` | `tools/list`, `resources.list`, `resources.templates.list` | `none` | denied known tools omitted; no command_journal write | `mcp_tools_list_filters_denied_tools` |
| `agent_operator` | `mcp_tools_call` | `p081.agent_operator.mcp_tools_call.command` | `runs.*`, `ideas.*`, `approvals.*`, `stages.*`, `reports.*`, `review_evidence.read.v1`, `review_context.get.v1`, `review_history.list.v1`, `review_history.search.v1`, `artifacts.*`, `workflow_outputs.submit`, `workflow_outputs.amend_draft.v1`, `review_source_access.configure.v1`, `review_storage.get.v1`, `review_storage.route.v1`, `review_storage.transfer.v1`, `review_storage.backup.v1`, `review_storage.admission.get.v1`, `review_storage.admission.attest.v1`, `review_storage.admission.disable.v1`, `p114.rollout.manage.v1`, `review_context.admission.get.v1`, `review_context.admission.attest.v1`, `review_context.admission.enable.v1`, `review_context.admission.disable.v1`, `steward.*`, `storage.*`, `runtime.*`, `boundary.*`, `effects.*`, `resources.*`, `temp_artifacts.*` (allow.wildcard=true) | `command_journal` | JSON-RPC -32004 with CAPABILITY_OUT_OF_SCOPE or MATRIX_NO_ROW | `allowed_mcp_command`, `denied_graphql_mutation`, `denied_out_of_scope_tool`, `mcp_command_idempotency` |
| `automation` | `mcp_tools_list` | `p081.automation.mcp_tools_list.discovery` | `tools/list`, `resources.list`, `resources.templates.list` | `none` | tools outside automation_capabilities omitted | `automation_tools_list_scope` |
| `automation` | `mcp_tools_call` | `p081.automation.mcp_tools_call.command` | `runs.*`, `ideas.*`, `approvals.*`, `stages.*`, `reports.*`, `review_evidence.read.v1`, `review_context.get.v1`, `review_history.list.v1`, `review_history.search.v1`, `artifacts.*`, `steward.*`, `storage.*`, `runtime.*`, `boundary.*`, `effects.*`, `resources.*`, `temp_artifacts.*` (allow.wildcard=true) | `command_journal` | JSON-RPC -32004 with CAPABILITY_OUT_OF_SCOPE | `token_scope_matrix`, `denial_side_effect_test`, `mcp_command_idempotency` |
| `observer` | `mcp_tools_call` | `p081.observer.mcp_tools_call.compact_read` | `runtime.health`, `boundary.runtime.get`, `runs.list`, `runs.get`, `runs.continuation_preview`, `runs.continuation_get`, `approvals.list`, `approvals.get`, `stages.list`, `stages.get`, `artifacts.list`, `artifacts.get`, `reports.list`, `reports.get`, `review_evidence.read.v1`, `review_context.get.v1`, `review_history.list.v1`, `review_history.search.v1`, `steward.status`, `resources.list`, `resources.read` (allow.wildcard=false, redaction mode `actionability_false`) | `projection_read_model` | OBSERVER_SCOPE for mutations; actionability forced false | `observer_cannot_mutate`, `observer_compact_read_only` |
| `observer` | `graphql_query` | `p081.observer.graphql_query.read_only_opt_in` | `graphql.read_only` explicit opt-in | `projection_read_model` | FORBIDDEN or redaction with OBSERVER_SCOPE; actionability forced false | `observer_graphql_default_denied`, `opt_in_redaction_parity`, `accessibility_redaction_parity` |
| `developer_break_glass` | `debug_endpoint` | `p081.developer_break_glass.debug_endpoint.disabled` | `debug.preflight` (allow.enabled=false until env gate set) | `audit_log` | BREAK_GLASS_DISABLED; E_AUDIT_UNAVAILABLE if audit row cannot commit | `env_gate_test`, `audit_event_assertion`, `no_projection_write_test`, `audit_unavailable_fail_closed` |

The [JSON matrix](boundary-first-api-auth-contract.json) lists the exact action patterns
in the [embedded policy](../../control-plane/crates/auth/src/boundary/embedded_fixture.json).
A valid deployed policy at `CHAINWORKS_BOUNDARY_POLICY_PATH` takes precedence.
Keep the deployment's own restrictions. An invalid override puts the daemon in
`read_only_safe_mode` with the embedded policy.

For [review history](../../control-plane/crates/mcp-server/src/tools/review_storage.rs),
both list and search check the principal's run scope and use the caller and run
to identify the recipient. The [storage owner](review-storage.md) enforces source
access. Listing accepted items works independently of text search. Search also
requires current search admission.

The principal-class capability check runs independently and can narrow a caller-class wildcard. `temp_artifacts.*` (the read-only inventory preview) is boundary-scoped to `agent_operator` and `automation`, but `auth::tool_allowed_for_class` admits only the `Operator` principal class — `Observer`, `Agent`, and `ReadOnlyOperator` are denied. It is also a direct tool: it writes no `command_journal` row despite sitting in a `command_journal` matrix row. See [managed-temporary-artifact-inventory.md](managed-temporary-artifact-inventory.md).

---

## Denial Reason Codes

| Code | HTTP | Description |
|---|---|---|
| `UNAUTHENTICATED` | 401 | Missing or expired bearer token. |
| `AMBIGUOUS_CALLER` | 403 | Principal resolves to multiple or unknown caller classes. |
| `CAPABILITY_OUT_OF_SCOPE` | 403 | Action not in the principal's capability set for this transport. |
| `NON_APPROVAL_MUTATION` | 403 | GraphQL mutation is not `approveApproval` or `rejectApproval`. |
| `APPROVAL_NOT_ACTIONABLE` | 200 | Approval is in a terminal state or not awaiting action. |
| `OBSERVER_SCOPE` | 403 | Caller is observer and the action requires a higher class. |
| `BREAK_GLASS_DISABLED` | 403 | Break-glass endpoint requested but env gate not set. |
| `MATRIX_NO_ROW` | 500 | No matrix row matched the request; fail closed. |
| `E_AUDIT_UNAVAILABLE` | 503 | Required durable audit row could not be committed. |
| `E_FIXTURE_DIGEST_MISMATCH` | 500 | Deployed fixture digest does not match embedded fixture. |
| `SQLITE_CONTENTION_RETRY_EXHAUSTED` | 503 | Retained client error code for unavailable idempotency storage. MCP refuses dispatch if the PostgreSQL lookup fails. |
| `IDEMPOTENCY_CONFLICT` | 409 | Same key with different canonical request hash, or replayed by a different caller fingerprint. The conflict envelope never echoes the original `approval_id` or journal id. |
| `IDEMPOTENCY_IN_FLIGHT` | — | MCP retry against a pending sentinel younger than 30 s; the caller must wait for the in-flight request to complete before retrying. |

### Deny Side-Effect Invariant

Denied calls write only matrix-declared deny side effects. A deny never appends
`command_journal` rows, approval settlements, projection writes, or any other
business-truth writes. Where the matrix requires durable deny audit, exactly one
primary deny audit row is written (via a bounded standalone audit transaction);
inability to commit a required audit row fails the request closed with
`E_AUDIT_UNAVAILABLE`.

### Operator Denial Copy

Primary operator-facing copy uses human titles; raw `reason_code`, `row_id`,
`caller_class`, `request_id`, and `redaction_id` remain available only in copied
diagnostics. Diagnostics exclude bearer tokens, token ids by default, principal
secrets, raw fixture contents, and route inventory for unauthenticated callers.

| Reason code | Operator copy |
|---|---|
| `UNAUTHENTICATED` | Session Expired |
| `AMBIGUOUS_CALLER` | Access Could Not Be Verified |
| `CAPABILITY_OUT_OF_SCOPE` | Action Not Available |
| `NON_APPROVAL_MUTATION` | GraphQL Action Blocked |
| `APPROVAL_NOT_ACTIONABLE` | Approval Not Actionable |
| `OBSERVER_SCOPE` | Read-Only Access |
| `BREAK_GLASS_DISABLED` | Debug Access Disabled |
| `MATRIX_NO_ROW` | Access Rule Missing |
| `E_AUDIT_UNAVAILABLE` | Audit Storage Unavailable |
| `SQLITE_CONTENTION_RETRY_EXHAUSTED` | Storage Busy |

---

## GraphQL Error Contract

Extensions use **camelCase**: `reasonCode`, `rowId`, `callerClass`, `requestId`, `redactionId`, `redactionMode`.

| Case | HTTP | extensions.code | Data |
|---|---|---|---|
| Missing/invalid token | 401 | `UNAUTHORIZED` | null |
| Authenticated transport surface denied before GraphQL execution | 403 | `FORBIDDEN` with `reasonCode = CAPABILITY_OUT_OF_SCOPE` | null |
| Authenticated resolver deny | 200 | `FORBIDDEN` | denied field null |
| Observer field redaction | 200 | — | redacted field null; extensions.redactions present |
| drop_resource | 200 | `FORBIDDEN` | resource field null |
| WebSocket connection_init invalid token | — | `UNAUTHORIZED` | close 4401 |
| WebSocket connection_init ambiguous caller or subscription surface denied | — | `FORBIDDEN` | close 4403 |
| WebSocket connection_init missing, malformed, or delayed | — | `INIT_TIMEOUT` | close 4408 |
| Subscription denied at subscribe-start | — | `FORBIDDEN` | complete with no events |
| Internal error from `approveApproval` / `rejectApproval` | 200 | `INTERNAL` | only `extensions.code = "INTERNAL"` and `extensions.requestId`; the full error chain is logged server-side and never returned to the client |

---

## MCP Error Contract

- **Unknown tools**: JSON-RPC `-32601` (method not found).
- **Known but denied tools**: JSON-RPC `-32004` with `data.reason_code`, `caller_class`, `row_id`, `request_id`, `boundary_policy_version`.
- **Internal dispatch errors**: JSON-RPC `-32603` with `message = "INTERNAL"` and `data = { code: "INTERNAL", request_id }`. The underlying error is logged server-side and not echoed to the client.
- **Side-effect refusals**: JSON-RPC `-32009` with [the effect and the next tool](mcp-northbound-control-plane-server.md#side-effect-refusals). The error text is logged server-side only.
- `tools/list` omits denied tools; decision rows never append `command_journal`.
- `initialize` exposes `boundary_policy` capability after Phase 4 shadow: `{matrix_id, schema_version, capability_schema_version: 1, mode, denied_known_tool_code: -32004, field_casing: "snake_case"}`.

## Boundary Runtime Readback

Operators can inspect the active boundary runtime without reading raw audit rows:

- GraphQL query `boundaryRuntime` returns `schemaVersion = "boundary_runtime.v1"`, `matrixId`, `policyInjected`, `policyMode`, `safeModeActive`, `fixtureDigest`, and `auditLogHealth`.
- GraphQL query `operatorAlerts` returns bounded `operator_alert_v1` rows derived from boundary runtime health. The safe-mode alert uses dedupe key `p081.boundary.safe_mode_active`, severity `critical`, is not silenceable while active, and embeds only the bounded `boundaryRuntime` envelope. Each alert includes lifecycle fields (`acknowledgedAtMs`, `silencedUntilMs`, `lifecycle.state`, `lifecycle.dedupeKey`, `lifecycle.ackRequired`, `lifecycle.clearCondition`) plus a native-delivery descriptor (`deliveryKey`, `dockBadgeContribution`, `requestUserAttention`, `notificationCategory`, `dedupePolicy`) so the macOS shell can drive Dock/status/notification escalation from readback, not local inference.
- Observer GraphQL reads are denied by default. The only v1 opt-in read action is `graphql.read_only`; on that path server resolvers must null sensitive fields before response serialization and attach camelCase `extensions.redactions` entries with `redactionMode = field_null_redacted`.
- MCP `runtime.health` includes the same object at `boundaryRuntime` for compatibility. MCP `boundary.runtime.get` returns the same P081 object as top-level `snake_case` fields, matching the `initialize.boundary_policy.field_casing = snake_case` contract.
- MCP tool `operator.alerts.list` returns `operator_alerts_readback_v1` with the same bounded alert rows and lifecycle/native-delivery shape. It is allowed in `read_only_safe_mode` as a diagnostic read, while state-changing MCP calls remain denied.
- `auditLogHealth` is bounded to `schemaVersion = "audit_log_health.v1"`, aggregate row count, latest row/checkpoint identifiers, latest checkpoint hash, `integrityState` from checkpoint verification, audit writability, retention minimum, cleanup state, cleanup eligible/protected row counts, payload budget/used bytes, and the shadow coverage report reference. It never exposes raw audit rows.

P081 rollout metrics are retained by exact name for enforcement readiness:

- `p081_boundary_policy_enforcement_parity_percent`
- `boundary_policy_decisions_total`
- `boundary_policy_shadow_disagreement_total`
- `auth_ambiguous_caller_warn_total`
- `boundary_no_op_label_total`
- `boundary_policy_evaluation_error_total`
- `audit_log_append_failure_total{event_type,transport,mode}`
- `audit_log_rate_limited_total`
- `operator_alert_native_delivery_total{severity,surface,result}`; emitted by the macOS notification service for actual delivered/deduped/silenced native alert outcomes, not by server-side readback availability.
- `approval_idempotency_duplicate_total`
- `mcp_command_idempotency_replay_total`
- `mcp_command_idempotency_conflict_total`
- `approval_actionability_false_total`
- `graphql_redaction_extensions_total`
- `boundary_policy_decision_latency_ms{transport,caller_class,mode}`
- `boundary_commit_transaction_latency_ms{transport,action_kind,decision}`
- `audit_budget_cleanup_duration_ms`
- `operator_alert_clear_latency_ms{alert_id,severity}`

---

## Fixture Schema and Validation

The machine-readable matrix is `boundary_matrix_fixture_v1`. Required top-level
fields: `schema_version`, `matrix_id`, `generated_from`. Required row fields:
`row_id`, `caller_class`, `transports`, `actions`, `allow`, `deny`, `redaction`,
`authoritative_record`, `read_model_delta`, `required_tests`, `rollout_mode`,
`deprecated_after_phase`.

`row_id` must match
`^p081\.[a-z0-9_]+\.(graphql_query|graphql_subscription|graphql_mutation|mcp_initialize|mcp_tools_list|mcp_tools_call|debug_endpoint)\.[a-z0-9_]+$`
and be unique within the fixture. The second segment must equal `caller_class`;
the third segment must equal the row's only transport for required rows. Rows
that intentionally apply to more than one transport are forbidden in
`required_rows` and must be split into single-transport rows.

The startup validator fails closed with these error codes:

`E_SCHEMA_VERSION`, `E_UNKNOWN_FIELD`, `E_MISSING_FIELD`, `E_DUPLICATE_ROW_ID`,
`E_UNKNOWN_ENUM`, `E_INVALID_ROW_ID`, `E_INVALID_ACTION_GRAMMAR`,
`E_WILDCARD_NOT_ALLOWED`, `E_REQUIRED_ROW_MISSING`,
`E_REQUIRED_ROW_TRANSPORT_MISMATCH`, `E_DENY_SIDE_EFFECT_CONFLICT`,
`E_NULLABILITY`, `E_FIXTURE_DIGEST_MISMATCH`.

Wildcard actions (`runs.*`) are valid only when the row sets
`allow.wildcard = true`; otherwise validation fails with
`E_WILDCARD_NOT_ALLOWED`.

---

## Approval Mutation Idempotency Contract

The GraphQL mutations `approveApproval` and `rejectApproval` take a lowercase UUIDv4 in
`requestId`. The app [keeps this ID](swift-macos-boundary-contract.md#approval-action-attempt-store)
across retries and restarts. Both contracts use the same ID space for one principal, so
an ID that settled one approval cannot settle another.

- **`immutable_v1`**: the decision row in `approval_presentation_decisions` stores the
  complete command. The [same command again](immutable-human-approval-presentations.md#decisions-and-retries)
  returns the first result. A different command with the same ID returns
  `IDEMPOTENCY_CONFLICT`.
- **Legacy**: the command must not carry `requestVersion` or `bundleSha256`.

A command with an internal `idempotency_key` keeps these rules for
`approval_mutation_idempotency` rows:

- Same caller, `approval_id`, action, and key after committed success replays
  the original result with no second settlement, no new `command_journal` row,
  and no new primary audit rows. Replay vs. conflict is distinguished by
  `request_hash`: same key + same hash replays; same key + different hash (or a
  different caller fingerprint) returns `IDEMPOTENCY_CONFLICT`.
- Duplicate attempts append an `approval_idempotency_duplicate` audit event when
  audit storage is available; failure to write that duplicate-audit row must not
  cause a second settlement.
- An already-terminal approval with a new key returns `APPROVAL_NOT_ACTIONABLE`
  with no settlement side effects.
- Terminal-state precheck, idempotency lookup, `command_journal` append,
  settlement, projection write, and required audit writes happen in one
  transaction.
- `approval_mutation_idempotency` rows are retained at least 7 days and at
  least as long as `ApprovalActionAttemptStore` persistence.

---

## Durable Idempotency Contract

The [write admission path](../../control-plane/crates/db/src/pool.rs)
opens a PostgreSQL transaction, confirms the execution owner, acquires
store-scoped locks and checks the committed frontier. A stale binding or
quarantine blocks the write. The command records the policy decision and
journal identity before its domain changes. Settlement, idempotency and audit
rows share the write unit. A successful response requires a confirmed commit.
An interrupted response after commit requires journal readback on retry.

Allowed MCP state-changing calls use a single-transaction command write-unit contract:

1. Before dispatch, the MCP server looks up `mcp_command_idempotency` by key. If a row exists with the same canonical request hash, the cached result is replayed, and a stored refusal is returned as the same error. A pending sentinel younger than 30 s returns `IDEMPOTENCY_IN_FLIGHT`; an older pending sentinel triggers committed-unack recovery against `command_journal`. A hash mismatch returns `IDEMPOTENCY_CONFLICT`.
2. The command write unit opens an admitted PostgreSQL transaction and inserts the pending sentinel via `mcp_command_idempotency::insert_pending_tx`. The same transaction stamps `idempotency_key`, request hash, caller class, BoundaryPolicy row id, and request id into `command_journal`, writes any durable domain rows owned by that command unit, and appends required audit rows.
3. After the transaction commits, the MCP server updates the sentinel with the result JSON and committed `command_journal_id`. Rollback before commit removes the sentinel along with the rest of the write unit. A decision that the side-effect ledger refuses inside the write unit of an `effects.*` tool commits its journal entry as `failed` and replaces the sentinel with the refusal in the same transaction.
4. Committed-unack recovery checks `command_journal` for the same idempotency key. A committed journal row returns a recovery response and updates the sentinel; no command is re-executed. If no committed journal row exists, the retry fails closed with `SQLITE_CONTENTION_RETRY_EXHAUSTED` or `IDEMPOTENCY_COMMITTED_UNACK` instead of guessing.

Post-commit projection rebuild may run after commit and is not part of the same write-unit guarantee. Acknowledgement of normal success occurs only after the command handler has committed and returned the journal-linked result.

---

## Audit Log Contract

`audit_log` is an adjunct durable append-evidence table, not the business
source of truth for approvals, stages, work items, or projections. Its
durability rules (implemented in `control-plane/crates/db/src/repos/audit_log.rs`):

- **Hash chain**: `row_hash = sha256(canonical audit row fields excluding
  row_hash, plus prev_hash)`; `prev_hash` is the previous committed `audit_log`
  `row_hash` in the same database. `checkpoint_hash =
  sha256(previous_checkpoint_hash + covered row_hash sequence + checkpoint
  metadata)`.
- **Checkpoints**: a checkpoint row is written every 1000 audit rows and at
  clean shutdown when the open window is non-empty. Startup verifies the latest
  checkpoint window and reports `verified`, `degraded`, or `tamper_suspected`
  (the latter coerces the daemon into `read_only_safe_mode`; see kill switches).
- **Payload budget**: payloads are canonical JSON capped at 16 KiB (byte
  length). Oversized diagnostics are stored as a truncation envelope
  `{diagnostic_truncated: true, payload_sha256, original_size_bytes,
  allowed_keys}` where `payload_sha256` hashes the untruncated canonical payload
  when available.
- `append_tx` writes the audit row in the same PostgreSQL
  transaction as the allowed mutation. A bounded standalone append records
  durable denials. The repository owns row-hash,
  prev-hash, checkpoint linkage, and truncation envelope construction, and never
  logs bearer tokens. Duplicate audit ids, hash-chain write failures, or
  inability to commit a required audit transaction fail the request closed.
- **Retention**: minimum 90 days locally. Cleanup runs outside request-handling
  transactions, deletes only complete checkpoint windows older than retention,
  and surfaces degraded/stalled cleanup through bounded audit health readback.
- **Readback**: bounded `audit_log_readback_v1` health/integrity/diagnostic
  surfaces only — no broad GraphQL audit browser or raw table browser.

---

## Rollout Phases

| Phase | Gate | What lands |
|---|---|---|
| 1 | `p081-matrix` | Matrix docs and JSON, fixture validator, embedded fixture, audit_log migrations, audit_log repo |
| 2 | `p081-identity` | CallerClass enum, CallerContext.caller_class, principal-table v3 parser |
| 3 | `p081-resolve` | auth::resolve derives caller_class; shadow warnings for ambiguous callers |
| 4 | `p081-surfaces` | BoundaryPolicy injected into GraphQL and MCP in shadow then enforce |
| 5 | `p081-approval` | ApprovalActionAttemptStore, idempotencyKey, typed redaction envelope |
| 6 | `p081-fixtures` | Enforce cutover, retire compat fixtures, CI citation report |

Kill switches (startup-only; daemon restart required):

- `CHAINWORKS_BOUNDARY_POLICY` selects the policy mode. Accepted values: `shadow`, `enforce`, `read_only_safe_mode`, `legacy` / `legacy_compat`. With no override and no deployed fixture path, the daemon defaults to `shadow` until Phase 4 shadow-coverage gates are met (legacy P072 guards remain authoritative; the matrix is advisory only). When a valid deployed fixture is loaded via `CHAINWORKS_BOUNDARY_POLICY_PATH` and no override is set, the default is `enforce`. Set `CHAINWORKS_BOUNDARY_POLICY=enforce` only after Phase 4 exit evidence. In `read_only_safe_mode`, GraphQL mutations and state-changing MCP calls are denied, while read/subscription paths and bounded diagnostic MCP reads such as `runtime.health`, `boundary.runtime.get`, and `operator.alerts.list` remain available.
- `CHAINWORKS_BOUNDARY_POLICY_PATH` optionally points at an absolute, non-symlink, regular-file path to a deployed boundary fixture JSON. The path must canonicalize to a location inside the trusted boundary fixture root (`${CHAINWORKS_META_ROOT:-~/.chainworks}/boundary/`); paths outside that root are rejected (SEC-M001). The daemon enters `read_only_safe_mode` (and falls back to the embedded last-known-good fixture) when the variable is set but the path is relative, a symlink, outside the trusted root, or cannot be canonicalized; when the file exceeds 1 MiB (SEC-M-002) or is not a regular file; or when the file fails to parse or validate. An unrecognized `CHAINWORKS_BOUNDARY_POLICY` value also coerces the daemon into `read_only_safe_mode` so a typo cannot silently fall back to `shadow`.
- Audit checkpoint verification runs once at startup. If `verify_latest_checkpoint` returns `tamper_suspected`, the daemon replaces the constructed `BoundaryPolicy` with `read_only_safe_mode` so state-changing calls remain denied until an operator confirms or repairs the audit trail. `degraded` and `verified` outcomes do not change the policy mode.

---

## Swift macOS Surface

SwiftUI sends only the two approval mutations. The other operator mutations are outside the app's action boundary.
For the macOS-side contract — accessibility parity for redacted-nil / drop_resource /
actionability_false, the approval retry stores,
window-state restoration after `4408 POLICY_RELOAD`, and macOS-native critical alert
delivery (Dock badge, `NSStatusItem`/`MenuBarExtra`, `UNUserNotificationCenter`) — see
[swift-macos-boundary-contract.md](swift-macos-boundary-contract.md).

---

## Coverage Guardrail

`scripts/check-boundary-coverage.sh` runs as part of the `guardrails` test-gate and the
P081 proposal gate. It fails in-scope changes that touch the boundary surface without
satisfying one of:

- Both `docs/reference/boundary-first-api-auth-contract.json` and
  `docs/reference/boundary-first-api-auth-contract.md` touched in the same change.
- A `matrix_row` citation comment in a changed Rust file (e.g.
  `// matrix_row: p081.ui_operator.graphql_mutation.approval_action`).
- A `boundary-no-op` label comment in a changed Rust file.

In-scope paths include `control-plane/crates/auth/`, `control-plane/crates/graphql-server/`,
`control-plane/crates/mcp-server/`, `control-plane/crates/engine/`,
`control-plane/crates/db/src/repos/audit_log*`, and the P081 audit/caller-class
migrations (`068_p081_audit_log.sql`, `069_p081_audit_log_checkpoints.sql`,
`070_p081_caller_class.sql`, `071_p081_approval_idempotency.sql`,
`072_p081_fix_payload_length_check.sql`,
`073_p081_approval_idempotency_request_hash.sql`,
`074_p081_mcp_command_idempotency.sql`,
`075_p081_command_journal_idempotency.sql`).

`scripts/validate-p081-canaries.py` parses
`control-plane/contracts/boundary-policy/boundary-policy-canaries.yaml` as
the fixed `boundary_policy_canaries_v1` subset and fails closed on duplicate
keys, unknown fields, malformed entries, matrix rows missing from the live
fixture, or drift against
`control-plane/contracts/boundary-policy/report.json`. It runs from the
`proposal-081` gate so canary rows contribute to the same
`boundary_policy_shadow_coverage_report_v1` schema as live observations.

---

## Migrations

The [PostgreSQL execution catalog](../../control-plane/crates/db/src/session_store/relational/catalog.json)
defines the boundary records. Migration numbers 068–075 identify the historical
schema changes. A new installation uses the catalog directly.

| Record | Durable contract |
|---|---|
| `audit_log`, `audit_log_checkpoints` | `prev_hash` and `row_hash` link decisions across verification windows. PostgreSQL measures each nonempty payload in UTF-8 bytes and enforces the same 16 KiB limit as the Rust writer. |
| `command_journal` | `caller_class`, `mcp_idempotency_key` and `boundary_row_id` associate state changes with the caller, retry key and matched policy row. |
| `approval_mutation_idempotency` | Approval and rejection retries use the original journal ID. A different request hash under the same key returns `IDEMPOTENCY_CONFLICT` without settling the approval again. |
| `mcp_command_idempotency` | State-changing tools keep a record per key for seven days. The dispatcher links the command before committing a successful result. |

Repository code lives at `control-plane/crates/db/src/repos/audit_log.rs`,
`control-plane/crates/db/src/repos/approval_mutation_idempotency.rs`, and
`control-plane/crates/db/src/repos/mcp_command_idempotency.rs`. Boundary
policy implementation and the embedded last-known-good fixture live under
`control-plane/crates/auth/src/boundary/`. MCP idempotency enforcement
(require key on state-changing tools, reject key on read-only tools, replay
cached result on duplicate hash, `IDEMPOTENCY_CONFLICT` on hash mismatch) lives
in `control-plane/crates/mcp-server/src/server.rs`.
