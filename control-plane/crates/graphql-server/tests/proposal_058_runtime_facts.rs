use std::sync::Arc;

use async_graphql::Request;
use chrono::Utc;
use db::repos::{
    agent_execution_discovery_diagnostics, agent_execution_runtime_facts,
    agent_retry_budget_ledger, artifact_contracts, artifacts,
};
use domain::agent::{AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement};
use domain::artifact::{Artifact, ArtifactFormat};
use domain::artifact_contracts::ActiveArtifactGenerationInput;
use domain::discovery::AgentExecutionDiscoveryDiagnostics;
use domain::escalation::{EscalationEvent, EscalationExecutionMetadata, EscalationLedger};
use domain::ids::{AgentExecutionId, ArtifactId, RunId, StageExecutionId};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

#[path = "../../../test-support/northbound/runtime_facts.rs"]
mod fixtures;
use fixtures::{
    accepted_discovery_decision, discovery_payload, stale_discovery_decision, test_pool,
};

async fn seed_execution(
    pool: &sqlx::SqlitePool,
) -> (RunId, StageExecutionId, AgentExecutionId, ArtifactId) {
    let (run, stage, agent, artifact) =
        fixtures::seed_execution(pool, "reused", Some("operator_reset"), true).await;
    (
        run,
        stage,
        agent,
        artifact.expect("GraphQL fixture requests an artifact ID"),
    )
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
async fn proposal_058_agent_execution_exposes_runtime_facts_and_session_provenance() {
    let pool = test_pool().await;

    let (run_id, stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_execution_id,
        agent_execution_id,
        Some(Utc::now() + chrono::Duration::minutes(30)),
    )
    .await
    .unwrap();
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.failure_kind_raw_debug = Some("future_provider_quota_variant".into());
    facts.failure_message_redacted = Some("limit resets 10pm (Asia/Nicosia)".into());
    facts.retry_after = Some(now);
    facts.operator_action_hint = Some(domain::agent::OperatorActionHint::WaitUntilRetryAfter);
    facts.provider_exit_status = Some(137);
    facts.transport_error_code = Some("EPIPE".into());
    facts.supervision_classification = Some("idle_hang_after_progress".into());
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    facts.valid_required_outputs = false;
    facts.late_output_count = 2;
    facts.ignored_late_output_count = 1;
    facts.session_reuse_reason = Some("same_family_within_run".into());
    facts.quota_ledger_id = Some(ledger.id.clone());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    stage(id: "{}") {{
                        id
                        executions {{
                            sessionReuseDisposition
                            sessionResetReason
                            ownerExecutionLineageId
                            sessionLineageId
                            sessionGenerationId
                            rehydratedFromCheckpointArtifactId
                            sessionReuseScope
                            sessionFamilyId
                            runtimeFacts {{
                                agentExecutionId
                                failureKind
                                failureKindRawDebug
                                failureKindVersion
                                failureMessageRedacted
                                failureMessageRedactionVersion
                                retryAfter
                                operatorActionHint
                                providerExitStatus
                                transportErrorCode
                                supervisionClassification
                                outputSettlement
                                validRequiredOutputs
                                lateOutputCount
                                ignoredLateOutputCount
                                sessionReuseReason
                                activeSessionGenerationId
                                activeGenerationMatchesExecution
                                generationStatus
                                quotaLedgerId
                                createdAt
                                updatedAt
                            }}
                        }}
                    }}
                }}"#,
                stage_execution_id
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
    let execution = &data["stage"]["executions"][0];
    assert_eq!(execution["sessionReuseDisposition"], "reused");
    assert_eq!(execution["sessionResetReason"], "operator_reset");
    assert_eq!(execution["ownerExecutionLineageId"], "lineage-owner-1");
    assert_eq!(execution["sessionLineageId"], "session-lineage-1");
    assert_eq!(execution["sessionGenerationId"], "session-generation-1");
    assert_eq!(
        execution["rehydratedFromCheckpointArtifactId"],
        "checkpoint-1"
    );
    assert_eq!(
        execution["sessionReuseScope"],
        "same_agent_family_within_run"
    );
    assert_eq!(execution["sessionFamilyId"], "family-1");

    let runtime_facts = &execution["runtimeFacts"];
    assert_eq!(
        runtime_facts["agentExecutionId"],
        agent_execution_id.to_string()
    );
    assert_eq!(runtime_facts["failureKind"], "PROVIDER_QUOTA");
    assert_eq!(
        runtime_facts["failureKindRawDebug"],
        "future_provider_quota_variant"
    );
    assert_eq!(runtime_facts["failureKindVersion"], 1);
    assert_eq!(
        runtime_facts["failureMessageRedacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(runtime_facts["retryAfter"], now.to_rfc3339());
    assert_eq!(
        runtime_facts["operatorActionHint"],
        "wait_until_retry_after"
    );
    assert_eq!(runtime_facts["providerExitStatus"], 137);
    assert_eq!(runtime_facts["transportErrorCode"], "EPIPE");
    assert_eq!(
        runtime_facts["supervisionClassification"],
        "idle_hang_after_progress"
    );
    assert_eq!(
        runtime_facts["outputSettlement"],
        "MISSING_REQUIRED_OUTPUTS"
    );
    assert_eq!(runtime_facts["validRequiredOutputs"], false);
    assert_eq!(runtime_facts["lateOutputCount"], 2);
    assert_eq!(runtime_facts["ignoredLateOutputCount"], 1);
    assert_eq!(
        runtime_facts["sessionReuseReason"],
        "same_family_within_run"
    );
    assert_eq!(
        runtime_facts["activeSessionGenerationId"],
        "session-generation-1"
    );
    assert_eq!(runtime_facts["activeGenerationMatchesExecution"], true);
    assert_eq!(runtime_facts["generationStatus"], "active");
    assert_eq!(runtime_facts["quotaLedgerId"], ledger.id);
    assert!(runtime_facts["createdAt"].is_string());
    assert!(runtime_facts["updatedAt"].is_string());
    assert_eq!(data["stage"]["id"], stage_execution_id.to_string());
    assert_eq!(data["stage"]["executions"].as_array().unwrap().len(), 1);
    assert_eq!(
        data["stage"]["executions"][0]["runtimeFacts"]["createdAt"],
        now.to_rfc3339()
    );
}

#[tokio::test]
async fn proposal_053_agent_execution_projects_discovery_reconciliation_pending() {
    let pool = test_pool().await;

    let (_run_id, stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let now = Utc::now();
    let diagnostics = AgentExecutionDiscoveryDiagnostics::from_payload(
        discovery_payload(
            agent_execution_id,
            vec![
                accepted_discovery_decision(agent_execution_id),
                stale_discovery_decision(agent_execution_id),
            ],
            now,
        ),
        now,
    );
    agent_execution_discovery_diagnostics::upsert(&pool, &diagnostics)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    stage(id: "{}") {{
                        executions {{
                            runtimeFacts {{
                                outputSettlement
                                validRequiredOutputs
                            }}
                            discoveryDiagnostics
                        }}
                    }}
                }}"#,
                stage_execution_id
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
    let execution = &data["stage"]["executions"][0];
    assert_eq!(
        execution["runtimeFacts"]["outputSettlement"],
        "VALID_OUTPUTS_FROM_COMPLETED_EXECUTION"
    );
    assert_eq!(execution["runtimeFacts"]["validRequiredOutputs"], false);
    assert_eq!(
        execution["discoveryDiagnostics"]["reconciliation_pending"],
        true
    );
    assert_eq!(
        execution["discoveryDiagnostics"]["stale_output_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        execution["discoveryDiagnostics"]["missing_required_output_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        execution["discoveryDiagnostics"]["payload"]["resume_warnings"],
        serde_json::json!(["reconciliation_pending"])
    );
    assert_eq!(
        execution["discoveryDiagnostics"]["runtime_facts_present"],
        true
    );
}

#[tokio::test]
async fn proposal_058_runtime_facts_exposes_operator_debug_on_operator_read_surface() {
    let pool = test_pool().await;

    let (_run_id, stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.failure_kind_raw_debug = Some("future_provider_quota_variant".into());
    facts.failure_message_redacted = Some("limit resets 10pm (Asia/Nicosia)".into());
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    stage(id: "{}") {{
                        executions {{
                            runtimeFacts {{
                                failureKind
                                failureKindRawDebug
                                failureMessageRedacted
                                outputSettlement
                            }}
                        }}
                    }}
                }}"#,
                stage_execution_id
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
    let runtime_facts = &data["stage"]["executions"][0]["runtimeFacts"];
    assert_eq!(runtime_facts["failureKind"], "PROVIDER_QUOTA");
    assert_eq!(
        runtime_facts["failureKindRawDebug"],
        "future_provider_quota_variant"
    );
    assert_eq!(
        runtime_facts["failureMessageRedacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(
        runtime_facts["outputSettlement"],
        "MISSING_REQUIRED_OUTPUTS"
    );

    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    agentExecutions(stageExecutionId: "{}") {{
                        runtimeFacts {{
                            failureKind
                            failureKindRawDebug
                            outputSettlement
                        }}
                    }}
                }}"#,
                stage_execution_id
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
    let runtime_facts = &data["agentExecutions"][0]["runtimeFacts"];
    assert_eq!(runtime_facts["failureKind"], "PROVIDER_QUOTA");
    assert_eq!(
        runtime_facts["failureKindRawDebug"],
        "future_provider_quota_variant"
    );
    assert_eq!(
        runtime_facts["outputSettlement"],
        "MISSING_REQUIRED_OUTPUTS"
    );
}

#[tokio::test]
async fn proposal_058_graphql_run_escalation_readback_exposes_live_parity_fields() {
    let pool = test_pool().await;

    let (run_id, _stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let now = Utc::now();

    let ledger = EscalationLedger {
        id: "ledger-p058-graphql-live-fields".into(),
        run_id,
        stage_id: "state_1".into(),
        stage_execution_id: None,
        agent_id: "code_writer".into(),
        policy_id: "policy_escalation_v1".into(),
        policy_hash: "sha256:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
            .into(),
        status_raw: "active".into(),
        current_tier_id: Some("primary_retry".into()),
        current_tier_kind_raw: Some("same_backend_retry".into()),
        chain_attempt_index: 1,
        trigger_raw: Some("contract_output_failure".into()),
        pause_reason_raw: None,
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: now,
        updated_at: now,
    };
    db::repos::escalation::insert_ledger(&pool, &ledger)
        .await
        .unwrap();

    db::repos::escalation::insert_execution_metadata(
        &pool,
        &EscalationExecutionMetadata {
            agent_execution_id,
            escalation_ledger_id: ledger.id.clone(),
            tier_id: "primary_retry".into(),
            tier_kind_raw: "same_backend_retry".into(),
            tier_attempt_index: 1,
            trigger_raw: Some("contract_output_failure".into()),
            digest_version: Some("escalation_blocker_digest_v1".into()),
            capacity_probe_counter: 0,
            created_at: now,
            updated_at: now,
            would_select_tier_id: None,
            would_select_trigger_raw: None,
            would_select_decision_json: None,
        },
    )
    .await
    .unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let decision_json = serde_json::json!({
        "policy_id": "policy_escalation_v1",
        "policy_hash": "sha256:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
        "tier_id": "primary_retry",
        "tier_kind_raw": "same_backend_retry",
        "trigger_raw": "contract_output_failure",
        "chain_attempt_index": 1,
        "redaction_version": "redaction_v1",
        "timestamp_utc": "2026-05-25T12:00:00Z"
    })
    .to_string();
    let mut tx = pool.begin().await.unwrap();
    db::repos::escalation::update_shadow_escalation_columns_tx(
        &mut tx,
        &agent_execution_id.to_string(),
        Some("primary_retry"),
        Some("contract_output_failure"),
        Some(&decision_json),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let event_payload = r#"{"digest_inputs":{"failure_kind":"contract_output_failure","output_settlement_state":"missing_required_outputs","validation_evidence_kind":"contract_validation"},"redacted_evidence_ref":"sha256:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789","waiting_retry_after_until":"2026-05-25T12:00:00Z","external_acknowledgement_ref":"ack_p058_graphql_001"}"#;
    db::repos::escalation::insert_event(
        &pool,
        &EscalationEvent {
            id: "event-p058-graphql-live-fields".into(),
            escalation_ledger_id: ledger.id.clone(),
            event_kind_raw: "escalation.tier_selected".into(),
            tier_id: Some("primary_retry".into()),
            tier_kind_raw: Some("same_backend_retry".into()),
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: None,
            payload_json: Some(event_payload.into()),
            redaction_version: Some("redaction_v1".into()),
            created_at: now,
        },
    )
    .await
    .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    runEscalationReadback(runId: "{}") {{
                        runId
                        hasActiveEscalation
                        chains {{
                            waitingRetryAfterUntil
                            externalAcknowledgementRef
                            featureFlagState
                            escalationTraceJsonRedacted
                            executionMetas {{
                                wouldSelectTierId
                                wouldSelectTriggerRaw
                                wouldSelectDecisionJson
                                digestInputs
                            }}
                        }}
                    }}
                }}"#,
                run_id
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
    let readback = &data["runEscalationReadback"];
    assert_eq!(readback["runId"], run_id.to_string());
    assert_eq!(readback["hasActiveEscalation"], true);
    let chain = &readback["chains"][0];
    assert_eq!(chain["waitingRetryAfterUntil"], "2026-05-25T12:00:00Z");
    assert_eq!(chain["externalAcknowledgementRef"], "ack_p058_graphql_001");
    assert_eq!(chain["featureFlagState"], "in_flight_continue");
    let trace: serde_json::Value =
        serde_json::from_str(chain["escalationTraceJsonRedacted"].as_str().unwrap()).unwrap();
    assert_eq!(
        trace["schema_version"],
        serde_json::json!("p058_escalation_trace_redacted_v1")
    );
    assert_eq!(trace["events"].as_array().unwrap().len(), 1);

    let meta = &chain["executionMetas"][0];
    assert_eq!(meta["wouldSelectTierId"], "primary_retry");
    assert_eq!(meta["wouldSelectTriggerRaw"], "contract_output_failure");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            meta["wouldSelectDecisionJson"].as_str().unwrap()
        )
        .unwrap()["tier_id"],
        serde_json::json!("primary_retry")
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(meta["digestInputs"].as_str().unwrap()).unwrap()
            ["failure_kind"],
        serde_json::json!("contract_output_failure")
    );
}

#[tokio::test]
async fn proposal_058_runtime_facts_marks_fresh_after_budget_as_fresh_process() {
    let pool = test_pool().await;

    let (_run_id, stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, Utc::now());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    sqlx::query("UPDATE agent_executions SET session_reuse_disposition = ?1 WHERE id = ?2")
        .bind("fresh_after_budget")
        .bind(agent_execution_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    stage(id: "{}") {{
                        executions {{
                            sessionReuseDisposition
                            runtimeFacts {{
                                freshProviderProcess
                            }}
                        }}
                    }}
                }}"#,
                stage_execution_id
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
    let execution = &data["stage"]["executions"][0];
    assert_eq!(execution["sessionReuseDisposition"], "fresh_after_budget");
    assert_eq!(execution["runtimeFacts"]["freshProviderProcess"], true);
}

#[tokio::test]
async fn proposal_058_artifact_projection_populates_source_generation_fields() {
    let pool = test_pool().await;

    let (run_id, stage_execution_id, agent_execution_id, _artifact_id) =
        seed_execution(&pool).await;
    let artifact_id = ArtifactId::new();

    artifacts::insert(
        &pool,
        &Artifact {
            id: artifact_id,
            run_id,
            stage_id: "state_1".into(),
            agent_id: "code_writer".into(),
            name: "prepush_review_report".into(),
            contract_id: "prepush_review_v1".into(),
            format: ArtifactFormat::Json,
            file_path: "/tmp/artifacts/prepush.json".into(),
            checksum_sha256: Some("sha256".into()),
            size_bytes: Some(128),
            provider: "claude".into(),
            model: Some("sonnet".into()),
            created_at: Utc::now(),
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id,
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "review/prepush.json".into(),
            raw_status: "PASS".into(),
            generation_id: "generation-1".into(),
            source_agent_execution_id: Some(agent_execution_id.to_string()),
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some("session-generation-1".into()),
            source_work_item_id: Some("work-item-1".into()),
            supersedes_generation_id: Some("generation-0".into()),
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();

    let schema = make_schema(pool);
    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    artifacts(runId: "{}") {{
                        artifactGenerationId
                        sourceAgentExecutionId
                        sourceStageExecutionId
                        sourceSessionGenerationId
                        sourceWorkItemId
                        supersedesArtifactGenerationId
                        outputSettlement
                        sourceGenerationVerified
                    }}
                }}"#,
                run_id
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
    let artifact = &data["artifacts"][0];
    assert_eq!(artifact["artifactGenerationId"], "generation-1");
    assert_eq!(
        artifact["sourceAgentExecutionId"],
        agent_execution_id.to_string()
    );
    assert_eq!(
        artifact["sourceStageExecutionId"],
        stage_execution_id.to_string()
    );
    assert_eq!(
        artifact["sourceSessionGenerationId"],
        "session-generation-1"
    );
    assert_eq!(artifact["sourceWorkItemId"], "work-item-1");
    assert_eq!(artifact["supersedesArtifactGenerationId"], "generation-0");
    assert_eq!(
        artifact["outputSettlement"],
        "VALID_OUTPUTS_FROM_COMPLETED_EXECUTION"
    );
    assert_eq!(artifact["sourceGenerationVerified"], false);
}
