// boundary-no-op: shared test setup for GraphQL and MCP readback.
use chrono::Utc;
use domain::ids::RunId;
use domain::mediation::{LeadConflictMediationRecord, LeadMediationStatus};
use domain::workflow_conflict::{
    candidate_transition_hash, workflow_conflict_fingerprint, CandidateTransitionEvaluation,
    CandidateTransitionResult, WorkflowConflictReason, WorkflowConflictRecord,
    WorkflowConflictStatus,
};

pub(crate) fn make_workflow_conflict(
    run_id: RunId,
    to_state: &str,
    condition: &str,
) -> WorkflowConflictRecord {
    let candidates = vec![CandidateTransitionEvaluation {
        transition_id: format!("review_to_{to_state}"),
        from_state_id: "review".into(),
        to_state_id: to_state.into(),
        condition_expression_id: Some(condition.into()),
        result: CandidateTransitionResult::MissingInput,
        required_artifacts: vec!["proposal_review_summary".into()],
        missing_artifacts: vec!["proposal_review_summary".into()],
        missing_fields: vec![],
        source_artifact_ids: vec![],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some("proposal_review_summary is required".into()),
    }];
    let reason = WorkflowConflictReason::RequiredArtifactOrFieldMissingForTransition;
    let candidate_hash = candidate_transition_hash(&candidates);
    WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: workflow_conflict_fingerprint(
            &run_id.to_string(),
            "review",
            &reason,
            &candidate_hash,
            &[],
        ),
        run_id: run_id.to_string(),
        stage_execution_id: None,
        lineage_id: Some("lineage-p017".into()),
        current_state_id: "review".into(),
        reason,
        operator_label: "Required transition input is missing".into(),
        status: WorkflowConflictStatus::Unresolved,
        candidate_transitions: candidates,
        candidate_transition_hash: candidate_hash,
        advisory_evidence_refs: vec![],
        lead_agent_id: None,
        mediation_record_id: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: "operator_safe".into(),
    }
}

pub(crate) fn make_lead_mediation_record(
    run_id: RunId,
    conflict: &WorkflowConflictRecord,
    mediation_id: &str,
) -> LeadConflictMediationRecord {
    LeadConflictMediationRecord {
        id: mediation_id.to_string(),
        run_id: run_id.to_string(),
        conflict_id: conflict.conflict_id.clone(),
        conflict_fingerprint: conflict.conflict_fingerprint.clone(),
        lead_agent_id: "lead-agent-1".into(),
        status: LeadMediationStatus::OperatorConfirmationRequired,
        settlement_result: Some("operator_confirmed".into()),
        recovery_action: None,
        chosen_action: Some("advance".into()),
        chosen_next_state_id: Some("release".into()),
        chosen_next_state_label: Some("Release".into()),
        operator_rationale: Some("PRIVATE rationale must not leave storage".into()),
        sanitized_progress: Some("Lead mediation selected a release transition.".into()),
        validation_errors_json: Some(
            serde_json::json!([{"field": "summary", "message": "safe validation note"}])
                .to_string(),
        ),
        cost_summary_json: Some(
            serde_json::json!({
                "total_cost_cents": 42,
                "input_tokens": 100,
                "output_tokens": 25
            })
            .to_string(),
        ),
        metric_event_id: Some("metric-1".into()),
        superseded_by_event_ref: Some("event-2".into()),
        agent_execution_id: Some("agent-exec-1".into()),
        confirmation_subject_id: Some("confirmation-1".into()),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        settled_at: None,
    }
}
