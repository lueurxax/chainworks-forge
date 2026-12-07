-- P086: Add 'cancelling' to the resurrection_phase CHECK constraint.
--
-- SQLite cannot ALTER an existing CHECK constraint, so we use the standard
-- SQLite table-rename pattern: create a replacement table with the widened
-- constraint, copy all rows, drop the original, and rename. All indexes from
-- migrations 065 and 079 are recreated verbatim.
--
-- The migration pool sets foreign_keys=false (migrate.rs:327), so FK references
-- from agent_external_side_effect_ledger and supervised_workers_continuation do
-- not block the DROP TABLE. sqlx wraps this migration in its own transaction.

CREATE TABLE agent_work_continuations_new (
-- @include fragments/083_p086_deadline_invariant-02.sql

  -- P086 resurrection substate: widened from migration 079 to include 'cancelling'.
-- @include fragments/083_p086_deadline_invariant-06.sql
  resurrection_deadline_at        TEXT
                                    CHECK (
                                      resurrection_deadline_at IS NULL
                                      OR mode = 'provider_session_resurrection'
                                    ),
-- @include fragments/083_p086_deadline_invariant-05.sql
  -- Added by migration 080.
  timeout_settled_at              TEXT NULL
                                    CHECK (
                                      timeout_settled_at IS NULL
                                      OR mode = 'provider_session_resurrection'
                                    )
);

INSERT INTO agent_work_continuations_new
SELECT
  id, run_id, stage_execution_id, agent_execution_id, command_journal_id,
  session_generation_id, provider_session_id, mode, trigger_kind, status,
  failure_reason, reconciliation_status, idempotency_scope, idempotency_key,
  request_fingerprint_sha256, canonical_request_artifact_id, attach_receipt_artifact_id,
  evidence_bundle_artifact_id, worktree_readback_artifact_id, continuation_report_artifact_id,
  response_fingerprint_sha256, response_artifact_id, result_or_no_progress_artifact_id,
  conflict_count, lead_decision_artifact_id, lead_decision_artifact_sha256,
  continuation_instruction_sha256, budget_json, metadata_json, created_at, updated_at,
  resurrection_phase, resurrection_deadline_at, resurrection_last_heartbeat_at,
  resurrection_timeout_class, timeout_settled_at
FROM agent_work_continuations;

DROP TABLE agent_work_continuations;
ALTER TABLE agent_work_continuations_new RENAME TO agent_work_continuations;

-- Recreate indexes from migration 065.
-- @include fragments/083_p086_deadline_invariant-04.sql

CREATE INDEX IF NOT EXISTS idx_awc_idempotency
  ON agent_work_continuations(idempotency_scope, idempotency_key, status);

-- Recreate indexes from migration 079.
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
