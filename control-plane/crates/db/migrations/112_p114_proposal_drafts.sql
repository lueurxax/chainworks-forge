-- Private immutable revisions share the P117 content-addressed durable object store.
-- No row in this history changes the accepted workflow output generation.
-- Submission authority is frozen while its original claim is active. Reusing
-- a work item on restart must not overwrite the source task's read manifest.
CREATE TABLE workflow_output_submission_origins (
    run_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    source_work_item_id TEXT NOT NULL REFERENCES work_items(id),
    task_payload_json TEXT NOT NULL CHECK(json_valid(task_payload_json)),
    PRIMARY KEY(run_id,agent_execution_id),
    FOREIGN KEY(run_id,agent_execution_id) REFERENCES workflow_output_submissions(run_id,agent_execution_id)
) WITHOUT ROWID;

-- Installed before copying a staged response to a recovered execution. Every
-- recovery points directly at the original submission, never at another copy.
CREATE TABLE workflow_output_recovery_sources (
    run_id TEXT NOT NULL REFERENCES runs(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    source_work_item_id TEXT NOT NULL REFERENCES work_items(id),
    source_agent_execution_id TEXT NOT NULL,
    expected_generation INTEGER NOT NULL CHECK(expected_generation>=0),
    PRIMARY KEY(run_id,agent_execution_id),
    FOREIGN KEY(run_id,source_agent_execution_id) REFERENCES workflow_output_submissions(run_id,agent_execution_id)
) WITHOUT ROWID;

CREATE TABLE workflow_proposal_draft_dispatches (
    grant_id TEXT PRIMARY KEY REFERENCES workflow_proposal_draft_grants(grant_id),
    run_id TEXT NOT NULL REFERENCES runs(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    sent_at TEXT NOT NULL,
    result_json TEXT CHECK(result_json IS NULL OR json_valid(result_json)),
    reconciled_at TEXT,
    reconciliation_outcome TEXT CHECK(reconciliation_outcome IS NULL OR reconciliation_outcome IN ('applied','rejected','failed'))
);

CREATE TABLE workflow_proposal_draft_revisions (
    draft_revision_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    root_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    parent_revision_id TEXT REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    source_agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    basis_hash TEXT NOT NULL CHECK(length(basis_hash)=64),
    basis_json TEXT NOT NULL CHECK(json_valid(basis_json)),
    input_versions_json TEXT NOT NULL CHECK(json_valid(input_versions_json)),
    output_hashes_json TEXT NOT NULL CHECK(json_valid(output_hashes_json)),
    settling_stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    settling_agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    created_at TEXT NOT NULL
);
CREATE UNIQUE INDEX workflow_proposal_draft_root_source ON workflow_proposal_draft_revisions(run_id,source_agent_execution_id) WHERE parent_revision_id IS NULL;
CREATE INDEX workflow_proposal_draft_lineage ON workflow_proposal_draft_revisions(run_id,root_revision_id);
CREATE TABLE workflow_proposal_draft_heads (
    root_revision_id TEXT PRIMARY KEY REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    run_id TEXT NOT NULL REFERENCES runs(id),
    tip_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    budget_limit INTEGER CHECK(budget_limit IS NULL OR budget_limit>=0),
    grants_issued INTEGER NOT NULL DEFAULT 0 CHECK(grants_issued>=0)
) WITHOUT ROWID;
CREATE TABLE workflow_proposal_draft_grants (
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
    created_at TEXT NOT NULL,
    UNIQUE(run_id,parent_revision_id,current_agent_execution_id,defect_id,output_name)
);
CREATE TABLE workflow_proposal_draft_receipts (
    run_id TEXT NOT NULL REFERENCES runs(id),
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
    draft_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    receipt_json TEXT NOT NULL CHECK(json_valid(receipt_json)),
    created_at TEXT NOT NULL,
    PRIMARY KEY(run_id,idempotency_key)
) WITHOUT ROWID;
CREATE TABLE workflow_proposal_draft_checks (
    draft_revision_id TEXT NOT NULL REFERENCES workflow_proposal_draft_revisions(draft_revision_id),
    run_id TEXT NOT NULL REFERENCES runs(id),
    settling_stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    settling_agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    checks_hash TEXT NOT NULL CHECK(length(checks_hash)=64),
    checks_json TEXT NOT NULL CHECK(json_valid(checks_json)),
    created_at TEXT NOT NULL,
    PRIMARY KEY(draft_revision_id,settling_agent_execution_id,checks_hash)
) WITHOUT ROWID;
