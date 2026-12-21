-- A private upload is not a publication. The version FK is filled only inside
-- the same transaction that accepts the complete workflow output bundle.
CREATE TABLE workflow_output_proofs (
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    base_generation INTEGER NOT NULL CHECK (base_generation >= 0),
    name TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    byte_length INTEGER NOT NULL CHECK (byte_length BETWEEN 1 AND 268435456),
    created_at TEXT NOT NULL,
    accepted_generation INTEGER CHECK (accepted_generation > base_generation),
    PRIMARY KEY (run_id, stage_execution_id, agent_execution_id, base_generation, name),
    UNIQUE (run_id, accepted_generation, name),
    FOREIGN KEY (run_id, name, accepted_generation)
        REFERENCES workflow_output_versions(run_id, name, generation)
) WITHOUT ROWID;
CREATE INDEX workflow_proof_stage ON workflow_output_proofs(stage_execution_id);
CREATE INDEX workflow_proof_agent ON workflow_output_proofs(agent_execution_id);
