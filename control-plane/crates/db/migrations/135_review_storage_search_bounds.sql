-- Old cursors used a duplicated payload per continuation; invalidate only the
-- disposable derived snapshots when switching representation.
DELETE FROM review_storage_search_snapshots;
ALTER TABLE review_storage_search_snapshots ADD COLUMN retained_bytes INTEGER NOT NULL DEFAULT 0 CHECK(retained_bytes>=0);
ALTER TABLE review_storage_search_snapshots ADD COLUMN corpus_hash TEXT NOT NULL DEFAULT '';
CREATE UNIQUE INDEX review_storage_search_corpus ON review_storage_search_snapshots(recipient_json,request_hash,policy_version,corpus_hash);
CREATE INDEX review_storage_search_recipient ON review_storage_search_snapshots(recipient_json,expires_at_ms);
CREATE INDEX review_storage_search_expiry ON review_storage_search_snapshots(expires_at_ms);
CREATE TABLE review_storage_search_continuations (
 token TEXT PRIMARY KEY,
 snapshot_token TEXT NOT NULL REFERENCES review_storage_search_snapshots(token) ON DELETE CASCADE,
 page_offset INTEGER NOT NULL CHECK(page_offset>=0),
 UNIQUE(snapshot_token,page_offset)
) WITHOUT ROWID;
