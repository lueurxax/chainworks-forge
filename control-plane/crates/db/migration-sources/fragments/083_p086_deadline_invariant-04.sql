CREATE INDEX IF NOT EXISTS idx_awc_agent_created_at
  ON agent_work_continuations(agent_execution_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_awc_run_status
  ON agent_work_continuations(run_id, status);

CREATE INDEX IF NOT EXISTS idx_awc_stage
  ON agent_work_continuations(stage_execution_id, status);

CREATE INDEX IF NOT EXISTS idx_awc_recon
  ON agent_work_continuations(reconciliation_status)
  WHERE reconciliation_status IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_awc_admission
  ON agent_work_continuations(status, created_at)
  WHERE status IN ('accepted', 'queued', 'starting');

CREATE INDEX IF NOT EXISTS idx_awc_recovery
  ON agent_work_continuations(status, updated_at)
  WHERE status NOT IN ('succeeded', 'no_progress', 'failed', 'cancelled');
