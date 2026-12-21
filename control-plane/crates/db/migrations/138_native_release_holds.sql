-- Preserve the invoking grant for operator verification after an ambiguous native upload.
CREATE VIEW workflow_native_release_holds AS
SELECT run_id, agent_execution_id FROM workflow_git_push_holds
UNION ALL
SELECT run_id, agent_execution_id FROM side_effects
WHERE effect_kind='connect_upload' AND idempotency_key LIKE 'forge-release-v1:%'
  AND external_write_attempted=1 AND status NOT IN ('settled','reconciled');

-- The frozen template may contain source-protected review material. Keep it
-- outside operator-visible effect intents until publication authorizes it.
ALTER TABLE native_release_effect_basis ADD COLUMN delivery_template_json TEXT;
