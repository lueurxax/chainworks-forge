-- Drafts belong exclusively to the PostgreSQL authority.
CREATE TABLE IF NOT EXISTS public.publication_drafts (
    store_id           TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id             TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    name               TEXT NOT NULL,
    sha256             TEXT NOT NULL,
    size_bytes         BIGINT NOT NULL,
    body               BYTEA,
    candidate_id       TEXT,
    -- Only a coupled control commit supplies this number. Native results
    -- must always verify their separate immutable terminal settlement.
    coupled_generation BIGINT DEFAULT NULL,
    CHECK (coupled_generation IS NULL OR (candidate_id IS NOT NULL AND coupled_generation > 0)),
    PRIMARY KEY (store_id, run_id, agent_execution_id, name),
    CHECK (run_id <> '' AND agent_execution_id <> '' AND OCTET_LENGTH(name) BETWEEN 1 AND 1024),
    CHECK (sha256 ~ '^[0-9a-f]{64}$' AND size_bytes BETWEEN 0 AND 67108864),
    CHECK ((body IS NOT NULL AND candidate_id IS NULL
            AND OCTET_LENGTH(body) = size_bytes AND ENCODE(SHA256(body), 'hex') = sha256)
        OR (body IS NULL AND candidate_id IS NOT NULL AND candidate_id <> ''))
);
CREATE INDEX IF NOT EXISTS publication_drafts_by_candidate
    ON public.publication_drafts(store_id, candidate_id, name) WHERE candidate_id IS NOT NULL;
