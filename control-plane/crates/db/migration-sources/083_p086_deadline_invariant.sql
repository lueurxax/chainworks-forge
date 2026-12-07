-- P086: Tighten resurrection_deadline_at invariants.
--
-- Migration 079/081 only require resurrection_deadline_at to be NULL or belong to
-- a provider_session_resurrection row. This migration adds two additional constraints:
--   1. Active (non-terminal) resurrection rows MUST have a non-null deadline.
--   2. Terminal resurrection phases (completed, failed_closed) MUST have a null deadline.
--
-- SQLite cannot ALTER an existing CHECK constraint. We use the standard table-rename
-- pattern: create a replacement table with the widened constraints, copy rows, drop
-- original, and rename. All indexes are recreated verbatim from migration 081.
--
-- Foreign-key enforcement is disabled by the migrate.rs pool (foreign_keys=false).

CREATE TABLE agent_work_continuations_new2 (
-- @include fragments/083_p086_deadline_invariant-02.sql

-- @include fragments/083_p086_deadline_invariant-06.sql

  -- Tightened deadline invariant:
  --   1. Only provider_session_resurrection rows may have a non-null deadline (unchanged).
  --   2. Terminal phases (completed, failed_closed) MUST have a null deadline.
  --   3. Non-terminal resurrection rows MUST have a non-null deadline (active progress tracked).
  resurrection_deadline_at        TEXT
                                    CHECK (
                                      resurrection_deadline_at IS NULL
                                      OR (
                                        mode = 'provider_session_resurrection'
                                        AND resurrection_phase IS NOT NULL
                                        AND resurrection_phase NOT IN ('completed', 'failed_closed')
                                      )
                                    )
                                    CHECK (
                                      mode != 'provider_session_resurrection'
                                      OR resurrection_phase IS NULL
                                      OR resurrection_phase IN ('completed', 'failed_closed')
                                      OR resurrection_deadline_at IS NOT NULL
                                    ),

-- @include fragments/083_p086_deadline_invariant-05.sql
  timeout_settled_at              TEXT NULL
                                    CHECK (
                                      timeout_settled_at IS NULL
                                      OR mode = 'provider_session_resurrection'
                                    )
);

-- Copy all existing rows, nullifying deadline for terminal phases (satisfy new constraint).
INSERT INTO agent_work_continuations_new2
SELECT
  id, run_id, stage_execution_id, agent_execution_id, command_journal_id,
  session_generation_id, provider_session_id, mode, trigger_kind, status,
  failure_reason, reconciliation_status, idempotency_scope, idempotency_key,
  request_fingerprint_sha256, canonical_request_artifact_id, attach_receipt_artifact_id,
  evidence_bundle_artifact_id, worktree_readback_artifact_id, continuation_report_artifact_id,
  response_fingerprint_sha256, response_artifact_id, result_or_no_progress_artifact_id,
  conflict_count, lead_decision_artifact_id, lead_decision_artifact_sha256,
  continuation_instruction_sha256, budget_json, metadata_json, created_at, updated_at,
  resurrection_phase,
  -- Enforce: terminal phases must have null deadline; admitted phase may have null deadline.
  CASE
    WHEN resurrection_phase IN ('completed', 'failed_closed') THEN NULL
    ELSE resurrection_deadline_at
  END,
  resurrection_last_heartbeat_at,
  resurrection_timeout_class,
  timeout_settled_at
FROM agent_work_continuations;

DROP TABLE agent_work_continuations;
ALTER TABLE agent_work_continuations_new2 RENAME TO agent_work_continuations;

-- Recreate all indexes from migrations 065, 079, and 081.
-- @include fragments/083_p086_deadline_invariant-04.sql

CREATE INDEX IF NOT EXISTS idx_awc_idempotency
  ON agent_work_continuations(idempotency_scope, idempotency_key, status);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_continuations_active_idempotency_run_scoped
  ON agent_work_continuations(run_id, idempotency_key)
  WHERE status IN (
    'accepted',
    'queued',
    'starting',
    'running',
    'preflight_passed',
    'prompt_sent',
    'observing',
    'worktree_observed',
    'needs_continuation_reconciliation',
    'finalizing',
    'cancelling'
  );

CREATE UNIQUE INDEX IF NOT EXISTS uniq_continuations_single_active_resurrection
  ON agent_work_continuations(agent_execution_id)
-- @include fragments/083_p086_deadline_invariant-01.sql

CREATE INDEX IF NOT EXISTS idx_agent_work_continuations_resurrection_deadline_active
  ON agent_work_continuations(resurrection_deadline_at)
-- @include fragments/083_p086_deadline_invariant-01.sql
