-- Preserve the original invocation and its publishing grant across restart.
-- An ambiguous native push has one operator recovery path, never an ACP retry.
CREATE VIEW workflow_git_push_holds AS
SELECT run_id, agent_execution_id FROM side_effects
WHERE effect_kind='git_push' AND idempotency_key LIKE 'forge-release-v1:%'
  AND external_write_attempted=1 AND status NOT IN ('settled','reconciled');
