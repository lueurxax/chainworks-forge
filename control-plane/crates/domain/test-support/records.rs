//! Shared bases for domain record literals in tests.
//!
//! Use a struct update to supply the test's identities, timestamps, statuses,
//! and other relevant values. These bases perform no I/O and use no clock or
//! random identifier generation.

// Each integration target imports this module independently and uses a subset.
#![allow(dead_code)]

use chrono::DateTime;
use domain::agent::{AgentExecution, AgentOutputSettlement, AgentStatus};
use domain::artifact::{Artifact, ArtifactFormat};
use domain::artifact_contracts::ActiveArtifactGenerationInput;
use domain::escalation::EscalationLedger;
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::{LeadConflictMediationRecord, LeadMediationStatus};
use domain::run::{Run, RunStatus};
use domain::session::{SessionGeneration, SessionGenerationStatus};
use domain::stage::{StageExecution, StageStatus};
use domain::workflow_conflict::{
    WorkflowConflictReason, WorkflowConflictRecord, WorkflowConflictStatus,
};
use uuid::Uuid;

pub(crate) fn run() -> Run {
    Run {
        id: RunId(Uuid::nil()),
        idea_id: IdeaId(Uuid::nil()),
        status: RunStatus::Pending,
        workflow_id: String::new(),
        workflow_title: String::new(),
        workspace_root: String::new(),
        artifact_root: String::new(),
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: None,
        workflow_yaml_path: None,
        agent_catalog_yaml_path: None,
        worktree_root: None,
        base_branch: None,
        base_revision: None,
        target_branch: None,
        delivery_configuration_json: None,
        delivery_preflight_json: None,
        workflow_family: None,
        project_key: None,
        risk_class: None,
        stack: None,
        workflow_snapshot_hash: None,
        catalog_snapshot_hash: None,
        workflow_snapshot_json: None,
        catalog_snapshot_json: None,
        drift_detected_at: None,
        drift_details_json: None,
        chainworks_meta_root: None,
        review_routing_json: None,
        closeout_readiness_mode: None,
    }
}

pub(crate) fn idea() -> Idea {
    Idea {
        id: IdeaId(Uuid::nil()),
        title: String::new(),
        body: String::new(),
        workspace_root_path: None,
        project_key: None,
        status: IdeaStatus::Draft,
        created_at: DateTime::UNIX_EPOCH,
        archived_at: None,
    }
}

pub(crate) fn stage_execution() -> StageExecution {
    StageExecution {
        id: StageExecutionId(Uuid::nil()),
        run_id: RunId(Uuid::nil()),
        stage_id: String::new(),
        label: String::new(),
        status: StageStatus::Pending,
        iteration: 0,
        attempt_number: 0,
        settlement_kind: None,
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        owner_agent: None,
        provider: None,
        model: None,
        stage_type: None,
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    }
}

pub(crate) fn agent_execution() -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId(Uuid::nil()),
        stage_execution_id: None,
        agent_id: String::new(),
        provider: String::new(),
        model: None,
        started_at: DateTime::UNIX_EPOCH,
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: None,
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    }
}

pub(crate) fn escalation_ledger() -> EscalationLedger {
    EscalationLedger {
        id: String::new(),
        run_id: RunId(Uuid::nil()),
        stage_id: String::new(),
        stage_execution_id: None,
        agent_id: String::new(),
        policy_id: String::new(),
        policy_hash: String::new(),
        status_raw: String::new(),
        current_tier_id: None,
        current_tier_kind_raw: None,
        chain_attempt_index: 0,
        trigger_raw: None,
        pause_reason_raw: None,
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
    }
}

pub(crate) fn artifact() -> Artifact {
    Artifact {
        id: ArtifactId(Uuid::nil()),
        run_id: RunId(Uuid::nil()),
        stage_id: String::new(),
        agent_id: String::new(),
        name: String::new(),
        contract_id: String::new(),
        format: ArtifactFormat::Json,
        file_path: String::new(),
        checksum_sha256: None,
        size_bytes: None,
        provider: String::new(),
        model: None,
        created_at: DateTime::UNIX_EPOCH,
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    }
}

pub(crate) fn session_generation() -> SessionGeneration {
    SessionGeneration {
        id: String::new(),
        lineage_id: String::new(),
        generation: 0,
        invocation_owner_key: String::new(),
        provider_session_id: None,
        binding_fingerprint: String::new(),
        rehydrated_from_checkpoint_artifact_id: None,
        working_directory: String::new(),
        workspace_mode: String::new(),
        runtime_provider: String::new(),
        runtime_model: String::new(),
        status: SessionGenerationStatus::Active,
        turn_count: 0,
        estimated_input_tokens: 0,
        latest_cached_input_tokens: None,
        latest_output_tokens: None,
        latest_model_context_window: None,
        cumulative_prompt_tokens: 0,
        cumulative_cost_cents: 0,
        created_at: DateTime::UNIX_EPOCH,
        last_activity_at: None,
        ended_at: None,
        end_reason: None,
    }
}

pub(crate) fn lead_mediation() -> LeadConflictMediationRecord {
    LeadConflictMediationRecord {
        id: String::new(),
        run_id: String::new(),
        conflict_id: String::new(),
        conflict_fingerprint: String::new(),
        lead_agent_id: String::new(),
        status: LeadMediationStatus::Pending,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: None,
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
        settled_at: None,
    }
}

pub(crate) fn workflow_conflict() -> WorkflowConflictRecord {
    WorkflowConflictRecord {
        conflict_id: String::new(),
        conflict_fingerprint: String::new(),
        run_id: String::new(),
        stage_execution_id: None,
        lineage_id: None,
        current_state_id: String::new(),
        reason: WorkflowConflictReason::NoDeclarativeTransitionMatched,
        operator_label: String::new(),
        status: WorkflowConflictStatus::Unresolved,
        candidate_transitions: Vec::new(),
        candidate_transition_hash: String::new(),
        advisory_evidence_refs: Vec::new(),
        lead_agent_id: None,
        mediation_record_id: None,
        created_at: DateTime::UNIX_EPOCH,
        updated_at: DateTime::UNIX_EPOCH,
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: String::new(),
    }
}

pub(crate) fn artifact_generation() -> ActiveArtifactGenerationInput {
    ActiveArtifactGenerationInput {
        run_id: RunId(Uuid::nil()),
        artifact_id: ArtifactId(Uuid::nil()),
        contract_id: String::new(),
        canonical_path: String::new(),
        raw_path: String::new(),
        raw_status: String::new(),
        generation_id: String::new(),
        source_agent_execution_id: None,
        source_stage_execution_id: None,
        source_session_generation_id: None,
        source_work_item_id: None,
        supersedes_generation_id: None,
        output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
        partial: false,
        warnings: Vec::new(),
    }
}
