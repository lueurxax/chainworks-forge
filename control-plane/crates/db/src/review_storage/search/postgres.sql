SELECT PG_ADVISORY_XACT_LOCK(715115117);
CREATE TABLE IF NOT EXISTS review_storage_search_segments (
    store_id      TEXT NOT NULL DEFAULT current_setting('chainworks.store_id'),
    segment_id    TEXT NOT NULL,
    PRIMARY KEY (store_id, segment_id),
    run_id        TEXT NOT NULL,
    generation    BIGINT NOT NULL,
    name          TEXT NOT NULL,
    pass_id       TEXT NOT NULL,
    item_id       TEXT NOT NULL,
    item_revision BIGINT NOT NULL,
    sources_json  TEXT NOT NULL,
    body          TEXT NOT NULL,
    search_vector TSVECTOR GENERATED ALWAYS AS (TO_TSVECTOR('simple', body)) STORED
);
CREATE INDEX IF NOT EXISTS review_storage_search_gin
    ON review_storage_search_segments USING GIN (search_vector);
CREATE INDEX IF NOT EXISTS review_storage_search_scope
    ON review_storage_search_segments (store_id, run_id, generation, pass_id, item_id, item_revision);

CREATE TABLE IF NOT EXISTS review_storage_search_applied (
    run_id     TEXT NOT NULL,
    generation BIGINT NOT NULL,
    store_id   TEXT NOT NULL DEFAULT current_setting('chainworks.store_id'),
    PRIMARY KEY (store_id, run_id, generation)
);

CREATE TABLE IF NOT EXISTS review_storage_projection_events_v1 (
    database_id TEXT NOT NULL,
    event_id    BIGINT NOT NULL,
    PRIMARY KEY (database_id, event_id)
);

CREATE TABLE IF NOT EXISTS review_storage_projection_cursors_v1 (
    database_id TEXT PRIMARY KEY,
    checkpoint  BIGINT NOT NULL
);
