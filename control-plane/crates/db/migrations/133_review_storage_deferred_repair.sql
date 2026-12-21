-- Durable normalization work is independent of run advancement. A cursor moves
-- only after a short guarded apply (or an explicitly unrepairable vocabulary).
CREATE TABLE review_storage_deferred_repairs (
    run_id TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE,
    cursor_generation_id TEXT NOT NULL DEFAULT '',
    revision INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','complete')),
    next_attempt_ms INTEGER NOT NULL DEFAULT 0,
    last_attempt_ms INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT
) WITHOUT ROWID;
CREATE INDEX review_storage_deferred_repairs_due
    ON review_storage_deferred_repairs(state,next_attempt_ms,last_attempt_ms,run_id);
CREATE INDEX artifact_contract_generations_normalization_scan
    ON artifact_contract_generations(run_id,valid,generation_id);
CREATE INDEX artifact_contract_generations_normalization_discovery
    ON artifact_contract_generations(valid,run_id);
