-- P113: source access is independent of permission to inspect a run.
CREATE TABLE review_source_access_policies (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    version INTEGER NOT NULL CHECK (version >= 1),
    rules_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Admission is the serialized release boundary. Revocations committed before
-- this row is written must be observed; already admitted bytes remain audited.
CREATE TABLE review_source_release_admissions (
    admission_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    recipient_json TEXT NOT NULL,
    policy_version INTEGER NOT NULL,
    sources_json TEXT NOT NULL,
    admitted_at TEXT NOT NULL
);
CREATE INDEX review_source_release_by_run
    ON review_source_release_admissions(run_id, admitted_at);
