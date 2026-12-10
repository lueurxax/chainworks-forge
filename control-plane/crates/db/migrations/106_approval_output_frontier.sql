-- The proposal can stay unchanged across several approvals. Pin its producing
-- version for the presentation and the observed run frontier for publishing
-- the next approved_proposal. Both are captured by the same approval INSERT.
ALTER TABLE workflow_approval_versions ADD COLUMN observed_generation INTEGER
    CHECK (observed_generation IS NULL OR observed_generation >= generation);

DROP TRIGGER pin_workflow_approval_version;
CREATE TRIGGER pin_workflow_approval_version AFTER INSERT ON approvals BEGIN
    INSERT INTO workflow_approval_versions(approval_id, run_id, generation, observed_generation)
    SELECT NEW.id, NEW.run_id, v.generation,
           (SELECT MAX(g.generation) FROM workflow_output_generations g WHERE g.run_id=NEW.run_id)
    FROM workflow_output_versions v
    WHERE v.run_id=NEW.run_id AND v.name='proposal_current'
    ORDER BY v.generation DESC LIMIT 1;
END;
