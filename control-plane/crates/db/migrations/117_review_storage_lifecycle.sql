-- Lifecycle metadata only: search text lives in PostgreSQL or a separate index.
CREATE TABLE review_storage_search_snapshots (
 token TEXT PRIMARY KEY, recipient_json TEXT NOT NULL, request_hash TEXT NOT NULL,
 policy_version INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL,
 payload_json TEXT NOT NULL
);
CREATE TABLE review_storage_projection_acks (
 event_id INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL
);
CREATE TABLE review_storage_projection_state (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), checkpoint INTEGER NOT NULL
);
INSERT INTO review_storage_projection_state VALUES(1,0);
CREATE TABLE review_storage_reader_pins (
 pin_id TEXT PRIMARY KEY, candidate_id TEXT NOT NULL, expires_at_ms INTEGER NOT NULL
);
CREATE TABLE review_storage_cleanup (
 candidate_id TEXT PRIMARY KEY, state TEXT NOT NULL CHECK(state IN ('deleting','deleted')),
 marked_at_ms INTEGER NOT NULL
);
CREATE TABLE review_storage_backup_windows (
 backup_id TEXT PRIMARY KEY, state TEXT NOT NULL,
 started_at_ms INTEGER NOT NULL, deadline_ms INTEGER NOT NULL,
 frontier INTEGER NOT NULL, destination TEXT NOT NULL, manifest_json TEXT,
 error_code TEXT
);
CREATE UNIQUE INDEX review_storage_one_backup ON review_storage_backup_windows((1))
 WHERE state IN ('backup_freezing','capturing','verifying');
CREATE TABLE review_storage_backup_routes (
 backup_id TEXT NOT NULL REFERENCES review_storage_backup_windows(backup_id),
 run_id TEXT NOT NULL, epoch INTEGER NOT NULL,
 PRIMARY KEY(backup_id,run_id)
);
CREATE TABLE review_storage_last_verified_backup (
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), backup_id TEXT NOT NULL,
 manifest_hash TEXT NOT NULL, verified_at_ms INTEGER NOT NULL
);
CREATE TABLE review_storage_transfers (
 transfer_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, idempotency_key TEXT NOT NULL,
 source_backend TEXT NOT NULL,target_backend TEXT NOT NULL,route_epoch INTEGER NOT NULL,
 frontier INTEGER NOT NULL,policy_version INTEGER NOT NULL,state TEXT NOT NULL,
 source_digest TEXT NOT NULL,receipt_json TEXT,
 UNIQUE(run_id,idempotency_key)
);
CREATE TABLE review_storage_archives (
 event_id INTEGER PRIMARY KEY, archive_path TEXT NOT NULL,
 manifest_hash TEXT NOT NULL, verified_at_ms INTEGER NOT NULL
);
CREATE TABLE review_storage_restore_gaps (
 run_id TEXT NOT NULL,generation INTEGER NOT NULL,reason TEXT NOT NULL,
 detected_at_ms INTEGER NOT NULL,PRIMARY KEY(run_id,generation)
);
CREATE TABLE review_storage_cleanup_objects (
 access_scope_id TEXT NOT NULL,sha256 TEXT NOT NULL,candidate_id TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state='deleting'),PRIMARY KEY(access_scope_id,sha256)
);
