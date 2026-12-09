//! Shared bases for domain record literals in tests.
//!
//! Use a struct update to supply the test's identities, timestamps, statuses,
//! and other relevant values. These bases perform no I/O and use no clock or
//! random identifier generation.
//! The `test_*` scenario constructors instead own ordinary fresh IDs/clocks.
//! Fixed values and clock relationships remain explicit at callers.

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

// boundary-no-op: Test-only setup preserves case inputs/assertions; APIs are unchanged.
// Scenario records own ordinary fresh identities and clocks. Explicit case values remain at callers.

pub(crate) fn test_run(idea_id: domain::ids::IdeaId) -> domain::run::Run {
    domain::run::Run {
        id: domain::ids::RunId::new(),
        idea_id: idea_id,
        status: domain::run::RunStatus::Running,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: chrono::Utc::now(),
        ..run()
    }
}

pub(crate) fn test_stage(run_id: domain::ids::RunId) -> domain::stage::StageExecution {
    domain::stage::StageExecution {
        id: domain::ids::StageExecutionId::new(),
        run_id: run_id,
        status: domain::stage::StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        started_at: chrono::Utc::now(),
        ..stage_execution()
    }
}

pub(crate) fn test_artifact(run_id: domain::ids::RunId) -> domain::artifact::Artifact {
    domain::artifact::Artifact {
        id: domain::ids::ArtifactId::new(),
        run_id: run_id,
        created_at: chrono::Utc::now(),
        ..artifact()
    }
}

pub(crate) fn test_execution(
    stage_execution_id: Option<domain::ids::StageExecutionId>,
) -> domain::agent::AgentExecution {
    domain::agent::AgentExecution {
        id: domain::ids::AgentExecutionId::new(),
        stage_execution_id: stage_execution_id,
        agent_id: "code_writer".into(),
        provider: "claude".into(),
        model: Some("sonnet".into()),
        started_at: chrono::Utc::now(),
        ..agent_execution()
    }
}

pub(crate) fn test_idea() -> domain::idea::Idea {
    domain::idea::Idea {
        id: domain::ids::IdeaId::new(),
        body: "body".into(),
        status: domain::idea::IdeaStatus::Active,
        created_at: chrono::Utc::now(),
        ..idea()
    }
}

pub(crate) fn test_generation() -> domain::session::SessionGeneration {
    domain::session::SessionGeneration {
        created_at: chrono::Utc::now(),
        ..session_generation()
    }
}

pub(crate) fn test_escalation_ledger(
    run_id: domain::ids::RunId,
) -> domain::escalation::EscalationLedger {
    domain::escalation::EscalationLedger {
        run_id: run_id,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        ..escalation_ledger()
    }
}

pub(crate) fn test_approval(run_id: domain::ids::RunId) -> domain::approval::Approval {
    domain::approval::Approval {
        id: domain::ids::ApprovalId::new(),
        run_id: run_id,
        stage_id: "stage_1".into(),
        decision: domain::approval::ApprovalDecision::Pending,
        requested_at: chrono::Utc::now(),
        decided_at: None,
        comment: None,
        expires_at: None,
    }
}

pub(crate) fn test_completion_receipt(
    run_id: domain::ids::RunId,
) -> domain::code_writer_completion::CodeWriterCompletionReceiptRecord {
    domain::code_writer_completion::CodeWriterCompletionReceiptRecord {
        id: "p088-receipt".into(),
        run_id: run_id,
        stage_execution_id: domain::ids::StageExecutionId::new(),
        agent_execution_id: domain::ids::AgentExecutionId::new(),
        session_generation_id: Some("generation-1".into()),
        original_runtime_receipt_id: Some("rr-original".into()),
        completion_repair_runtime_receipt_id: None,
        provider: "claude".into(),
        model: Some("sonnet".into()),
        completion_mode: Some("code_writer_completion_repair_turn".into()),
        published_at: None,
        activation_source: "declared_output_settlement_failed".into(),
        ingestion_boundary_failure: Some("none".into()),
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: None,
        post_prompt_worktree_fingerprint_path: None,
        pre_prompt_worktree_fingerprint_sha256: None,
        post_prompt_worktree_fingerprint_sha256: None,
        current_attempt_changed_path_count: 1,
        preexisting_dirty_path_count: 0,
        completion_status: "missing_required_outputs".into(),
        failure_class: None,
        provider_runtime_family: Some("claude_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("present".into()),
        progress_before_handoff: Some("none".into()),
        runtime_preflight_phase: Some("ready".into()),
        runtime_tool_path_preflight_json: None,
        final_completion_payload_capture_json: None,
        engine_failure_envelope_json: None,
        repair_failure_envelope_json: None,
        repair_materialization_summary_json: None,
        repair_materialization_mode: Some("legacy_all_or_nothing".into()),
        strict_final_payload_enabled: false,
        staged_repair_settlement_enabled: false,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: true,
        completion_turn_result: Some("not_attempted".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: Some("captured".into()),
        completion_repair_raw_text_artifact_path: None,
        completion_repair_redacted_text_artifact_path: None,
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 1,
        stale_required_output_count: 0,
        missing_required_output_count: 1,
        control_plane_output_count: 0,
        completion_repair_turn_count: 1,
        generic_repair_turn_count: 0,
        missing_outputs: vec![],
        stale_outputs: Vec::new(),
        transcript_status: Some("unavailable".into()),
        transcript_absence_reason: Some("provider_did_not_supply".into()),
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at: chrono::Utc::now(),
    }
}

pub(crate) fn test_transition_evaluation(
) -> domain::workflow_conflict::CandidateTransitionEvaluation {
    domain::workflow_conflict::CandidateTransitionEvaluation {
        transition_id: "review_to_refine".into(),
        from_state_id: "state_4_proposal_reviewed".into(),
        to_state_id: "state_5_proposal_refined".into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: domain::workflow_conflict::CandidateTransitionResult::NotMatched,
        required_artifacts: Vec::new(),
        missing_artifacts: vec![],
        missing_fields: vec![],
        source_artifact_ids: vec![],
        source_agent_execution_id: None,
        sanitized_diagnostic: None,
    }
}

pub(crate) fn test_lineage(run_id: String) -> domain::session::SessionLineage {
    domain::session::SessionLineage {
        id: "session-lineage-1".into(),
        run_id: run_id,
        agent_id: "code_writer".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: None,
        active_generation_id: None,
        created_at: chrono::Utc::now(),
        closed_at: None,
    }
}

pub(crate) fn test_expected_output() -> domain::discovery::ExpectedOutputSpec {
    domain::discovery::ExpectedOutputSpec {
        output_name: "proposal_review".to_string(),
        output_role: domain::discovery::ExpectedOutputRole::Machine,
        target_path: "/tmp/run/implementation/tests-result.json".to_string(),
        companion_of: None,
        display_label: "Proposal review".to_string(),
        contract_id: None,
        required: true,
        reuse_policy: domain::discovery::OutputReusePolicy::MustProduce,
        max_bytes: 10 * 1024 * 1024,
        aggregate_acceptance_cap_bytes: 64 * 1024 * 1024,
        authorized_roots: Vec::new(),
        source_generation_owner: domain::discovery::SourceGenerationOwner::Agent,
    }
}

pub(crate) fn test_discovery_decision() -> domain::discovery::OutputDiscoveryDecision {
    domain::discovery::OutputDiscoveryDecision {
        output_name: "proposal_review".into(),
        output_role: domain::discovery::ExpectedOutputRole::Machine,
        target_path: "implementation/self-assessment.json".into(),
        companion_of: None,
        status: domain::discovery::OutputDiscoveryStatus::Accepted,
        reason: domain::discovery::OutputDiscoveryReason::StaleExpectedOutput,
        provenance: None,
        canonical_path: None,
        root_class: None,
        baseline_status: None,
        size_bytes: None,
        content_digest: None,
        max_bytes_applied: None,
        aggregate_bytes_after_acceptance: None,
        accepted_payload_ref: None,
        accepted_bytes_sha256: None,
        generated_by: None,
        diagnostics: std::collections::BTreeMap::new(),
        decision_at: chrono::Utc::now(),
    }
}

pub(crate) fn test_escalation_metadata() -> domain::escalation::EscalationExecutionMetadata {
    domain::escalation::EscalationExecutionMetadata {
        agent_execution_id: domain::ids::AgentExecutionId::new(),
        escalation_ledger_id: "ledger-runtime-advance".into(),
        tier_id: "primary_retry".into(),
        tier_kind_raw: "same_backend_retry".into(),
        tier_attempt_index: 0,
        trigger_raw: Some("contract_output_failure".into()),
        digest_version: Some("escalation_blocker_digest_v1".into()),
        capacity_probe_counter: 0,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        would_select_tier_id: None,
        would_select_trigger_raw: None,
        would_select_decision_json: None,
    }
}

pub(crate) fn test_escalation_event() -> domain::escalation::EscalationEvent {
    domain::escalation::EscalationEvent {
        id: "event-p058-graphql-live-fields".into(),
        escalation_ledger_id: "ledger-p058-late-frame".into(),
        event_kind_raw: "escalation.tier_selected".to_string(),
        tier_id: Some("primary_retry".to_string()),
        tier_kind_raw: Some("same_backend_retry".to_string()),
        trigger_raw: Some("contract_output_failure".to_string()),
        pause_reason_raw: None,
        payload_json: None,
        redaction_version: Some("redaction_v1".to_string()),
        created_at: chrono::Utc::now(),
    }
}
