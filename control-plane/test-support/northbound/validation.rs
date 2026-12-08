// boundary-no-op: shared test setup for GraphQL and MCP readback.
use chrono::Utc;
use domain::ids::{AgentExecutionId, ArtifactId, RunId, StageExecutionId};
use domain::validation::{
    ContractValidationMetadata, OutputValidationResult, RecoveryRecommendation,
    ValidationFailureClass, ValidationFailureRecord, ValidationStatus,
};

pub(crate) async fn seed_validation_attempt(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
) -> (StageExecutionId, AgentExecutionId) {
    seed_validation_attempt_with(pool, run_id, |_| None).await
}

pub(crate) async fn seed_validation_attempt_with(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    xcode_observation: impl FnOnce(AgentExecutionId) -> Option<String>,
) -> (StageExecutionId, AgentExecutionId) {
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    db::repos::stages::insert(
        pool,
        &domain::stage::StageExecution {
            id: stage_execution_id,
            run_id,
            stage_id: "stage_1".to_string(),
            label: "Stage 1".to_string(),
            status: domain::stage::StageStatus::Failed,
            iteration: 1,
            attempt_number: 1,
            settlement_kind: Some(domain::stage::StageSettlementKind::Failed),
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            owner_agent: Some("validation_agent".to_string()),
            provider: Some("system".to_string()),
            ..crate::test_records::stage_execution()
        },
    )
    .await
    .unwrap();
    db::repos::agent_executions::insert(
        pool,
        &domain::agent::AgentExecution {
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "validation_agent".to_string(),
            provider: "system".to_string(),
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
            status: domain::agent::AgentStatus::Failed,
            session_reuse_disposition: Some("reused".into()),
            session_reset_reason: Some("operator_reset".into()),
            backend_profile_id: Some("codex_with_mcp".into()),
            requested_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            predicted_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            predicted_mcp_runtime_ids_json: Some(r#"["fs-runtime"]"#.into()),
            actual_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
            actual_mcp_runtime_ids_json: Some(r#"["fs-runtime"]"#.into()),
            denied_mcp_extensions_json: Some("[]".into()),
            mcp_blocking_issues_json: Some("[]".into()),
            actual_mcp_observation_json: Some(
                r#"{"source":"provider_session_new_response"}"#.into(),
            ),
            actual_xcode_runtime_observation_json: xcode_observation(agent_execution_id),
            mcp_session_startup_latency_ms: Some(17),
            ..crate::test_records::agent_execution()
        },
    )
    .await
    .unwrap();
    (stage_execution_id, agent_execution_id)
}

pub(crate) fn validation_failure_payload(id: &str, run_id: RunId) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "timestamp": "2026-04-15T09:30:00Z",
        "agentID": "validation_agent",
        "stageID": "stage_1",
        "runID": run_id.to_string(),
        "outputResults": [{
            "outputName": "report",
            "contractID": "report_v1",
            "status": "failed",
            "missingFields": ["summary"],
            "validationError": "Missing required fields: summary",
            "rawPayloadSize": 17
        }],
        "failureSummary": "report: Missing required fields: summary",
        "failureClass": "output_contract_mismatch",
        "contractMetadata": [{
            "outputName": "report",
            "contractID": "report_v1",
            "machineFormat": "json",
            "validationMode": "strict_structured",
            "requiredFieldCount": 1,
            "rawArtifactName": "report_raw",
            "normalizedArtifactName": "report"
        }],
        "rawOutputExists": true,
        "receiptExists": false,
        "transcriptExists": true,
        "recoveryRecommendation": {
            "action": "retry_failed_agent",
            "explanation": "Retry the agent with the same inputs.",
            "source": "runtime_policy"
        }
    })
}

pub(crate) fn validation_failure_record(
    id: &str,
    artifact_id: ArtifactId,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
) -> ValidationFailureRecord {
    ValidationFailureRecord {
        id: id.to_string(),
        artifact_id,
        timestamp: chrono::DateTime::parse_from_rfc3339("2026-04-15T09:30:00Z")
            .unwrap()
            .with_timezone(&Utc),
        agent_id: "validation_agent".to_string(),
        stage_id: "stage_1".to_string(),
        stage_execution_id,
        agent_execution_id,
        run_id,
        output_results: vec![OutputValidationResult {
            output_name: "report".to_string(),
            contract_id: Some("report_v1".to_string()),
            status: ValidationStatus::Failed,
            missing_fields: vec!["summary".to_string()],
            validation_error: Some("Missing required fields: summary".to_string()),
            raw_payload_size: 17,
        }],
        failure_summary: "report: Missing required fields: summary".to_string(),
        failure_class: ValidationFailureClass::OutputContractMismatch,
        contract_metadata: vec![ContractValidationMetadata {
            output_name: "report".to_string(),
            contract_id: "report_v1".to_string(),
            machine_format: "json".to_string(),
            validation_mode: "strict_structured".to_string(),
            required_field_count: 1,
            raw_artifact_name: Some("report_raw".to_string()),
            normalized_artifact_name: Some("report".to_string()),
        }],
        raw_output_exists: true,
        receipt_exists: false,
        transcript_exists: true,
        diagnostic_artifact_paths: Vec::new(),
        recovery_recommendation: RecoveryRecommendation {
            action: "retry_failed_agent".to_string(),
            explanation: "Retry the agent with the same inputs.".to_string(),
        },
    }
}
