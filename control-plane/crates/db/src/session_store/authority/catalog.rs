//! Fixed relation and key names. Never interpolate identifiers from a replay log.
pub(super) struct Table {
    pub local: &'static str,
    pub remote: &'static str,
    pub columns: &'static str,
    pub keys: &'static str,
}

pub(super) const TABLES: &[Table] = &[
    Table {
        local: "work_items",
        remote: "work_items",
        columns: "id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,started_at,completed_at,failed_at,attempt_count,last_error,worktree_access_mode,worktree_resource_key,queue_rowid,transition_export_sha256",
        keys: "id",
    },
    Table {
        local: "workflow_output_objects",
        remote: "workflow_output_objects",
        columns: "sha256,size_bytes,inline_body",
        keys: "sha256",
    },
    Table {
        local: "workflow_output_generations",
        remote: "workflow_output_generations",
        columns: "run_id,generation,stage_execution_id,agent_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at",
        keys: "run_id,generation",
    },
    Table {
        local: "workflow_output_versions",
        remote: "workflow_output_versions",
        columns: "run_id,generation,name,sha256,next_stage_hint,next_action_hint",
        keys: "run_id,name,generation",
    },
    Table {
        local: "workflow_output_absences",
        remote: "workflow_output_absences",
        columns: "run_id,name,generation",
        keys: "run_id,name,generation",
    },
    Table {
        local: "workflow_output_submissions",
        remote: "workflow_output_submissions",
        columns: "run_id,stage_execution_id,agent_execution_id,task_name,expected_generation,idempotency_key,request_hash,output_hashes_json,created_at,received_at_ms",
        keys: "run_id,agent_execution_id",
    },
    Table {
        local: "workflow_output_submission_origins",
        remote: "workflow_output_submission_origins",
        columns: "run_id,agent_execution_id,stage_execution_id,source_work_item_id,task_payload_json",
        keys: "run_id,agent_execution_id",
    },
    Table {
        local: "workflow_output_recovery_sources",
        remote: "workflow_output_recovery_sources",
        columns: "run_id,agent_execution_id,stage_execution_id,source_work_item_id,source_agent_execution_id,expected_generation",
        keys: "run_id,agent_execution_id",
    },
    Table {
        local: "workflow_output_input_provenance",
        remote: "workflow_output_input_provenance",
        columns: "run_id,generation,name,kind,source_generation,source_sha256,basis_json",
        keys: "run_id,generation,name",
    },
    Table {
        local: "workflow_output_approval_link_intents",
        remote: "workflow_output_approval_link_intents",
        columns: "run_id,stage_execution_id,operation,idempotency_key,basis_sha256,basis_json,expected_generation,approval_id,requested_at",
        keys: "run_id,stage_execution_id,operation",
    },
    Table {
        local: "workflow_output_proofs",
        remote: "workflow_output_proofs",
        columns: "run_id,stage_execution_id,agent_execution_id,base_generation,name,sha256,byte_length,created_at,accepted_generation",
        keys: "run_id,stage_execution_id,agent_execution_id,base_generation,name",
    },
    Table {
        local: "workflow_approval_versions",
        remote: "workflow_approval_versions",
        columns: "approval_id,run_id,generation,observed_generation",
        keys: "approval_id",
    },
    Table {
        local: "workflow_diagnostics",
        remote: "workflow_diagnostics",
        columns: "artifact_id,sha256",
        keys: "artifact_id",
    },
    Table {
        local: "review_storage_candidates",
        remote: "publication_candidates",
        columns: "candidate_id,run_id,route_epoch,expected_generation,idempotency_key,request_hash,manifest_hash,lease_until_ms,state,manifest_json,gc_retry_after_ms",
        keys: "candidate_id",
    },
    Table {
        local: "review_storage_candidate_objects",
        remote: "publication_candidate_objects",
        columns: "candidate_id,access_scope_id,sha256",
        keys: "candidate_id,access_scope_id,sha256",
    },
    Table {
        local: "review_storage_acceptances",
        remote: "publication_acceptances",
        columns: "event_id,run_id,generation,candidate_id,manifest_hash,request_hash,receipt_json,route_epoch,accepted_at_ms",
        keys: "event_id",
    },
    Table {
        local: "review_storage_locations",
        remote: "publication_locations",
        columns: "run_id,name,generation,candidate_id,access_scope_id,sha256,size_bytes,mime_type",
        keys: "run_id,name,generation",
    },
    Table {
        local: "review_storage_decisions",
        remote: "publication_decisions",
        columns: "run_id,generation,name,decision_id,fragment_id,candidate_id,selector,source_sha256,access_scope_id,sha256,size_bytes,mime_type",
        keys: "run_id,name,generation,decision_id",
    },
];
