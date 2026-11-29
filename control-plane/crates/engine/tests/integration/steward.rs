#[tokio::test]
async fn steward_pipeline_tests_persists_analysis_and_deterministic_artifacts() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let completed_at = Utc::now();

    for idx in 0..10 {
        let mut run = make_run(RunId::new(), idea_id, RunStatus::Completed);
        run.workflow_family = Some("mvp_live".into());
        run.project_key = Some("crypto-savings".into());
        run.risk_class = Some("high".into());
        run.stack = Some("swiftui".into());
        run.workflow_snapshot_hash = Some("a".repeat(64));
        run.catalog_snapshot_hash = Some("b".repeat(64));
        run.workflow_snapshot_json = Some(r#"{"workflow":{"id":"mvp_live"}}"#.into());
        run.catalog_snapshot_json = Some(r#"{"agents":[]}"#.into());
        run.completed_at = Some(completed_at - chrono::Duration::seconds(idx));
        runs::insert(&pool, &run).await.unwrap();
    }

    let mut legacy = make_run(RunId::new(), idea_id, RunStatus::Completed);
    legacy.completed_at = Some(completed_at - chrono::Duration::seconds(20));
    runs::insert(&pool, &legacy).await.unwrap();

    let artifact_base = tempfile::tempdir().unwrap();
    let runtime_inputs = steward_test_runtime_inputs();
    let analysis = engine::steward::run_steward_analysis(
        &pool,
        &runtime_inputs,
        engine::steward::StewardAnalysisRequest::manual(artifact_base.path()),
    )
    .await
    .unwrap();

    assert_eq!(analysis.status.to_string(), "completed");
    assert_eq!(analysis.cohort_quality.to_string(), "strong");
    assert_eq!(analysis.run_count, 5);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&analysis.cohort_keys_json).unwrap(),
        serde_json::json!({
            "risk_class": "high",
            "workflow_family": "mvp_live"
        })
    );
    assert_eq!(
        analysis.agent_catalog_snapshot_hash,
        runtime_inputs.agent_catalog_hash
    );
    assert_eq!(
        analysis.steward_config_snapshot_hash,
        runtime_inputs.steward_config_hash
    );

    let persisted = db::repos::steward::find_analysis(&pool, &analysis.id)
        .await
        .unwrap()
        .expect("analysis should persist");
    assert_eq!(
        persisted.metrics_snapshot_artifact_id,
        analysis.metrics_snapshot_artifact_id
    );

    let root = analysis_root(artifact_base.path(), &analysis.id);
    let metrics_path = root
        .join("active-catalog-io")
        .join("steward")
        .join("metrics-window.json");
    let metrics_json = std::fs::read_to_string(metrics_path).unwrap();
    let metrics: serde_json::Value = serde_json::from_str(&metrics_json).unwrap();
    assert_eq!(metrics["run_count"], 5);
    assert_eq!(metrics["legacy_pre_p049_excluded_count"], 1);

    let workflow_snapshot_path = root
        .join("active-catalog-io")
        .join("steward")
        .join("workflow-snapshot.json");
    let workflow_snapshot: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(workflow_snapshot_path).unwrap()).unwrap();
    assert_eq!(
        workflow_snapshot["primary_workflow_family"],
        serde_json::json!("mvp_live")
    );
    assert_eq!(workflow_snapshot["snapshot_count"], serde_json::json!(1));
    assert!(
        root.join("active-catalog-io")
            .join("steward")
            .join("catalog-snapshot.json")
            .exists(),
        "analysis must materialize current daemon-owned catalog snapshot"
    );
}

#[tokio::test]
async fn steward_pipeline_tests_persists_failed_analysis_when_deterministic_slice_errors() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let completed_at = Utc::now();
    let mut run = make_run(RunId::new(), idea_id, RunStatus::Completed);
    run.workflow_family = Some("mvp_live".into());
    run.project_key = Some("crypto-savings".into());
    run.risk_class = Some("high".into());
    run.stack = Some("swiftui".into());
    run.workflow_snapshot_hash = Some("a".repeat(64));
    run.catalog_snapshot_hash = Some("b".repeat(64));
    run.workflow_snapshot_json = Some("{not-json".into());
    run.catalog_snapshot_json = Some(r#"{"agents":[]}"#.into());
    run.completed_at = Some(completed_at);
    runs::insert(&pool, &run).await.unwrap();

    let result = engine::steward::run_steward_analysis(
        &pool,
        &steward_test_runtime_inputs(),
        engine::steward::StewardAnalysisRequest::manual(tempfile::tempdir().unwrap().path()),
    )
    .await;

    assert!(result.is_err());
    let failed = db::repos::steward::list_analyses(
        &pool,
        10,
        Some(domain::steward::StewardAnalysisStatus::Failed),
    )
    .await
    .unwrap();
    assert_eq!(failed.len(), 1);
    assert!(failed[0]
        .error_summary
        .as_deref()
        .unwrap_or_default()
        .contains("parse workflow snapshot"));
}

#[tokio::test]
async fn steward_pipeline_tests_detects_degradation_and_persists_recommendation() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let completed_at = Utc::now();

    for idx in 0..5 {
        insert_steward_completed_run(
            &pool,
            idea_id,
            completed_at - chrono::Duration::seconds(idx),
            200,
        )
        .await;
    }
    for idx in 5..10 {
        insert_steward_completed_run(
            &pool,
            idea_id,
            completed_at - chrono::Duration::seconds(idx),
            100,
        )
        .await;
    }

    let mut runtime_inputs = steward_test_runtime_inputs();
    runtime_inputs.steward_config.thresholds.insert(
        "lead_time_median_seconds".into(),
        engine::steward::config::StewardThreshold {
            method: "median_percentage".into(),
            trigger: 0.2,
        },
    );

    let artifact_base = tempfile::tempdir().unwrap();
    let analysis = engine::steward::run_steward_analysis(
        &pool,
        &runtime_inputs,
        engine::steward::StewardAnalysisRequest::manual(artifact_base.path()),
    )
    .await
    .unwrap();

    assert_eq!(analysis.degradation_count, 1);
    let recommendations = db::repos::steward::list_recommendations(&pool, &analysis.id)
        .await
        .unwrap();
    assert_eq!(recommendations.len(), 1);
    assert_eq!(recommendations[0].target_metric, "lead_time_median_seconds");

    let alerts_path =
        analysis_root(artifact_base.path(), &analysis.id).join("degradation-alerts.json");
    let alerts_json = std::fs::read_to_string(&alerts_path).unwrap();
    assert!(
        !alerts_json.contains("analysis_id"),
        "deterministic alert artifacts must not embed random analysis ids"
    );
    let second = engine::steward::run_steward_analysis(
        &pool,
        &runtime_inputs,
        engine::steward::StewardAnalysisRequest::manual(artifact_base.path()),
    )
    .await
    .unwrap();
    let second_alerts_json = std::fs::read_to_string(
        analysis_root(artifact_base.path(), &second.id).join("degradation-alerts.json"),
    )
    .unwrap();
    assert_eq!(
        alerts_json, second_alerts_json,
        "deterministic alert artifact bytes must be stable across unchanged reruns"
    );
}

#[tokio::test]
async fn steward_metrics_tests_use_domain_decisions_and_frozen_stage_families() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let run_id = RunId::new();
    let completed_at = Utc::now();
    let mut run = make_run(run_id, idea_id, RunStatus::Completed);
    run.workflow_family = Some("mvp_live".into());
    run.project_key = Some("crypto-savings".into());
    run.risk_class = Some("high".into());
    run.stack = Some("swiftui".into());
    run.workflow_snapshot_hash = Some("a".repeat(64));
    run.catalog_snapshot_hash = Some("b".repeat(64));
    run.workflow_snapshot_json = Some(
        serde_json::json!({
            "workflow": {"id": "mvp_live"},
            "states": {
                "alpha": {"label": "Proposal drafting", "owner": "writer"},
                "beta": {"label": "Build execution", "run": {"sequence": [{"agent": "code_writer", "task": "Implementation pass"}]}},
                "gamma": {"label": "Independent quality audit", "owner": "reviewer"}
            }
        })
        .to_string(),
    );
    run.catalog_snapshot_json = Some(r#"{"agents":[]}"#.into());
    run.started_at = completed_at - chrono::Duration::seconds(100);
    run.completed_at = Some(completed_at);
    runs::insert(&pool, &run).await.unwrap();

    let mut granted = make_approval(run_id, "approval", ApprovalDecision::Granted);
    granted.decided_at = Some(completed_at);
    approvals::insert(&pool, &granted).await.unwrap();
    let mut rejected = make_approval(run_id, "approval", ApprovalDecision::Rejected);
    rejected.decided_at = Some(completed_at);
    approvals::insert(&pool, &rejected).await.unwrap();

    for (stage_id, cost) in [("alpha", 10), ("beta", 20), ("gamma", 30)] {
        let stage_execution_id = StageExecutionId::new();
        let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Completed);
        stage.stage_id = stage_id.into();
        stage.started_at = completed_at - chrono::Duration::seconds(10);
        stage.completed_at = Some(completed_at);
        stages::insert(&pool, &stage).await.unwrap();

        let lineage_id = format!("lineage-{stage_id}");
        let generation_id = format!("generation-{stage_id}");
        sessions::insert_lineage(
            &pool,
            &domain::session::SessionLineage {
                id: lineage_id.clone(),
                run_id: run_id.to_string(),
                agent_id: "agent".into(),
                lineage_id: stage_id.into(),
                session_reuse_scope: "same_invocation_owner".into(),
                session_family_id: None,
                active_generation_id: Some(generation_id.clone()),
                created_at: completed_at,
                closed_at: None,
            },
        )
        .await
        .unwrap();
        sessions::insert_generation(
            &pool,
            &domain::session::SessionGeneration {
                id: generation_id.clone(),
                lineage_id,
                generation: 1,
                invocation_owner_key: "owner".into(),
                provider_session_id: Some("provider-session".into()),
                binding_fingerprint: "fingerprint".into(),
                rehydrated_from_checkpoint_artifact_id: None,
                working_directory: "/tmp/ws".into(),
                workspace_mode: "read_only".into(),
                runtime_provider: "claude".into(),
                runtime_model: "opus".into(),
                status: domain::session::SessionGenerationStatus::Closed,
                turn_count: 1,
                estimated_input_tokens: 0,
                latest_cached_input_tokens: None,
                latest_output_tokens: None,
                latest_model_context_window: None,
                cumulative_prompt_tokens: 0,
                cumulative_cost_cents: cost,
                created_at: completed_at,
                last_activity_at: None,
                ended_at: Some(completed_at),
                end_reason: Some("completed".into()),
            },
        )
        .await
        .unwrap();

        let mut execution = make_agent_execution(stage_execution_id, AgentStatus::Completed);
        execution.session_generation_id = Some(generation_id);
        agent_executions::insert(&pool, &execution).await.unwrap();
    }

    let metrics = engine::steward::metrics::collect_metrics(
        &pool,
        &[run],
        Some(&engine::steward::cohort::CohortKey {
            workflow_family: "mvp_live".into(),
            risk_class: "high".into(),
        }),
        0,
    )
    .await
    .unwrap();

    assert_eq!(metrics.approval_rejection_rate, 0.5);
    assert_eq!(metrics.cost_by_stage_family.get("proposal"), Some(&10));
    assert_eq!(
        metrics.cost_by_stage_family.get("implementation"),
        Some(&20)
    );
    assert_eq!(metrics.cost_by_stage_family.get("audit"), Some(&30));
}

struct FakeStewardAgentExecutor;

#[async_trait::async_trait]
impl engine::steward::service::StewardAgentExecutor for FakeStewardAgentExecutor {
    async fn run_steward_agent(
        &self,
        invocation: engine::steward::service::StewardAgentInvocation,
    ) -> anyhow::Result<()> {
        let steward_root = invocation.chainworks_meta_root.join("steward");
        match invocation.agent_id.as_str() {
            "system_steward" => {
                std::fs::create_dir_all(steward_root.join("reports"))?;
                std::fs::create_dir_all(steward_root.join("proposals"))?;
                std::fs::write(
                    steward_root.join("reports").join("health-report.json"),
                    r#"{"analysis_id":"test","confidence":"high"}"#,
                )?;
                std::fs::write(
                    steward_root.join("proposals").join("agent-tuning.json"),
                    r#"{"analysis_id":"test","status":"proposed"}"#,
                )?;
            }
            "steward_auditor" => {
                std::fs::create_dir_all(steward_root.join("reports"))?;
                std::fs::write(
                    steward_root.join("reports").join("audit-report.json"),
                    r#"{"analysis_id":"test","confidence":"high"}"#,
                )?;
            }
            other => anyhow::bail!("unexpected steward agent {other}"),
        }
        Ok(())
    }
}

#[tokio::test]
async fn steward_pipeline_tests_runs_optional_catalog_lanes_after_inputs_exist() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let completed_at = Utc::now();
    for idx in 0..10 {
        insert_steward_completed_run(
            &pool,
            idea_id,
            completed_at - chrono::Duration::seconds(idx),
            120,
        )
        .await;
    }

    let artifact_base = tempfile::tempdir().unwrap();
    let runtime_inputs = steward_test_runtime_inputs();
    let analysis = engine::steward::service::run_steward_analysis_with_executor(
        &pool,
        &runtime_inputs,
        engine::steward::StewardAnalysisRequest::manual(artifact_base.path()),
        Some(&FakeStewardAgentExecutor),
    )
    .await
    .unwrap();

    assert!(analysis.health_report_artifact_id.is_some());
    assert!(analysis.audit_report_artifact_id.is_some());
    assert!(analysis.agent_tuning_artifact_id.is_some());
    let root = analysis_root(artifact_base.path(), &analysis.id)
        .join("active-catalog-io")
        .join("steward");
    assert!(root.join("reports").join("health-report.json").exists());
    assert!(root.join("reports").join("audit-report.json").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn steward_executor_tests_work_item_runs_active_catalog_agents_through_acp() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let completed_at = Utc::now();
    for idx in 0..10 {
        insert_steward_completed_run(
            &pool,
            idea_id,
            completed_at - chrono::Duration::seconds(idx),
            120,
        )
        .await;
    }

    let temp = tempfile::tempdir().unwrap();
    let temp_root = std::fs::canonicalize(temp.path()).unwrap();
    let script = temp_root.join("steward_acp_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    return json.loads(line)

msg = recv()
send({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": 1}})
msg = recv()
cwd = msg.get("params", {}).get("cwd")
send({"jsonrpc": "2.0", "id": msg["id"], "result": {"sessionId": "steward-fixture"}})
msg = recv()
reports = os.path.join(cwd, "steward", "reports")
proposals = os.path.join(cwd, "steward", "proposals")
os.makedirs(reports, exist_ok=True)
os.makedirs(proposals, exist_ok=True)
with open(os.path.join(reports, "health-report.json"), "w") as f:
    f.write('{"status":"healthy"}')
with open(os.path.join(reports, "audit-report.json"), "w") as f:
    f.write('{"status":"audited"}')
with open(os.path.join(proposals, "agent-tuning.json"), "w") as f:
    f.write('{"status":"proposed"}')
send({"jsonrpc": "2.0", "id": msg["id"], "result": {"stopReason": "end_turn", "sessionId": "steward-fixture"}})
recv()
"#,
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).unwrap();

    let catalog_path = temp_root.join("agents.yaml");
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  steward_profile:
    provider: claude_acp
    model: fixture
    mcp: []
artifacts:
  metrics_window: ${CHAINWORKS_META_ROOT:-.chainworks}/steward/metrics-window.json
  baseline_window: ${CHAINWORKS_META_ROOT:-.chainworks}/steward/baseline-window.json
  sdlc_health_report: ${CHAINWORKS_META_ROOT:-.chainworks}/steward/reports/health-report.json
  stewardship_audit_report: ${CHAINWORKS_META_ROOT:-.chainworks}/steward/reports/audit-report.json
  agent_tuning_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/steward/proposals/agent-tuning.json
skills:
  steward_core:
    type: inline_skill
    description: Steward fixture skill.
agents:
  - id: system_steward
    backend_profile: steward_profile
    skill_ref: steward_core
    inputs: [metrics_window, baseline_window]
    outputs: [sdlc_health_report, agent_tuning_proposal]
    prompt: "Run system steward."
  - id: steward_auditor
    backend_profile: steward_profile
    skill_ref: steward_core
    inputs: [sdlc_health_report]
    outputs: [stewardship_audit_report]
    prompt: "Run steward auditor."
"#,
    )
    .unwrap();

    let (catalog_json, catalog_hash) =
        engine::steward::config::load_agent_catalog_json(&catalog_path).unwrap();
    let mut runtime_inputs = steward_test_runtime_inputs();
    runtime_inputs.agent_catalog_path = catalog_path;
    runtime_inputs.agent_catalog_json = catalog_json;
    runtime_inputs.agent_catalog_hash = catalog_hash;

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_string_lossy().into_owned(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter]));
    let executor = BackgroundExecutor::new_with_steward_runtime_inputs(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp,
        events,
        Arc::new(runtime_inputs),
    );

    let artifact_base = temp_root.join("artifacts");
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::StewardAnalysis,
            None,
            None,
            serde_json::json!({
                "reason": "manual",
                "artifact_base": artifact_base.to_string_lossy()
            }),
        )
        .await
        .unwrap();

    assert!(process_due_item(&executor).await.unwrap());
    let analyses = db::repos::steward::list_analyses(&pool, 10, None)
        .await
        .unwrap();
    assert_eq!(analyses.len(), 1);
    assert!(
        analyses[0].health_report_artifact_id.is_some(),
        "Steward ACP analysis status={} error={:?}",
        analyses[0].status,
        analyses[0].error_summary
    );
    assert!(
        analyses[0].audit_report_artifact_id.is_some(),
        "Steward ACP analysis status={} error={:?}",
        analyses[0].status,
        analyses[0].error_summary
    );
    assert!(
        analyses[0].agent_tuning_artifact_id.is_some(),
        "Steward ACP analysis status={} error={:?}",
        analyses[0].status,
        analyses[0].error_summary
    );
}

#[tokio::test]
async fn steward_trigger_tests_manual_command_enqueues_shared_work_item() {
    let pool = test_pool().await;
    let handler = make_command_handler(pool.clone());

    let result = handler
        .handle(
            Command::RunStewardAnalysis(RunStewardAnalysisCmd {
                reason: "manual".into(),
                artifact_base: Some("/tmp/steward-artifacts".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    assert!(matches!(
        result.result,
        engine::command_handler::CommandResult::StewardAnalysisQueued
    ));
    let item = work_items::claim_next(&pool)
        .await
        .unwrap()
        .expect("manual trigger should enqueue a work item");
    assert_eq!(item.kind, db::work_item::WorkItemKind::StewardAnalysis);
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(payload["reason"], "manual");
    assert_eq!(payload["artifact_base"], "/tmp/steward-artifacts");
}

#[tokio::test]
async fn steward_trigger_tests_completed_run_consumes_config_change_pending_first() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: steward-trigger
  family: steward_family
  risk_class: standard
  stack: rust
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: lead
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  lead_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: lead
    system_role: lead
    backend_profile: lead_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("done".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();
    db::repos::steward::mark_config_change_pending(
        &pool,
        Some("config-hash"),
        Some("catalog-hash"),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let item = work_items::claim_next(&pool)
        .await
        .unwrap()
        .expect("completed run should enqueue steward analysis");
    assert_eq!(item.kind, db::work_item::WorkItemKind::StewardAnalysis);
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(payload["reason"], "config_change");
    assert!(
        db::repos::steward::take_config_change_pending(&pool)
            .await
            .unwrap()
            .is_none(),
        "config-change pending flag must be consumed once"
    );
}

#[tokio::test]
async fn steward_trigger_tests_post_run_hook_honors_interval() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    db::repos::steward::set_post_run_trigger_config(&pool, true, 2)
        .await
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: steward-trigger
  family: steward_family
  risk_class: standard
  stack: rust
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: lead
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  lead_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: lead
    system_role: lead
    backend_profile: lead_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    for idx in 0..2 {
        let run_id = RunId::new();
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.current_state = Some("done".into());
        run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
        run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
        runs::insert(&pool, &run).await.unwrap();
        orchestrator.advance_run(run_id).await.unwrap();

        if idx == 0 {
            for item in work_items::list_by_status(&pool, WorkItemStatus::Pending)
                .await
                .unwrap()
            {
                if item.kind == WorkItemKind::StewardAnalysis {
                    let payload: serde_json::Value =
                        serde_json::from_str(&item.payload_json).unwrap();
                    assert_ne!(
                        payload["completed_run_id"],
                        run_id.to_string(),
                        "first completed run must only increment post-run counter"
                    );
                }
            }
        } else {
            // The scheduler's indexed cutoff delays claims of freshly queued work.
            let item = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(item) = work_items::claim_next(&pool).await.unwrap() {
                        break item;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("second completed run should enqueue steward analysis");
            assert_eq!(item.kind, db::work_item::WorkItemKind::StewardAnalysis);
            let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
            assert_eq!(payload["reason"], "post_run_hook");
            assert_eq!(payload["completed_run_id"], run_id.to_string());
        }
    }
}
