use std::str::FromStr;

use chrono::Utc;
use domain::workflow_conflict::{
    candidate_transition_hash, classify_workflow_conflict_reason,
    proposal_review_summary_v1_authority_table, proposal_review_summary_v1_field_authority,
    proposal_review_summary_v2_authority_table, proposal_review_summary_v2_field_authority,
    workflow_conflict_fingerprint, AdvisoryHintExtraction, AggregateFieldAuthority,
    CandidateTransitionEvaluation, CandidateTransitionResult, WorkflowAdvisoryRejectionRecord,
    WorkflowConflictReason, WorkflowConflictRecord, WorkflowConflictStatus,
};
use serde_json::Value;

const FIXTURE_INVENTORY: &str = include_str!("fixtures/proposal_017_fixture_inventory.json");

#[test]
fn proposal_017_conflict_enums_round_trip_surface_casing() {
    use CandidateTransitionResult as R;
    use WorkflowConflictReason as W;
    use WorkflowConflictStatus as S;
    for (reason, snake) in [
        (W::InvalidNextStageHint, "invalid_next_stage_hint"),
        (
            W::NoDeclarativeTransitionMatched,
            "no_declarative_transition_matched",
        ),
        (
            W::MultipleDeclarativeTransitionsMatchedWithoutTieBreak,
            "multiple_declarative_transitions_matched_without_tie_break",
        ),
        (
            W::RequiredArtifactOrFieldMissingForTransition,
            "required_artifact_or_field_missing_for_transition",
        ),
        (
            W::AggregateTransitionTruthConflicted,
            "aggregate_transition_truth_conflicted",
        ),
        (
            W::WorkflowConflictUnverifiable,
            "workflow_conflict_unverifiable",
        ),
        (
            W::ImplementationHandoffUnavailable,
            "implementation_handoff_unavailable",
        ),
    ] {
        assert_eq!(reason.to_string(), snake);
        assert_eq!(reason.graphql_name(), snake.to_ascii_uppercase());
        assert_eq!(W::from_str(snake).unwrap(), reason);
        assert_eq!(
            serde_json::to_value(&reason).unwrap(),
            Value::String(snake.into())
        );
    }
    for (status, snake, blocking) in [
        (S::Unresolved, "unresolved", true),
        (S::LeadMediationPending, "lead_mediation_pending", true),
        (
            S::OperatorConfirmationRequired,
            "operator_confirmation_required",
            true,
        ),
        (S::Resolved, "resolved", false),
        (S::Superseded, "superseded", false),
        (S::TerminalUnverifiable, "terminal_unverifiable", false),
    ] {
        assert_eq!(status.to_string(), snake);
        assert_eq!(status.graphql_name(), snake.to_ascii_uppercase());
        assert_eq!(status.is_current_blocking(), blocking);
        assert_eq!(S::from_str(snake).unwrap(), status);
    }
    for (res, snake) in [
        (R::Matched, "matched"),
        (R::NotMatched, "not_matched"),
        (R::MissingInput, "missing_input"),
        (R::InvalidExpression, "invalid_expression"),
        (R::EvaluationError, "evaluation_error"),
    ] {
        assert_eq!(res.to_string(), snake);
        assert_eq!(res.graphql_name(), snake.to_ascii_uppercase());
        assert_eq!(R::from_str(snake).unwrap(), res);
    }
}

#[test]
fn proposal_017_record_contracts_serialize_with_required_fields() {
    let now = Utc::now();
    let candidate = CandidateTransitionEvaluation {
        transition_id: "proposal_review_failed_refine".into(),
        condition_expression_id: Some("proposal_review_summary.pass_false".into()),
        result: CandidateTransitionResult::Matched,
        required_artifacts: vec!["proposal_review_summary".into()],
        source_artifact_ids: vec!["proposal_review_summary:latest".into()],
        source_agent_execution_id: Some("agent-exec-review-aggregate".into()),
        ..crate::test_records::test_transition_evaluation()
    };
    let conflict = WorkflowConflictRecord {
        conflict_id: "conflict-1".into(),
        conflict_fingerprint: "sha256:conflict".into(),
        run_id: "run-1".into(),
        stage_execution_id: Some("stage-1".into()),
        lineage_id: Some("lineage-1".into()),
        current_state_id: "state_4_proposal_reviewed".into(),
        operator_label: "No declarative transition matched".into(),
        candidate_transitions: vec![candidate.clone()],
        candidate_transition_hash: "sha256:candidates".into(),
        advisory_evidence_refs: vec!["run_state_projection.next_stage".into()],
        created_at: now,
        updated_at: now,
        diagnostic_redaction_tier: "operator_safe".into(),
        ..crate::test_records::workflow_conflict()
    };
    let value = serde_json::to_value(&conflict).unwrap();
    for required in [
        "conflict_id",
        "conflict_fingerprint",
        "run_id",
        "stage_execution_id",
        "lineage_id",
        "current_state_id",
        "reason",
        "operator_label",
        "status",
        "candidate_transitions",
        "candidate_transition_hash",
        "advisory_evidence_refs",
        "lead_agent_id",
        "mediation_record_id",
        "created_at",
        "updated_at",
        "resolved_at",
        "superseded_by_conflict_id",
        "resolution_record_json",
        "terminal_failure_reason",
        "diagnostic_redaction_tier",
    ] {
        assert!(value.get(required).is_some(), "missing field {required}");
    }
    let rejection = WorkflowAdvisoryRejectionRecord {
        rejection_id: "rejection-1".into(),
        run_id: "run-1".into(),
        stage_execution_id: Some("stage-1".into()),
        lineage_id: Some("lineage-1".into()),
        current_state_id: "state_4_proposal_reviewed".into(),
        selected_transition_id: candidate.transition_id,
        selected_next_state_id: candidate.to_state_id,
        advisory_next_stage_hint: Some("state_3_proposal_drafted".into()),
        advisory_next_action: Some("revise_proposal".into()),
        advisory_hint_hash: "sha256:advisory".into(),
        advisory_hint_provenance: vec![AdvisoryHintExtraction {
            source_artifact_id: "proposal_review_summary:latest".into(),
            source_agent_execution_id: Some("agent-exec-review-aggregate".into()),
            advisory_path: "$.next_stage".into(),
            raw_value_hash: "sha256:raw-advisory".into(),
            redacted_value: Some("state_3_proposal_drafted".into()),
            graph_membership_result: "absent_from_graph".into(),
            superseded_by_projection: false,
            included_in_candidate_transition_hash: true,
        }],
        graph_membership_result: "absent_from_graph".into(),
        created_at: now,
    };
    let value = serde_json::to_value(&rejection).unwrap();
    assert_eq!(
        value["advisory_hint_provenance"][0]["included_in_candidate_transition_hash"],
        true
    );
    assert_eq!(value["selected_next_state_id"], "state_5_proposal_refined");
}

#[test]
fn proposal_017_proposal_review_summary_field_authority_is_deterministic() {
    use AggregateFieldAuthority::*;
    assert_eq!(proposal_review_summary_v1_authority_table().len(), 8);
    for (field, expected) in [
        ("pass", Some(TransitionAuthoritative)),
        ("blocker_count", Some(TransitionAuthoritative)),
        ("blocking_issues", Some(TransitionAuthoritative)),
        ("required_changes", Some(TransitionAuthoritative)),
        ("decision", Some(ContradictionBearing)),
        ("next_action", Some(AdvisoryOnly)),
        ("next_stage", Some(AdvisoryOnly)),
        ("summary", Some(NonAuthoritative)),
        ("score", None),
    ] {
        assert_eq!(proposal_review_summary_v1_field_authority(field), expected);
    }
}

#[test]
fn proposal_017_proposal_review_summary_v2_field_authority_is_deterministic() {
    use AggregateFieldAuthority::*;
    assert_eq!(proposal_review_summary_v2_authority_table().len(), 8);
    for (field, expected) in [
        ("pass", Some(TransitionAuthoritative)),
        ("blocker_count", Some(TransitionAuthoritative)),
        ("blocking_issues", Some(TransitionAuthoritative)),
        ("blocking_required_changes", Some(TransitionAuthoritative)),
        ("advisory_follow_ups", Some(AdvisoryOnly)),
        ("decision", Some(ContradictionBearing)),
        ("summary", Some(NonAuthoritative)),
        ("required_changes", None),
    ] {
        assert_eq!(proposal_review_summary_v2_field_authority(field), expected);
    }
}

#[test]
fn proposal_017_conflict_reason_classification_matches_candidate_results() {
    use CandidateTransitionResult as R;
    use WorkflowConflictReason as W;
    let c = |id: &str, result: R| CandidateTransitionEvaluation {
        transition_id: id.into(),
        condition_expression_id: Some(format!("{id}.condition")),
        result,
        required_artifacts: vec!["proposal_review_summary".into()],
        ..crate::test_records::test_transition_evaluation()
    };
    assert_eq!(
        classify_workflow_conflict_reason(&[c("failed_review_refine", R::Matched)]),
        None
    );
    for (pair, expected) in [
        (
            [R::Matched, R::Matched],
            W::MultipleDeclarativeTransitionsMatchedWithoutTieBreak,
        ),
        (
            [R::MissingInput, R::NotMatched],
            W::RequiredArtifactOrFieldMissingForTransition,
        ),
        (
            [R::MissingInput, R::InvalidExpression],
            W::WorkflowConflictUnverifiable,
        ),
        (
            [R::NotMatched, R::NotMatched],
            W::NoDeclarativeTransitionMatched,
        ),
    ] {
        let [a, b] = pair;
        assert_eq!(
            classify_workflow_conflict_reason(&[
                c("failed_review_refine", a),
                c("approved_implementation", b)
            ]),
            Some(expected)
        );
    }
}

#[test]
fn proposal_017_conflict_hashes_are_stable_and_fingerprint_sorts_advisory_refs() {
    let candidates = vec![CandidateTransitionEvaluation {
        transition_id: "failed_review_refine".into(),
        condition_expression_id: Some("proposal_review_summary.pass_false".into()),
        result: CandidateTransitionResult::MissingInput,
        required_artifacts: vec!["proposal_review_summary".into()],
        missing_artifacts: vec!["proposal_review_summary".into()],
        sanitized_diagnostic: Some("Declared artifact proposal_review_summary is absent".into()),
        ..crate::test_records::test_transition_evaluation()
    }];
    let hash = candidate_transition_hash(&candidates);
    assert!(hash.starts_with("sha256:") && hash == candidate_transition_hash(&candidates));
    let (a, b) = (
        "artifact_contract_advisories.next_stage".to_string(),
        "run_state_projection.next_action".to_string(),
    );
    let fp = |refs: &[String]| {
        workflow_conflict_fingerprint(
            "run-1",
            "state_4_proposal_reviewed",
            &WorkflowConflictReason::RequiredArtifactOrFieldMissingForTransition,
            &hash,
            refs,
        )
    };
    let (fp_a, fp_b) = (fp(&[a.clone(), b.clone()]), fp(&[b, a]));
    assert!(fp_a.starts_with("sha256:") && fp_a == fp_b);
}

#[test]
fn proposal_017_phase0_fixture_inventory_names_required_groups() {
    let i: Value = serde_json::from_str(FIXTURE_INVENTORY).unwrap();
    assert_eq!(
        i["schema_version"],
        "proposal_017_phase0_fixture_inventory_v1"
    );

    let b = i["blocking_conflict_fixtures"].as_array().unwrap();
    for r in [
        "no_declarative_transition_matched",
        "multiple_declarative_transitions_matched_without_tie_break",
        "required_artifact_or_field_missing_for_transition",
        "aggregate_transition_truth_conflicted",
        "workflow_conflict_unverifiable",
        "implementation_handoff_unavailable",
    ] {
        assert!(b.iter().any(|f| f["reason"] == r) && WorkflowConflictReason::from_str(r).is_ok());
    }
    assert!(i["advisory_rejection_fixtures"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| {
            f["name"] == "d4f404b7_legal_refinement_rejects_absent_next_stage_advisory"
                && f["expected_current_conflict"] == false
                && f["expected_history_event"] == "non_blocking_advisory_rejection"
        }));
    let s = i["report_surface_fixtures"].as_array().unwrap();
    for [surface, key, field_c, enum_c] in [
        [
            "swift_report_json",
            "workflowConflict",
            "camelCase",
            "snake_case",
        ],
        [
            "mcp_reports_get",
            "workflow_conflict",
            "snake_case",
            "snake_case",
        ],
        [
            "graphql",
            "workflowConflict",
            "camelCase",
            "SCREAMING_SNAKE_CASE",
        ],
        [
            "latest_summary",
            "workflowConflict",
            "camelCase",
            "snake_case",
        ],
    ] {
        let f = s.iter().find(|f| f["surface"] == surface).unwrap();
        assert_eq!(f["object_key"], key);
        assert_eq!(f["field_casing"], field_c);
        assert_eq!(f["enum_casing"], enum_c);
    }
    let c = i["transition_cursor_resume_fixtures"].as_array().unwrap();
    for f in [
        "d4f404b7_legal_refinement_cursor_settled",
        "no_match_blocking_conflict_cursor_awaits_resolution",
        "lead_resolved_continuation_reenters_graph_settlement",
        "terminal_unverifiable_cursor_terminal_failure_reason",
        "restart_readback_prefers_cursor_and_workflow_conflict",
    ] {
        assert!(c.iter().any(|e| e == f));
    }
    let u = i["unknown_transition_input_fixtures"].as_array().unwrap();
    for [name, res] in [
        [
            "exists_unknown_artifact_invalid_expression",
            "invalid_expression",
        ],
        ["declared_absent_artifact_missing_input", "missing_input"],
    ] {
        assert!(u.iter().any(|f| f["name"] == name
            && f["expected_result"] == res
            && f["expected_match"] == false));
    }
}

#[path = "../test-support/records.rs"]
mod test_records;
