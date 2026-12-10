-- Preserve grants and dispatch fences while allowing a second grant for the
-- same defect on the same revision and execution.
CREATE TEMP TABLE p114_saved_dispatches AS SELECT * FROM workflow_proposal_draft_dispatches;
DROP TABLE workflow_proposal_draft_dispatches;

CREATE TABLE workflow_proposal_draft_grants_v2 (
    grant_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    root_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_heads(root_revision_id),
    parent_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    current_agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    defect_id TEXT NOT NULL,
    output_name TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
    grant_json TEXT NOT NULL CHECK(json_valid(grant_json)),
    used_by_revision_id TEXT REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    created_at TEXT NOT NULL
);
INSERT INTO workflow_proposal_draft_grants_v2 SELECT * FROM workflow_proposal_draft_grants;
DROP TABLE workflow_proposal_draft_grants;
ALTER TABLE workflow_proposal_draft_grants_v2 RENAME TO workflow_proposal_draft_grants;
CREATE INDEX workflow_proposal_draft_grant_lookup ON workflow_proposal_draft_grants
    (run_id,parent_revision_id,current_agent_execution_id,defect_id,output_name,created_at);

CREATE TABLE workflow_proposal_draft_dispatches (
    grant_id TEXT PRIMARY KEY REFERENCES workflow_proposal_draft_grants(grant_id),
    run_id TEXT NOT NULL REFERENCES runs(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    sent_at TEXT NOT NULL,
    result_json TEXT CHECK(result_json IS NULL OR json_valid(result_json)),
    reconciled_at TEXT,
    reconciliation_outcome TEXT CHECK(reconciliation_outcome IS NULL OR reconciliation_outcome IN ('applied','rejected','failed'))
);
INSERT INTO workflow_proposal_draft_dispatches SELECT * FROM p114_saved_dispatches;
DROP TABLE p114_saved_dispatches;

-- A reserved grant is the first attempt for that grant. Additional valid
-- operator submissions against an unused grant reserve a new attempt.
CREATE TABLE workflow_proposal_draft_attempts (
    run_id TEXT NOT NULL REFERENCES runs(id),
    root_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_heads(root_revision_id),
    defect_id TEXT NOT NULL,
    defect_attempt INTEGER NOT NULL CHECK(defect_attempt>=1),
    grant_id TEXT NOT NULL REFERENCES workflow_proposal_draft_grants(grant_id),
    outcome TEXT NOT NULL CHECK(outcome IN ('reserved','applied','rejected','failed')),
    rejected_key TEXT,
    rejected_hash TEXT CHECK(rejected_hash IS NULL OR length(rejected_hash)=64),
    rejection_code TEXT CHECK(rejection_code IS NULL OR rejection_code IN ('scope','invalid')),
    PRIMARY KEY(root_revision_id,defect_id,defect_attempt),
    UNIQUE(run_id,rejected_key),
    CHECK((rejected_key IS NULL AND rejected_hash IS NULL AND rejection_code IS NULL)
          OR (outcome='rejected' AND rejected_key IS NOT NULL AND rejected_hash IS NOT NULL
              AND rejection_code IS NOT NULL))
) WITHOUT ROWID;
CREATE INDEX workflow_proposal_draft_attempt_grant ON workflow_proposal_draft_attempts(grant_id,defect_attempt);

WITH legacy AS (
    SELECT g.*,
           CASE WHEN substr(g.defect_id,-10) IN ('-attempt-0','-attempt-1')
                THEN substr(g.defect_id,1,length(g.defect_id)-10)
                ELSE g.defect_id END AS stable_defect,
           CASE WHEN g.used_by_revision_id IS NOT NULL THEN 'applied'
                ELSE COALESCE(d.reconciliation_outcome,'reserved') END AS outcome
    FROM workflow_proposal_draft_grants g
    LEFT JOIN workflow_proposal_draft_dispatches d ON d.grant_id=g.grant_id
)
INSERT INTO workflow_proposal_draft_attempts
    (run_id,root_revision_id,defect_id,defect_attempt,grant_id,outcome)
SELECT run_id,root_revision_id,stable_defect,
       row_number() OVER (PARTITION BY root_revision_id,stable_defect ORDER BY created_at,grant_id),
       grant_id,outcome
FROM legacy;

-- An ordinary stage retry keeps the original private root and attempt ledger.
-- The current active claim is checked whenever this association is consumed.
CREATE TABLE workflow_proposal_draft_successors (
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    source_work_item_id TEXT NOT NULL REFERENCES work_items(id),
    root_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_heads(root_revision_id),
    PRIMARY KEY(run_id,agent_execution_id)
) WITHOUT ROWID;
CREATE INDEX workflow_proposal_draft_successor_stage ON workflow_proposal_draft_successors(stage_execution_id);
