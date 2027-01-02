use super::*;

#[test]
fn unrelated_persistence_failures_keep_provider_contract_classification() {
    for (output_name, summary) in [("run_state", "ordinary artifact persistence failure"),
        ("implementation_plan", "control_plane_run_state_unavailable: unrelated output",),
    ] {
        let validation = TaskValidationSummary {
            output_results: vec![domain::validation::OutputValidationResult { output_name: output_name.into(),
                contract_id: None, status: domain::validation::ValidationStatus::Failed, missing_fields: Vec::new(), validation_error: Some(summary.into()),
                raw_payload_size: 0,
            }],
            contract_metadata: Vec::new(), raw_output_exists: false, failure_class: Some(domain::validation::ValidationFailureClass::PersistenceFailure),
            failure_summary: Some(summary.into()), };
        let facts = runtime_facts_for_execution_result(domain::ids::AgentExecutionId::new(),
            AgentStatus::Completed, Some(&validation), None, chrono::Utc::now(), None, None, None,);
        assert!(!is_control_plane_run_state_failure(&facts));
        assert_eq!(facts.failure_kind, Some(AgentFailureKind::InvalidOutputContract));
        assert_eq!(facts.operator_action_hint, Some(OperatorActionHint::Retry));
        assert_eq!(crate::shadow_escalation::classify_trigger_from_runtime_facts(&facts), Some("contract_output_failure"));
    }
}
