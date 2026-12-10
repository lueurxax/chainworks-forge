-- The inbox and later handoff address the generation visible when this
-- particular approval was requested, including after a retry or restore.
CREATE TABLE workflow_approval_versions (
    approval_id TEXT PRIMARY KEY REFERENCES approvals(id),
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    FOREIGN KEY(run_id, generation) REFERENCES workflow_output_generations(run_id, generation)
) WITHOUT ROWID;

CREATE TRIGGER pin_workflow_approval_version AFTER INSERT ON approvals BEGIN
    INSERT INTO workflow_approval_versions(approval_id, run_id, generation)
    SELECT NEW.id, NEW.run_id, generation FROM workflow_output_versions
    WHERE run_id = NEW.run_id AND name = 'proposal_current'
    ORDER BY generation DESC LIMIT 1;
END;
