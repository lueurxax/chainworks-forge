-- Disposable, store-scoped metadata. No accepted body text or snippets.
-- Retain cursors over restarts, never import them during a cold restore.
CREATE TABLE IF NOT EXISTS public.review_storage_search_snapshots (
    store_id       TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    token          TEXT NOT NULL CHECK (OCTET_LENGTH(token) = 64),
    run_id         TEXT NOT NULL,
    route_epoch    BIGINT NOT NULL CHECK (route_epoch > 0),
    recipient_hash TEXT NOT NULL CHECK (OCTET_LENGTH(recipient_hash) = 64),
    recipient_json TEXT NOT NULL,
    request_hash   TEXT NOT NULL CHECK (OCTET_LENGTH(request_hash) = 64),
    policy_version BIGINT NOT NULL,
    corpus_hash    TEXT NOT NULL CHECK (OCTET_LENGTH(corpus_hash) = 64),
    expires_at_ms  BIGINT NOT NULL,
    payload_json   TEXT NOT NULL,
    retained_bytes BIGINT NOT NULL,
    CHECK (retained_bytes BETWEEN OCTET_LENGTH(payload_json) + OCTET_LENGTH(recipient_json) AND 8388608),
    PRIMARY KEY (store_id, token)
);
CREATE UNIQUE INDEX IF NOT EXISTS review_storage_search_corpus_uidx
    ON public.review_storage_search_snapshots(store_id, run_id, route_epoch, recipient_hash, request_hash, policy_version, corpus_hash);
CREATE INDEX IF NOT EXISTS review_storage_search_expiry_idx
    ON public.review_storage_search_snapshots(store_id, expires_at_ms);
CREATE INDEX IF NOT EXISTS review_storage_search_latest_idx
    ON public.review_storage_search_snapshots(store_id, run_id, route_epoch, policy_version, expires_at_ms DESC, token DESC);
CREATE TABLE IF NOT EXISTS public.review_storage_search_continuations (
    store_id       TEXT NOT NULL,
    token          TEXT NOT NULL CHECK (OCTET_LENGTH(token) = 64),
    snapshot_token TEXT NOT NULL,
    page_offset    BIGINT NOT NULL CHECK (page_offset BETWEEN 1 AND 4095),
    PRIMARY KEY (store_id, token),
    FOREIGN KEY (store_id, snapshot_token)
        REFERENCES public.review_storage_search_snapshots(store_id, token) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS review_storage_search_offset_uidx
    ON public.review_storage_search_continuations(store_id, snapshot_token, page_offset);
