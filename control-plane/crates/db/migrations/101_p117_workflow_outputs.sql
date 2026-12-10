-- A generation is one accepted, immutable publication within a run. Readers pin
-- its number across a sequence of reads, including reads of unchanged outputs.
CREATE TABLE workflow_output_generations (
    run_id TEXT NOT NULL REFERENCES runs(id),
    generation INTEGER NOT NULL CHECK (generation > 0),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT REFERENCES agent_executions(id),
    base_generation INTEGER NOT NULL CHECK (base_generation >= 0 AND base_generation < generation),
    inputs_json TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
    created_at TEXT NOT NULL,
    PRIMARY KEY (run_id, generation),
    UNIQUE (run_id, idempotency_key)
) WITHOUT ROWID;

-- A NULL inline body refers to a daemon-owned object next to this database.
-- Object names are derived solely from the digest. The public API never
-- accepts a filesystem path or looks up content by an unscoped digest.
CREATE TABLE workflow_output_objects (
    sha256 TEXT PRIMARY KEY CHECK (length(sha256) = 64),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    inline_body BLOB CHECK (inline_body IS NULL OR length(inline_body) = size_bytes)
) WITHOUT ROWID;

CREATE TABLE workflow_output_versions (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    sha256 TEXT NOT NULL REFERENCES workflow_output_objects(sha256),
    PRIMARY KEY (run_id, name, generation),
    FOREIGN KEY (run_id, generation) REFERENCES workflow_output_generations(run_id, generation)
) WITHOUT ROWID;

-- Only the engine may promote a private submission. One execution binds to one
-- immutable submission so a late writer cannot replace bytes under validation.
CREATE TABLE workflow_output_submissions (
    run_id TEXT NOT NULL REFERENCES runs(id),
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    task_name TEXT NOT NULL,
    expected_generation INTEGER NOT NULL CHECK (expected_generation >= 0),
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
    output_hashes_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (run_id, agent_execution_id),
    UNIQUE (run_id, idempotency_key)
) WITHOUT ROWID;
