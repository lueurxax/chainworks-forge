-- An agent execution may issue multiple separately billed provider turns.
-- An unfinished dispatch remains visible after a crash, with unknown usage.
CREATE TABLE review_provider_calls (
    agent_execution_id TEXT NOT NULL REFERENCES agent_executions(id) ON DELETE CASCADE,
    call_key TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    review_pass_id TEXT,
    input_generation INTEGER,
    started_at_us INTEGER NOT NULL,
    send_state TEXT NOT NULL DEFAULT 'unknown' CHECK(send_state IN ('unknown','not_sent','sent')),
    send_evidence TEXT CHECK(send_evidence IN ('prompt_flushed','adapter_result')),
    sent_at_us INTEGER,
    duration_us INTEGER,
    provider_status TEXT,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cached_input_tokens INTEGER,
    CHECK ((send_state='sent' AND sent_at_us IS NOT NULL AND send_evidence IS NOT NULL)
        OR (send_state<>'sent' AND sent_at_us IS NULL AND send_evidence IS NULL)),
    CHECK (duration_us IS NULL OR (send_state='sent' AND duration_us>=0)),
    PRIMARY KEY (agent_execution_id, call_key)
);
CREATE INDEX review_provider_calls_by_run ON review_provider_calls(run_id, started_at_us);

-- The last 256 delivery observations per run (released and held together).
CREATE TABLE review_package_samples (
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    sample_key TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL REFERENCES stage_executions(id) ON DELETE CASCADE,
    review_pass_id TEXT,
    accepted_review_generation INTEGER,
    started_at_us INTEGER,
    finished_at_us INTEGER NOT NULL,
    outcome TEXT NOT NULL CHECK(outcome IN ('released','assembly_hold','verification_hold','release_hold','preflight_hold','send_unknown','restored')),
    PRIMARY KEY (run_id,sample_key)
);
CREATE INDEX review_package_samples_window ON review_package_samples(run_id,finished_at_us DESC,sample_key DESC);
