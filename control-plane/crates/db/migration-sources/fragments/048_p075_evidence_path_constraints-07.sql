
CREATE INDEX IF NOT EXISTS idx_evidence_spool_refs_run_created
  ON evidence_spool_refs(run_id, created_at);

CREATE INDEX IF NOT EXISTS idx_evidence_spool_refs_stage_execution
  ON evidence_spool_refs(stage_execution_id);

CREATE INDEX IF NOT EXISTS idx_evidence_spool_refs_agent_execution
  ON evidence_spool_refs(agent_execution_id);

CREATE INDEX IF NOT EXISTS idx_evidence_spool_refs_kind
  ON evidence_spool_refs(kind);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_evidence_spool_refs_run_relative_path
  ON evidence_spool_refs(run_id, relative_path);
