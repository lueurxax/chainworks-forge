-- Versioned tasks can run after a manual grant while the run still reports
-- waiting_approval. Preserve which stage execution received the decision.
CREATE TABLE workflow_gate_approval_attempts (
    approval_id TEXT PRIMARY KEY REFERENCES approvals(id) ON DELETE CASCADE,
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id) ON DELETE CASCADE
) WITHOUT ROWID;

-- A pre-upgrade approval only names its logical stage. Recover the attempt
-- when exactly one stage lifetime contains the request. Overlapping attempts
-- or missing dates require operator reconciliation.
INSERT INTO workflow_gate_approval_attempts (approval_id, stage_execution_id)
SELECT a.id, MIN(s.id) FROM approvals a
JOIN runs r ON r.id = a.run_id AND r.current_state = a.stage_id
JOIN stage_executions s ON s.run_id = a.run_id AND s.stage_id = a.stage_id
    AND s.stage_type = 'manual_gate'
    AND julianday(s.started_at) <= julianday(a.requested_at)
    AND (s.completed_at IS NULL OR julianday(s.completed_at) >= julianday(a.requested_at))
WHERE r.status NOT IN ('completed','cancelled','failed','cancelling')
    AND a.requested_at GLOB '????-??-??*'
    AND json_extract(CASE WHEN json_valid(r.workflow_snapshot_json) THEN r.workflow_snapshot_json END,
                     '$.workflow.execution.artifact_transport') = 'versioned_api'
    AND NOT EXISTS (
        SELECT 1 FROM stage_executions n
        WHERE n.run_id = a.run_id AND n.stage_id = a.stage_id AND n.stage_type = 'manual_gate'
            AND (n.started_at NOT GLOB '????-??-??*' OR julianday(n.started_at) IS NULL
                 OR (n.completed_at IS NOT NULL AND
                     (n.completed_at NOT GLOB '????-??-??*' OR julianday(n.completed_at) IS NULL
                      OR julianday(n.completed_at) < julianday(n.started_at))))
    )
GROUP BY a.id HAVING count(*) = 1;

CREATE TRIGGER bind_workflow_gate_approval_attempt AFTER INSERT ON approvals BEGIN
    INSERT INTO workflow_gate_approval_attempts (approval_id, stage_execution_id)
    SELECT NEW.id, s.id FROM runs r JOIN stage_executions s ON s.run_id = r.id
    WHERE r.id = NEW.run_id AND r.current_state = NEW.stage_id AND s.stage_id = NEW.stage_id
        AND s.stage_type = 'manual_gate' AND s.status = 'waiting_approval'
        AND s.rowid = (SELECT MAX(n.rowid) FROM stage_executions n
                       WHERE n.run_id = r.id AND n.stage_id = s.stage_id)
        AND json_extract(CASE WHEN json_valid(r.workflow_snapshot_json) THEN r.workflow_snapshot_json END,
                         '$.workflow.execution.artifact_transport') = 'versioned_api';
END;
