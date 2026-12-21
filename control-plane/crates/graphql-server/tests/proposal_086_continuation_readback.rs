#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/pool.rs"]
mod pool_fixture;
#[path = "support/schema.rs"]
mod schema_fixture;

use pool_fixture::test_pool;
use schema_fixture::make_schema;

use async_graphql::Request;
use chrono::Utc;
use db::repos::{agent_work_continuations, ideas, runs, sessions, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::continuation::ResurrectionPhase;
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use domain::session::{SessionGeneration, SessionLineage};
use domain::stage::{StageExecution, StageStatus};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        workflow_id: "proposal-086".into(),
        workflow_title: "P086".into(),
        current_state: Some("state_10_implementation_refined".into()),
        worktree_root: Some("/tmp/ws/.chainworks/worktrees/p086".into()),
        chainworks_meta_root: Some("/tmp/ws/.chainworks/runs/p086".into()),
        ..crate::test_records::test_run(idea_id)
    }
}

async fn seed_continuation_readback(pool: &sqlx::PgPool) -> (RunId, StageExecutionId, AgentExecutionId, String) {
    let (idea_id, run_id, stage_execution_id, agent_execution_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new(), AgentExecutionId::new());
    let (lin_id, gen_id, continuation_id, now) = ("p086-lineage".to_string(), "p086-generation-1".to_string(), "p086-continuation-readback".to_string(), Utc::now());
    ideas::insert(pool, &Idea { id: idea_id, title: "P086 idea".into(), body: "Body".into(), created_at: now, ..crate::test_records::test_idea() }).await.unwrap();
    runs::insert(pool, &make_run(run_id, idea_id)).await.unwrap();
    stages::insert(pool, &StageExecution {
        id: stage_execution_id, stage_id: "state_10_implementation_refined".into(),
        label: "Implementation refined".into(), status: StageStatus::Completed, iteration: 10,
        started_at: now, completed_at: Some(now), owner_agent: Some("code_writer".into()),
        provider: Some("claude".into()), model: Some("claude-sonnet".into()), stage_type: Some("agent".into()),
        ..crate::test_records::test_stage(run_id)
    }).await.unwrap();
    sessions::insert_lineage(pool, &SessionLineage {
        id: lin_id.clone(), lineage_id: "lineage-code-writer".into(), session_reuse_scope: "run".into(),
        session_family_id: Some("family-code-writer".into()), active_generation_id: Some(gen_id.clone()),
        created_at: now, closed_at: None, ..crate::test_records::test_lineage(run_id.to_string())
    }).await.unwrap();
    sessions::insert_generation(pool, &SessionGeneration {
        id: gen_id.clone(), lineage_id: lin_id.clone(), generation: 1,
        invocation_owner_key: "code_writer:state_10".into(), provider_session_id: Some("provider-session-p086".into()),
        binding_fingerprint: "binding-p086".into(), working_directory: "/tmp/ws/.chainworks/worktrees/p086".into(),
        workspace_mode: "worktree".into(), runtime_provider: "claude".into(), runtime_model: "claude-sonnet".into(),
        turn_count: 1, estimated_input_tokens: 100, latest_output_tokens: Some(20),
        cumulative_prompt_tokens: 100, cumulative_cost_cents: 1, created_at: now, last_activity_at: Some(now),
        ..crate::test_records::test_generation()
    }).await.unwrap();
    db::repos::agent_executions::insert(pool, &AgentExecution {
        id: agent_execution_id, model: Some("claude-sonnet".into()), started_at: now, completed_at: Some(now),
        status: AgentStatus::Completed, session_lineage_id: Some(lin_id), session_generation_id: Some(gen_id),
        session_reuse_scope: Some("run".into()), session_family_id: Some("family-code-writer".into()),
        session_reuse_disposition: Some("reused".into()), backend_profile_id: Some("claude_code_writer_acp".into()),
        owner_kind: Some("stage_execution".into()), owner_id: Some(stage_execution_id.to_string()),
        ..crate::test_records::test_execution(Some(stage_execution_id))
    }).await.unwrap();
    let admission = agent_work_continuations::ContinuationAdmission {
        continuation_id: continuation_id.clone(), command_journal_id: "p086-command-readback".into(),
        run_id: run_id.to_string(), stage_execution_id: stage_execution_id.to_string(),
        agent_execution_id: agent_execution_id.to_string(), mode: "provider_session_resurrection".into(),
        trigger_kind: "operator_mcp".into(), idempotency_scope: format!("{run_id}:{agent_execution_id}"),
        idempotency_key: "p086-readback-key".into(),
        request_fingerprint_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        lead_decision_artifact_id: None, lead_decision_artifact_sha256: None,
        continuation_instruction_sha256: None, budget_json: Some(r#"{"max_turns":1}"#.into()),
        caller_principal_id: "operator".into(), caller_surface: "mcp".into(),
        caller_principal_class: "operator".into(), caller_tool: "agents.continue_work".into(),
        created_at: now.to_rfc3339(),
    };
    assert!(matches!(
        agent_work_continuations::admit_continuation_atomic(pool, &admission, r#"{"tool":"agents.continue_work"}"#).await.unwrap(),
        agent_work_continuations::AtomicAdmissionOutcome::Accepted
    ), "expected accepted continuation admission");
    agent_work_continuations::set_canonical_request_artifact(pool, &continuation_id, "artifact:p086:canonical-request").await.unwrap();
    agent_work_continuations::set_evidence_artifact_ids(pool, &continuation_id, Some("artifact:p086:attach-receipt"), Some("artifact:p086:evidence-bundle"), Some("artifact:p086:worktree-readback"), Some("artifact:p086:report")).await.unwrap();
    agent_work_continuations::settle_with_artifacts(pool, &continuation_id, "succeeded", None, "artifact:p086:response", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "artifact:p086:result").await.unwrap();
    agent_work_continuations::update_resurrection_phase(pool, &continuation_id, ResurrectionPhase::Completed, None).await.unwrap();
    let (r_str, s_str, a_str) = (run_id.to_string(), stage_execution_id.to_string(), agent_execution_id.to_string());
    for (metric_name, labels, value) in [
        ("continuation_settlement_total", serde_json::json!({"mode": "provider_session_resurrection", "trigger_kind": "operator_mcp", "terminal_status": "succeeded"}), 1),
        ("continuation_fresh_session_avoided_total", serde_json::json!({"outcome": "reused_existing_session"}), 1),
        ("continuation_changed_files_total", serde_json::json!({"terminal_status": "succeeded"}), 2),
        ("continuation_tests_or_gates_total", serde_json::json!({"terminal_status": "succeeded"}), 2),
        ("continuation_tests_passed_total", serde_json::json!({"terminal_status": "succeeded"}), 1),
        ("continuation_useful_progress_total", serde_json::json!({"terminal_status": "succeeded"}), 1),
        ("continuation_followup_validation_total", serde_json::json!({"validation_outcome": "success"}), 1),
        ("continuation_time_saved_seconds", serde_json::json!({"estimate_source": "fresh_retry_estimate_seconds"}), 120),
        ("continuation_provider_session_budget_input_tokens_total", serde_json::json!({"budget_dimension": "input_tokens"}), 100),
        ("continuation_provider_session_budget_output_tokens_total", serde_json::json!({"budget_dimension": "output_tokens"}), 40),
        ("continuation_provider_session_budget_cached_input_tokens_total", serde_json::json!({"budget_dimension": "cached_input_tokens"}), 20),
        ("continuation_provider_session_budget_cost_cents_total", serde_json::json!({"budget_dimension": "cost_cents"}), 7),
        ("continuation_resurrection_total", serde_json::json!({"resurrection_status": "unsupported"}), 1),
        ("provider_session_resurrection_prompt_sent_total", serde_json::json!({"mode": "provider_session_resurrection", "outcome": "prompt_sent"}), 1),
    ] {
        agent_work_continuations::record_p086_continuation_metric_event(pool, Some(&r_str), Some(&s_str), Some(&a_str), Some(&continuation_id), metric_name, labels, value).await.unwrap();
    }
    (run_id, stage_execution_id, agent_execution_id, continuation_id)
}

#[tokio::test]
async fn p086_graphql_continuation_readback_exposes_terminal_fields_without_mutation() {
    let pool = test_pool().await;
    let (run_id, _, agent_execution_id, continuation_id) = seed_continuation_readback(&pool).await;
    let schema = make_schema(pool);
    let sdl = schema.sdl();
    assert!(!sdl.contains("continueWork(") && !sdl.contains("agentsContinueWork("), "P086 must remain read-only over GraphQL");
    let response = operator_request(&schema, format!(
        r#"{{ continuationStatus(agentExecutionId: "{agent_execution_id}") {{ freshnessState active {{ id }} history {{ id runId stageExecutionId agentExecutionId modeRaw modeDisplay triggerKindRaw triggerKindDisplay statusRaw statusDisplay isTerminal resurrectionPhase requestFingerprintSha256 canonicalRequestArtifactId attachReceiptArtifactId evidenceBundleArtifactId worktreeReadbackArtifactId continuationReportArtifactId responseFingerprintSha256 responseArtifactId resultOrNoProgressArtifactId }} }} continuationCandidates(runId: "{run_id}") {{ freshnessState candidates {{ agentExecutionId runId stageExecutionId agentRole statusRaw statusDisplay eligible disabledReason providerSessionId }} }} continuationMetricsSummary(runId: "{run_id}") {{ runId admissionTotal acceptedTotal successTotal freshSessionAvoidedTotal operatorMcpTotal changedFilesTotal testsOrGatesTotal terminalTotal usefulProgressTotal usefulProgressRate noProgressRate testsPassedAfterContinuationTotal followupValidationTotal followupValidationSuccessTotal followupValidationSuccessRate operatorMcpSuccessTotal operatorMcpSuccessRate timeSavedSecondsTotal timeSavedSampleCount averageTimeSavedSeconds providerSessionBudgetInputTokensTotal providerSessionBudgetOutputTokensTotal providerSessionBudgetCachedInputTokensTotal providerSessionBudgetCostCentsTotal providerSessionResurrectionAttachSuccessTotal providerSessionResurrectionAttachFailureTotal providerSessionResurrectionPromptSentTotal resurrectionUnsupportedTotal }} continuations(runId: "{run_id}") {{ id statusRaw responseArtifactId continuationReportArtifactId }} }}"#
    )).await;
    assert!(response.errors.is_empty(), "GraphQL continuation readback failed: {:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let status = &data["continuationStatus"];
    assert_eq!(status["freshnessState"], "live");
    assert!(status["active"].is_null(), "terminal row must not be active");
    let row = &status["history"][0];
    for (k, v) in [
        ("id", continuation_id.as_str()), ("modeRaw", "provider_session_resurrection"),
        ("modeDisplay", "Provider Session Resurrection"), ("triggerKindRaw", "operator_mcp"),
        ("triggerKindDisplay", "Operator MCP"), ("statusRaw", "succeeded"), ("statusDisplay", "Succeeded"),
        ("resurrectionPhase", "completed"),
        ("requestFingerprintSha256", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ("canonicalRequestArtifactId", "artifact:p086:canonical-request"),
        ("attachReceiptArtifactId", "artifact:p086:attach-receipt"),
        ("evidenceBundleArtifactId", "artifact:p086:evidence-bundle"),
        ("worktreeReadbackArtifactId", "artifact:p086:worktree-readback"),
        ("continuationReportArtifactId", "artifact:p086:report"),
        ("responseFingerprintSha256", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        ("responseArtifactId", "artifact:p086:response"), ("resultOrNoProgressArtifactId", "artifact:p086:result"),
    ] { assert_eq!(row[k], v, "history.{k}"); }
    assert_eq!(row["isTerminal"], true);

    let c = &data["continuationCandidates"]["candidates"][0];
    assert_eq!(c["agentExecutionId"], agent_execution_id.to_string());
    assert_eq!(c["runId"], run_id.to_string());
    for (k, v) in [("agentRole", "code_writer"), ("statusRaw", "completed"), ("statusDisplay", "Completed"), ("providerSessionId", "provider-session-p086")] {
        assert_eq!(c[k], v, "candidate.{k}");
    }
    assert_eq!(c["eligible"], true);

    let m = &data["continuationMetricsSummary"];
    assert_eq!(m["runId"], run_id.to_string());
    for (k, v) in [
        ("admissionTotal", 1), ("acceptedTotal", 1), ("successTotal", 1), ("freshSessionAvoidedTotal", 1),
        ("operatorMcpTotal", 1), ("changedFilesTotal", 2), ("testsOrGatesTotal", 2), ("terminalTotal", 1),
        ("usefulProgressTotal", 1), ("testsPassedAfterContinuationTotal", 1), ("followupValidationTotal", 1),
        ("followupValidationSuccessTotal", 1), ("operatorMcpSuccessTotal", 1), ("timeSavedSecondsTotal", 120),
        ("timeSavedSampleCount", 1), ("providerSessionBudgetInputTokensTotal", 100),
        ("providerSessionBudgetOutputTokensTotal", 40), ("providerSessionBudgetCachedInputTokensTotal", 20),
        ("providerSessionBudgetCostCentsTotal", 7), ("providerSessionResurrectionAttachSuccessTotal", 0),
        ("providerSessionResurrectionAttachFailureTotal", 1), ("providerSessionResurrectionPromptSentTotal", 1),
        ("resurrectionUnsupportedTotal", 1),
    ] { assert_eq!(m[k], v, "metrics.{k}"); }
    for (k, v) in [("usefulProgressRate", 1.0), ("noProgressRate", 0.0), ("followupValidationSuccessRate", 1.0), ("operatorMcpSuccessRate", 1.0), ("averageTimeSavedSeconds", 120.0)] {
        assert_eq!(m[k], v, "metrics.{k}");
    }
    assert_eq!(data["continuations"][0]["id"], continuation_id);
    assert_eq!(data["continuations"][0]["statusRaw"], "succeeded");
    assert_eq!(data["continuations"][0]["responseArtifactId"], "artifact:p086:response");
}

#[tokio::test]
async fn p086_graphql_attach_receipt_requires_run_id_for_raw_readback_scope() {
    let schema = make_schema(test_pool().await);
    assert!(schema.sdl().contains("providerSessionAttachReceipt(continuationId: ID!, runId: ID!)"));
    let response = operator_request(&schema, r#"{ providerSessionAttachReceipt(continuationId: "p086-continuation-readback") }"#).await;
    assert!(!response.errors.is_empty(), "GraphQL must reject attach receipt readback when runId is omitted");
}

#[tokio::test]
async fn p086_graphql_attach_receipt_wrong_run_rejects_non_operator_projections() {
    let pool = test_pool().await;
    let (_, _, _, continuation_id) = seed_continuation_readback(&pool).await;
    let schema = make_schema(pool);
    for class in [auth::PrincipalClass::Observer, auth::PrincipalClass::ReadOnlyOperator, auth::PrincipalClass::Agent] {
        let response = schema.execute(Request::new(format!(r#"{{ providerSessionAttachReceipt(continuationId: "{continuation_id}", runId: "wrong-run") }}"#)).data(auth::Principal::new("non-operator", class))).await;
        assert!(!response.errors.is_empty(), "non-Operator wrong-run attach receipt access must be rejected");
        assert!(response.errors[0].message.contains("auth_failure"), "wrong-run denial should use auth_failure: {}", response.errors[0].message);
    }
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
