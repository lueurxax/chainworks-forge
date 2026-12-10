-- P113: accepted input names alone cannot distinguish an output dependency
-- from an inline initial value or a declared first-review observation.
CREATE TABLE workflow_output_input_provenance (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('workflow_output','inline_idea','absent_first_review','missing_required')),
    source_generation INTEGER,
    source_sha256 TEXT,
    basis_json TEXT NOT NULL,
    PRIMARY KEY (run_id,generation,name),
    FOREIGN KEY (run_id,generation) REFERENCES workflow_output_generations(run_id,generation),
    CHECK (source_generation IS NULL OR (source_generation > 0 AND source_generation < generation)),
    CHECK (source_sha256 IS NULL OR length(source_sha256)=64),
    CHECK (kind<>'workflow_output' OR (source_generation IS NOT NULL AND source_sha256 IS NOT NULL))
) WITHOUT ROWID;

CREATE TRIGGER workflow_input_provenance_no_update BEFORE UPDATE ON workflow_output_input_provenance
BEGIN SELECT RAISE(ABORT,'accepted input provenance is immutable'); END;
CREATE TRIGGER workflow_input_provenance_no_delete BEFORE DELETE ON workflow_output_input_provenance
BEGIN SELECT RAISE(ABORT,'accepted input provenance is immutable'); END;
