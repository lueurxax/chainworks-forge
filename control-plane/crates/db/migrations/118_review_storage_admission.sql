CREATE TABLE review_storage_admission (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    reason TEXT NOT NULL,
    proof_json TEXT,
    search_enabled INTEGER NOT NULL DEFAULT 0 CHECK (search_enabled IN (0, 1)),
    search_reason TEXT NOT NULL DEFAULT 'search_quality_proof_required',
    search_proof_json TEXT
);
INSERT INTO review_storage_admission (
    singleton, revision, enabled, reason, proof_json,
    search_enabled, search_reason, search_proof_json
) VALUES (
    1, 0, 0, 'native_proof_required', NULL,
    0, 'search_quality_proof_required', NULL
);
