-- Clock samples cannot grant access, alter work or modify a prior intent.
CREATE TABLE IF NOT EXISTS public.execution_clock_baselines (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    revision BIGINT NOT NULL CHECK (revision>0),
    sample_id TEXT NOT NULL,
    boot_id TEXT NOT NULL CHECK (boot_id<>''),
    baseline_generation BIGINT NOT NULL CHECK (baseline_generation>0),
    sample_state TEXT NOT NULL CHECK (sample_state='baseline'),
    monotonic_ms BIGINT NOT NULL CHECK (monotonic_ms>=0),
    observed_at_wall_clock TEXT NOT NULL,
    wall_clock_iso8601 TEXT NOT NULL CHECK (wall_clock_iso8601=observed_at_wall_clock),
    clock_skew_ms BIGINT NOT NULL CHECK (clock_skew_ms=0),
    created_at TEXT NOT NULL CHECK (created_at=observed_at_wall_clock),
    prior_digest TEXT CHECK ((revision=1)=(prior_digest IS NULL)),
    digest TEXT NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (store_id,revision),
    UNIQUE (store_id,sample_id),
    UNIQUE (store_id,boot_id,baseline_generation)
);

-- Health history is per execution store. A native terminal receipt can produce
-- one notification transition even if several workers reconcile it together.
CREATE TABLE IF NOT EXISTS public.scheduler_reports (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    revision BIGINT NOT NULL CHECK (revision > 0),
    receipt_id TEXT,
    snapshot JSONB NOT NULL CHECK (jsonb_typeof(snapshot) = 'object'),
    summaries JSONB NOT NULL CHECK (jsonb_typeof(summaries) = 'array'),
    wait_ms BIGINT NOT NULL CHECK (wait_ms >= 0),
    operation TEXT NOT NULL,
    service JSONB CHECK (service IS NULL OR
        (receipt_id IS NULL AND jsonb_typeof(service) = 'object'
         AND operation='scheduler.commit_invoke_start')),
    PRIMARY KEY (store_id, revision),
    UNIQUE (store_id, receipt_id)
);

-- A passive observation receipt is part of the same PostgreSQL transaction
-- as its epoch. Older reports have no receipt and cannot extend a sealed cut.
ALTER TABLE public.scheduler_reports ADD COLUMN IF NOT EXISTS monitor_witness JSONB
    CHECK (monitor_witness IS NULL OR (jsonb_typeof(monitor_witness)='object'
           AND operation='host_interruption.record_non_disruptive_epoch'
           AND receipt_id IS NULL AND service IS NULL));

CREATE INDEX IF NOT EXISTS scheduler_service_by_scope
    ON public.scheduler_reports(store_id,(service->>'scope'),(service->>'scope_id'),revision DESC)
    WHERE service IS NOT NULL;
CREATE INDEX IF NOT EXISTS scheduler_active_queue
    ON public.work_items (store_id, scheduled_at COLLATE "C", queue_rowid)
    WHERE kind = 'invoke_agent' AND status IN ('pending', 'running');
CREATE INDEX IF NOT EXISTS scheduler_command_samples
    ON public.publication_guards (store_id, (facts->>'completed_at') COLLATE "C" DESC, identity COLLATE "C")
    WHERE relation='control_command_journal' AND facts->>'completed_at' IS NOT NULL
      AND facts->>'command_type' IN ('ApproveStage', 'RetryStage', 'CancelRun');
CREATE INDEX IF NOT EXISTS scheduler_interruption
    ON public.publication_guards (store_id, (facts->>'started_at') COLLATE "C" DESC,
                                (facts->>'created_at') COLLATE "C" DESC, identity COLLATE "C")
    WHERE relation='control_host_interruption_epochs';
CREATE INDEX IF NOT EXISTS scheduler_waiting_quota
    ON public.publication_guards (store_id, (facts->>'retry_after') COLLATE "C")
    WHERE relation='control_agent_retry_budget_ledger' AND facts->>'failure_kind'='provider_quota'
      AND facts->>'normal_budget_consumed'='0' AND facts->>'state'='waiting_for_reset';

-- Derived pressure samples must not change the execution witness, enqueue
-- publication work or make a command wait for a local projection.
CREATE TABLE IF NOT EXISTS public.storage_write_pressure_snapshots (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    window_start TEXT NOT NULL,
    window_end TEXT NOT NULL,
    payload_json TEXT NOT NULL CHECK (octet_length(payload_json) <= 65536 AND payload_json IS JSON),
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (store_id, id),
    UNIQUE (store_id, window_start, window_end)
);
CREATE INDEX IF NOT EXISTS storage_pressure_recent
    ON public.storage_write_pressure_snapshots(store_id, created_at DESC, id DESC);
