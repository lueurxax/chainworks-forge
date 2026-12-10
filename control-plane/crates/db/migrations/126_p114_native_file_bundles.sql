-- Prepared directories can exist without a row, but only a row in the
-- acceptance transaction authorizes visibility or startup pointer repair.
CREATE TABLE p114_native_file_bundles (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    export_root TEXT NOT NULL,
    manifest_sha256 TEXT NOT NULL CHECK(length(manifest_sha256) = 64),
    manifest_json TEXT NOT NULL CHECK(json_valid(manifest_json)),
    published_at TEXT,
    PRIMARY KEY (run_id, generation),
    FOREIGN KEY (run_id, generation) REFERENCES workflow_output_generations(run_id, generation)
) WITHOUT ROWID;
