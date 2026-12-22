#[path = "../../domain/test-support/records.rs"]
mod test_records;
#[path = "fixtures/workflow_records.rs"]
mod workflow;

use chrono::Utc;
use db::repos::{
    agent_executions, agent_retry_budget_ledger, approvals,
    artifact_contracts as artifact_contract_repos, artifacts, ideas, projections, runs, stages,
    steward, validation,
};
use domain::agent::{AgentExecution, AgentStatus, ArtifactSourceClaimState};
use domain::approval::{Approval, ApprovalDecision};
use domain::artifact::Artifact;
use domain::artifact_contracts::{ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::OwnerKind;
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};
use domain::steward::{
    CohortQuality, StewardAnalysis, StewardAnalysisRunLink, StewardAnalysisStatus,
    StewardRecommendation,
};
use domain::validation::{
    ContractValidationMetadata, OutputValidationResult, RecoveryRecommendation,
    ValidationFailureClass, ValidationFailureRecord, ValidationStatus,
};
use domain::xcode_runtime::{
    McpBrokerObservation, XcodeHostExecutorEvent, XcodeRuntimeFailureClass,
    XcodeRuntimeObservation, XcodeRuntimeObservationUpdate, XcodeShimEvent, XcodeShimWarningEvent,
    XCODE_RUNTIME_OBSERVATION_MAX_BYTES, XCODE_RUNTIME_OBSERVATION_MAX_EVENTS,
};

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.expect("isolated PostgreSQL owner");
    register_test_shared_writer(&pool).await;
    pool
}

async fn register_test_shared_writer(pool: &sqlx::PgPool) {
    let _ = register_test_shared_writer_handle(pool).await;
}

async fn register_test_shared_writer_handle(
    pool: &sqlx::PgPool,
) -> std::sync::Arc<db::writer::DbWriter> {
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(pool, writer.clone())
        .await
        .expect("test shared DbWriter registration failed");
    writer
}

async fn seed_idea(title: &str, pool: &sqlx::PgPool) -> IdeaId {
    let idea = workflow::active_idea(IdeaId::new(), title, Utc::now());
    ideas::insert(pool, &idea).await.unwrap();
    idea.id
}

async fn insert_running_run(
    pool: &sqlx::PgPool,
    idea_title: &str,
    wf_id: &str,
    wf_title: &str,
) -> (IdeaId, RunId) {
    let idea_id = seed_idea(idea_title, pool).await;
    let run = workflow::running_run(RunId::new(), idea_id, wf_id, wf_title, Utc::now());
    runs::insert(pool, &run).await.unwrap();
    (idea_id, run.id)
}

async fn insert_p017_run(pool: &sqlx::PgPool) -> RunId {
    insert_running_run(pool, "P017", "wf-p017", "P017").await.1
}

async fn insert_mediation_execution(pool: &sqlx::PgPool, owner_id: &str) -> AgentExecution {
    let execution = AgentExecution {
        id: AgentExecutionId::new(),
        agent_id: "lead_orchestrator".into(),
        provider: "codex".into(),
        model: Some("test-model".into()),
        started_at: Utc::now(),
        status: AgentStatus::Running,
        owner_execution_lineage_id: Some(owner_id.into()),
        owner_kind: Some("lead_conflict_mediation".into()),
        owner_id: Some(owner_id.into()),
        lead_mediation_record_id: Some(owner_id.into()),
        ..test_records::agent_execution()
    };
    agent_executions::insert(pool, &execution).await.unwrap();
    execution
}

async fn insert_p051_test_agent_execution(pool: &sqlx::PgPool) -> AgentExecutionId {
    let run_id = insert_running_run(pool, "Idea", "wf-p051", "P051").await.1;
    let stage = StageExecution {
        owner_agent: Some("xcode_agent".into()),
        provider: Some("codex".into()),
        ..workflow::running_stage(
            StageExecutionId::new(),
            run_id,
            "stage-p051",
            "Stage P051",
            Utc::now(),
        )
    };
    stages::insert(pool, &stage).await.unwrap();
    let execution = AgentExecution {
        agent_id: "xcode_agent".into(),
        provider: "codex".into(),
        model: crate::test_records::agent_execution().model,
        ..crate::test_records::test_execution(Some(stage.id))
    };
    agent_executions::insert(pool, &execution).await.unwrap();
    execution.id
}

async fn load_xcode_obs(
    pool: &sqlx::PgPool,
    execution_id: AgentExecutionId,
) -> XcodeRuntimeObservation {
    let found = agent_executions::find_by_id(pool, execution_id)
        .await
        .unwrap()
        .expect("execution should exist");
    serde_json::from_str(
        found
            .actual_xcode_runtime_observation_json
            .as_deref()
            .expect("observation should be persisted"),
    )
    .unwrap()
}

async fn find_active_proj(
    pool: &sqlx::PgPool,
    run_id: RunId,
) -> db::repos::projections::RunProjectionRow {
    projections::list_active_projection(pool)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.id == run_id.to_string())
        .expect("run missing from active projection")
}

async fn find_run_proj(
    pool: &sqlx::PgPool,
    run_id: RunId,
) -> db::repos::projections::RunProjectionRow {
    projections::find_run_projection(pool, &run_id.to_string())
        .await
        .unwrap()
        .expect("run projection")
}

fn make_stage(
    run_id: RunId,
    stage_id: &str,
    label: &str,
    status: StageStatus,
    settlement_kind: Option<StageSettlementKind>,
) -> StageExecution {
    let now = Utc::now();
    StageExecution {
        stage_id: stage_id.into(),
        label: label.into(),
        status,
        settlement_kind: settlement_kind.clone(),
        started_at: now,
        completed_at: settlement_kind.map(|_| now),
        ..crate::test_records::test_stage(run_id)
    }
}

fn make_approval(
    run_id: RunId,
    stage_id: &str,
    decision: ApprovalDecision,
    requested_at: chrono::DateTime<Utc>,
) -> Approval {
    let decided_at =
        matches!(decision, ApprovalDecision::Granted | ApprovalDecision::Rejected)
            .then_some(requested_at);
    Approval {
        stage_id: stage_id.into(),
        decision,
        requested_at,
        decided_at,
        expires_at: None,
        ..crate::test_records::test_approval(run_id)
    }
}

fn spawned_broker_observation(lease_id: &str, prompt_cycle_index: i64) -> McpBrokerObservation {
    McpBrokerObservation {
        source: "xcode_mcp_broker".into(),
        backend_start_disposition: "spawned".into(),
        pool_id: Some("pool-1".into()),
        lease_id: Some(lease_id.into()),
        xcode_pid: Some("77907".into()),
        backend_process_id: Some(24837),
        http_endpoint: Some("127.0.0.1:<redacted>".into()),
        xcode_home_disposition: Some("host_user_home".into()),
        xcode_tmpdir_disposition: Some("host_user_temp".into()),
        simulator_selection: None,
        sibling_leases_at_spawn: Some(1),
        backend_initialize_wait_ms: Some(420),
        backend_startup_latency_ms: Some(23031),
        http_session_startup_latency_ms: Some(42),
        backend_failure_class: None,
        originating_execution_id: None,
        prompt_cycle_index: Some(prompt_cycle_index),
        status_update: None,
    }
}

fn xcode_warning(excerpt: String) -> XcodeRuntimeObservationUpdate {
    XcodeRuntimeObservationUpdate::XcodeShimEvent(XcodeShimEvent::Warning(XcodeShimWarningEvent {
        ts: Utc::now(),
        policy_reason: "xcode_absolute_path_in_prompt".into(),
        source_field: "agent.prompt".into(),
        matched_substring: "/usr/bin/xcrun mcpbridge".into(),
        excerpt,
    }))
}

async fn append_observation(
    pool: &sqlx::PgPool,
    execution_id: AgentExecutionId,
    update: XcodeRuntimeObservationUpdate,
) {
    agent_executions::append_xcode_runtime_observation(pool, execution_id, update)
        .await
        .unwrap();
}

#[tokio::test]
async fn p017_mediation_owned_agent_execution_does_not_require_stage_execution() {
    let pool = test_pool().await;
    let execution = insert_mediation_execution(&pool, "mediation-001").await;
    let stored = agent_executions::find_by_id(&pool, execution.id)
        .await
        .expect("find execution")
        .expect("execution exists");
    assert_eq!(stored.stage_execution_id, None);
    assert_eq!(stored.owner_kind.as_deref(), Some("lead_conflict_mediation"));
    assert_eq!(stored.owner_id.as_deref(), Some("mediation-001"));
}

#[tokio::test]
async fn p017_mediation_owned_retry_budget_and_artifact_claims_are_owner_keyed() {
    let pool = test_pool().await;
    let run_id = insert_p017_run(&pool).await;
    let now = Utc::now();
    let execution = insert_mediation_execution(&pool, "mediation-claim-001").await;

    let mut tx = pool.begin().await.unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure_for_owner_tx(
        &mut tx,
        run_id,
        OwnerKind::LeadConflictMediation,
        "mediation-claim-001".into(),
        None,
        execution.id,
        None,
    )
    .await
    .unwrap();
    let owner_rows = agent_retry_budget_ledger::list_quota_for_owner_tx(
        &mut tx,
        run_id,
        OwnerKind::LeadConflictMediation,
        "mediation-claim-001",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(ledger.stage_execution_id, None);
    assert_eq!(ledger.owner_kind, OwnerKind::LeadConflictMediation);
    assert_eq!(ledger.owner_id, "mediation-claim-001");
    assert_eq!(owner_rows.len(), 1);
    assert_eq!(owner_rows[0].id, ledger.id);

    let key = ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::LeadConflictMediation,
        owner_id: "mediation-claim-001".into(),
        stage_execution_id: None,
        agent_execution_id: execution.id,
        source_work_item_id: "lead-mediation-work-item".into(),
    };
    artifact_contract_repos::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            key: key.clone(),
            current_session_generation_id: Some("generation-1".into()),
            claim_state: ArtifactSourceClaimState::Active,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: None,
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();

    let stored = artifact_contract_repos::load_source_generation_claim(&pool, &key)
        .await
        .unwrap()
        .expect("mediation-owned claim");
    assert_eq!(stored.key.stage_execution_id, None);
    assert_eq!(stored.key.owner_kind, OwnerKind::LeadConflictMediation);
    assert_eq!(stored.key.owner_id, "mediation-claim-001");
}

#[tokio::test]
async fn session_lineage_migration_renames_legacy_table_and_creates_canonical_tables() {
    use sqlx::Row;
    let pool = test_pool().await;
    let rows = sqlx::query(
        r#"SELECT viewname::text AS name
           FROM pg_catalog.pg_views
           WHERE schemaname='forge'
             AND viewname IN ('session_lineages_legacy', 'session_lineages', 'session_generations', 'session_events')
           ORDER BY name ASC"#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let names: Vec<String> = rows.into_iter().map(|row| row.get("name")).collect();
    assert_eq!(
        names,
        vec![
            "session_events",
            "session_generations",
            "session_lineages",
            "session_lineages_legacy",
        ]
    );
}

#[tokio::test]
async fn session_generation_usage_update_persists_budget_snapshot_fields() {
    let pool = test_pool().await;
    let run_id = insert_running_run(&pool, "Idea", "wf-session-budget", "Session Budget").await.1;
    let lineage = domain::session::SessionLineage {
        id: "lineage-budget".into(),
        agent_id: "proposal_writer".into(),
        session_family_id: Some("proposal-loop".into()),
        active_generation_id: Some("generation-budget".into()),
        ..crate::test_records::test_lineage(run_id.to_string())
    };
    db::repos::sessions::insert_lineage(&pool, &lineage).await.unwrap();
    db::repos::sessions::insert_generation(
        &pool,
        &domain::session::SessionGeneration {
            id: "generation-budget".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            binding_fingerprint: "fingerprint".into(),
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "sonnet".into(),
            created_at: Utc::now(),
            last_activity_at: None,
            ended_at: None,
            ..crate::test_records::test_generation()
        },
    )
    .await
    .unwrap();

    let last_activity_at = Utc::now();
    db::repos::sessions::update_generation_usage(
        &pool, "generation-budget", "provider-session", 1, 12_000, 17, 12_000,
        Some(3_000), Some(1_200), Some(200_000), last_activity_at,
    )
    .await
    .unwrap();
    let generation = db::repos::sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("generation should exist");
    assert_eq!(generation.provider_session_id.as_deref(), Some("provider-session"));
    assert_eq!(generation.turn_count, 1);
    assert_eq!(generation.estimated_input_tokens, 12_000);
    assert_eq!(generation.latest_cached_input_tokens, Some(3_000));
    assert_eq!(generation.latest_output_tokens, Some(1_200));
    assert_eq!(generation.latest_model_context_window, Some(200_000));
    assert_eq!(generation.cumulative_prompt_tokens, 12_000);
    assert_eq!(generation.cumulative_cost_cents, 17);
    assert_eq!(generation.last_activity_at, Some(last_activity_at));

    let live_progress_at = last_activity_at + chrono::Duration::seconds(30);
    db::repos::sessions::touch_generation_activity(&pool, "generation-budget", live_progress_at)
        .await
        .unwrap();
    let generation = db::repos::sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("generation should still exist");
    assert_eq!(generation.turn_count, 1);
    assert_eq!(generation.cumulative_prompt_tokens, 12_000);
    assert_eq!(generation.cumulative_cost_cents, 17);
    assert_eq!(generation.last_activity_at, Some(live_progress_at));
}

#[tokio::test]
async fn steward_run_metadata_and_project_key_roundtrip() {
    let pool = test_pool().await;
    let idea = Idea {
        project_key: Some("crypto-savings".into()),
        ..workflow::active_idea(IdeaId::new(), "Steward idea", Utc::now())
    };
    ideas::insert(&pool, &idea).await.unwrap();
    assert_eq!(
        ideas::find_by_id(&pool, idea.id).await.unwrap().unwrap().project_key.as_deref(),
        Some("crypto-savings")
    );

    let run = Run {
        current_state: Some("start".into()),
        workflow_yaml_path: Some("/tmp/workflow.yaml".into()),
        agent_catalog_yaml_path: Some("/tmp/catalog.yaml".into()),
        workflow_family: Some("mvp_live".into()),
        project_key: Some("crypto-savings".into()),
        risk_class: Some("high".into()),
        stack: Some("swiftui".into()),
        workflow_snapshot_hash: Some("a".repeat(64)),
        catalog_snapshot_hash: Some("b".repeat(64)),
        workflow_snapshot_json: Some(r#"{"workflow":{"id":"wf-steward"}}"#.into()),
        catalog_snapshot_json: Some(r#"{"agents":[]}"#.into()),
        ..workflow::running_run(RunId::new(), idea.id, "wf-steward", "Steward Workflow", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    let loaded = runs::find_by_id(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(loaded.workflow_family.as_deref(), Some("mvp_live"));
    assert_eq!(loaded.project_key.as_deref(), Some("crypto-savings"));
    assert_eq!(loaded.risk_class.as_deref(), Some("high"));
    assert_eq!(loaded.stack.as_deref(), Some("swiftui"));
    assert_eq!(loaded.workflow_snapshot_hash, Some("a".repeat(64)));
    assert_eq!(loaded.catalog_snapshot_hash, Some("b".repeat(64)));
    assert!(loaded.workflow_snapshot_json.as_deref().unwrap().contains("wf-steward"));
    assert!(loaded.catalog_snapshot_json.as_deref().unwrap().contains("agents"));
}

#[tokio::test]
async fn steward_analysis_schema_roundtrips_p049_contract() {
    let pool = test_pool().await;
    let now = Utc::now();
    let analysis = StewardAnalysis {
        id: "analysis-db".into(),
        created_at: now,
        window_start: now,
        window_end: now,
        run_count: 7,
        cohort_keys_json: serde_json::json!({"workflow_family": "mvp_live", "risk_class": "high"}).to_string(),
        cohort_quality: CohortQuality::Acceptable,
        status: StewardAnalysisStatus::Completed,
        degradation_count: 2,
        improvement_count: 1,
        workflow_snapshot_artifact_hash: "workflow-artifact-hash".into(),
        agent_catalog_snapshot_hash: "catalog-hash".into(),
        steward_config_snapshot_hash: "config-hash".into(),
        metrics_snapshot_artifact_id: Some("steward/metrics-window.json".into()),
        baseline_snapshot_artifact_id: Some("steward/baseline-window.json".into()),
        agent_catalog_snapshot_artifact_id: Some("steward/catalog-snapshot.json".into()),
        workflow_snapshot_artifact_id: Some("steward/workflow-snapshot.json".into()),
        config_change_log_artifact_id: Some("steward/config-change-log.json".into()),
        health_report_artifact_id: Some("steward/reports/health-report.json".into()),
        degradation_alert_artifact_id: Some("steward/reports/degradation-alert.json".into()),
        agent_tuning_artifact_id: Some("steward/proposals/agent-tuning.json".into()),
        workflow_tuning_artifact_id: Some("steward/proposals/workflow-tuning.json".into()),
        experiment_plan_artifact_id: Some("steward/proposals/experiment-plan.json".into()),
        audit_report_artifact_id: Some("steward/reports/audit-report.json".into()),
        trigger_reason: "manual".into(),
        error_summary: None,
    };
    steward::insert_analysis(&pool, &analysis).await.unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(
        &pool,
        &Idea {
            project_key: Some("crypto-savings".into()),
            ..workflow::active_idea(idea_id, "Steward DB idea", now)
        },
    )
    .await
    .unwrap();
    runs::insert(
        &pool,
        &Run {
            status: RunStatus::Completed,
            completed_at: Some(now),
            workflow_family: Some("mvp_live".into()),
            project_key: Some("crypto-savings".into()),
            risk_class: Some("high".into()),
            stack: Some("swiftui".into()),
            workflow_snapshot_hash: Some("a".repeat(64)),
            catalog_snapshot_hash: Some("b".repeat(64)),
            workflow_snapshot_json: Some("{}".into()),
            catalog_snapshot_json: Some("{}".into()),
            ..workflow::running_run(run_id, idea_id, "wf", "Workflow", now)
        },
    )
    .await
    .unwrap();
    steward::insert_run_link(
        &pool,
        &StewardAnalysisRunLink {
            id: "link-db".into(),
            analysis_id: analysis.id.clone(),
            run_id: run_id.to_string(),
            role: "implicated".into(),
        },
    )
    .await
    .unwrap();
    steward::insert_recommendation(
        &pool,
        &StewardRecommendation {
            id: "rec-db".into(),
            analysis_id: analysis.id.clone(),
            created_at: now,
            category: "degradation".into(),
            summary: "Regression detected".into(),
            target_metric: "failed_run_rate".into(),
            confidence_level: "medium".into(),
            status: "proposed".into(),
            source_artifact_name: Some("deterministic_signal".into()),
            decision_comment: None,
            decided_at: None,
        },
    )
    .await
    .unwrap();

    let loaded = steward::find_analysis(&pool, &analysis.id).await.unwrap().unwrap();
    assert_eq!(loaded.run_count, 7);
    assert_eq!(loaded.degradation_count, 2);
    assert_eq!(loaded.trigger_reason, "manual");
    assert_eq!(
        loaded.workflow_snapshot_artifact_id.as_deref(),
        Some("steward/workflow-snapshot.json")
    );
    assert_eq!(steward::list_run_links(&pool, &analysis.id).await.unwrap()[0].role, "implicated");
    let recs = steward::list_recommendations(&pool, &analysis.id).await.unwrap();
    assert_eq!(recs[0].target_metric, "failed_run_rate");
    assert_eq!(recs[0].source_artifact_name.as_deref(), Some("deterministic_signal"));
}

#[tokio::test]
async fn agent_execution_provenance_round_trips_without_lineage_joins() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea", &pool).await;
    let run = Run {
        cancellation_settlement_log: Some("[{\"agent_execution_id\":\"ae-1\"}]".into()),
        ..workflow::running_run(RunId::new(), idea_id, "wf-session", "Session", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    let stage = StageExecution {
        owner_agent: Some("proposal_writer".into()),
        provider: Some("claude".into()),
        ..workflow::running_stage(StageExecutionId::new(), run.id, "proposal", "Proposal", Utc::now())
    };
    stages::insert(&pool, &stage).await.unwrap();
    let execution = AgentExecution {
        agent_id: "proposal_writer".into(),
        owner_execution_lineage_id: Some("stage-execution-lineage-1".into()),
        session_lineage_id: Some("lineage-1".into()),
        session_generation_id: Some("generation-2".into()),
        rehydrated_from_checkpoint_artifact_id: Some("artifact-3".into()),
        invocation_owner_key: Some("run:agent:stage:task:lineage".into()),
        session_reuse_scope: Some("same_agent_family_within_run".into()),
        session_family_id: Some("proposal_authoring_loop".into()),
        session_reuse_disposition: Some("reused_after_resume".into()),
        session_reset_reason: Some("operator_reset".into()),
        ..crate::test_records::test_execution(Some(stage.id))
    };
    agent_executions::insert(&pool, &execution).await.unwrap();

    let found = agent_executions::find_by_stage(&pool, stage.id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("agent execution");
    assert_eq!(found.session_lineage_id.as_deref(), Some("lineage-1"));
    assert_eq!(found.owner_execution_lineage_id.as_deref(), Some("stage-execution-lineage-1"));
    assert_eq!(found.session_generation_id.as_deref(), Some("generation-2"));
    assert_eq!(found.rehydrated_from_checkpoint_artifact_id.as_deref(), Some("artifact-3"));
    assert_eq!(found.invocation_owner_key.as_deref(), Some("run:agent:stage:task:lineage"));
    assert_eq!(found.session_reuse_scope.as_deref(), Some("same_agent_family_within_run"));
    assert_eq!(found.session_family_id.as_deref(), Some("proposal_authoring_loop"));
    assert_eq!(found.session_reuse_disposition.as_deref(), Some("reused_after_resume"));
    assert_eq!(found.session_reset_reason.as_deref(), Some("operator_reset"));
}

#[tokio::test]
async fn proposal_048_persistence_fields_round_trip() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea", &pool).await;
    let run = Run {
        delivery_preflight_json: Some(r#"{"passed":true}"#.into()),
        ..workflow::running_run(RunId::new(), idea_id, "wf-p048", "P048", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    let stage = StageExecution {
        stage_id: "stage-p048".into(),
        label: "Stage P048".into(),
        status: StageStatus::Failed,
        settlement_kind: Some(StageSettlementKind::Failed),
        started_at: Utc::now(),
        completed_at: Some(Utc::now()),
        owner_agent: Some("agent-p048".into()),
        provider: Some("codex".into()),
        model: Some("gpt-5.4".into()),
        validation_failure_json: Some(r#"{"failureClass":"output_contract_mismatch"}"#.into()),
        evidence_packet_json: Some(r#"{"failure_summary":"bad output"}"#.into()),
        recovery_snapshot_json: Some(r#"{"action":"retry_failed_agent"}"#.into()),
        ..crate::test_records::test_stage(run.id)
    };
    stages::insert(&pool, &stage).await.unwrap();
    let execution = AgentExecution {
        agent_id: "agent-p048".into(),
        provider: "codex".into(),
        model: Some("gpt-5.4".into()),
        started_at: Utc::now(),
        completed_at: Some(Utc::now()),
        status: AgentStatus::Failed,
        backend_profile_id: Some("codex_with_mcp".into()),
        requested_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
        predicted_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
        predicted_mcp_runtime_ids_json: Some(r#"["fs-runtime"]"#.into()),
        actual_mcp_extensions_json: Some(r#"[]"#.into()),
        actual_mcp_runtime_ids_json: Some(r#"[]"#.into()),
        denied_mcp_extensions_json: Some(r#"["filesystem"]"#.into()),
        mcp_blocking_issues_json: Some(r#"["missing registry entry: filesystem"]"#.into()),
        actual_mcp_observation_json: Some(r#"{"source":"not_started_blocked_before_session_new"}"#.into()),
        mcp_session_startup_latency_ms: Some(42),
        ..crate::test_records::test_execution(Some(stage.id))
    };
    agent_executions::insert(&pool, &execution).await.unwrap();

    let found_run = runs::find_by_id(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(found_run.delivery_preflight_json, run.delivery_preflight_json);
    let found_stage = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
    assert_eq!(found_stage.validation_failure_json, stage.validation_failure_json);
    assert_eq!(found_stage.evidence_packet_json, stage.evidence_packet_json);
    assert_eq!(found_stage.recovery_snapshot_json, stage.recovery_snapshot_json);
    let found_exec = agent_executions::find_by_id(&pool, execution.id).await.unwrap().unwrap();
    assert_eq!(found_exec.backend_profile_id, execution.backend_profile_id);
    assert_eq!(found_exec.requested_mcp_extensions_json, execution.requested_mcp_extensions_json);
    assert_eq!(found_exec.predicted_mcp_runtime_ids_json, execution.predicted_mcp_runtime_ids_json);
    assert_eq!(found_exec.mcp_blocking_issues_json, execution.mcp_blocking_issues_json);
    assert_eq!(found_exec.actual_mcp_observation_json, execution.actual_mcp_observation_json);
    assert_eq!(found_exec.mcp_session_startup_latency_ms, execution.mcp_session_startup_latency_ms);
}

#[tokio::test]
async fn proposal_051_xcode_runtime_observation_append_recovers_corrupt_json() {
    let pool = test_pool().await;
    let execution_id = insert_p051_test_agent_execution(&pool).await;
    append_observation(&pool, execution_id, XcodeRuntimeObservationUpdate::McpBrokerObservation(spawned_broker_observation("lease-1", 0))).await;
    append_observation(&pool, execution_id, xcode_warning("run /usr/bin/xcrun mcpbridge".into())).await;

    let observation = load_xcode_obs(&pool, execution_id).await;
    assert_eq!(observation.version, 1);
    assert_eq!(observation.mcp_broker_observations.len(), 1);
    assert_eq!(observation.xcode_shim_events.len(), 1);
    assert_eq!(observation.mcp_broker_observations[0].lease_id.as_deref(), Some("lease-1"));

    sqlx::query("UPDATE agent_executions SET actual_xcode_runtime_observation_json = $1 WHERE id = $2")
        .bind("{not-json")
        .bind(execution_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    append_observation(
        &pool,
        execution_id,
        XcodeRuntimeObservationUpdate::XcodeHostExecutorEvent(XcodeHostExecutorEvent {
            ts: Utc::now(),
            tool: "xcodebuild".into(),
            argv: vec!["build".into()],
            cwd: "/tmp/ws".into(),
            host_env_disposition: "host_user_home".into(),
            env_allowlist_applied: vec!["HOME".into(), "TMPDIR".into()],
            env_dropped_from_provider: vec!["CODEX_HOME".into()],
            selected_simulator_id: None,
            exit_status: 0,
            duration_ms: 17,
        }),
    )
    .await;
    append_observation(
        &pool,
        execution_id,
        XcodeRuntimeObservationUpdate::McpBrokerStatusUpdate(
            domain::xcode_runtime::McpBrokerStatusUpdate {
                lease_id: "lease-1".into(),
                backend_failure_class: XcodeRuntimeFailureClass::PoolPidDrift,
                status_update: "backend_failed_after_spawn".into(),
            },
        ),
    )
    .await;

    let recovered = load_xcode_obs(&pool, execution_id).await;
    assert_eq!(recovered.xcode_host_executor_events.len(), 1);
    assert_eq!(recovered.mcp_broker_observations.len(), 1);
    assert_eq!(
        recovered.mcp_broker_observations[0].status_update.as_deref(),
        Some("backend_failed_after_spawn")
    );
    assert_eq!(recovered.storage.corrupt_json_recovery_count, 1);
    assert_eq!(recovered.storage.corrupt_json_quarantined_bytes, "{not-json".len());
}

#[tokio::test]
async fn proposal_051_xcode_runtime_observation_append_serializes_parallel_writers() {
    let tmp = tempfile::tempdir().unwrap();
    let db_url = format!("{}", tmp.path().join("p051-observation-contention.db").display());
    let pool = crate::pg_fixture::open(&db_url).await.unwrap();
    register_test_shared_writer(&pool).await;
    let execution_id = insert_p051_test_agent_execution(&pool).await;
    let writer_count = 12usize;
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(writer_count));

    let mut handles = Vec::new();
    for idx in 0..writer_count {
        let pool = pool.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let obs = McpBrokerObservation {
                backend_start_disposition: "lease_active".into(),
                lease_id: Some(format!("lease-{idx}")),
                xcode_pid: Some("36971".into()),
                backend_process_id: Some(25000 + idx as i64),
                http_endpoint: Some(format!("http://127.0.0.1:4000/xcode-mcp/lease-{idx}")),
                xcode_home_disposition: Some("host_operator_home_available".into()),
                xcode_tmpdir_disposition: Some("darwin_tmpdir_available".into()),
                sibling_leases_at_spawn: Some(idx as i64),
                backend_initialize_wait_ms: Some(0),
                backend_startup_latency_ms: None,
                http_session_startup_latency_ms: None,
                originating_execution_id: Some(execution_id.to_string()),
                prompt_cycle_index: None,
                status_update: Some(format!("parallel observation {idx}")),
                ..spawned_broker_observation("", 0)
            };
            agent_executions::append_xcode_runtime_observation(
                &pool,
                execution_id,
                XcodeRuntimeObservationUpdate::McpBrokerObservation(obs),
            )
            .await
        }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }

    let observation = load_xcode_obs(&pool, execution_id).await;
    assert_eq!(observation.mcp_broker_observations.len(), writer_count);
    assert!(!observation.storage.truncated);
    assert_eq!(observation.storage.total_events_dropped, 0);
}

#[tokio::test]
async fn proposal_051_xcode_runtime_observation_append_enforces_event_and_byte_bounds() {
    let pool = test_pool().await;
    let execution_id = insert_p051_test_agent_execution(&pool).await;
    for idx in 0..(XCODE_RUNTIME_OBSERVATION_MAX_EVENTS + 2) {
        append_observation(
            &pool,
            execution_id,
            XcodeRuntimeObservationUpdate::McpBrokerObservation(spawned_broker_observation(
                &format!("lease-{idx}"),
                idx as i64,
            )),
        )
        .await;
    }

    let observation = load_xcode_obs(&pool, execution_id).await;
    assert_eq!(observation.total_event_count(), XCODE_RUNTIME_OBSERVATION_MAX_EVENTS);
    assert!(observation.storage.truncated);
    assert_eq!(observation.storage.total_events_dropped, 2);
    assert_eq!(observation.storage.mcp_broker_observations_dropped, 2);
    assert_eq!(observation.mcp_broker_observations[0].lease_id.as_deref(), Some("lease-2"));

    let oversized_id = insert_p051_test_agent_execution(&pool).await;
    append_observation(
        &pool,
        oversized_id,
        xcode_warning("x".repeat(XCODE_RUNTIME_OBSERVATION_MAX_BYTES + 1)),
    )
    .await;
    let oversized_found = agent_executions::find_by_id(&pool, oversized_id).await.unwrap().unwrap();
    let oversized_json = oversized_found.actual_xcode_runtime_observation_json.as_deref().unwrap();
    let oversized_obs: XcodeRuntimeObservation = serde_json::from_str(oversized_json).unwrap();
    assert!(oversized_json.len() <= XCODE_RUNTIME_OBSERVATION_MAX_BYTES);
    assert!(oversized_obs.storage.truncated);
    assert_eq!(oversized_obs.total_event_count(), 0);
    assert_eq!(oversized_obs.storage.total_events_dropped, 1);
    assert_eq!(oversized_obs.storage.xcode_shim_events_dropped, 1);
}

#[tokio::test]
async fn stage_projection_validation_flag_is_attempt_scoped() {
    let pool = test_pool().await;
    let run_id = insert_running_run(&pool, "Idea", "wf-validation", "Validation").await.1;
    let failed_attempt = StageExecution {
        owner_agent: Some("reviewer".into()),
        provider: Some("claude".into()),
        ..make_stage(run_id, "proposal_review", "Proposal review", StageStatus::Failed, Some(StageSettlementKind::Failed))
    };
    let successful_retry = StageExecution {
        iteration: 2,
        attempt_number: 2,
        owner_agent: Some("reviewer".into()),
        provider: Some("claude".into()),
        ..make_stage(run_id, "proposal_review", "Proposal review", StageStatus::Completed, Some(StageSettlementKind::Completed))
    };
    stages::insert(&pool, &failed_attempt).await.unwrap();
    stages::insert(&pool, &successful_retry).await.unwrap();

    let mut failed_exec = AgentExecution {
        agent_id: "reviewer".into(),
        started_at: Utc::now(),
        completed_at: Some(Utc::now()),
        status: AgentStatus::Failed,
        model: crate::test_records::agent_execution().model,
        ..crate::test_records::test_execution(Some(failed_attempt.id))
    };
    let failed_exec_id = failed_exec.id;
    agent_executions::insert(&pool, &failed_exec).await.unwrap();
    failed_exec.id = AgentExecutionId::new();
    failed_exec.stage_execution_id = Some(successful_retry.id);
    failed_exec.status = AgentStatus::Completed;
    agent_executions::insert(&pool, &failed_exec).await.unwrap();

    let artifact = Artifact {
        stage_id: failed_attempt.stage_id.clone(),
        agent_id: "reviewer".into(),
        name: "validation_failure_reviewer".into(),
        contract_id: "validation_failure_record".into(),
        file_path: "/tmp/art/validation-failure.json".into(),
        provider: "claude".into(),
        report_kind: Some("validation_failure".into()),
        report_version: Some(1),
        ..crate::test_records::test_artifact(run_id)
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    validation::insert(
        &pool,
        &ValidationFailureRecord {
            id: "55555555-5555-5555-5555-555555555555".into(),
            artifact_id: artifact.id,
            timestamp: Utc::now(),
            agent_id: "reviewer".into(),
            stage_id: failed_attempt.stage_id.clone(),
            stage_execution_id: failed_attempt.id,
            agent_execution_id: failed_exec_id,
            run_id,
            output_results: vec![OutputValidationResult {
                output_name: "proposal_review".into(),
                contract_id: Some("proposal_review_v1".into()),
                status: ValidationStatus::Failed,
                missing_fields: vec!["summary".into()],
                validation_error: Some("Missing required fields: summary".into()),
                raw_payload_size: 12,
            }],
            failure_summary: "proposal_review: Missing required fields: summary".into(),
            failure_class: ValidationFailureClass::OutputContractMismatch,
            contract_metadata: vec![ContractValidationMetadata {
                output_name: "proposal_review".into(),
                contract_id: "proposal_review_v1".into(),
                machine_format: "json".into(),
                validation_mode: "strict_structured".into(),
                required_field_count: 1,
                raw_artifact_name: Some("proposal_review_raw".into()),
                normalized_artifact_name: Some("proposal_review".into()),
            }],
            raw_output_exists: true,
            receipt_exists: false,
            transcript_exists: true,
            recovery_recommendation: RecoveryRecommendation {
                action: "retry_failed_agent".into(),
                explanation: "Retry the failed agent.".into(),
            },
            diagnostic_artifact_paths: Vec::new(),
        },
    )
    .await
    .unwrap();

    projections::rebuild_all_for_run(&pool, run_id).await.unwrap();
    let rows = projections::list_stages_projection(&pool, &run_id.to_string()).await.unwrap();
    assert!(rows.iter().find(|r| r.id == failed_attempt.id.to_string()).unwrap().has_validation_failure);
    assert!(!rows.iter().find(|r| r.id == successful_retry.id.to_string()).unwrap().has_validation_failure);
}

#[tokio::test]
async fn test_idea_insert_and_find() {
    let pool = test_pool().await;
    let idea = Idea {
        title: "Test Idea".into(),
        body: "Body content".into(),
        status: IdeaStatus::Draft,
        ..crate::test_records::test_idea()
    };
    ideas::insert(&pool, &idea).await.expect("insert failed");
    assert_eq!(ideas::find_by_id(&pool, idea.id).await.unwrap().unwrap().title, "Test Idea");
}

#[tokio::test]
async fn test_run_insert_and_find() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea for run", &pool).await;
    let run = Run {
        status: RunStatus::Pending,
        ..workflow::running_run(RunId::new(), idea_id, "wf1", "Workflow 1", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    assert_eq!(runs::find_by_id(&pool, run.id).await.unwrap().unwrap().status, RunStatus::Pending);
}

#[tokio::test]
async fn test_run_status_update() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea", &pool).await;
    let run = Run {
        status: RunStatus::Pending,
        workspace_root: "/tmp".into(),
        ..workflow::running_run(RunId::new(), idea_id, "wf1", "WF", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    runs::update_status(&pool, run.id, RunStatus::Running).await.unwrap();
    assert_eq!(runs::find_by_id(&pool, run.id).await.unwrap().unwrap().status, RunStatus::Running);
}

#[tokio::test]
async fn test_projection_parity_after_rebuild() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Parity idea", &pool).await;
    let run = Run {
        workspace_root: "/tmp/parity".into(),
        artifact_root: "/tmp/parity/art".into(),
        ..workflow::running_run(RunId::new(), idea_id, "wf-parity", "Parity Workflow", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(run.id, "stage_a", "Stage A", StageStatus::Completed, Some(StageSettlementKind::Completed))).await.unwrap();
    stages::insert(&pool, &make_stage(run.id, "stage_b", "Stage B", StageStatus::Failed, Some(StageSettlementKind::Failed))).await.unwrap();

    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    let row = find_active_proj(&pool, run.id).await;
    assert_eq!(row.status, run.status.to_string());
    assert_eq!((row.total_stages, row.completed_stages, row.failed_stages, row.pending_approvals), (2, 1, 1, 0));

    let stage_rows = projections::list_stages_projection(&pool, &run.id.to_string()).await.unwrap();
    assert_eq!(stage_rows.len(), 2);
    assert_eq!(stage_rows.iter().find(|s| s.stage_id == "stage_a").unwrap().status, StageStatus::Completed.to_string());
    assert_eq!(stage_rows.iter().find(|s| s.stage_id == "stage_b").unwrap().status, StageStatus::Failed.to_string());
}

#[tokio::test]
async fn p075_projection_rebuild_uses_production_class_b_coalescing() {
    let tmp = tempfile::tempdir().unwrap();
    let pool = crate::pg_fixture::open(&format!("{}", tmp.path().join("p075-production-class-b.db").display())).await.unwrap();
    let writer = register_test_shared_writer_handle(&pool).await;
    let run_id = insert_p017_run(&pool).await;
    let worker_count = 8usize;
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(worker_count));
    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let pool = pool.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            projections::rebuild_run_summary(&pool, run_id).await
        }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }

    let summary_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM run_summaries WHERE run_id = $1")
        .bind(run_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(summary_count, 1);
    assert!(
        writer.heartbeat.snapshot().coalesced_merged_total > 0,
        "production projection rebuilds must merge through Class B coalescing"
    );
    writer.shutdown().await;
}

#[test]
fn projection_rebuild_survives_small_runtime_stack() {
    let worker = std::thread::Builder::new()
        .name("small-stack-projection-caller".into())
        .stack_size(512 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let pool = test_pool().await;
                    let run_id = insert_p017_run(&pool).await;
                    projections::rebuild_all_for_run(&pool, run_id).await.unwrap();
                    let projection = find_run_proj(&pool, run_id).await;
                    assert_eq!(projection.id, run_id.to_string());
                    assert!(projection.projection_present);
                });
        })
        .expect("spawn small-stack projection caller");
    worker.join().expect("small-stack projection caller");
}

#[tokio::test]
async fn test_projection_status_uses_canonical_run_when_summary_lags() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Lagging summary idea", &pool).await;
    let run = Run {
        workspace_root: "/tmp/lag".into(),
        artifact_root: "/tmp/lag/art".into(),
        current_state: Some("review".into()),
        ..workflow::running_run(RunId::new(), idea_id, "wf-lag", "Lag Workflow", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    runs::update_status(&pool, run.id, RunStatus::Blocked).await.unwrap();

    for row in [
        find_active_proj(&pool, run.id).await,
        projections::list_by_idea_projection(&pool, &idea_id.to_string()).await.unwrap().into_iter().next().unwrap(),
        find_run_proj(&pool, run.id).await,
    ] {
        assert_eq!(row.status, "blocked");
        assert!(row.projection_lag);
    }

    runs::update_status(&pool, run.id, RunStatus::Cancelled).await.unwrap();
    assert!(projections::list_active_projection(&pool).await.unwrap().is_empty());
    let all = projections::list_all_projection(&pool).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].status, "cancelled");
    assert!(all[0].projection_lag);
    assert!(projections::list_by_idea_projection(&pool, &IdeaId::new().to_string()).await.unwrap().is_empty());
}

#[tokio::test]
async fn test_projection_pending_approvals_uses_canonical_approvals_when_summary_lags() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Lagging approval summary idea", &pool).await;
    let run = Run {
        status: RunStatus::WaitingApproval,
        workflow_id: "wf-approval-lag".into(),
        workflow_title: "Approval Lag Workflow".into(),
        workspace_root: "/tmp/approval-lag".into(),
        artifact_root: "/tmp/approval-lag/art".into(),
        current_state: Some("manual_gate".into()),
        ..crate::test_records::test_run(idea_id)
    };
    runs::insert(&pool, &run).await.unwrap();
    let approval = make_approval(run.id, "manual_gate", ApprovalDecision::Requested, Utc::now());
    approvals::insert(&pool, &approval).await.unwrap();
    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    approvals::resolve(&pool, approval.id, ApprovalDecision::Granted, Utc::now(), Some("approved".into())).await.unwrap();

    for row in [
        find_active_proj(&pool, run.id).await,
        projections::list_by_idea_projection(&pool, &idea_id.to_string()).await.unwrap().into_iter().next().unwrap(),
        find_run_proj(&pool, run.id).await,
    ] {
        assert_eq!(row.pending_approvals, 0);
        assert!(row.projection_lag);
    }
}

#[tokio::test]
async fn cancelled_run_pending_approval_is_not_actionable_in_projection_or_inbox() {
    let pool = test_pool().await;
    let run_id = insert_p017_run(&pool).await;
    let now = Utc::now();
    approvals::insert(&pool, &make_approval(run_id, "manual_release", ApprovalDecision::Requested, now)).await.unwrap();
    runs::mark_cancelled(&pool, run_id, now).await.unwrap();
    projections::rebuild_all_for_run(&pool, run_id).await.unwrap();

    let found = find_run_proj(&pool, run_id).await;
    assert_eq!(found.status, "cancelled");
    assert_eq!(found.pending_approvals, 0, "pending approvals on cancelled runs are not actionable");
    assert!(projections::list_pending_inbox_projection(&pool).await.unwrap().is_empty());
    assert!(approvals::list_pending(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn test_file_backed_sqlite_durability_across_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db_file = tmp.path().join("parity.db");
    let db_url = format!("{}", db_file.display());
    let (idea_id, run_id, stage_id, artifact_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new(), ArtifactId::new());
    {
        let pool = crate::pg_fixture::open(&db_url).await.expect("first open failed");
        register_test_shared_writer(&pool).await;
        ideas::insert(&pool, &workflow::active_idea(idea_id, "Durable idea", Utc::now())).await.unwrap();
        let run = Run {
            workspace_root: tmp.path().to_string_lossy().into_owned(),
            artifact_root: tmp.path().to_string_lossy().into_owned(),
            ..workflow::running_run(run_id, idea_id, "wf-durable", "Durable Workflow", Utc::now())
        };
        runs::insert(&pool, &run).await.unwrap();
        stages::insert(&pool, &StageExecution { id: stage_id, ..make_stage(run_id, "build", "Build", StageStatus::Completed, Some(StageSettlementKind::Completed)) }).await.unwrap();
        artifacts::insert(
            &pool,
            &Artifact {
                id: artifact_id,
                stage_id: "build".into(),
                agent_id: "claude".into(),
                name: "report.json".into(),
                contract_id: "claude.output".into(),
                file_path: "/tmp/report.json".into(),
                provider: "claude".into(),
                report_kind: Some("execution_report".into()),
                report_version: Some(1),
                ..crate::test_records::test_artifact(run_id)
            },
        )
        .await
        .unwrap();
        projections::rebuild_all_for_run(&pool, run_id).await.unwrap();
        pool.close().await;
    }
    assert!(db_file.exists(), "SQLite file must persist after pool close");
    {
        let pool = crate::pg_fixture::open(&db_url).await.expect("reopen failed");
        assert_eq!(ideas::find_by_id(&pool, idea_id).await.unwrap().unwrap().title, "Durable idea");
        assert_eq!(runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status, RunStatus::Running);
        let run_stages = stages::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!((run_stages.len(), &run_stages[0].status), (1, &StageStatus::Completed));
        let run_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!((run_artifacts.len(), run_artifacts[0].name.as_str()), (1, "report.json"));
        let proj = find_active_proj(&pool, run_id).await;
        assert_eq!((proj.total_stages, proj.completed_stages), (1, 1));
        assert!(!projections::list_artifacts_projection(&pool, &run_id.to_string()).await.unwrap().is_empty());
        pool.close().await;
    }
}

#[tokio::test]
async fn test_projection_parity_matches_canonical_repo_values() {
    let pool = test_pool().await;
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(&pool, &workflow::active_idea(idea_id, "Parity harness idea", Utc::now())).await.unwrap();
    let run = Run {
        workspace_root: "/tmp/ph".into(),
        artifact_root: "/tmp/ph/art".into(),
        ..workflow::running_run(run_id, idea_id, "wf-parity2", "Parity Harness", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();

    for (sid, status, kind) in [
        ("alpha", StageStatus::Completed, Some(StageSettlementKind::Completed)),
        ("beta", StageStatus::Failed, Some(StageSettlementKind::Failed)),
        ("gamma", StageStatus::Pending, None),
    ] {
        stages::insert(&pool, &make_stage(run_id, sid, &sid.to_uppercase(), status, kind)).await.unwrap();
    }
    for n in 0u8..2 {
        artifacts::insert(
            &pool,
            &Artifact {
                stage_id: "alpha".into(),
                agent_id: "claude".into(),
                name: format!("artifact_{n}.json"),
                contract_id: "claude.output".into(),
                file_path: format!("/tmp/ph/artifact_{n}.json"),
                provider: "claude".into(),
                ..crate::test_records::test_artifact(run_id)
            },
        )
        .await
        .unwrap();
    }

    projections::rebuild_all_for_run(&pool, run_id).await.unwrap();
    let canonical_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let canonical_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let proj = find_active_proj(&pool, run_id).await;
    assert_eq!(proj.total_stages as usize, canonical_stages.len());
    assert_eq!(proj.completed_stages as usize, canonical_stages.iter().filter(|s| s.status == StageStatus::Completed).count());
    assert_eq!(proj.failed_stages as usize, canonical_stages.iter().filter(|s| s.status == StageStatus::Failed).count());

    let art_proj = projections::list_artifacts_projection(&pool, &run_id.to_string()).await.unwrap();
    assert_eq!(art_proj.len(), canonical_artifacts.len());
    let stage_proj = projections::list_stages_projection(&pool, &run_id.to_string()).await.unwrap();
    assert_eq!(stage_proj.len(), canonical_stages.len());
    for canonical in &canonical_stages {
        let proj_stage = stage_proj.iter().find(|s| s.stage_id == canonical.stage_id).unwrap();
        assert_eq!(proj_stage.status, canonical.status.to_string());
    }
}

#[tokio::test]
async fn test_projection_list_before_rebuild_returns_run_with_zero_counts() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Cold idea", &pool).await;
    let run = Run {
        status: RunStatus::Pending,
        workflow_id: "wf-cold".into(),
        workflow_title: "Cold Workflow".into(),
        workspace_root: "/tmp/cold".into(),
        artifact_root: "/tmp/cold/art".into(),
        ..crate::test_records::test_run(idea_id)
    };
    runs::insert(&pool, &run).await.unwrap();
    let row = find_active_proj(&pool, run.id).await;
    assert_eq!((row.total_stages, row.completed_stages, row.failed_stages), (0, 0, 0));
}

#[tokio::test]
async fn run_projection_derives_cancellation_settlement_summary_from_canonical_log() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea", &pool).await;
    let run = Run {
        status: RunStatus::Cancelled,
        workflow_id: "wf-cancel".into(),
        workflow_title: "Cancelled".into(),
        artifact_root: "/tmp/art".into(),
        started_at: Utc::now(),
        cancellation_requested_at: Some(Utc::now()),
        cancellation_settled_at: Some(Utc::now()),
        cancellation_settlement_log: Some(
            serde_json::json!([
                {"agent_execution_id": "ae-1", "agent_id": "proposal_writer", "prior_status": "running", "terminal_status": "cancelled", "session_close_attempted": true, "session_close_succeeded": true, "settled_at": "2026-04-15T10:00:00Z"},
                {"agent_execution_id": "ae-2", "agent_id": "reviewer", "prior_status": "running", "terminal_status": "cancelled", "session_close_attempted": true, "session_close_succeeded": false, "settled_at": "2026-04-15T10:00:02Z"}
            ])
            .to_string(),
        ),
        ..crate::test_records::test_run(idea_id)
    };
    runs::insert(&pool, &run).await.unwrap();
    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    assert_eq!(
        find_run_proj(&pool, run.id).await.cancellation_settlement_summary.as_deref(),
        Some("2/2 agents settled, 1 sessions closed")
    );
}

#[tokio::test]
async fn rebuild_all_for_run_refreshes_run_state_projection_status() {
    let pool = test_pool().await;
    let idea_id = seed_idea("Idea", &pool).await;
    let run = Run {
        current_state: Some("state_1".into()),
        ..workflow::running_run(RunId::new(), idea_id, "wf-status", "Status Projection", Utc::now())
    };
    runs::insert(&pool, &run).await.unwrap();
    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    assert_eq!(artifact_contract_repos::find_run_state_projection(&pool, run.id).await.unwrap().unwrap().run_state_json["status"], "running");
    runs::update_status(&pool, run.id, RunStatus::Blocked).await.unwrap();
    projections::rebuild_all_for_run(&pool, run.id).await.unwrap();
    assert_eq!(artifact_contract_repos::find_run_state_projection(&pool, run.id).await.unwrap().unwrap().run_state_json["status"], "blocked");
}

#[tokio::test]
async fn test_approval_inbox_projection_parity_vs_canonical() {
    let pool = test_pool().await;
    let run_id = insert_running_run(&pool, "Approval parity idea", "wf-approval-parity", "Approval Parity").await.1;
    let now = Utc::now();
    let specs = [
        ("gate_pending", ApprovalDecision::Pending),
        ("gate_requested", ApprovalDecision::Requested),
        ("gate_granted", ApprovalDecision::Granted),
        ("gate_rejected", ApprovalDecision::Rejected),
        ("gate_expired", ApprovalDecision::Expired),
    ];
    for (stage_id, decision) in &specs {
        approvals::insert(&pool, &make_approval(run_id, stage_id, decision.clone(), now)).await.unwrap();
    }
    projections::rebuild_all_for_run(&pool, run_id).await.unwrap();

    let canonical_all = approvals::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(canonical_all.len(), specs.len());
    let is_actionable = |d: &ApprovalDecision| matches!(d, ApprovalDecision::Pending | ApprovalDecision::Requested);
    let mut canonical_pending: Vec<String> = canonical_all.iter().filter(|a| is_actionable(&a.decision)).map(|a| a.id.to_string()).collect();
    canonical_pending.sort();

    let projection_rows = projections::list_pending_inbox_projection(&pool).await.unwrap();
    let mut projection_ids: Vec<String> = projection_rows.iter().map(|r| r.id.clone()).collect();
    projection_ids.sort();
    assert_eq!(projection_ids, canonical_pending);

    for proj_row in &projection_rows {
        let canonical = canonical_all.iter().find(|a| a.id.to_string() == proj_row.id).unwrap();
        assert_eq!(proj_row.decision, canonical.decision.to_string());
        assert_eq!(proj_row.stage_id, canonical.stage_id);
        assert_eq!(proj_row.run_id, canonical.run_id.to_string());
    }
    for approval in &canonical_all {
        let in_proj = projection_rows.iter().any(|r| r.id == approval.id.to_string());
        assert_eq!(in_proj, is_actionable(&approval.decision));
    }
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
