-- The owner UUID and immutable genesis digest bind every execution table.
-- The deployed column name import_sha256 is kept for historical DDL identity.
CREATE TABLE IF NOT EXISTS public.session_stores (
    store_id      TEXT PRIMARY KEY,
    import_sha256 TEXT NOT NULL,
    applied_seq   BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS public.session_lineages_legacy (
    store_id            TEXT NOT NULL REFERENCES public.session_stores (store_id),
    id                  TEXT NOT NULL,
    run_id              TEXT NOT NULL,
    stage_id            TEXT NOT NULL,
    agent_id            TEXT NOT NULL,
    lineage_kind        TEXT NOT NULL,
    previous_session_id TEXT,
    created_at          TEXT NOT NULL,
    PRIMARY KEY (store_id, id)
);

CREATE TABLE IF NOT EXISTS public.session_lineages (
    store_id             TEXT NOT NULL REFERENCES public.session_stores (store_id),
    id                   TEXT NOT NULL,
    run_id               TEXT NOT NULL,
    agent_id             TEXT NOT NULL,
    lineage_id           TEXT NOT NULL,
    session_reuse_scope  TEXT NOT NULL,
    session_family_id    TEXT,
    active_generation_id TEXT,
    created_at           TEXT NOT NULL,
    closed_at            TEXT,
    PRIMARY KEY (store_id, id)
);
CREATE INDEX IF NOT EXISTS idx_session_lineages_run_id
    ON public.session_lineages (store_id, run_id);

CREATE TABLE IF NOT EXISTS public.session_generations (
    store_id                               TEXT NOT NULL REFERENCES public.session_stores (store_id),
    id                                     TEXT NOT NULL,
    lineage_id                             TEXT NOT NULL,
    generation                             BIGINT NOT NULL,
    invocation_owner_key                   TEXT NOT NULL,
    provider_session_id                    TEXT,
    binding_fingerprint                    TEXT NOT NULL,
    rehydrated_from_checkpoint_artifact_id TEXT,
    working_directory                      TEXT NOT NULL,
    workspace_mode                         TEXT NOT NULL,
    runtime_provider                       TEXT NOT NULL,
    runtime_model                          TEXT NOT NULL,
    status                                 TEXT NOT NULL,
    turn_count                             BIGINT NOT NULL DEFAULT 0,
    cumulative_prompt_tokens               BIGINT NOT NULL DEFAULT 0,
    cumulative_cost_cents                  BIGINT NOT NULL DEFAULT 0,
    created_at                             TEXT NOT NULL,
    ended_at                               TEXT,
    end_reason                             TEXT,
    estimated_input_tokens                 BIGINT NOT NULL DEFAULT 0,
    last_activity_at                       TEXT,
    latest_cached_input_tokens             BIGINT,
    latest_output_tokens                   BIGINT,
    latest_model_context_window            BIGINT,
    PRIMARY KEY (store_id, id),
    FOREIGN KEY (store_id, lineage_id) REFERENCES public.session_lineages (store_id, id)
);
CREATE INDEX IF NOT EXISTS idx_session_generations_lineage_id
    ON public.session_generations (store_id, lineage_id);

CREATE TABLE IF NOT EXISTS public.session_events (
    store_id      TEXT NOT NULL REFERENCES public.session_stores (store_id),
    id            TEXT NOT NULL,
    lineage_id    TEXT NOT NULL,
    generation_id TEXT NOT NULL,
    event_type    TEXT NOT NULL,
    recorded_at   TEXT NOT NULL,
    details_json  TEXT,
    PRIMARY KEY (store_id, id),
    FOREIGN KEY (store_id, lineage_id) REFERENCES public.session_lineages (store_id, id),
    FOREIGN KEY (store_id, generation_id) REFERENCES public.session_generations (store_id, id)
);
CREATE INDEX IF NOT EXISTS idx_session_events_lineage_id
    ON public.session_events (store_id, lineage_id);
CREATE INDEX IF NOT EXISTS idx_session_events_generation_id
    ON public.session_events (store_id, generation_id);

CREATE TABLE IF NOT EXISTS public.provider_sessions (
    store_id                TEXT NOT NULL REFERENCES public.session_stores (store_id),
    provider_session_id     TEXT NOT NULL,
    run_id                  TEXT NOT NULL,
    agent_execution_id      TEXT,
    provider                TEXT NOT NULL,
    lifecycle_state         TEXT NOT NULL DEFAULT 'registered' CHECK (lifecycle_state IN (
        'registered', 'spawn_error_no_child', 'launch_handshake', 'live', 'self_exit_observed',
        'terminated_graceful', 'terminated_by_kill', 'orphan_settled', 'shutdown_interrupted',
        'backpressure_cutoff'
    )),
    process_id              BIGINT CHECK (process_id IS NULL OR process_id > 0),
    process_start_identity  TEXT,
    process_fate            TEXT NOT NULL DEFAULT 'running' CHECK (process_fate IN (
        'running', 'backpressure_cutoff_shutdown_pending', 'absent_verified',
        'interrupted_receipt_recorded', 'identity_ambiguous'
    )),
    process_fate_updated_at TEXT,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    PRIMARY KEY (store_id, provider_session_id)
);
CREATE INDEX IF NOT EXISTS provider_sessions_process_fate_idx
    ON public.provider_sessions (store_id, process_fate);
CREATE INDEX IF NOT EXISTS provider_sessions_run_id_idx
    ON public.provider_sessions (store_id, run_id);

-- As in 093, a cancellation intent survives independently of the process row.
CREATE TABLE IF NOT EXISTS public.provider_cancellation_intents (
    store_id                  TEXT NOT NULL REFERENCES public.session_stores (store_id),
    provider_session_id       TEXT NOT NULL,
    cancellation_epoch        BIGINT NOT NULL,
    intent_state              TEXT NOT NULL CHECK (intent_state IN (
        'requested', 'shutdown_started', 'settled', 'held'
    )),
    reason                    TEXT NOT NULL CHECK (reason IN (
        'operator_cancel', 'backpressure_cutoff', 'shutdown_recovery'
    )),
    requested_at_monotonic_ms BIGINT NOT NULL,
    requested_at_wall_clock   TEXT NOT NULL,
    baseline_sample_id        TEXT,
    shutdown_epoch            BIGINT,
    shutdown_epoch_assigned_at TEXT,
    PRIMARY KEY (store_id, provider_session_id, cancellation_epoch)
);
CREATE INDEX IF NOT EXISTS provider_cancellation_intents_shutdown_epoch_idx
    ON public.provider_cancellation_intents (store_id, provider_session_id, shutdown_epoch)
    WHERE shutdown_epoch IS NOT NULL;
CREATE INDEX IF NOT EXISTS provider_cancellation_intents_state_idx
    ON public.provider_cancellation_intents (store_id, intent_state, reason);

CREATE TABLE IF NOT EXISTS public.run_progress (
    store_id         TEXT NOT NULL REFERENCES public.session_stores (store_id),
    run_id           TEXT NOT NULL,
    revision         BIGINT NOT NULL CHECK (revision > 0),
    run_status       TEXT NOT NULL,
    current_state    TEXT,
    completed_at     TEXT,
    published_at     TEXT NOT NULL,
    applied_revision BIGINT NOT NULL DEFAULT 0 CHECK (applied_revision BETWEEN 0 AND revision),
    PRIMARY KEY (store_id, run_id)
);
CREATE INDEX IF NOT EXISTS run_progress_unapplied_idx
    ON public.run_progress (store_id, run_id) WHERE applied_revision < revision;

CREATE TABLE IF NOT EXISTS public.work_item_completions (
    store_id           TEXT NOT NULL REFERENCES public.session_stores (store_id),
    work_item_id       TEXT NOT NULL,
    attempt_count      BIGINT NOT NULL,
    kind               TEXT NOT NULL,
    run_id             TEXT,
    stage_id           TEXT,
    agent_execution_id TEXT,
    completed_at       TEXT,
    receipt_id         TEXT NOT NULL,
    PRIMARY KEY (store_id, work_item_id, attempt_count),
    UNIQUE (store_id, receipt_id)
);
CREATE INDEX IF NOT EXISTS work_item_completions_run_idx
    ON public.work_item_completions (store_id, run_id) WHERE run_id IS NOT NULL;
