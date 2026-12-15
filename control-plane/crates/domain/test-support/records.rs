//! Shared bases for domain record literals in tests.
//!
//! Use a struct update to supply the test's identities, timestamps, statuses,
//! and other relevant values. These bases perform no I/O and use no clock or
//! random identifier generation.
//! The `test_*` scenario constructors instead own ordinary fresh IDs/clocks.
//! Fixed values and clock relationships remain explicit at callers.

// Each integration target imports this module independently and uses a subset.
#![allow(dead_code)]

use chrono::Utc;
use domain::agent::{AgentExecution, AgentOutputSettlement};
use domain::approval::Approval;
use domain::artifact::Artifact;
use domain::artifact_contracts::ActiveArtifactGenerationInput;
use domain::code_writer_completion::CodeWriterCompletionReceiptRecord;
use domain::discovery::{ExpectedOutputSpec, OutputDiscoveryDecision};
use domain::escalation::{EscalationEvent, EscalationExecutionMetadata, EscalationLedger};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ApprovalId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::LeadConflictMediationRecord;
use domain::run::{Run, RunStatus};
use domain::session::{SessionGeneration, SessionLineage};
use domain::stage::{StageExecution, StageStatus};
use domain::workflow_conflict::{CandidateTransitionEvaluation, WorkflowConflictRecord};
use uuid::Uuid;

pub(crate) fn run() -> Run {
    Run {
        id: RunId(Uuid::nil()),
        idea_id: IdeaId(Uuid::nil()),
        ..Run::default()
    }
}

pub(crate) fn idea() -> Idea {
    Idea {
        id: IdeaId(Uuid::nil()),
        ..Idea::default()
    }
}

pub(crate) fn stage_execution() -> StageExecution {
    StageExecution {
        id: StageExecutionId(Uuid::nil()),
        run_id: RunId(Uuid::nil()),
        ..StageExecution::default()
    }
}

pub(crate) fn agent_execution() -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId(Uuid::nil()),
        ..AgentExecution::default()
    }
}

pub(crate) fn escalation_ledger() -> EscalationLedger {
    EscalationLedger {
        run_id: RunId(Uuid::nil()),
        ..EscalationLedger::default()
    }
}

pub(crate) fn artifact() -> Artifact {
    Artifact {
        id: ArtifactId(Uuid::nil()),
        run_id: RunId(Uuid::nil()),
        ..Artifact::default()
    }
}

pub(crate) fn session_generation() -> SessionGeneration {
    SessionGeneration::default()
}

pub(crate) fn lead_mediation() -> LeadConflictMediationRecord {
    LeadConflictMediationRecord::default()
}

pub(crate) fn workflow_conflict() -> WorkflowConflictRecord {
    WorkflowConflictRecord::default()
}

pub(crate) fn artifact_generation() -> ActiveArtifactGenerationInput {
    ActiveArtifactGenerationInput {
        run_id: RunId(Uuid::nil()),
        artifact_id: ArtifactId(Uuid::nil()),
        output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
        ..ActiveArtifactGenerationInput::default()
    }
}

// boundary-no-op: Test-only setup preserves case inputs/assertions; APIs are unchanged.
// Scenario records own ordinary fresh identities and clocks. Explicit case values remain at callers.

pub(crate) fn test_run(idea_id: IdeaId) -> Run {
    Run {
        id: RunId::new(),
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        ..run()
    }
}

pub(crate) fn test_stage(run_id: RunId) -> StageExecution {
    StageExecution {
        id: StageExecutionId::new(),
        run_id,
        status: StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        started_at: Utc::now(),
        ..stage_execution()
    }
}

pub(crate) fn test_artifact(run_id: RunId) -> Artifact {
    Artifact {
        id: ArtifactId::new(),
        run_id,
        created_at: Utc::now(),
        ..artifact()
    }
}

pub(crate) fn test_execution(stage_execution_id: Option<StageExecutionId>) -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id,
        agent_id: "code_writer".into(),
        provider: "claude".into(),
        model: Some("sonnet".into()),
        started_at: Utc::now(),
        ..agent_execution()
    }
}

pub(crate) fn test_idea() -> Idea {
    Idea {
        id: IdeaId::new(),
        body: "body".into(),
        status: IdeaStatus::Active,
        created_at: Utc::now(),
        ..idea()
    }
}

pub(crate) fn test_generation() -> SessionGeneration {
    SessionGeneration {
        created_at: Utc::now(),
        ..session_generation()
    }
}

pub(crate) fn test_escalation_ledger(run_id: RunId) -> EscalationLedger {
    let now = Utc::now();
    EscalationLedger {
        run_id,
        created_at: now,
        updated_at: now,
        ..escalation_ledger()
    }
}

pub(crate) fn test_approval(run_id: RunId) -> Approval {
    Approval {
        id: ApprovalId::new(),
        run_id,
        stage_id: "stage_1".into(),
        requested_at: Utc::now(),
        ..Approval::default()
    }
}

pub(crate) fn test_completion_receipt(run_id: RunId) -> CodeWriterCompletionReceiptRecord {
    CodeWriterCompletionReceiptRecord {
        id: "p088-receipt".into(),
        run_id,
        session_generation_id: Some("generation-1".into()),
        original_runtime_receipt_id: Some("rr-original".into()),
        provider: "claude".into(),
        model: Some("sonnet".into()),
        completion_mode: Some("code_writer_completion_repair_turn".into()),
        activation_source: "declared_output_settlement_failed".into(),
        ingestion_boundary_failure: Some("none".into()),
        work_change_kind: Some("current_attempt_diff".into()),
        current_attempt_changed_path_count: 1,
        completion_status: "missing_required_outputs".into(),
        provider_runtime_family: Some("claude_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("present".into()),
        progress_before_handoff: Some("none".into()),
        runtime_preflight_phase: Some("ready".into()),
        repair_materialization_mode: Some("legacy_all_or_nothing".into()),
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: true,
        completion_turn_result: Some("not_attempted".into()),
        completion_text_capture_count: 1,
        completion_repair_text_status: Some("captured".into()),
        fresh_required_output_count: 1,
        missing_required_output_count: 1,
        completion_repair_turn_count: 1,
        transcript_status: Some("unavailable".into()),
        transcript_absence_reason: Some("provider_did_not_supply".into()),
        created_at: Utc::now(),
        ..Default::default()
    }
}

pub(crate) fn test_transition_evaluation() -> CandidateTransitionEvaluation {
    CandidateTransitionEvaluation {
        transition_id: "review_to_refine".into(),
        from_state_id: "state_4_proposal_reviewed".into(),
        to_state_id: "state_5_proposal_refined".into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        ..Default::default()
    }
}

pub(crate) fn test_lineage(run_id: String) -> SessionLineage {
    SessionLineage {
        id: "session-lineage-1".into(),
        run_id,
        agent_id: "code_writer".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        created_at: Utc::now(),
        ..Default::default()
    }
}

pub(crate) fn test_expected_output() -> ExpectedOutputSpec {
    ExpectedOutputSpec {
        output_name: "proposal_review".into(),
        target_path: "/tmp/run/implementation/tests-result.json".into(),
        display_label: "Proposal review".into(),
        required: true,
        max_bytes: 10 * 1024 * 1024,
        aggregate_acceptance_cap_bytes: 64 * 1024 * 1024,
        ..Default::default()
    }
}

pub(crate) fn test_discovery_decision() -> OutputDiscoveryDecision {
    OutputDiscoveryDecision {
        output_name: "proposal_review".into(),
        target_path: "implementation/self-assessment.json".into(),
        decision_at: Utc::now(),
        ..Default::default()
    }
}

pub(crate) fn test_escalation_metadata() -> EscalationExecutionMetadata {
    let now = Utc::now();
    EscalationExecutionMetadata {
        escalation_ledger_id: "ledger-runtime-advance".into(),
        tier_id: "primary_retry".into(),
        tier_kind_raw: "same_backend_retry".into(),
        trigger_raw: Some("contract_output_failure".into()),
        digest_version: Some("escalation_blocker_digest_v1".into()),
        created_at: now,
        updated_at: now,
        ..Default::default()
    }
}

pub(crate) fn test_escalation_event() -> EscalationEvent {
    EscalationEvent {
        id: "event-p058-graphql-live-fields".into(),
        escalation_ledger_id: "ledger-p058-late-frame".into(),
        event_kind_raw: "escalation.tier_selected".into(),
        tier_id: Some("primary_retry".into()),
        tier_kind_raw: Some("same_backend_retry".into()),
        trigger_raw: Some("contract_output_failure".into()),
        redaction_version: Some("redaction_v1".into()),
        created_at: Utc::now(),
        ..Default::default()
    }
}
