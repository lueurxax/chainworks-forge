-- Admission revisions are appended by the operator. New runs freeze one
-- decision; a later disable preserves every already-started run and output.
CREATE TABLE p114_rollout_policies (
    revision INTEGER PRIMARY KEY CHECK(revision >= 0),
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
    actor TEXT NOT NULL,
    changed_at TEXT NOT NULL,
    gate_receipt TEXT,
    gate_sha256 TEXT,
    trial_receipt TEXT,
    trial_sha256 TEXT,
    CHECK (
        (enabled=0 AND gate_receipt IS NULL AND gate_sha256 IS NULL AND trial_receipt IS NULL AND trial_sha256 IS NULL)
        OR
        (enabled=1 AND gate_receipt IS NOT NULL AND trial_receipt IS NOT NULL
            AND gate_sha256 IS NOT NULL AND length(gate_sha256)=64
            AND trial_sha256 IS NOT NULL AND length(trial_sha256)=64)
    )
);
INSERT INTO p114_rollout_policies (revision, enabled, actor, changed_at)
    VALUES (0, 0, 'migration', CURRENT_TIMESTAMP);

CREATE TABLE p114_run_admissions (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    enable_revision INTEGER NOT NULL REFERENCES p114_rollout_policies(revision),
    mode TEXT NOT NULL CHECK(mode IN ('targeted_v1', 'hold')),
    status TEXT NOT NULL CHECK(status IN ('pass', 'fail', 'stale', 'tamper_detected')),
    reasons_json TEXT NOT NULL CHECK(json_valid(reasons_json)),
    workflow_sha256 TEXT NOT NULL CHECK(length(workflow_sha256)=64),
    catalog_sha256 TEXT NOT NULL CHECK(length(catalog_sha256)=64),
    CHECK ((mode='targeted_v1') = (status='pass'))
) WITHOUT ROWID;

-- An author send fence and runtime diagnostic are durable facts. The other
-- metrics project from authoritative admission, budget, recovery, and
-- publication ledgers so replay never creates a second metric event.
CREATE TABLE p114_author_calls (
    run_id TEXT NOT NULL REFERENCES p114_run_admissions(run_id),
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id),
    sent_at TEXT NOT NULL,
    PRIMARY KEY (run_id, agent_execution_id)
) WITHOUT ROWID;

CREATE TABLE p114_runtime_holds (
    run_id TEXT NOT NULL REFERENCES runs(id),
    operation_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    PRIMARY KEY (run_id, operation_id, reason)
) WITHOUT ROWID;

CREATE TABLE p114_checker_costs (
    receipt_id TEXT PRIMARY KEY,
    source_sha256 TEXT NOT NULL CHECK(length(source_sha256)=64),
    category TEXT NOT NULL CHECK(category IN ('development', 'maintenance')),
    duration_ms INTEGER NOT NULL CHECK(duration_ms > 0),
    recorded_at TEXT NOT NULL,
    actor TEXT NOT NULL
) WITHOUT ROWID;
