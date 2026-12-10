-- P113 enrollment is opt-in. Closing admission never rewrites frozen runs.
CREATE TABLE review_context_admission (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    revision INTEGER NOT NULL CHECK (revision>=0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0,1)),
    reason TEXT NOT NULL,
    latest_shadow_id TEXT,
    proof_json TEXT
);
INSERT INTO review_context_admission VALUES (1,0,0,'shadow_validation_required',NULL,NULL);

CREATE TABLE review_context_shadow_results (
    shadow_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    review_pass_id TEXT NOT NULL,
    request_sha256 TEXT NOT NULL CHECK (length(request_sha256)=64),
    result_json TEXT NOT NULL,
    UNIQUE (run_id,review_pass_id)
) WITHOUT ROWID;
