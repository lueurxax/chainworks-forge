-- The acceptance and its current placement are the durable work item. Only
-- failed attempts and verified archives require additional per-event state.
CREATE TABLE IF NOT EXISTS public.review_storage_event_archives (
    store_id        TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    event_id        BIGINT NOT NULL CHECK (event_id > 0),
    run_id          TEXT NOT NULL,
    generation      BIGINT NOT NULL CHECK (generation > 0),
    candidate_id    TEXT NOT NULL,
    acceptance_hash TEXT NOT NULL CHECK (acceptance_hash ~ '^[0-9a-f]{64}$'),
    request_hash    TEXT NOT NULL CHECK (request_hash ~ '^[0-9a-f]{64}$'),
    next_attempt_ms BIGINT NOT NULL CHECK (next_attempt_ms >= 0),
    archive_path    TEXT,
    manifest_hash   TEXT,
    verified_at_ms  BIGINT,
    PRIMARY KEY (store_id, event_id),
    CHECK ((archive_path IS NULL AND manifest_hash IS NULL AND verified_at_ms IS NULL)
        OR (archive_path IS NOT NULL AND LEFT(archive_path, 1) = '/'
            AND manifest_hash IS NOT NULL AND manifest_hash ~ '^[0-9a-f]{64}$'
            AND verified_at_ms IS NOT NULL AND verified_at_ms > 0 AND next_attempt_ms = 0))
);

CREATE INDEX IF NOT EXISTS archive_location_event
    ON public.publication_locations (store_id, run_id, generation, candidate_id);
CREATE INDEX IF NOT EXISTS archive_decision_event
    ON public.publication_decisions (store_id, run_id, generation, candidate_id);

-- The cold image never vouches for its own validity. This live receipt is
-- promoted only after rehearsal and a durable rename in the independent
-- archive. The operator retains the exported receipt outside both stores.
CREATE TABLE IF NOT EXISTS public.execution_archive_heads (
    store_id TEXT PRIMARY KEY REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    current_point JSONB,
    pending_point JSONB,
    verified_at TIMESTAMPTZ,
    pending_since TIMESTAMPTZ,
    CHECK ((pending_point IS NULL) = (pending_since IS NULL)),
    CHECK (current_point IS NULL OR jsonb_typeof(current_point)='object'),
    CHECK (pending_point IS NULL OR jsonb_typeof(pending_point)='object'),
    CHECK ((current_point IS NULL) = (verified_at IS NULL))
);
