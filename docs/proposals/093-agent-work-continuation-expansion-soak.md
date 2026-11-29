# Proposal 093: Agent Work Continuation Expansion Soak

| Field | Value |
|---|---|
| Date | 2026-05-19 |
| Status | Draft |
| Author | Operator-directed split from agent work continuation implementation |
| Depends on | Implemented continuation and provider-session resurrection contract in [`docs/reference/agent-work-continuation.md`](../reference/agent-work-continuation.md) |
| Related | Agent work continuation readback in [`docs/reference/agent-work-continuation.md`](../reference/agent-work-continuation.md); retained `proposal-086` / `p086` gate and evidence aliases |
| Scope | Own expansion after the implemented continuation contract: 14-day no-hold soak, SLO-budget validation, and at least 100 successful continuations across 30 runs. |
| Non-goal | Do not change the implemented phases 1-4 continuation contract. |

---

## 1. Problem

Expansion and soak is an operational milestone. Its closeout depends on calendar
time and production-style evidence that cannot be produced by more refinement
cycles alone.

**Scope correction.** §3.1 introduces a new runtime surface — a daemon soak
monitor, the `p093_expansion_hold` / `p093_expansion_hold_events` tables, the
`rollout.expansion_hold.write` capability, and the `p093_hold` operator command —
so the soak is **not** implementation-free. Per the
[executable rollout gate template](../reference/executable-rollout-gate-template.md),
any proposal that introduces a new operator surface or schema migration must
declare an inline `rollout_contract_v1` before implementation is scheduled, and
the run-start preflight blocks work enqueue under enforce mode when that contract
is absent. This proposal therefore declares the contract below and names the
implementation owner, the admission-to-soak order, and the gate for the new
mechanisms.

### Implementation ownership, admission order, and gate

- **Owner of the implementation slice:** the P093 control-plane implementer
  (Rust `control-plane` daemon + `db` migrations + `mcp-server`/`graphql-server`
  readback). This is a prerequisite to, not a part of, the soak itself.
- **Admission-to-soak order:** (1) land the `rollout_contract_v1` declaration and
  its negative fixtures; (2) land the `p093_expansion_hold` /
  `p093_expansion_hold_events` migrations and the monitor; (3) wire the
  `rollout.expansion_hold.write` capability and `p093_hold` command; (4) gate
  soak entry behind a passing `proposal-093` / `p093` test gate that proves the
  new mechanisms; only then does the 14-day soak begin.
- **Gate for the new mechanisms:** `./scripts/test-gate.sh proposal-093` (alias
  `p093`) registered in `rollout_contract_v1.gate_aliases`; the gate is a
  declarative expectation enforced by `lint-rollout-contract`, not executed by
  the linter.

## 2. Decision

Track expansion and soak as a separate follow-up proposal.

The stable continuation baseline already owns:

1. read-only continuation status/candidates and parity evidence;
2. operator MCP live-handle continuation command path;
3. lead-auto continuation hardening and enablement gates;
4. provider-session resurrection admission, attach/readback, and fail-closed adapter boundaries.

Proposal 093 owns only post-implementation expansion.

## 3. Acceptance Criteria

1. The agent work continuation contract is implemented, validated, and enabled for internal use.
2. No continuation rollout hold condition trips for 14 consecutive days.
3. SLO budgets remain within the continuation rollout contract thresholds.
4. At least 100 successful continuations are observed across at least 30 runs.
5. Duplicate provider sends remain zero.
6. Unresolved side-effect ledger rows older than 10 minutes remain zero.
7. Operator report and readback lanes show stable parity across MCP, GraphQL, run reports, and release receipts.

### 3.1. Hold / Rollback Procedure (P1-01)

A hold condition trip MUST trigger a deterministic, auditable sequence. The operator
table below applies to all continuation paths — `operator_mcp` (MCP-admitted) and
`lead_auto` (engine-owned, see `executor.rs:6474`) — at the moment the trip is
detected. Crucially, `lead_auto` is initiated by the engine itself (not by an MCP
call from a human), so the hold mechanism must gate admission at the engine level,
not just at the preflight layer.

The separation between preflight and admission is intentional:
- `implementation_run_start_rollout_contract_preflight`
   (`orchestrator.rs:2102`) checks hold status **only when a new run starts**.
  It blocks the run from entering the implementation stage. It does **not**
  directly block continuation admission for runs already in progress.
- `lead_auto_capability_allows` (`executor.rs:6339`) gates `lead_auto` decisions
  by reading the **frozen** catalog snapshot for each run. The catalog snapshot
  is captured at run startup; changing `proposal_current` after a run has started
  has no effect on the frozen `continuation_capability` for that run.
- An expansion hold MUST therefore gate at the admission point (the `lead_auto`
  capability check itself, plus the `operator_mcp` admission path) to ensure
  both paths are stopped simultaneously. A hold that only checks preflight is
  insufficient: `lead_auto` admitted before the hold or via the admission path
  bypassing preflight would continue independently after a rollback.

A dedicated **soak monitor** — a periodic background task in the daemon —
owns the hold predicate. It runs once per heartbeat (default 30 s, configurable),
reads a single `BEGIN IMMEDIATE` transaction, and atomically sets or clears the
flag. The monitor is the **only** writer to the flag. Manual trips and clears are
issued through a single operator command `p093_hold {trip|clear|extend}` with
capability `rollout.expansion_hold.write` in scope `run:<run_id>` (or `*` for all
runs). The capability is distinct from the generic `write` capability and from
`principal_class=operator`: an `operator` principal without
`rollout.expansion_hold.write` cannot change the hold. Agent, Observer, and
capability-less Operator principals are rejected with `CapabilityDenied` and never
mutate the flag. A successful trip/clear/extend records the caller principal and
command in the `p093_expansion_hold_events` audit row (the initiator of the
transition), so the trail is attributable even though the daemon monitor — not the
operator — performs the `UPDATE`.

| Element | Value |
|---|---|
| Hold flag schema | `p093_expansion_hold` table (not an extension of P086 events): `(run_id PK, is_active BOOLEAN NOT NULL DEFAULT 0, transition_seq INTEGER NOT NULL DEFAULT 0, triggered_at TEXT, reason TEXT, cleared_at TEXT NULL, pending_reconcile BOOLEAN NOT NULL DEFAULT 0)`. A single row per run. `transition_seq` is a monotonic counter incremented on every trip and clear and is the ordering token used to reject stale writers; `pending_reconcile` marks a run whose rollback reconciliation is unfinished. |
| Flag readers | `lead_auto_capability_allows` (`executor.rs:6339`): checks `p093_expansion_hold.is_active` **before** reading the frozen catalog, returns `false` if `is_active=1`; `operator_mcp` admission in `agents.rs:admit_continuation_atomic`: checks the flag at a separate SQL statement **after** the idempotency check and **before** the saturation check. This is the second gate: even if an idempotency check passes, the flag blocks a *new* admission from insertion (see *Capacity oracle precedence* below; the hold gates new admissions only, after idempotency). |
| Monitored predicates | Each acceptance criterion is read from a **current** source at every heartbeat, never from the last preflight readback. `rollout_contract_hold_conditions` (`rollout_contract_checks.rs:320`) is a static record of saved contract-check failures and is used only as an initial seed, not as a live predicate. Live sources per criterion: (2) no hold trip in 14d — `p093_expansion_hold_events` trip count; (3) SLO budgets — current `agent_work_continuations` queue depth / concurrency vs `QUEUE_DEPTH_MAX`/`CONCURRENCY_MAX`; (4) admission-latency/timeout violations — the **durable** admission-timeout count, not just current queue/concurrency, because the timeout sweeper (`agent_work_continuations.rs:762`, `sweep_admission_timeouts`) moves a `accepted`/`queued`/`starting` row past `301 s` to terminal `failed` (with `failure_reason='admission_timeout'`), after which the live queue/concurrency counters can read green; the monitor reads the durable `failure_reason='admission_timeout'` rows in the window, so a timeout that fires **between heartbeat checks** still trips the hold even after the queue has drained; (5) duplicate provider sends = 0 — the live duplicate-send ledger; (6) unresolved side-effect ledger rows > 10m = 0 — the live side-effect ledger age; (7) parity — terminal readback across the MCP / GraphQL / run-report / release-receipt lanes. Mapping: a live PASS requires every criterion source to be available and green; any criterion with a current unresolved effect (a >10m ledger row, a duplicate send) forces `NOT-PASS` **even when the last preflight is clean**; any source that cannot be read forces the soak to `UNKNOWN` rather than `PASS`. |
| Interval | 30 seconds default (configurable via `p093_monitor_interval_secs`). |
| Atomic trip | A single `UPDATE` sets `is_active=1, transition_seq=transition_seq+1, triggered_at=now(), reason=<current_hold_reason>` **unconditionally** (no `WHERE cleared_at IS NULL` guard). A trip is always allowed even if the row was previously cleared, so `trip → clear → trip` re-blocks admission. A clear that races a newer trip loses on `transition_seq`: the clear is ignored unless it carries the highest `transition_seq`. |
| Atomic clear | The monitor clears on a positive `safe_to_clear` predicate that does **not** require the hold to already be clear (clearing is what sets `is_active=0`, so the condition must be satisfiable after a successful drain). `safe_to_clear = (all live predicates green, §3.1 Monitored predicates) AND (no continuation in the full affected set has `status` in the non-terminal set, §3.3) AND (zero unresolved side-effect ledger rows older than 10 minutes) AND (`pending_reconcile=0`). A clear is `UPDATE ... SET is_active=0, cleared_at=now(), transition_seq=transition_seq+1 WHERE run_id=? AND transition_seq=? AND pending_reconcile=0 AND <safe_to_clear sub-conditions>`; it is a no-op if a newer trip advanced `transition_seq`, so a stale clear can never remove a newer hold. A pending reconciliation, any non-terminal continuation, or any overdue effect forbids the clear. |
| Runtime effect on admission | When `is_expansion_hold_active = 1`: (a) `lead_auto_capability_allows` returns `false` before checking the frozen catalog; (b) `operator_mcp` path in `admit_continuation_atomic` rejects with `AtomicAdmissionOutcome::ExpansionHeld` (new variant) before insertioning. Both paths log `expansion_hold_active` in their metric events. |
| Runtime effect on in-flight continuations | Continuations already accepted and in the FSM continue to terminal state without forced cancellation. The hold only gates **new** admissions. An incomplete cleanup (e.g., a `lead_auto` row stuck in `queued` without terminal evidence) does **not** count as a successful rollback. |
| Restart behavior | On daemon restart the monitor first **restores** any tripped hold: it re-asserts `is_active=1` for every run whose latest `transition_seq` event was a trip or whose `pending_reconcile=1`, *before* running the first predicate check. A restart never auto-clears a tripped hold and never permits admission while a reconcile is pending. The operator `manual_restart_hold` command only *extends* an existing trip (it bumps `transition_seq`); it never clears a hold. |
| Runtime effect on existing runs | `block_implementation_run_start_if_rollout_contract_hold` already prevents new runs from starting when preflight holds. For runs already in progress, the frozen catalog is unchanged; only new `lead_auto` decisions are blocked at the admission gate. |
| Rollback resume condition | Admission stays blocked while **any** of: (a) the hold is tripped (`is_active=1`); (b) a reconcile is pending (`pending_reconcile=1`, including a restart before the first clear); (c) any `agent_work_continuations` row in the full affected set has `status` in the non-terminal set (see §3.3); (d) unresolved side-effect ledger rows older than 10 minutes are non-zero. These are blocking conditions; clearing requires their negation via the positive `safe_to_clear` predicate above — which does **not** require `is_active` to already be `0` (that is the effect of clearing, not a precondition). A restart or an unfinished reconciliation never by itself permits admission. |
| Confirmatory readback | Per-continuation state via `continuations(runId:)` or `continuationStatus(agentExecutionId:)` (GraphQL) and `agents.continuation_status` / `agents.continuation_candidates` (MCP) — these expose individual continuation state, not aggregates. An affected continuation left in a non-terminal state after rollback excludes success regardless of summary aggregates. |
| Affected mechanisms | `lead_auto` engine loop (`executor.rs:6474`), `operator_mcp` admission path (preflight + atomic admission), `block_implementation_run_start_if_rollout_contract_hold` (`orchestrator.rs:2102`), `p086_lead_auto_capability_allows` (`executor.rs:6339`), continuation state machine (`agent_work_continuations.rs`), soak monitor (`p093_expansion_hold` table). |

A documented failure scenario: a SLO threshold breach (e.g., `QUEUE_DEPTH_MAX` or
`CONCURRENCY_MAX` exceeded) while `queued`, `prompt_sent`, and an active
`lead_auto` continuation coexist results in:
(1) monitor predicate returns `true` at next 30 s check;
(2) `UPDATE p093_expansion_hold SET is_active=1, transition_seq=transition_seq+1, reason="saturated"` fires atomically;
(3) next `lead_auto_capability_allows` call for `code_writer` returns `false` before catalog check;
(4) next `operator_mcp` call enters `admit_continuation_atomic`, sees `is_active=1`, returns `ExpansionHeld` before `INSERT`;
(5) `block_implementation_run_start_if_rollout_contract_hold` continues to block new runs;
(6) existing continuations in FSM complete or timeout normally. An incomplete cleanup (e.g., a `lead_auto` row stuck in `queued` without terminal evidence) does **not** count as a successful rollback.

### 3.1.1 Rollout / migration / proof contract (P1-02)

Because §3.1 introduces a new operator surface and schema, the following
`rollout_contract_v1` declaration is required before soak entry. Fields follow
the executable rollout gate template; only the P093-specific values are filled,
the rest inherit the template defaults.

```json
{
  "schema_version": "rollout_contract_v1",
  "applicability": "required",
  "gate_aliases": ["proposal-093", "p093"],
  "commands": {"allowlist": ["./scripts/test-gate.sh proposal-093", "./scripts/test-gate.sh p093"]},
  "migrations": {
    "description": "Add p093_expansion_hold (run_id PK, is_active, transition_seq, triggered_at, reason, cleared_at, pending_reconcile) and p093_expansion_hold_events (id, run_id, event_type, transition_seq, initiator_principal, command, triggered_at, cleared_at, reason, created_at).",
    "not_applicable": false
  },
  "metrics": {"operational_metrics": [
    "p093_expansion_hold_active{run_id}",
    "p093_expansion_hold_transitions_total{run_id,event_type}",
    "p093_monitor_heartbeat_total{run_id,outcome}",
    "p093_admission_lat_timeout_total{run_id}"
  ]},
  "readback_lanes": ["run_report", "mcp", "graphql", "release_receipt"],
  "readback_fields": [
    "p093_expansion_hold_status",
    "p093_expansion_hold_transition_seq",
    "p093_expansion_hold_pending_reconcile",
    "p093_expansion_hold_events",
    "p093_window_coverage",
    "p093_continuation_readback_cutoff"
  ],
  "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p093-full-surface.fixture.json",
  "operator_report_fields": [
    "p093_expansion_hold_status",
    "p093_expansion_hold_transition_seq",
    "p093_expansion_hold_pending_reconcile",
    "p093_expansion_hold_events",
    "p093_window_coverage",
    "p093_continuation_readback_cutoff"
  ],
  "hold_conditions": [
    "Queue depth >= QUEUE_DEPTH_MAX or concurrency >= CONCURRENCY_MAX",
    "Duplicate provider send detected in the live duplicate-send ledger",
    "Unresolved side-effect ledger row older than 10 minutes",
    "Admission latency timeout (301s) swept to failed between heartbeats",
    "Rollback reconciliation pending (pending_reconcile=1)"
  ],
  "rollback_disposition": {"mode": "feature_flag_disable_hold_monitor", "data_loss_risk": "none"},
  "decision_vocabulary": ["pass", "fail", "unknown", "not_applicable"],
  "negative_fixtures": {
    "missing_hold_and_rollback": "docs/evidence/rollout-contract/negative/p093-missing-hold-and-rollback.json"
  }
}
```

### 3.2. Evidence Protocol for 14-Day Window and Cross-Channel Matching (P2-01, P2-02, P2-03)

The 14-day no-hold soak and the 100-successions / 30-runs thresholds require a
defined evidence protocol to prevent double-counting and handle incomplete history.

#### Observation window

A rolling 14-day window ending at the closeout time, anchored
to `triggered_at` in `p093_expansion_hold` for soak status (hold trip or clear), and
to `occurred_at` in `p086_continuation_metric_events` for counting successes and
violations. Events older than 14 days are excluded from the soak count but retained
for violation detection.

#### Capacity oracle precedence (P2-01)

The admission path has a defined precedence order. Idempotency runs first so a retried request is deterministic; the expansion hold then gates only *new* admissions:

1. Idempotency check: `idempotency_scope` + `idempotency_key` match → `Replay` or `IdempotencyConflict` (never re-enqueued).
2. Expansion hold: if `p093_expansion_hold.is_active=1`, a *new* admission rejects with `ExpansionHeld` (no enqueue); it gates new admissions only and never reorders idempotency.
3. Active-continuation check (same `agent_execution_id`) → `AlreadyRunning`.
4. Lead-auto limits (max 1 per agent, max 2 per stage) → `LeadAutoLimitExceeded`.
5. Saturation check (queue depth ≥ 64 or concurrency ≥ 16) → `Saturated`.
6. All checks passed → `Accepted`.

Within this order, idempotency (item 1) always runs first so a retried request after a lost response returns the same idempotent outcome. Items 3-4 and the expansion hold (item 2) have defined outcomes independent of saturation: a replay returns `Replay`/`IdempotencyConflict` even when the queue is saturated or a hold is active; an active-continuation check failure and lead-auto limit exceeded return their specific rejections even when saturated. The expansion hold gates only new admissions. Saturation (item 5) only gates item 6.

Near-miss (queue depth = 63, concurrency = 15) is `Accepted`. Boundary
(queue depth = 64, concurrency = 16) is `Saturated`. No ambiguity zone. These
oracles apply to a *new admissible* request only: they exclude idempotent replays
(item 1), which return `Replay`/`IdempotencyConflict`, and `AlreadyRunning`
rejections below the saturation threshold, which are checked before saturation.

#### Deduplication

Unique terminal successes are counted by `(run_id, continuation_id)`
from the `agent_work_continuations` table (`list_for_run`, LIMIT 200). The same
continuation cannot appear twice in the count regardless of trigger_kind or channel.
The 200-record history cap on `list_for_run` and the 500-event cap on
`list_p086_continuation_metric_events_for_run` (ORDER BY `occurred_at` DESC LIMIT 500)
are hard bounds: if a single run's 14-day window contains more than 200 continuation
records or more than 500 metric events, some records will be excluded from the DESC-LIMIT
result even if they fall within the window. This triggers the Incomplete history handling
path (see below).

#### Historical violations — durable hold event log (P2-02)

A durable event log is required for the 14-day soak: `p093_expansion_hold_events`
with primary key `(id UUID, run_id, event_type TEXT CHECK(event_type IN ('tripped','extended','cleared')), transition_seq INTEGER NOT NULL, initiator_principal TEXT, command TEXT, triggered_at TEXT, cleared_at TEXT NULL, reason TEXT, created_at TEXT)`.
The event contract mirrors the `p093_expansion_hold` row: every event carries the
`transition_seq` it advanced, the `initiator_principal` (monitor or operator
principal), and the `command` (`p093_hold trip|extend|clear`). `transition_seq`
is the ordering token that makes `trip → extend → clear → trip` with identical
`triggered_at` timestamps uniquely recoverable after restart or archive (ties
broken by `transition_seq`, then `created_at`, then `id`), and
`initiator_principal`/`command` preserve authorship of each action across the
restart and 90-day archive boundary.

- **Trip event** (`event_type='tripped'`): written by the soak monitor at the same time
  it sets `is_active=1`, `transition_seq=transition_seq+1`. `triggered_at` is the timestamp; `cleared_at` is NULL.
- **Extend event** (`event_type='extended'`): written on `p093_hold extend` (operator) or `manual_restart_hold`, bumping `transition_seq` without changing `is_active`. `triggered_at` is the extend time; `cleared_at` is NULL.
- **Clear event** (`event_type='cleared'`): written by the soak monitor when it sets
  `is_active=0`, `transition_seq=transition_seq+1`. `triggered_at` is the clear time; `cleared_at` is NULL.
- **Retention**: the table is never truncated or purged. Events older than 90 days
  are archived to a separate table (`p093_expansion_hold_events_archive`) but remain
  queryable by `run_id`.
- **14-day window query**: `SELECT event_type, triggered_at FROM p093_expansion_hold_events WHERE run_id=? AND triggered_at >= ? ORDER BY triggered_at` (passing `14 days ago` as the parameter).
- **After `tripped → cleared → 15 days`**: the `tripped` event for that run is still
  readable with the same `id` and `triggered_at`, and shows `cleared_at` from the second
  event row. It does **not** appear in the active `p093_expansion_hold` read (which shows
  `is_active=0`). It shows as a historical violation, not a current hold.
- **Acceptance test**: for a given `run_id`, if the last trip → clear sequence is
  within the window, the soak is `FAIL` on the hold criterion; if the last clear is
  beyond the 14-day boundary, the hold criterion passes but the event remains
  readable for audit.

#### Cross-channel parity — mapping and matching rules (P2-03)

The MCP `agents.continue_work` **response** schema
(`agents.continue_work.response.schema.json`) contains at the top level:
`outcome` (enum: `accepted` / `replay` / `rejected`), `continuation_id` (present on
accepted and replay), `request_fingerprint_sha256` (hex SHA-256), `status` (current
continuation row status), `journal_id`, and `error` (on rejection).
Critically, **there is no top-level `run_id` or `occurred_at`** in the MCP response.
It is an **asynchronous admission response**, not a terminal result. An engine-owned
`lead_auto` admission has no corresponding MCP call from a caller.

Therefore, cross-channel parity for the acceptance criteria must be based on
**terminal readback** — not on the MCP admission response directly:
- **MCP terminal readback**: `agents.continuation_status(agentExecutionId:)` reads
  directly from `agent_work_continuations` rows for a given `agent_execution_id`;
  `agents.continuation_candidates(runId:)` reads candidacy for a run. Both read
  from the same DB projection as the GraphQL lane.
- **GraphQL terminal readback**: `continuations(runId:)` (list of `GqlContinuationRecord`
  rows) and `continuationStatus(agentExecutionId:)` (single row for an agent execution).
  `GqlContinuationRecord.status_raw` mirrors `agent_work_continuations.status`.
- **Run report lane**: the engine's run report summary, which reads from the same
  `agent_work_continuations` DB projection.
- **Release receipt lane**: the deployment-level receipt tied to the run's artifact manifest.

**Mapping rules** (each continuation's terminal outcome across all lanes):
| Channel | Key to run | Terminal value | Key source |
|---|---|---|---|
| MCP `agents.continuation_status` | `agent_execution_id` arg → matches `agent_work_continuations.agent_execution_id` | `status` of the `history.items[k]` whose **`id`** (normalized `continuation_id`) matches | DB row `status` |
| GraphQL `continuations` | `runId` arg → matches `agent_work_continuations.run_id` | `status_raw` in each `GqlContinuationRecord` | DB row `status` |
| GraphQL `continuationStatus` | `agentExecutionId` arg → matches `agent_work_continuations.agent_execution_id` | `continuation_id`-matched `history` item `status_raw` (not the `active` row, which may be `null` once terminal) | DB row `status` |
| Run report | `run_id` context | From same DB projection | DB row `status` |
| Release receipt | `continuation_readback` array `{continuation_id, status, occurred_at, snapshot_cutoff}` from the receipt builder (`executor.rs:19530`), matched by `(continuation_id, status)` against the same `run_id` | Per-continuation `status` from the receipt's `continuation_readback` array (not a bare ID set) | Producer-built receipt, not from DB |

**ID normalization (P2-02).** The matcher keys on the continuation's primary key,
whose **field name differs across channels** and must be normalized before
comparison: the MCP `continuation_history_item_v1` (`agents.rs:353`) exposes it as
`id`, the GraphQL `GqlContinuationRecord` (`continuation.rs:109`) exposes it as
`id`, the DB row `agent_work_continuations.id` is the same value, and the release
receipt's `continuation_readback` array exposes it as `continuation_id`. A single
normalization `MCP.id ↔ GraphQL.id ↔ DB.id ↔ receipt.continuation_id` maps all four to
the one primary key; matching never uses the MCP field name `continuation_id`
(the item field is `id`) and never an array index.

For the four non-release-lane channels, a single continuation's terminal outcome is
the single DB row's `status`. A continuation's terminal value is matched **by the
normalized primary key**, not by array index: the MCP lane reads
`agents.continuation_status(agentExecutionId:)` and the **specific**
`history.items[k]` whose **`id`** equals the row's `id`
(`history.items[0]` is the newest item and is never assumed to be the continuation
under test; two continuations of one `agent_execution_id` are matched by `id`,
independent of history order). The GraphQL `continuationStatus` lane must not be read
from the `active` row, which holds the in-flight continuation, not a terminal one;
`active` may legitimately be `null` once a continuation is terminal, so the terminal
value is read from the `id`-matched `history` item, not from `active`. A parity
mismatch occurs when GraphQL reports `status='succeeded'` for the same
`agent_execution_id` / `run_id` / normalized `id` but the MCP lane's
`id`-matched `history` item reports a different terminal status.

A parity mapping across all four lanes:
- For any continuation where `status IN ('succeeded','no_progress','failed','cancelled')`,
  the terminal value is verified by checking that:
   - GraphQL `continuations` row `status_raw` (matched by `continuation_id`) matches: **PASS**
   - MCP `agents.continuation_status` `continuation_id`-matched `history` item status matches: **PASS**
   - Run report lane shows the same terminal value: **PASS**
   - Release receipt lane matches: **PASS**
- A **proven divergence** — two channels that both carry the same normalized `continuation_id`
  and report *different* terminal statuses for that same id *within the snapshot cutoff* —
  is a **parity violation**, adding +1 to the parity failure count (criterion 7). This is
  distinct from *absent evidence* (orphan / missing / absent receipt array), which is
  `UNKNOWN` and is **not** counted as a failure. The two classes are mutually exclusive: a
  divergence requires both sides present and disagreeing; `UNKNOWN` requires a side missing.

Two continuations that share an `agent_execution_id` are evaluated **independently**
(one parity check per `continuation_id`); a divergence on one does not mask the other.
For `lead_auto` admissions there is no *admission* MCP response (engine-owned), but the
terminal **readback** call `agents.continuation_status(agentExecutionId:)` *is*
available and **is** checked: a `lead_auto` continuation whose MCP terminal readback
diverges from the GraphQL / run-report / release-receipt lanes is a **recorded
MCP-only divergence** (counted as a parity violation), not a silent skip. Only the
*admission* absence is normal; the *terminal readback* is not.

**Key-based matching**: `(run_id, continuation_id, agent_execution_id)`.
The `continuation_id` is the primary key in `agent_work_continuations`. The
`agent_execution_id` is the FK for the MCP `continuation_status` read. The
`run_id` is the FK for the GraphQL `continuations` read. All three are present
in the DB row and in every channel's match.

For the release receipt lane, which does not read from the DB, matching is by a
defined per-continuation mapping — not by a bare ID set, because set equality does
not prove outcome equality. The producer is the release-receipt builder
(`executor.rs:19530`, `p080_release_receipt_section` / `rollout_contract_readback`),
which must emit a `continuation_readback` array of
`{ continuation_id, status, occurred_at, snapshot_cutoff }` per continuation, plus a
top-level `continuation_readback_cutoff` timestamp (the snapshot cutoff after which
no further terminal events are accepted into this lane). Matching is by
`(continuation_id, status)` against the same `run_id` from the DB:
- a receipt `continuation_id` absent from the DB is **orphan evidence**;
- a DB `continuation_id` absent from the receipt is **missing evidence**;
- a `continuation_id` present in both but with a different `status` (a changed status
  after `snapshot_cutoff`) is a **status mismatch**;
- a continuation whose terminal event post-dates `snapshot_cutoff` is out of the
  lane's window and does not participate in the comparison.
Absent evidence is `UNKNOWN`, not PASS: an **orphan** `continuation_id` (in the receipt,
absent from the DB), a **missing** `continuation_id` (in the DB, absent from the receipt),
or a receipt that carries no `continuation_readback` array (projection absent) all mark the
continuation's / lane's parity `UNKNOWN` and are **not** counted toward the failure total.
A **status mismatch** — a `continuation_id` present in *both* the DB and the receipt with
*different* terminal statuses within `snapshot_cutoff` — is instead a **proven divergence**
and is counted as +1 parity violation (criterion 7), not `UNKNOWN`. A terminal event that
post-dates `snapshot_cutoff` is out of the lane's window and does not participate. In short:
*absent* evidence → `UNKNOWN` (no failure increment); *disagreeing-present* evidence → violation.

#### Incomplete history handling

If `p086_continuation_metric_events` is truncated or
missing for any period within the 14-day window, the soak is marked `UNKNOWN` (not PASS),
and the operator must supply corroborating evidence before closeout.

The completeness signal is **not** a count alone. The 14-day window is `COMPLETE`
only when **both** hold: (a) an independent durable coverage attestation
(`p093_window_coverage`, one row per `run_id` + window, written by the monitor and
sealed at window end) records `covered=true` for the full interval with no gaps,
and (b) `(SELECT COUNT(*) FROM p086_continuation_metric_events WHERE run_id=? AND
occurred_at >= ?)` returns within ±50% of `N` (the expected fully-observed count,
derived from observed throughput × 14 days) as a secondary cross-check. A gap in the
coverage attestation — any sub-period of the window without a sealed `covered=true`
record, including a gap a plausible event count could hide (e.g. losing 100 of 400
events, one of them a violation) — forces `UNKNOWN` for the whole window **even
when the event count is within tolerance**. A count mismatch alone (no coverage gap)
is `INCOMPLETE`; an `INCOMPLETE` signal or any coverage gap marks the entire soak as
`UNKNOWN`. The coverage attestation is durable and retained like
`p086_continuation_metric_events`, so a closeout cannot substitute a count for a
missed period.

The same completeness signal is extended to `agent_work_continuations` for
the 200-row cap: if a `run_id` has `COUNT(*) > 200`, the 14-day window for
that run is marked `INCOMPLETE`. Any `UNKNOWN` soak marks the entire proposal
as `UNKNOWN` (a single `UNKNOWN` does not downgrade a `PASS` — it marks it
as `UNKNOWN`).

#### Rules

- Repeated readback of the same window does not increment the success count beyond the
  deduplicated `(run_id, continuation_id)` set.
- A temporary threshold violation (e.g., 301 seconds on a single admission) remains a
  violation even after the underlying cause is resolved and the window rolls past it.
- Truncated history or missing observation periods yield `UNKNOWN`, never PASS.
- Identical statuses across different continuations are not counted as parity proof;
  each `continuation_id` is evaluated independently.
- A near-miss (queue depth = 63 / concurrency = 15) yields `Accepted` with no soak
  impact. At the exact boundary (64 / 16), the outcome is `Saturated`. Above/below
  are deterministic and bounded.
- A `Replay` (same idempotency scope+key+fingerprint) is counted as a **non-additional**
  admission — it does not increment the 100-successions count, regardless of terminal
  outcome. A `replay` of a `succeeded` continuation from a prior window does not carry
  that success forward into the current 14-day window.
- A terminal outcome (`succeeded`, `no_progress`, `failed`, or `cancelled`) from a
  window where the completeness signal was `INCOMPLETE` does not count — the run is
  excluded from the 100-successions tally but added to the `UNKNOWN` count.

### 3.3. Readback for Rollback Verification (P2-04)

Rollback verification MUST check individual continuation states, not aggregates.
The `continuationMetricsSummary` (GraphQL,
`graphql-server/types/continuation.rs:238`) is a **rollup** — it reports aggregate
counts (admission_total, accepted_total, rejected_total, etc.) but does **not** show
individual continuation states. It is insufficient to prove that no continuation is
left in a non-terminal state.

Correct readback sources for rollback confirmation:
- **GraphQL `continuations(runId:)`**: returns a list of all continuation rows for the
  run, including their individual `status` fields. Check for any row with
  `status NOT IN ('succeeded','no_progress','failed','cancelled')`.
- **GraphQL `continuationStatus(agentExecutionId:)`**: returns a single continuation
  status for a specific agent execution. Use this to verify affected continuation IDs.
- **MCP `agents.continuation_status(agentExecutionId:)`**: returns the status of a
  continuation row for a specific agent execution.
- **MCP `agents.continuation_candidates(runId:)`**: returns `ContinuationCandidate`
  rows (`agent_work_continuations.rs:511`) where `eligible = (has_active_continuation == 0)`.
  This is an **eligibility** flag per `agent_execution_id`, **not** a registry of active
  continuations: `eligible=true` (or an empty candidate list) does **not** prove the run is
  drained, because the candidate set is filtered to `code_writer` stage-owned executions
  and only reports whether *each* has an active continuation. Rollback drain is proven
  **only** by the full set of affected `agent_work_continuations` records (§3.3
  non-terminal status set), never by the candidate list. An empty candidate list with an
  unfinished continuation in another execution does not permit rollback `PASS`.
- **MCP `agents.continuation_status` `active` field**: if `history.items` is non-empty
  and `history.items[n]`'s `status` is non-terminal, that is evidence of an active continuation.
  If `active` is non-null and non-terminal, that is also evidence of an active continuation.

**Complete non-terminal status set**: per `domain::continuation::ContinuationStatus`,
the non-terminal statuses that must be checked are: `accepted`, `queued`, `starting`,
`running`, `preflight_passed`, `prompt_sent`, `observing`, `worktree_observed`,
`needs_continuation_reconciliation`, `finalizing`, `cancelling`. Per the
`ContinuationStatus.is_terminal()` method, only `succeeded`, `no_progress`,
`failed`, `cancelled` are terminal.

A rollback is successful **only if** all of the above show that every affected
continuation is in a terminal state (`succeeded`, `no_progress`, `failed`, or
`cancelled`). A single continuation left in `queued`, `prompt_sent`, `preflight_passed`,
`needs_continuation_reconciliation`, or any other non-terminal state after the
rollback — regardless of what the aggregate `continuationMetricsSummary` shows —
excludes the rollback from being considered successful.

### 3.4. Soak Closeout — Decision Matrix (P1-01, P2-01, P2-02, P2-03)

| 14-day hold status | 100 successes | 30 runs | Parity | Closeout |
|---|---|---|---|---|
| No trips (hold never tripped) | ≥100 | ≥30 | Stable (0 violations) | **PASS** |
| Tripped then cleared ≥14 days ago | ≥100 | ≥30 | Stable | **PASS** (event traceable) |
| Tripped within 14 days | N/A | N/A | N/A | **FAIL** |
| 14-day window `UNKNOWN` (incomplete) | N/A | N/A | N/A | **UNKNOWN** (not PASS) |

A soak marked `UNKNOWN` does not constitute a failure — it prevents a `PASS` verdict
until the evidence gap is resolved. The operator must supply corroborating evidence
(e.g., external logs, manual audit) before re-evaluation.

## 4. Rollback

If any hold condition trips during expansion, pause expansion, keep continuation
contract evidence intact, and return the affected surface to the narrowest safe
enabled phase. Rollback follows the procedure in §3.1 and requires per-continuation
state verification through `continuations(runId:)` (GraphQL) and
`agents.continuation_status` / `agents.continuation_candidates` (MCP) that no
continuation is left in a non-terminal state inconsistent with the rollback target
phase. A single continuation in `queued`, `prompt_sent`, `preflight_passed`,
`needs_continuation_reconciliation`, `cancelling`, or any other non-terminal state
after rollback excludes success regardless of summary aggregates; incomplete cleanup
does not count as a successful rollback.
