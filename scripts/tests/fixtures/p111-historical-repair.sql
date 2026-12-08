-- Disposable P111 UI fixture for a freshly migrated MODE=test database.
-- The completed run ID, repair ID, execution ID, raw family strings and
-- skipped status match installed-host/historical-api-readback.json.
-- Titles, paths, timestamps, stage and unrelated run are sanitized fixtures.
.bail on
PRAGMA foreign_keys = ON;
BEGIN;
INSERT INTO ideas (id, title, body, status, created_at) VALUES
  ('b6900000-0000-4000-8000-000000000001', 'Historical Gemini repair', 'Sanitized historical output repair', 'draft', '2026-11-25T10:00:00Z'),
  ('b6900000-0000-4000-8000-000000000002', 'Unrelated completed run', 'Independent history remains accessible', 'draft', '2026-11-25T09:00:00Z');
INSERT INTO runs (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at, completed_at) VALUES
  ('2c74aef7-739c-4ac6-baa0-f67ca36cc7ef', 'b6900000-0000-4000-8000-000000000001', 'completed', 'historical-repair', 'Historical workflow', '/tmp/p111-ui-fixture', '/tmp/p111-ui-fixture/artifacts', '2026-11-25T10:01:00Z', '2026-11-25T10:05:00Z'),
  ('b6900000-0000-4000-8000-000000000003', 'b6900000-0000-4000-8000-000000000002', 'completed', 'unrelated-workflow', 'Unrelated workflow', '/tmp/p111-ui-fixture', '/tmp/p111-ui-fixture/artifacts', '2026-11-25T09:01:00Z', '2026-11-25T09:05:00Z');
INSERT INTO stage_executions (id, run_id, stage_id, label, status, started_at, completed_at, provider) VALUES
  ('b6900000-0000-4000-8000-000000000004', '2c74aef7-739c-4ac6-baa0-f67ca36cc7ef', 'review', 'Historical review', 'completed', '2026-11-25T10:01:00Z', '2026-11-25T10:05:00Z', 'gemini');
INSERT INTO agent_executions (id, stage_execution_id, owner_kind, owner_id, agent_id, provider, provider_family, status, started_at, completed_at) VALUES
  ('0e6b9091-dd6c-425e-ad4e-4516677f3829', 'b6900000-0000-4000-8000-000000000004', 'stage_execution', 'b6900000-0000-4000-8000-000000000004', 'reviewer', 'gemini', 'gemini', 'completed', '2026-11-25T10:01:00Z', '2026-11-25T10:05:00Z');
INSERT INTO output_contract_repair_events (
  repair_attempt_id, run_id, stage_execution_id, agent_execution_id, session_generation_id,
  role, provider_family, adapter_family, required_output_mode, initial_failure_class,
  status, presentation_category, recorded_at, created_at, updated_at
) VALUES (
  'c310edf9-c616-4431-a1f9-3b02a6fcb5b2', '2c74aef7-739c-4ac6-baa0-f67ca36cc7ef', 'b6900000-0000-4000-8000-000000000004',
  '0e6b9091-dd6c-425e-ad4e-4516677f3829', 'b6900000-0000-4000-8000-000000000005',
  'reviewer', 'gemini', 'gemini', 'strict_structured', 'missing_required_outputs', 'skipped', 'skipped',
  '2026-11-25T10:05:00Z', '2026-11-25T10:05:00Z', '2026-11-25T10:05:00Z'
);
COMMIT;
