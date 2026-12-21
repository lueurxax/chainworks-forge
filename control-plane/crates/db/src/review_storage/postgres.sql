CREATE TABLE IF NOT EXISTS review_storage_candidates (
    candidate_id  TEXT PRIMARY KEY,
    run_id        TEXT NOT NULL,
    request_hash  TEXT NOT NULL,
    manifest_hash TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    created_at    BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS review_storage_outputs (
    candidate_id    TEXT NOT NULL REFERENCES review_storage_candidates (candidate_id),
    name            TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256          TEXT NOT NULL,
    size_bytes      BIGINT NOT NULL,
    mime_type       TEXT NOT NULL,
    body            BYTEA NOT NULL,
    PRIMARY KEY (candidate_id, name)
);
CREATE TABLE IF NOT EXISTS review_storage_decisions (
    candidate_id    TEXT NOT NULL REFERENCES review_storage_candidates (candidate_id),
    fragment_id     TEXT NOT NULL,
    output_name     TEXT NOT NULL,
    decision_id     TEXT NOT NULL,
    selector        TEXT NOT NULL,
    source_sha256   TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256          TEXT NOT NULL,
    size_bytes      BIGINT NOT NULL,
    mime_type       TEXT NOT NULL,
    body            BYTEA NOT NULL,
    PRIMARY KEY (candidate_id, fragment_id)
);
