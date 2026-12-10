-- Server-side API arrival is immutable across private submission redelivery.
ALTER TABLE workflow_output_submissions ADD COLUMN received_at_ms INTEGER NOT NULL DEFAULT 0;

-- SQLite remains the acceptance authority. No original review text belongs in
-- this journal: manifests contain only typed, scoped content references.
CREATE TABLE review_storage_identity (singleton INTEGER PRIMARY KEY CHECK(singleton=1), database_id TEXT NOT NULL UNIQUE);
INSERT INTO review_storage_identity VALUES (1,lower(hex(randomblob(16))));
CREATE TABLE review_storage_routes (
    run_id TEXT PRIMARY KEY REFERENCES runs(id),
    backend TEXT NOT NULL CHECK(backend IN ('sqlite_indexed_v1','postgresql_v1')),
    epoch INTEGER NOT NULL CHECK(epoch>=1),
    state TEXT NOT NULL CHECK(state IN ('active','freezing','held'))
) WITHOUT ROWID;
INSERT INTO review_storage_routes SELECT id,'sqlite_indexed_v1',1,'active' FROM runs;
CREATE TRIGGER review_storage_route_on_run AFTER INSERT ON runs BEGIN
    INSERT INTO review_storage_routes VALUES (NEW.id,'sqlite_indexed_v1',1,'active');
END;
CREATE TABLE review_storage_candidates (
    candidate_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id),
    route_epoch INTEGER NOT NULL,
    expected_generation INTEGER NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
    manifest_hash TEXT NOT NULL CHECK(length(manifest_hash)=64),
    lease_until_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('reserved','prepared','accepted','discarded')),
    manifest_json TEXT NOT NULL,
    UNIQUE(run_id,idempotency_key)
) WITHOUT ROWID;
CREATE TABLE review_storage_acceptances (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id),
    manifest_hash TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    route_epoch INTEGER NOT NULL,
    accepted_at_ms INTEGER NOT NULL,
    UNIQUE(run_id,generation), UNIQUE(candidate_id),
    FOREIGN KEY(run_id,generation) REFERENCES workflow_output_generations(run_id,generation)
);
CREATE TABLE review_storage_locations (
    run_id TEXT NOT NULL,
    name TEXT NOT NULL,
    generation INTEGER NOT NULL,
    candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id),
    access_scope_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),
    mime_type TEXT NOT NULL,
    PRIMARY KEY(run_id,name,generation),
    FOREIGN KEY(run_id,name,generation) REFERENCES workflow_output_versions(run_id,name,generation)
) WITHOUT ROWID;

-- Compact fragment provenance. Original decision text belongs to the selected
-- history backend; an arbitrary local proposal output is never moved wholesale.
CREATE TABLE review_storage_decisions (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    fragment_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id),
    selector TEXT NOT NULL,
    source_sha256 TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    mime_type TEXT NOT NULL,
    PRIMARY KEY(run_id,name,generation,decision_id),
    FOREIGN KEY(run_id,name,generation) REFERENCES workflow_output_versions(run_id,name,generation)
) WITHOUT ROWID;
