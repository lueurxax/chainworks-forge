use std::sync::Arc;

use async_graphql::Request;
use chrono::Utc;
use db::pool::create_pool;
use db::repos::work_items;
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::commands::{CallerContext, CallerSurface, Command, RetryStageCmd};
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::PrincipalClass;
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

#[path = "../../../test-support/northbound/completion.rs"]
mod fixtures;

async fn seed_receipt(
    pool: &sqlx::SqlitePool,
) -> (RunId, StageExecutionId, AgentExecutionId, String) {
    fixtures::seed_receipt(
        pool,
        "p088-receipt-readback",
        "terminal_response_capture_truncated_before_output",
        1,
    )
    .await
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
    pool: &sqlx::SqlitePool,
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

fn make_schema(pool: sqlx::SqlitePool) -> graphql_server::schema::AppSchema {
    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    build_schema(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events),
    )
}

#[tokio::test]
async fn proposal_088_targeted_retry_recovery_carries_preserved_evidence_to_activation_and_readback(
) {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, stage_execution_id, agent_execution_id, receipt_id) = seed_receipt(&pool).await;
    seed_p088_source_invoke_work_item(&pool, run_id, stage_execution_id, agent_execution_id).await;

    let handler = CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    );
    // P083: request_id is now required for all RetryStage paths (including narrow retry).
    let narrow_retry_request_id = uuid::Uuid::new_v4().to_string();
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
                request_id: Some(narrow_retry_request_id),
            }),
            operator_caller(),
        )
        .await
        .unwrap();
    assert!(matches!(
        result.result,
        CommandResult::StageRetryScheduled { .. }
    ));

    let retry_item = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending
        })
        .expect("targeted retry should enqueue one pending InvokeAgent item");
    let retry_payload: serde_json::Value = serde_json::from_str(&retry_item.payload_json).unwrap();
    let source_agent_execution_id = agent_execution_id.to_string();
    assert_eq!(
        retry_payload
            .pointer("/p088/activation_source")
            .and_then(serde_json::Value::as_str),
        Some("operator_retry_completion_recovery")
    );
    assert_eq!(
        retry_payload
            .pointer("/p088/operator_retry_completion_recovery")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        retry_payload
            .pointer("/p088/preserved_historical_evidence_packet_path")
            .and_then(serde_json::Value::as_str),
        Some(".chainworks/p088/failed-stage.json")
    );
    assert_eq!(
        retry_payload
            .pointer("/p088/source_agent_execution_id")
            .and_then(serde_json::Value::as_str),
        Some(source_agent_execution_id.as_str())
    );
    assert_eq!(
        retry_payload
            .get("retry_reason")
            .and_then(serde_json::Value::as_str),
        Some("operator_retry_completion_recovery")
    );

    // The indexed scheduler cutoff intentionally admits newly enqueued work
    // after the current whole-second window has elapsed.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    let claimed = engine::executor::claim_next_invoke_agent_with_start(&pool)
        .await
        .unwrap()
        .expect("retry InvokeAgent should be claimable");
    assert_eq!(claimed.work_item_id, retry_item.id);
    let claimed_item = work_items::find_by_id(&pool, &claimed.work_item_id)
        .await
        .unwrap()
        .expect("claimed retry work item should remain readable");
    let claimed_payload: serde_json::Value =
        serde_json::from_str(&claimed_item.payload_json).unwrap();
    let claimed_agent_execution_id = claimed.agent_execution_id.to_string();
    assert_eq!(
        claimed_payload
            .pointer("/p088/activation_source")
            .and_then(serde_json::Value::as_str),
        Some("operator_retry_completion_recovery")
    );
    assert_eq!(
        claimed_payload
            .pointer("/p088/preserved_historical_evidence_packet_path")
            .and_then(serde_json::Value::as_str),
        Some(".chainworks/p088/failed-stage.json")
    );
    assert_eq!(
        claimed_payload
            .pointer("/p058_claimed/agent_execution_id")
            .and_then(serde_json::Value::as_str),
        Some(claimed_agent_execution_id.as_str())
    );

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    run(id: "{run_id}") {{
                        implementationCompletion {{
                            activationSource
                            failedStageEvidencePath
                            receiptArtifactPath
                            nextOperatorAction {{ value raw known }}
                        }}
                        codeWriterCompletionReceipts {{
                            id
                            agentExecutionId
                            activationSource
                            failedStageEvidencePath
                            receiptArtifactPath
                        }}
                    }}
                }}"#
            ))
            .data(auth::Principal::new(
                "operator",
                auth::PrincipalClass::Operator,
            )),
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    let implementation_completion = &data["run"]["implementationCompletion"];
    assert_eq!(
        implementation_completion["activationSource"],
        "p037_idle_terminalization"
    );
    assert_eq!(
        implementation_completion["failedStageEvidencePath"],
        ".chainworks/p088/failed-stage.json"
    );
    assert_eq!(
        implementation_completion["receiptArtifactPath"],
        ".chainworks/p088/receipt.json"
    );
    assert_eq!(
        implementation_completion["nextOperatorAction"]["value"],
        "unknown"
    );

    let receipt = &data["run"]["codeWriterCompletionReceipts"][0];
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["agentExecutionId"], agent_execution_id.to_string());
    assert_eq!(receipt["activationSource"], "p037_idle_terminalization");
    assert_eq!(
        receipt["failedStageEvidencePath"],
        ".chainworks/p088/failed-stage.json"
    );
}

#[tokio::test]
async fn proposal_088_graphql_exposes_code_writer_completion_receipts_by_run_and_execution() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, stage_execution_id, agent_execution_id, receipt_id) = seed_receipt(&pool).await;
    let schema = make_schema(pool);

    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    run(id: "{run_id}") {{
                        implementationCompletion {{
                            status {{ value raw known }}
                            ingestionBoundaryFailure {{ value raw known }}
                            completionTurnResult {{ value raw known }}
                            providerRuntimeFamily
                            completionBoundarySubtype {{ value raw known }}
                            finalPayloadStatus
                            runtimePreflightPhase
                            runtimeToolPathPreflightJson
                            finalCompletionPayloadCaptureJson
                            engineFailureEnvelopeJson
                            repairFailureEnvelopeJson
                            failureEnvelopeAuthority
                            repairMaterializationMode
                            strictFinalPayloadEnabled
                            stagedRepairSettlementEnabled
                            nextOperatorAction {{ value raw known }}
                            completionTurnAttempted
                            promptTemplateId
                            freshRequiredOutputCount
                            staleRequiredOutputCount
                            missingRequiredOutputCount
                            controlPlaneOutputCount
                            completionTextCaptures {{
                                completionTextCaptureSource
                                extractionInputTruncated
                            }}
                        }}
                        codeWriterCompletionReceipts {{
                            id
                            runId
                            stageExecutionId
                            agentExecutionId
                            provider
                            model
                            activationSource
                            ingestionBoundaryFailure
                            workChangeKind
                            completionStatus
                            failureClass
                            providerRuntimeFamily
                            completionBoundarySubtype
                            finalPayloadStatus
                            runtimePreflightPhase
                            runtimeToolPathPreflightJson
                            engineFailureEnvelopeJson
                            repairFailureEnvelopeJson
                            repairMaterializationMode
                            strictFinalPayloadEnabled
                            stagedRepairSettlementEnabled
                            terminalResponseStatus
                            completionTurnAttempted
                            completionTurnResult
                            freshRequiredOutputCount
                            staleRequiredOutputCount
                            missingRequiredOutputCount
                            controlPlaneOutputCount
                            transcriptStatus
                            transcriptAbsenceReason
                            textCaptures {{
                                promptKind
                                completionTextStatus
                                completionTextCaptureSource
                                extractionInputTruncated
                                extractionInputSha256
                            }}
                            outputDecisions {{
                                outputName
                                contractId
                                canonicalPath
                                settlementSource
                                validationStatus
                                rejectionReason
                            }}
                            settlementRows {{
                                outputName
                                decision
                                sourceGenerationOwner
                                materializationState
                                activePointerGenerationId
                                rejectionReason
                            }}
                        }}
                    }}
                    stage(id: "{stage_execution_id}") {{
                        executions {{
                            id
                            codeWriterCompletionReceipt {{
                                id
                                agentExecutionId
                                completionStatus
                                completionTurnResult
                            }}
                        }}
                    }}
                }}"#
            ))
            .data(auth::Principal::new(
                "operator",
                auth::PrincipalClass::Operator,
            )),
        )
        .await;

    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    let implementation_completion = &data["run"]["implementationCompletion"];
    assert_eq!(implementation_completion["status"]["value"], "failed");
    assert_eq!(implementation_completion["status"]["known"], true);
    assert_eq!(
        implementation_completion["ingestionBoundaryFailure"]["value"],
        "terminal_response_capture_truncated_before_output"
    );
    assert_eq!(
        implementation_completion["completionTurnResult"]["value"],
        "unknown"
    );
    assert_eq!(
        implementation_completion["completionTurnResult"]["raw"],
        "unknown_future_completion_result"
    );
    assert_eq!(
        implementation_completion["completionTurnResult"]["known"],
        false
    );
    assert_eq!(
        implementation_completion["providerRuntimeFamily"],
        "junie_acp"
    );
    assert_eq!(
        implementation_completion["completionBoundarySubtype"]["value"],
        "junie_repair_outputs_partially_materialized"
    );
    assert_eq!(
        implementation_completion["completionBoundarySubtype"]["raw"],
        "junie_repair_outputs_partially_materialized"
    );
    assert_eq!(
        implementation_completion["completionBoundarySubtype"]["known"],
        true
    );
    assert_eq!(implementation_completion["finalPayloadStatus"], "present");
    assert_eq!(implementation_completion["runtimePreflightPhase"], "passed");
    assert_eq!(
        implementation_completion["failureEnvelopeAuthority"],
        "provider_claim_rejected"
    );
    let engine_envelope: serde_json::Value = serde_json::from_str(
        implementation_completion["engineFailureEnvelopeJson"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        engine_envelope["schema_version"],
        "code_writer_engine_failure.v1"
    );
    let repair_envelope: serde_json::Value = serde_json::from_str(
        implementation_completion["repairFailureEnvelopeJson"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        repair_envelope["schema_version"],
        "code_writer_repair_failure.v1"
    );
    let final_payload: serde_json::Value = serde_json::from_str(
        implementation_completion["finalCompletionPayloadCaptureJson"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        final_payload["redacted_text_artifact_path"],
        ".chainworks/p090/final-payload.redacted.txt"
    );
    assert_eq!(
        implementation_completion["repairMaterializationMode"],
        "staged_per_output"
    );
    assert_eq!(implementation_completion["strictFinalPayloadEnabled"], true);
    assert_eq!(
        implementation_completion["stagedRepairSettlementEnabled"],
        true
    );
    assert_eq!(
        implementation_completion["nextOperatorAction"]["value"],
        "unknown"
    );
    assert_eq!(
        implementation_completion["promptTemplateId"],
        "code_writer_completion_repair_v1"
    );
    assert_eq!(
        implementation_completion["completionTextCaptures"][0]["completionTextCaptureSource"],
        "streamed_update_tail"
    );
    let receipt = &data["run"]["codeWriterCompletionReceipts"][0];
    assert_eq!(receipt["id"], receipt_id);
    assert_eq!(receipt["agentExecutionId"], agent_execution_id.to_string());
    assert_eq!(receipt["activationSource"], "p037_idle_terminalization");
    assert_eq!(
        receipt["ingestionBoundaryFailure"],
        "terminal_response_capture_truncated_before_output"
    );
    assert_eq!(receipt["workChangeKind"], "current_attempt_diff");
    assert_eq!(
        receipt["failureClass"],
        "terminal_response_completed_missing_required_outputs"
    );
    assert_eq!(receipt["providerRuntimeFamily"], "junie_acp");
    assert_eq!(
        receipt["completionBoundarySubtype"],
        "junie_repair_outputs_partially_materialized"
    );
    assert_eq!(receipt["runtimePreflightPhase"], "passed");
    assert!(receipt["engineFailureEnvelopeJson"]
        .as_str()
        .unwrap()
        .contains("code_writer_engine_failure.v1"));
    assert!(receipt["repairFailureEnvelopeJson"]
        .as_str()
        .unwrap()
        .contains("code_writer_repair_failure.v1"));
    let settlement_rows = receipt["settlementRows"].as_array().unwrap();
    assert_eq!(settlement_rows.len(), 2);
    let accepted = settlement_rows
        .iter()
        .find(|row| row["outputName"] == "implementation_progress")
        .unwrap();
    assert_eq!(accepted["decision"], "accepted");
    assert_eq!(accepted["sourceGenerationOwner"], "agent");
    assert_eq!(accepted["materializationState"], "committed");
    assert_eq!(
        accepted["activePointerGenerationId"],
        "session-generation-p090"
    );
    let rejected = settlement_rows
        .iter()
        .find(|row| row["outputName"] == "implementation_self_assessment")
        .unwrap();
    assert_eq!(rejected["decision"], "rejected");
    assert_eq!(rejected["rejectionReason"], "malformed_json");
    assert_eq!(
        rejected["activePointerGenerationId"],
        serde_json::Value::Null
    );
    assert_eq!(
        receipt["completionTurnResult"],
        "unknown_future_completion_result"
    );
    assert_eq!(receipt["freshRequiredOutputCount"], 1);
    assert_eq!(receipt["staleRequiredOutputCount"], 1);
    assert_eq!(receipt["missingRequiredOutputCount"], 1);
    assert_eq!(receipt["controlPlaneOutputCount"], 1);
    assert_eq!(
        receipt["transcriptAbsenceReason"],
        "session_reuse_without_terminal_capture"
    );
    assert_eq!(
        receipt["textCaptures"][0]["completionTextCaptureSource"],
        "streamed_update_tail"
    );
    assert_eq!(receipt["textCaptures"][0]["extractionInputTruncated"], true);
    assert_eq!(receipt["outputDecisions"][0]["validationStatus"], "fresh");
    assert_eq!(
        receipt["outputDecisions"][0]["rejectionReason"],
        "unknown_future_rejection"
    );

    let execution_receipt = &data["stage"]["executions"][0]["codeWriterCompletionReceipt"];
    assert_eq!(execution_receipt["id"], receipt_id);
    assert_eq!(
        execution_receipt["completionTurnResult"],
        "unknown_future_completion_result"
    );
}
