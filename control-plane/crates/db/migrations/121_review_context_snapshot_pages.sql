-- Content-addressed pages retain the complete authorized projection at receipt
-- time. Concurrent captures of identical state share both the manifest and pages.
CREATE TABLE review_context_snapshots (
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
    size_bytes INTEGER NOT NULL CHECK(size_bytes>0),
    sources_json TEXT NOT NULL,
    sources_sha256 TEXT NOT NULL CHECK(length(sources_sha256)=64),
    PRIMARY KEY(run_id,sha256)
) WITHOUT ROWID;

CREATE TABLE review_context_page_objects (
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
    body BLOB NOT NULL CHECK(length(body) BETWEEN 1 AND 65536),
    PRIMARY KEY(run_id,sha256)
) WITHOUT ROWID;

CREATE TABLE review_context_snapshot_pages (
    run_id TEXT NOT NULL,
    snapshot_sha256 TEXT NOT NULL,
    page INTEGER NOT NULL CHECK(page>=0),
    page_sha256 TEXT NOT NULL,
    PRIMARY KEY(run_id,snapshot_sha256,page),
    FOREIGN KEY(run_id,snapshot_sha256) REFERENCES review_context_snapshots(run_id,sha256) ON DELETE CASCADE,
    FOREIGN KEY(run_id,page_sha256) REFERENCES review_context_page_objects(run_id,sha256)
) WITHOUT ROWID;

-- Match the streaming traversal order without sorting the decision bodies.
CREATE INDEX review_decision_history_order
    ON review_item_decisions(run_id,source_review_pass_id,review_pass_id,issuer_key,decision_id);
CREATE INDEX review_event_history_order
    ON review_item_events(run_id,source_review_pass_id,event_id);
