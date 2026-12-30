-- The namespace is shared with the durable session binding. Queue order
-- includes the exact tie breaker used by the local authorization projection.
CREATE TABLE IF NOT EXISTS public.execution_frontiers (
    store_id TEXT PRIMARY KEY REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    applied_seq BIGINT NOT NULL CHECK (applied_seq >= 0),
    token TEXT NOT NULL CHECK (LENGTH(token) = 32)
);

CREATE TABLE IF NOT EXISTS public.work_items (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL,
    run_id TEXT,
    stage_id TEXT,
    created_at TEXT NOT NULL,
    scheduled_at TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT,
    failed_at TEXT,
    attempt_count BIGINT NOT NULL,
    last_error TEXT,
    worktree_access_mode TEXT,
    worktree_resource_key TEXT,
    queue_rowid BIGINT NOT NULL,
    PRIMARY KEY (store_id, id),
    UNIQUE (store_id, queue_rowid),
    CHECK (attempt_count >= 0)
);

-- A failed successor can have completed the predecessor's mandatory export.
-- Existing failed rows without a receipt retain the original dispatch hold.
ALTER TABLE public.work_items ADD COLUMN IF NOT EXISTS transition_export_sha256 TEXT;

CREATE TABLE IF NOT EXISTS public.workflow_output_objects (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    sha256 TEXT NOT NULL,
    size_bytes BIGINT NOT NULL,
    inline_body TEXT,
    PRIMARY KEY (store_id, sha256),
    CHECK (size_bytes >= 0 AND (inline_body IS NULL OR LENGTH(inline_body) = size_bytes * 2))
);

CREATE TABLE IF NOT EXISTS public.workflow_output_generations (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    agent_execution_id TEXT,
    base_generation BIGINT NOT NULL,
    inputs_json TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, generation),
    UNIQUE (store_id, run_id, idempotency_key),
    CHECK (generation > base_generation AND base_generation >= 0)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_versions (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    name TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    next_stage_hint TEXT,
    next_action_hint TEXT,
    PRIMARY KEY (store_id, run_id, name, generation)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_absences (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    name TEXT NOT NULL,
    generation BIGINT NOT NULL,
    PRIMARY KEY (store_id, run_id, name, generation)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_submissions (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    task_name TEXT NOT NULL,
    expected_generation BIGINT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    output_hashes_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    received_at_ms BIGINT NOT NULL,
    PRIMARY KEY (store_id, run_id, agent_execution_id),
    UNIQUE (store_id, run_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_submission_origins (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    source_work_item_id TEXT NOT NULL,
    task_payload_json TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, agent_execution_id)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_recovery_sources (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    source_work_item_id TEXT NOT NULL,
    source_agent_execution_id TEXT NOT NULL,
    expected_generation BIGINT NOT NULL,
    PRIMARY KEY (store_id, run_id, agent_execution_id)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_input_provenance (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    source_generation BIGINT,
    source_sha256 TEXT,
    basis_json TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, generation, name)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_approval_link_intents (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    operation TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    basis_sha256 TEXT NOT NULL,
    basis_json TEXT NOT NULL,
    expected_generation BIGINT NOT NULL,
    approval_id TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, stage_execution_id, operation)
);

CREATE TABLE IF NOT EXISTS public.workflow_output_proofs (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    stage_execution_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    base_generation BIGINT NOT NULL,
    name TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    byte_length BIGINT NOT NULL,
    created_at TEXT NOT NULL,
    accepted_generation BIGINT,
    PRIMARY KEY (store_id, run_id, stage_execution_id, agent_execution_id, base_generation, name),
    UNIQUE (store_id, run_id, accepted_generation, name),
    CHECK (byte_length BETWEEN 1 AND 268435456)
);

CREATE TABLE IF NOT EXISTS public.workflow_approval_versions (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    approval_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    observed_generation BIGINT,
    PRIMARY KEY (store_id, approval_id)
);

CREATE TABLE IF NOT EXISTS public.workflow_diagnostics (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    artifact_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (store_id, artifact_id)
);

CREATE TABLE IF NOT EXISTS public.publication_candidates (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    candidate_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    route_epoch BIGINT NOT NULL,
    expected_generation BIGINT NOT NULL,
    idempotency_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    manifest_hash TEXT NOT NULL,
    lease_until_ms BIGINT NOT NULL,
    state TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    gc_retry_after_ms BIGINT NOT NULL,
    PRIMARY KEY (store_id, candidate_id),
    UNIQUE (store_id, run_id, idempotency_key),
    CHECK (state IN ('reserved','prepared','accepted','discarded'))
);

-- Keep the hot lease check and transition independent of accepted history,
-- including the first prepare after bulk import, before autovacuum runs.
CREATE INDEX IF NOT EXISTS publication_active_lease
    ON public.publication_candidates (candidate_id,store_id,run_id)
    WHERE state IN ('reserved','prepared');

CREATE TABLE IF NOT EXISTS public.publication_candidate_objects (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    candidate_id TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (store_id, candidate_id, access_scope_id, sha256)
);

CREATE TABLE IF NOT EXISTS public.publication_acceptances (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    event_id BIGINT NOT NULL,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    candidate_id TEXT NOT NULL,
    manifest_hash TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    route_epoch BIGINT NOT NULL,
    accepted_at_ms BIGINT NOT NULL,
    PRIMARY KEY (store_id, event_id),
    UNIQUE (store_id, run_id, generation),
    UNIQUE (store_id, candidate_id)
);

CREATE TABLE IF NOT EXISTS public.publication_locations (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    name TEXT NOT NULL,
    generation BIGINT NOT NULL,
    candidate_id TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes BIGINT NOT NULL,
    mime_type TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, name, generation)
);

CREATE TABLE IF NOT EXISTS public.publication_decisions (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    name TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    fragment_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL,
    selector TEXT NOT NULL,
    source_sha256 TEXT NOT NULL,
    access_scope_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    size_bytes BIGINT NOT NULL,
    mime_type TEXT NOT NULL,
    PRIMARY KEY (store_id, run_id, name, generation, decision_id)
);

CREATE TABLE IF NOT EXISTS public.publication_settlements (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    run_id TEXT NOT NULL,
    agent_execution_id TEXT NOT NULL,
    generation BIGINT NOT NULL CHECK (generation>0),
    terminal JSONB NOT NULL CHECK (JSONB_TYPEOF(terminal)='object'),
    PRIMARY KEY (store_id,run_id,agent_execution_id),
    UNIQUE (store_id,run_id,generation),
    CHECK (terminal->'facts'->>'agent_execution_id'=agent_execution_id)
);

CREATE TABLE IF NOT EXISTS public.steward_runtime_state (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    state_key TEXT NOT NULL,
    state_value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (store_id,state_key)
);

-- A principal read cannot establish producer authority. Keep these audit
-- receipts separate from the input graph of an agent execution.
CREATE TABLE IF NOT EXISTS public.principal_release_admissions (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    admission_id TEXT NOT NULL CHECK(admission_id <> ''),
    run_id TEXT NOT NULL CHECK(run_id <> ''),
    principal_id TEXT NOT NULL CHECK(principal_id <> ''),
    policy_version BIGINT NOT NULL CHECK(policy_version >= 0),
    sources_json TEXT NOT NULL CHECK(JSONB_TYPEOF(sources_json::jsonb)='array'),
    admitted_at TEXT NOT NULL CHECK(admitted_at <> ''),
    PRIMARY KEY (store_id,admission_id)
);
CREATE INDEX IF NOT EXISTS principal_release_history
    ON public.principal_release_admissions(store_id,run_id,admitted_at,admission_id);

CREATE TABLE IF NOT EXISTS public.publication_guards (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    relation TEXT NOT NULL,
    identity TEXT NOT NULL,
    facts JSONB NOT NULL CHECK (JSONB_TYPEOF(facts)='object'),
    PRIMARY KEY (store_id,relation,identity)
);
-- Every lookup is scoped to the immutable execution store.
CREATE INDEX IF NOT EXISTS control_accepted_filtered ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'source_review_pass_id'),
     (facts->>'review_pass_id'),((facts->>'proposal_generation')::bigint),
     (facts->>'status'),(facts->>'item_id'),((facts->>'item_revision')::bigint))
    WHERE relation='control_review_storage_accepted_items';
CREATE INDEX IF NOT EXISTS idx_side_effects_unresolved_run_page ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'created_at'),(facts->>'id'))
    WHERE relation='control_side_effects' AND facts->>'status' IN
        ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable');
CREATE INDEX IF NOT EXISTS idx_side_effects_unresolved_page ON public.publication_guards
    (store_id,(facts->>'created_at'),(facts->>'id'))
    WHERE relation='control_side_effects' AND facts->>'status' IN
        ('prepared','executing','externally_observed','needs_reconciliation','conflict','unrecoverable');
CREATE INDEX IF NOT EXISTS idx_artifacts_run_stage_id ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'stage_id'))
    WHERE relation='control_artifact_metadata';
CREATE INDEX IF NOT EXISTS control_accepted_page ON public.publication_guards
    (store_id,(facts->>'run_id'),((facts->>'source_review_pass_id') COLLATE "C"),
     ((facts->>'review_pass_id') COLLATE "C"),((facts->>'item_id') COLLATE "C"),((facts->>'item_revision')::bigint))
    WHERE relation='control_review_storage_accepted_items';
CREATE INDEX IF NOT EXISTS control_accepted_revision ON public.publication_guards
    (store_id,(facts->>'run_id'),((facts->>'source_review_pass_id') COLLATE "C"),
     ((facts->>'item_id') COLLATE "C"),((facts->>'item_revision')::bigint))
    WHERE relation='control_review_item_revisions';
CREATE INDEX IF NOT EXISTS control_artifact_preview ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'artifact_id'),((facts->>'created_at') COLLATE "C") DESC,
     identity COLLATE "C" DESC) WHERE relation='control_artifact_contract_generations';
CREATE INDEX IF NOT EXISTS control_override_expiry ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'expires_at_stage'),((facts->>'created_at') COLLATE "C"),identity)
    WHERE relation='control_artifact_contract_overrides' AND facts->>'active'='1';
CREATE INDEX IF NOT EXISTS control_command_request ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'request_id')) WHERE relation='control_command_idempotency';
CREATE INDEX IF NOT EXISTS control_pending_approval ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'stage_id'),(facts->>'requested_at') DESC,identity DESC)
    WHERE relation='control_approvals' AND facts->>'decision' IN ('requested','pending');
CREATE INDEX IF NOT EXISTS control_command_alias ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'request_id')) WHERE relation='control_command_request_aliases';
CREATE INDEX IF NOT EXISTS control_committed_command ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'command'),(facts->>'intent_hash'))
    WHERE relation='control_command_idempotency' AND facts->>'lease_state'='committed';
CREATE INDEX IF NOT EXISTS control_latest_failed_command ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'command'),(facts->>'intent_hash'),
     ((facts->>'lease_generation')::bigint) DESC, identity DESC)
    WHERE relation='control_command_idempotency' AND facts->>'lease_state'='failed';
CREATE INDEX IF NOT EXISTS control_git_release ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'target_key')) WHERE relation='control_side_effects'
    AND facts->>'effect_kind'='git_push';
CREATE INDEX IF NOT EXISTS control_connect_release ON public.publication_guards
    (store_id,(facts->>'run_id'),(right(facts->>'target_key',64))) WHERE relation='control_side_effects'
    AND facts->>'effect_kind'='connect_upload';
CREATE INDEX IF NOT EXISTS control_release_first ON public.publication_guards
    (store_id,(facts->>'first_effect_id')) WHERE relation='control_native_release_effect_basis';
CREATE INDEX IF NOT EXISTS control_release_effect ON public.publication_guards
    (store_id,(facts->>'effect_id')) WHERE relation='control_native_release_effect_basis';
CREATE INDEX IF NOT EXISTS control_command_intent ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'command'),(facts->>'intent_hash'))
    WHERE relation='control_command_idempotency';
-- A retired lease can share the intent with any number of later attempts.
-- Seek both the canonical result and the most recent failure directly.
CREATE INDEX IF NOT EXISTS control_intent_result ON public.publication_guards
    (store_id,(facts->>'principal_id'),(facts->>'command'),(facts->>'intent_hash'),
     (facts->>'lease_state'),((facts->>'lease_generation')::bigint) DESC,identity DESC)
    WHERE relation='control_command_idempotency' AND facts->>'lease_state' IN ('committed','failed');
CREATE INDEX IF NOT EXISTS control_mcp_request ON public.publication_guards
    (store_id,(facts->>'mcp_idempotency_key'))
    WHERE relation='control_command_journal' AND facts->>'result_status'='completed';
CREATE INDEX IF NOT EXISTS human_file_publications_page ON public.publication_guards
    (store_id,(facts->>'run_id'),(facts->>'published_at') DESC,(facts->>'version_id'))
    WHERE relation='record_human_file_publications';
-- Saved material is read by content address and by owner. Without these a
-- lookup would detoast every chunk body of the store.
CREATE INDEX IF NOT EXISTS human_file_chunk_address ON public.publication_guards
    (store_id,(facts->>'object_sha256'),((facts->>'ordinal')::bigint))
    WHERE relation='record_human_file_chunks';
CREATE INDEX IF NOT EXISTS human_file_component_version ON public.publication_guards
    (store_id,(facts->>'version_id'),((facts->>'ordinal')::bigint))
    WHERE relation='record_human_file_components';
CREATE INDEX IF NOT EXISTS human_file_component_object ON public.publication_guards
    (store_id,(facts->>'sha256')) WHERE relation='record_human_file_components';
CREATE INDEX IF NOT EXISTS human_presentation_request ON public.publication_guards
    (store_id,(facts->>'approval_id'),((facts->>'request_version')::bigint))
    WHERE relation='record_human_presentations';
CREATE INDEX IF NOT EXISTS control_source_order ON public.publication_guards
    (store_id,((facts->>'admission_order')::bigint) DESC)
    WHERE relation='control_review_source_release_admissions';
CREATE INDEX IF NOT EXISTS control_source_recipient ON public.publication_guards
    (store_id,(facts->>'run_id'),MD5(CASE WHEN facts->>'recipient_shape_valid'='1'
        THEN (facts->>'recipient_json')::JSONB->>'agent_execution_id' END))
    WHERE relation='control_review_source_release_admissions';
CREATE INDEX IF NOT EXISTS control_invalid_recipient ON public.publication_guards
    (store_id,(facts->>'run_id')) WHERE relation='control_review_source_release_admissions'
    AND (facts->>'recipient_shape_valid') IS DISTINCT FROM '1';

CREATE INDEX IF NOT EXISTS publication_execution_guards
    ON public.publication_guards(store_id,relation,(facts->>'agent_execution_id'));
CREATE INDEX IF NOT EXISTS publication_stage_guards
    ON public.publication_guards(store_id,relation,(facts->>'run_id'),(facts->>'stage_id'));
CREATE INDEX IF NOT EXISTS publication_scope_guards
    ON public.publication_guards(store_id,relation,(facts->>'access_scope_id'),(facts->>'sha256'));
CREATE INDEX IF NOT EXISTS publication_candidate_guards
    ON public.publication_guards(store_id,relation,(facts->>'candidate_id'));

CREATE INDEX IF NOT EXISTS publication_names ON public.publication_settlements USING GIN ((terminal->'publication'->'published_names'));
CREATE INDEX IF NOT EXISTS publication_absences ON public.publication_settlements USING GIN ((terminal->'publication'->'absences'));
CREATE INDEX IF NOT EXISTS execution_pending_order
    ON public.work_items(store_id, scheduled_at COLLATE "C", queue_rowid) WHERE status = 'pending';
CREATE INDEX IF NOT EXISTS execution_pending_invoke
    ON public.work_items(store_id, scheduled_at COLLATE "C", queue_rowid)
    WHERE status = 'pending' AND kind = 'invoke_agent';
CREATE INDEX IF NOT EXISTS execution_pending_noninvoke
    ON public.work_items(store_id, scheduled_at COLLATE "C", queue_rowid)
    WHERE status = 'pending' AND kind <> 'invoke_agent';
CREATE INDEX IF NOT EXISTS execution_running
    ON public.work_items(store_id, status, kind, run_id);
CREATE INDEX IF NOT EXISTS execution_output_history
    ON public.workflow_output_versions(store_id, run_id, generation, name);
CREATE INDEX IF NOT EXISTS execution_proof_stage
    ON public.workflow_output_proofs(store_id, stage_execution_id);

-- Creation precedes the filesystem operation. Transfer erases the one-use
-- cleanup key atomically with the durable runtime receipt. It is never a
-- publication fact, source grant, or part of the change stream.
CREATE TABLE IF NOT EXISTS public.execution_source_custody (
    store_id TEXT NOT NULL REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    scope_id TEXT NOT NULL CHECK (length(scope_id)=36),
    controller_epoch TEXT NOT NULL CHECK (length(controller_epoch)=36),
    controller_identity_json TEXT NOT NULL CHECK (length(controller_identity_json)<=8192),
    lifetime_label TEXT NOT NULL CHECK (length(lifetime_label)=36),
    runtime_root TEXT NOT NULL CHECK (runtime_root ~ '^/private/tmp/cws-[a-f0-9]{32}$'),
    custody_key BYTEA CHECK (octet_length(custody_key)=32),
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts>=0),
    next_attempt_at BIGINT NOT NULL DEFAULT 0,
    prepared_at TEXT,
    runtime_layout_json TEXT,
    execution_facts_json TEXT,
    observation_json TEXT,
    observed_at TEXT,
    completed_at BIGINT,
    PRIMARY KEY (store_id,scope_id),
    CHECK ((custody_key IS NULL) = (prepared_at IS NOT NULL)),
    CHECK ((prepared_at IS NULL) = (runtime_layout_json IS NULL)),
    CHECK ((prepared_at IS NULL) = (execution_facts_json IS NULL)),
    CHECK ((observed_at IS NULL) = (observation_json IS NULL)),
    CHECK (prepared_at IS NOT NULL OR (observed_at IS NULL AND completed_at IS NULL)),
    CHECK ((runtime_layout_json::jsonb->>'scope_id') IS NOT DISTINCT FROM
        (CASE WHEN prepared_at IS NOT NULL THEN scope_id END))
);
CREATE INDEX IF NOT EXISTS execution_source_custody_due
    ON public.execution_source_custody (store_id, next_attempt_at, scope_id)
    WHERE completed_at IS NULL;
-- A live execution can only be backed by an open, unsuperseded claim.
-- Keep the detail side of the command view proportional to active claims
-- even before PostgreSQL refreshes statistics after a burst of completions.
CREATE INDEX IF NOT EXISTS control_active_source_claim
    ON public.publication_guards (store_id,identity)
    WHERE relation='detail_artifact_source_generation_claims'
      AND facts->>'claim_state'='active' AND facts->>'closed_at' IS NULL
      AND facts->>'superseded_at' IS NULL AND facts->>'superseding_work_item_id' IS NULL
      AND facts->>'superseded_by_agent_execution_id' IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS execution_source_live_owner
    ON public.publication_guards (store_id,(facts->>'run_id'),(facts->>'agent_execution_id'))
    WHERE relation='execution_source_scopes';

-- Controller rotation is a PostgreSQL commit. Its predecessor and ordinal
-- must agree with the sealed image across an operator restore.
CREATE TABLE IF NOT EXISTS public.execution_source_epochs (
    store_id TEXT PRIMARY KEY REFERENCES public.session_stores(store_id) ON DELETE CASCADE,
    rotation BIGINT NOT NULL CHECK (rotation>0),
    prior_epoch TEXT CHECK(length(prior_epoch)=36 AND prior_epoch<>epoch),
    epoch TEXT NOT NULL CHECK (length(epoch)=36),
    identity_json TEXT NOT NULL CHECK (length(identity_json)<=8192),
    CHECK ((rotation=1)=(prior_epoch IS NULL))
);
