-- A trusted system producer elects its random approval identity before durable
-- output preparation. This private intent is not a visible approval or accepted
-- generation; publication and approval insertion still share one transaction.
CREATE TABLE workflow_output_approval_link_intents (
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    operation TEXT NOT NULL CHECK(operation='quality_gate_boundary_link_v1'),
    idempotency_key TEXT NOT NULL,
    basis_sha256 TEXT NOT NULL CHECK(length(basis_sha256)=64),
    basis_json TEXT NOT NULL,
    expected_generation INTEGER NOT NULL CHECK(expected_generation>=0),
    approval_id TEXT NOT NULL UNIQUE,
    requested_at TEXT NOT NULL,
    PRIMARY KEY(run_id,stage_execution_id,operation),
    UNIQUE(run_id,idempotency_key)
) WITHOUT ROWID;
