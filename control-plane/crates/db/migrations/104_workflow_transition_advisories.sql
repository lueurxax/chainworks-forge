-- Transitions need two optional scalar hints. Read them without opening the
-- private objects or parsing every historical workflow output on each step.
ALTER TABLE workflow_output_versions ADD COLUMN next_stage_hint TEXT;
ALTER TABLE workflow_output_versions ADD COLUMN next_action_hint TEXT;
CREATE INDEX workflow_output_advisory_lookup
ON workflow_output_versions(run_id, name, generation)
WHERE next_stage_hint IS NOT NULL OR next_action_hint IS NOT NULL;
