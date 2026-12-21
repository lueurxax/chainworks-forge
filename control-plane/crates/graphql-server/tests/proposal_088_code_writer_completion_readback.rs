#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

#[path = "support/schema.rs"]
mod schema_fixture;
use schema_fixture::make_schema;

use std::sync::Arc;

use chrono::Utc;
use db::repos::{code_writer_completion_receipts, ideas, runs, stages, work_items};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::commands::{CallerContext, CallerSurface, Command, RetryStageCmd};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::PrincipalClass;
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
use engine::work_queue::WorkQueue;

#[path = "../../../test-support/northbound/completion.rs"]
mod fixtures;

async fn setup_p088_pool_and_receipt() -> (sqlx::PgPool, RunId, StageExecutionId, AgentExecutionId, String) {
    let pool = pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone()))).await.unwrap();
    let (run_id, stage_execution_id, agent_execution_id, receipt_id) = fixtures::seed_receipt(
        &pool,
        "p088-receipt-readback",
        "terminal_response_capture_truncated_before_output",
        1,
    )
    .await;
    (pool, run_id, stage_execution_id, agent_execution_id, receipt_id)
}

fn operator_caller() -> CallerContext {
    CallerContext {
        surface: CallerSurface::Graphql,
        principal_id: "operator-p088".into(),
        principal_class: PrincipalClass::Operator,
        caller_tool: "stages.retry".into(),
        request_id: None,
        caller_class: None,
        token_id: None,
        mcp_idempotency_key: None,
        mcp_idempotency_request_hash: None,
        boundary_row_id: None,
    }
}

async fn seed_p088_source_invoke_work_item(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
) {
    let now = Utc::now();
    let source_work_item_id = format!("p088-source-invoke:{stage_execution_id}");
    work_items::enqueue(
        pool,
        &WorkItem {
            id: source_work_item_id.clone(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_code",
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "code_writer",
                "provider": "codex",
                "model": "gpt-5",
                "prompt": "write code and required outputs",
                "task_name": "code",
                "task_inputs": [],
                "task_outputs": [],
                "declared_outputs": [],
                "requested_mcp_server_ids": [],
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "code_writer",
                "worktree_write_enabled": false,
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "artifact_claim_key": {
                        "run_id": run_id.to_string(),
                        "stage_execution_id": stage_execution_id.to_string(),
                        "agent_execution_id": agent_execution_id.to_string(),
                        "source_work_item_id": source_work_item_id,
                    }
                }
            })
            .to_string(),
            status: WorkItemStatus::Failed,
            run_id: Some(run_id),
            stage_id: Some("state_code".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: Some("P088 missing required outputs".into()),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn proposal_088_targeted_retry_recovery_carries_preserved_evidence_to_activation_and_readback(
) {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, stage_execution_id, agent_execution_id, receipt_id) = seed_receipt(&pool).await;
    seed_p088_source_invoke_work_item(&pool, run_id, stage_execution_id, agent_execution_id).await;

    let handler = CommandHandler::new(pool.clone(), event_bus::new_bus(16), WorkQueue::new(pool.clone()));
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_code".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(agent_execution_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            operator_caller(),
        )
        .await
        .unwrap();
    assert!(matches!(result.result, CommandResult::StageRetryScheduled { .. }));

    let retry_item = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending)
        .expect("targeted retry should enqueue one pending InvokeAgent item");
    let retry_payload: serde_json::Value = serde_json::from_str(&retry_item.payload_json).unwrap();
    let source_agent_execution_id = agent_execution_id.to_string();
    assert_eq!(retry_payload.pointer("/p088/activation_source").and_then(serde_json::Value::as_str), Some("operator_retry_completion_recovery"));
    assert_eq!(retry_payload.pointer("/p088/operator_retry_completion_recovery").and_then(serde_json::Value::as_bool), Some(true));
    assert_eq!(retry_payload.pointer("/p088/preserved_historical_evidence_packet_path").and_then(serde_json::Value::as_str), Some(".chainworks/p088/failed-stage.json"));
    assert_eq!(retry_payload.pointer("/p088/source_agent_execution_id").and_then(serde_json::Value::as_str), Some(source_agent_execution_id.as_str()));
    assert_eq!(retry_payload.get("retry_reason").and_then(serde_json::Value::as_str), Some("operator_retry_completion_recovery"));

    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    let claimed = engine::executor::claim_next_invoke_agent_with_start(&pool).await.unwrap().expect("claimable");
    assert_eq!(claimed.work_item_id, retry_item.id);
    let claimed_item = work_items::find_by_id(&pool, &claimed.work_item_id).await.unwrap().expect("readable");
    let claimed_payload: serde_json::Value = serde_json::from_str(&claimed_item.payload_json).unwrap();
    let claimed_agent_execution_id = claimed.agent_execution_id.to_string();
    assert_eq!(claimed_payload.pointer("/p088/activation_source").and_then(serde_json::Value::as_str), Some("operator_retry_completion_recovery"));
    assert_eq!(claimed_payload.pointer("/p088/preserved_historical_evidence_packet_path").and_then(serde_json::Value::as_str), Some(".chainworks/p088/failed-stage.json"));
    assert_eq!(claimed_payload.pointer("/p058_claimed/agent_execution_id").and_then(serde_json::Value::as_str), Some(claimed_agent_execution_id.as_str()));

    let schema = make_schema(pool);
    let response = operator_request(
        &schema,
        format!(
            r#"{{ run(id: "{run_id}") {{ implementationCompletion {{ activationSource failedStageEvidencePath receiptArtifactPath nextOperatorAction {{ value raw known }} }} codeWriterCompletionReceipts {{ id agentExecutionId activationSource failedStageEvidencePath receiptArtifactPath }} }} }}"#
        ),
    )
    .await;
    assert!(response.errors.is_empty(), "graphql errors: {:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let ic = &data["run"]["implementationCompletion"];
    assert_eq!(ic["activationSource"], "p037_idle_terminalization");
    assert_eq!(ic["failedStageEvidencePath"], ".chainworks/p088/failed-stage.json");
    assert_eq!(ic["receiptArtifactPath"], ".chainworks/p088/receipt.json");
    assert_eq!(ic["nextOperatorAction"]["value"], "unknown");
    let receipt = &data["run"]["codeWriterCompletionReceipts"][0];
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["agentExecutionId"], agent_execution_id.to_string());
    assert_eq!(receipt["activationSource"], "p037_idle_terminalization");
    assert_eq!(receipt["failedStageEvidencePath"], ".chainworks/p088/failed-stage.json");
}

#[tokio::test]
async fn proposal_088_graphql_exposes_code_writer_completion_receipts_by_run_and_execution() {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, stage_execution_id, agent_execution_id, receipt_id) = seed_receipt(&pool).await;
    let schema = make_schema(pool);
    let response = operator_request(
        &schema,
        format!(
            r#"{{
              run(id: "{run_id}") {{
                implementationCompletion {{
                  status {{ value raw known }} ingestionBoundaryFailure {{ value raw known }} completionTurnResult {{ value raw known }}
                  providerRuntimeFamily completionBoundarySubtype {{ value raw known }} finalPayloadStatus runtimePreflightPhase
                  runtimeToolPathPreflightJson finalCompletionPayloadCaptureJson engineFailureEnvelopeJson repairFailureEnvelopeJson
                  failureEnvelopeAuthority repairMaterializationMode strictFinalPayloadEnabled stagedRepairSettlementEnabled
                  nextOperatorAction {{ value raw known }} completionTurnAttempted promptTemplateId freshRequiredOutputCount
                  staleRequiredOutputCount missingRequiredOutputCount controlPlaneOutputCount
                  completionTextCaptures {{ completionTextCaptureSource extractionInputTruncated }}
                }}
                codeWriterCompletionReceipts {{
                  id runId stageExecutionId agentExecutionId provider model activationSource ingestionBoundaryFailure workChangeKind
                  completionStatus failureClass providerRuntimeFamily completionBoundarySubtype finalPayloadStatus runtimePreflightPhase
                  runtimeToolPathPreflightJson engineFailureEnvelopeJson repairFailureEnvelopeJson repairMaterializationMode
                  strictFinalPayloadEnabled stagedRepairSettlementEnabled terminalResponseStatus completionTurnAttempted completionTurnResult
                  freshRequiredOutputCount staleRequiredOutputCount missingRequiredOutputCount controlPlaneOutputCount transcriptStatus transcriptAbsenceReason
                  textCaptures {{ promptKind completionTextStatus completionTextCaptureSource extractionInputTruncated extractionInputSha256 }}
                  outputDecisions {{ outputName contractId canonicalPath settlementSource validationStatus rejectionReason }}
                  settlementRows {{ outputName decision sourceGenerationOwner materializationState activePointerGenerationId rejectionReason }}
                }}
              }}
              stage(id: "{stage_execution_id}") {{ executions {{ id codeWriterCompletionReceipt {{ id agentExecutionId completionStatus completionTurnResult }} }} }}
            }}"#
        ),
    )
    .await;
    assert!(response.errors.is_empty(), "graphql errors: {:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let ic = &data["run"]["implementationCompletion"];
    assert_eq!(ic["status"]["value"], "failed");
    assert_eq!(ic["status"]["known"], true);
    assert_eq!(ic["ingestionBoundaryFailure"]["value"], "terminal_response_capture_truncated_before_output");
    assert_eq!(ic["completionTurnResult"]["value"], "unknown");
    assert_eq!(ic["completionTurnResult"]["raw"], "unknown_future_completion_result");
    assert_eq!(ic["completionTurnResult"]["known"], false);
    assert_eq!(ic["providerRuntimeFamily"], "junie_acp");
    assert_eq!(ic["completionBoundarySubtype"]["value"], "junie_repair_outputs_partially_materialized");
    assert_eq!(ic["completionBoundarySubtype"]["raw"], "junie_repair_outputs_partially_materialized");
    assert_eq!(ic["completionBoundarySubtype"]["known"], true);
    assert_eq!(ic["finalPayloadStatus"], "present");
    assert_eq!(ic["runtimePreflightPhase"], "passed");
    assert_eq!(ic["failureEnvelopeAuthority"], "provider_claim_rejected");
    let parse_json = |v: &serde_json::Value| serde_json::from_str::<serde_json::Value>(v.as_str().unwrap()).unwrap();
    assert_eq!(parse_json(&ic["engineFailureEnvelopeJson"])["schema_version"], "code_writer_engine_failure.v1");
    assert_eq!(parse_json(&ic["repairFailureEnvelopeJson"])["schema_version"], "code_writer_repair_failure.v1");
    assert_eq!(parse_json(&ic["finalCompletionPayloadCaptureJson"])["redacted_text_artifact_path"], ".chainworks/p090/final-payload.redacted.txt");
    assert_eq!(ic["repairMaterializationMode"], "staged_per_output");
    assert_eq!(ic["strictFinalPayloadEnabled"], true);
    assert_eq!(ic["stagedRepairSettlementEnabled"], true);
    assert_eq!(ic["nextOperatorAction"]["value"], "unknown");
    assert_eq!(ic["promptTemplateId"], "code_writer_completion_repair_v1");
    assert_eq!(ic["completionTextCaptures"][0]["completionTextCaptureSource"], "streamed_update_tail");

    let receipt = &data["run"]["codeWriterCompletionReceipts"][0];
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["agentExecutionId"], agent_execution_id.to_string());
    assert_eq!(receipt["activationSource"], "p037_idle_terminalization");
    assert_eq!(receipt["ingestionBoundaryFailure"], "terminal_response_capture_truncated_before_output");
    assert_eq!(receipt["workChangeKind"], "current_attempt_diff");
    assert_eq!(receipt["failureClass"], "terminal_response_completed_missing_required_outputs");
    assert_eq!(receipt["providerRuntimeFamily"], "junie_acp");
    assert_eq!(receipt["completionBoundarySubtype"], "junie_repair_outputs_partially_materialized");
    assert_eq!(receipt["runtimePreflightPhase"], "passed");
    assert!(receipt["engineFailureEnvelopeJson"].as_str().unwrap().contains("code_writer_engine_failure.v1"));
    assert!(receipt["repairFailureEnvelopeJson"].as_str().unwrap().contains("code_writer_repair_failure.v1"));
    let settlement_rows = receipt["settlementRows"].as_array().unwrap();
    assert_eq!(settlement_rows.len(), 2);
    let accepted = settlement_rows.iter().find(|r| r["outputName"] == "implementation_progress").unwrap();
    assert_eq!(accepted["decision"], "accepted");
    assert_eq!(accepted["sourceGenerationOwner"], "agent");
    assert_eq!(accepted["materializationState"], "committed");
    assert_eq!(accepted["activePointerGenerationId"], "session-generation-p090");
    let rejected = settlement_rows.iter().find(|r| r["outputName"] == "implementation_self_assessment").unwrap();
    assert_eq!(rejected["decision"], "rejected");
    assert_eq!(rejected["rejectionReason"], "malformed_json");
    assert_eq!(rejected["activePointerGenerationId"], serde_json::Value::Null);
    assert_eq!(receipt["completionTurnResult"], "unknown_future_completion_result");
    assert_eq!(receipt["freshRequiredOutputCount"], 1);
    assert_eq!(receipt["staleRequiredOutputCount"], 1);
    assert_eq!(receipt["missingRequiredOutputCount"], 1);
    assert_eq!(receipt["controlPlaneOutputCount"], 1);
    assert_eq!(receipt["transcriptAbsenceReason"], "session_reuse_without_terminal_capture");
    assert_eq!(receipt["textCaptures"][0]["completionTextCaptureSource"], "streamed_update_tail");
    assert_eq!(receipt["textCaptures"][0]["extractionInputTruncated"], true);
    assert_eq!(receipt["outputDecisions"][0]["validationStatus"], "fresh");
    assert_eq!(receipt["outputDecisions"][0]["rejectionReason"], "unknown_future_rejection");

    let execution_receipt = &data["stage"]["executions"][0]["codeWriterCompletionReceipt"];
    assert_eq!(execution_receipt["id"], receipt_id);
    assert_eq!(execution_receipt["completionTurnResult"], "unknown_future_completion_result");
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
