CREATE TABLE workflow_diagnostics (
    artifact_id TEXT PRIMARY KEY REFERENCES artifacts(id),
    sha256 TEXT NOT NULL REFERENCES workflow_output_objects(sha256)
) WITHOUT ROWID;
