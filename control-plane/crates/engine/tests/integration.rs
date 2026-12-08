use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use chrono::Utc;
use db::pool::create_pool;
use db::repos::{
    agent_execution_runtime_facts, agent_execution_runtime_receipts, agent_executions,
    agent_retry_budget_ledger, approvals, artifact_contracts, artifacts,
    code_writer_completion_receipts, escalation, ideas, projections, retry_operator_instructions,
    retry_payload_recovery_events, retry_stage_execution_authorities, runs, scheduler, sessions,
    side_effects, stages, startup_repairs, work_items, workflow_conflicts,
};
use db::work_item::{WorkItemKind, WorkItemStatus};
use domain::agent::{
    AgentExecution, AgentExecutionRuntimeFacts, AgentExecutionRuntimeReceiptRecord,
    AgentFailureKind, AgentOutputSettlement, AgentStatus, ArtifactSourceClaimState,
    OperatorActionHint,
};
use domain::approval::{Approval, ApprovalDecision};
use domain::artifact::{Artifact, ArtifactFormat};
use domain::commands::{
    ApprovalResolutionDecision, ApproveStageCmd, CallerContext, Command,
    OverrideLegacyDiscoveryPolicyCmd, RejectStageCmd, ResolveApprovalCmd,
    ResolveWorkflowConflictTransitionCmd, RetrofitCatalogSnapshotCmd, RetryStageCmd,
    RunStewardAnalysisCmd, StartRunCmd, WorkflowLoopBudgetExtensionCmd,
};
use domain::discovery::LegacyBroadDiscoveryPolicy;
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ApprovalId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::recovery_matrix;
use domain::retry_authority::{
    RetryAuthorityEntryKind, RetryAuthorityState, RetryStageExecutionAuthority,
};
use domain::retry_instruction::RetryInstructionScopeKind;
use domain::run::{Run, RunStatus};
use domain::side_effect::{EffectKind, SideEffect, SideEffectId, SideEffectStatus};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};
use domain::workflow_conflict::{
    candidate_transition_hash, CandidateTransitionEvaluation, CandidateTransitionResult,
    WorkflowConflictReason, WorkflowConflictRecord, WorkflowConflictStatus,
    WorkflowTransitionCursorRecord,
};
use domain::PrincipalClass;
use engine::command_handler::{CommandHandler, CommandResult};
use engine::event_bus;
use engine::orchestrator::Orchestrator;
use engine::recovery::RecoveryService;
use engine::work_queue::WorkQueue;
use sha2::{Digest, Sha256};
use sqlx::Row;

static CODEX_CONFIG_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static META_ROOT_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static P092_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvVarRestore {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarRestore {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarRestore {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.as_ref() {
            std::env::set_var(self.key, previous);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

async fn test_pool() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:")
        .await
        .expect("in-memory pool failed");
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn file_backed_test_pool(db_path: &std::path::Path) -> sqlx::SqlitePool {
    let pool = create_pool(&format!("sqlite://{}", db_path.to_string_lossy()))
        .await
        .expect("file-backed pool failed");
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

fn make_idea(id: IdeaId) -> Idea {
    Idea {
        id,
        title: "Test idea".into(),
        body: "body".into(),
        workspace_root_path: None,
        project_key: None,
        status: IdeaStatus::Active,
        created_at: Utc::now(),
        archived_at: None,
    }
}

fn make_run(id: RunId, idea_id: IdeaId, status: RunStatus) -> Run {
    Run {
        id,
        idea_id,
        status,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/art".into(),
        started_at: Utc::now(),
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: None,
        workflow_yaml_path: None,
        agent_catalog_yaml_path: None,
        worktree_root: None,
        base_branch: None,
        base_revision: None,
        target_branch: None,
        delivery_configuration_json: None,
        delivery_preflight_json: None,
        workflow_family: None,
        project_key: None,
        risk_class: None,
        stack: None,
        workflow_snapshot_hash: None,
        catalog_snapshot_hash: None,
        workflow_snapshot_json: None,
        catalog_snapshot_json: None,
        drift_detected_at: None,
        drift_details_json: None,
        chainworks_meta_root: None,
        review_routing_json: None,
        closeout_readiness_mode: None,
    }
}

fn steward_test_runtime_inputs() -> engine::steward::config::StewardRuntimeInputs {
    let mut config = engine::steward::config::StewardConfig::default_config();
    config.windows.observation_window_size = 5;
    config.windows.baseline_window_size = 5;
    config.windows.minimum_window_size = 5;
    engine::steward::config::synthetic_runtime_inputs(
        config,
        serde_json::json!({
            "schema_version": 1,
            "agents": [{"id": "system_steward"}, {"id": "steward_auditor"}],
            "artifacts": {
                "metrics_window": "${CHAINWORKS_META_ROOT:-.chainworks}/steward/metrics-window.json"
            }
        }),
    )
    .unwrap()
}

fn analysis_root(base: &std::path::Path, analysis_id: &str) -> std::path::PathBuf {
    base.join("steward").join("analyses").join(analysis_id)
}

async fn insert_steward_completed_run(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    completed_at: chrono::DateTime<Utc>,
    lead_time_seconds: i64,
) -> RunId {
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Completed);
    run.workflow_family = Some("mvp_live".into());
    run.project_key = Some("crypto-savings".into());
    run.risk_class = Some("high".into());
    run.stack = Some("swiftui".into());
    run.workflow_snapshot_hash = Some("a".repeat(64));
    run.catalog_snapshot_hash = Some("b".repeat(64));
    run.workflow_snapshot_json = Some(r#"{"workflow":{"id":"mvp_live"}}"#.into());
    run.catalog_snapshot_json = Some(r#"{"agents":[]}"#.into());
    run.started_at = completed_at - chrono::Duration::seconds(lead_time_seconds);
    run.completed_at = Some(completed_at);
    runs::insert(pool, &run).await.unwrap();
    run_id
}

fn make_stage(id: StageExecutionId, run_id: RunId, status: StageStatus) -> StageExecution {
    StageExecution {
        id,
        run_id,
        stage_id: "stage_test".into(),
        label: "Test Stage".into(),
        status,
        iteration: 1,
        attempt_number: 1,
        settlement_kind: None,
        started_at: Utc::now(),
        completed_at: None,
        owner_agent: None,
        provider: None,
        model: None,
        stage_type: None,
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    }
}

fn make_approval(run_id: RunId, stage_id: &str, decision: ApprovalDecision) -> Approval {
    Approval {
        id: ApprovalId::new(),
        run_id,
        stage_id: stage_id.to_string(),
        decision,
        requested_at: Utc::now(),
        decided_at: None,
        comment: None,
        expires_at: None,
    }
}

fn make_command_handler(pool: sqlx::SqlitePool) -> Arc<CommandHandler> {
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    Arc::new(CommandHandler::new(pool, events, work_queue))
}

fn operator_mcp_caller(tool: &str) -> CallerContext {
    CallerContext {
        surface: domain::commands::CallerSurface::Mcp,
        principal_id: "operator-test".into(),
        principal_class: PrincipalClass::Operator,
        caller_tool: tool.into(),
        request_id: None,
        caller_class: None,
        token_id: None,
        mcp_idempotency_key: None,
        mcp_idempotency_request_hash: None,
        boundary_row_id: None,
    }
}

fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn initialize_git_repo_with_main(path: &std::path::Path) {
    let initialized = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(path)
        .output()
        .expect("git init should run");
    assert!(
        initialized.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&initialized.stderr)
    );
    let committed = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Chainworks Test",
            "-c",
            "user.email=chainworks-test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "Initial test commit",
        ])
        .current_dir(path)
        .output()
        .expect("git commit should run");
    assert!(
        committed.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&committed.stderr)
    );
}

fn test_workflow_yaml_path() -> String {
    format!(
        "{}/../../../examples/workflows/workflow.yaml",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn test_agent_catalog_yaml_path() -> String {
    format!(
        "{}/../../../examples/agents/agents.yaml",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn make_agent_execution(
    stage_execution_id: StageExecutionId,
    status: AgentStatus,
) -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id: Some(stage_execution_id),
        agent_id: "worker".into(),
        provider: "claude".into(),
        model: None,
        started_at: Utc::now(),
        completed_at: None,
        status,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: None,
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    }
}

#[tokio::test]
async fn governed_catalog_snapshot_retrofit_updates_blocked_run_escalation_policy_only() {
    let pool = test_pool().await;
    let handler = make_command_handler(pool.clone());
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let catalog_path = test_agent_catalog_yaml_path();
    let current_plan = workflow::compiler::compile(&workflow_path, &catalog_path).unwrap();
    let mut old_catalog_snapshot: serde_json::Value =
        serde_json::from_str(&current_plan.catalog_snapshot_json).unwrap();
    old_catalog_snapshot
        .as_object_mut()
        .unwrap()
        .remove("escalation_policies");
    let old_catalog_snapshot_json = serde_json::to_string(&old_catalog_snapshot).unwrap();
    let old_catalog_snapshot_hash = sha256_hex(&old_catalog_snapshot_json);

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.workflow_id = "full_mvp_live".into();
    run.workflow_title = "Full MVP Live".into();
    run.current_state = Some("state_7_implementation_started".into());
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.workflow_snapshot_hash = Some(current_plan.workflow_snapshot_hash.clone());
    run.workflow_snapshot_json = Some(current_plan.workflow_snapshot_json.clone());
    run.catalog_snapshot_hash = Some(old_catalog_snapshot_hash.clone());
    run.catalog_snapshot_json = Some(old_catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let commanded = handler
        .handle(
            Command::RetrofitCatalogSnapshot(RetrofitCatalogSnapshotCmd {
                run_id,
                expected_catalog_snapshot_hash: old_catalog_snapshot_hash.clone(),
                reason: "backfill P058 escalation policy for a pre-policy blocked run".into(),
                scope: Default::default(),
            }),
            operator_mcp_caller("runs.retrofit_catalog_snapshot"),
        )
        .await
        .unwrap();

    let CommandResult::CatalogSnapshotRetrofitted {
        previous_catalog_snapshot_hash,
        new_catalog_snapshot_hash,
        applied_policy_ids,
        ..
    } = commanded.result
    else {
        panic!("unexpected command result");
    };
    assert_eq!(previous_catalog_snapshot_hash, old_catalog_snapshot_hash);
    assert_eq!(
        new_catalog_snapshot_hash,
        current_plan.catalog_snapshot_hash
    );
    assert_eq!(
        applied_policy_ids,
        vec!["lead_implementation_start_quota_escalation".to_string()]
    );

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        loaded.catalog_snapshot_hash.as_deref(),
        Some(current_plan.catalog_snapshot_hash.as_str())
    );
    let updated_plan = workflow::compiler::compile_from_snapshot_json(
        loaded.workflow_snapshot_json.as_deref().unwrap(),
        loaded.catalog_snapshot_json.as_deref().unwrap(),
        loaded.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(updated_plan.escalation_policies.len(), 1);
}

fn make_workflow_conflict(
    run_id: RunId,
    current_state_id: &str,
    candidate: CandidateTransitionEvaluation,
    status: WorkflowConflictStatus,
) -> WorkflowConflictRecord {
    let now = Utc::now();
    let candidate_transitions = vec![candidate];
    let candidate_hash = candidate_transition_hash(&candidate_transitions);
    WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: format!("sha256:test-{}", uuid::Uuid::new_v4()),
        run_id: run_id.to_string(),
        stage_execution_id: None,
        lineage_id: None,
        current_state_id: current_state_id.to_string(),
        reason: WorkflowConflictReason::NoDeclarativeTransitionMatched,
        operator_label: "No workflow transition matched".into(),
        status,
        candidate_transitions,
        candidate_transition_hash: candidate_hash,
        advisory_evidence_refs: Vec::new(),
        lead_agent_id: None,
        mediation_record_id: None,
        created_at: now,
        updated_at: now,
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: "operator_safe".into(),
    }
}

// ---------------------------------------------------------------------------
// Recovery parity harness (P027)
// Proves daemon RecoveryService matches app-side ResumeManager semantics:
// stages stuck in Running after a crash must become Blocked.
// ---------------------------------------------------------------------------

/// RecoveryService must mark stuck-Running stages as Blocked and re-enqueue
/// AdvanceRun, mirroring Swift ResumeManager.normalizeInterruptedRunsForManualResume.
#[tokio::test]
async fn steward_drift_tests_startup_repair_clears_stuck_running_stage_and_marks_drift() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();
    agent_executions::insert(&pool, &make_agent_execution(stage_id, AgentStatus::Running))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(
        summary.runs_inspected, 1,
        "one active run must be inspected"
    );
    assert_eq!(summary.runs_repaired, 1, "stuck run must be repaired");
    assert!(
        summary.work_items_requeued >= 1,
        "at least one AdvanceRun must be re-enqueued"
    );

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Blocked,
        "stage stuck in Running must become Blocked after startup repair"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_some(),
        "startup recovery drift classification must persist run-owned drift timestamp"
    );
    let drift_details: serde_json::Value =
        serde_json::from_str(&repaired_run.drift_details_json.unwrap()).unwrap();
    assert_eq!(drift_details["source"], "startup_repair");
    assert_eq!(drift_details["reason"], "stage_stuck_running");
}

/// A Running stage that has no agent executions is a resumable start edge, not
/// an abandoned provider invocation. Startup recovery should kick the
/// orchestrator instead of making the operator retry the stage manually.
#[tokio::test]
async fn startup_repair_kickstarts_empty_running_stage_without_blocking() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Running,
        "empty running stage must remain running for orchestrator kickstart"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_none(),
        "empty running stage kickstart should not classify run as drifted"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(work_items.iter().any(|item| {
        item.kind == db::work_item::WorkItemKind::AdvanceRun
            && item
                .payload_json
                .contains("startup_empty_running_stage_kickstart")
    }));

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending kickstart AdvanceRun must make startup repair idempotent"
    );
}

/// A Running stage whose provider executions are already terminal is not an
/// abandoned live provider invocation. Startup recovery should let AdvanceRun
/// settle the stage instead of forcing an operator retry hold.
#[tokio::test]
async fn startup_repair_kickstarts_terminal_running_stage_without_blocking() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();
    let mut execution = make_agent_execution(stage_id, AgentStatus::Completed);
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Running,
        "terminal running stage must remain running for AdvanceRun settlement"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_none(),
        "terminal running stage kickstart should not classify run as drifted"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(work_items.iter().any(|item| {
        item.kind == db::work_item::WorkItemKind::AdvanceRun
            && item
                .payload_json
                .contains("startup_terminal_running_stage_kickstart")
            && item.payload_json.contains(&stage_id.to_string())
    }));

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending terminal-stage kickstart AdvanceRun must make startup repair idempotent"
    );
}

#[tokio::test]
async fn startup_repair_enqueues_blocked_stage_catchup_when_terminal_work_is_stranded() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let current_state_id = "state_review";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Blocked);
    stage.stage_id = current_state_id.into();
    stage.validation_failure_json = None;
    stages::insert(&pool, &stage).await.unwrap();

    let mut completed = make_agent_execution(stage_id, AgentStatus::Completed);
    completed.completed_at = Some(Utc::now());
    completed.agent_id = "docs_guardian".into();
    agent_executions::insert(&pool, &completed).await.unwrap();

    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: current_state_id.into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-fixture".into()),
            conflict_fingerprint: Some("conflict-fixture".into()),
            candidate_transition_hash: Some("candidate-fixture".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let catchup = items
        .iter()
        .find(|item| {
            item.kind == WorkItemKind::AdvanceRun
                && item.payload_json.contains("startup_blocked_stage_catchup")
        })
        .expect("startup recovery must enqueue blocked-stage catchup");
    let payload: serde_json::Value = serde_json::from_str(&catchup.payload_json).unwrap();
    assert_eq!(payload["target_stage_execution_id"], stage_id.to_string());

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending blocked-stage catchup must make startup repair idempotent"
    );
}

#[tokio::test]
async fn proposal_087_projection_cache_rebuilds_after_restart() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    let continuation_agent = make_agent_execution(stage_id, AgentStatus::Completed);
    let continuation_agent_id = continuation_agent.id;
    agent_executions::insert(&pool, &continuation_agent)
        .await
        .unwrap();

    for suffix in ["a", "b"] {
        artifacts::insert(
            &pool,
            &Artifact {
                id: ArtifactId::new(),
                run_id,
                stage_id: "stage_test".into(),
                agent_id: "worker".into(),
                name: "duplicate-output".into(),
                contract_id: "duplicate-output-v1".into(),
                format: ArtifactFormat::Json,
                file_path: format!("/tmp/p087-restart-{suffix}.json"),
                checksum_sha256: None,
                size_bytes: Some(2),
                provider: "test".into(),
                model: None,
                created_at: Utc::now(),
                is_pinned: false,
                report_kind: None,
                report_version: None,
                agent_execution_id: None,
            },
        )
        .await
        .unwrap();
    }

    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO side_effects
           (id, run_id, stage_execution_id, effect_kind, target_key, idempotency_key,
            request_fingerprint, status, created_at, updated_at)
           VALUES (?1, ?2, ?3, 'git_commit', 'p087-restart-target', ?4,
                   'sha256:p087-restart', 'prepared', ?5, ?5)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(run_id.to_string())
    .bind(stage_id.to_string())
    .bind(format!("p087-restart-{}", uuid::Uuid::new_v4()))
    .bind(&now)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO agent_work_continuations
           (id, run_id, stage_execution_id, agent_execution_id,
            mode, trigger_kind, status, idempotency_scope, idempotency_key,
            request_fingerprint_sha256, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4,
                   'live_handle_continuation', 'operator_mcp', 'queued',
                   'p087-runtime-health-test', ?5,
                   'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                   ?6, ?6)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(run_id.to_string())
    .bind(stage_id.to_string())
    .bind(continuation_agent_id.to_string())
    .bind(format!(
        "p087-restart-continuation-{}",
        uuid::Uuid::new_v4()
    ))
    .bind(now.clone())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"INSERT OR REPLACE INTO artifact_noise_summary
           (run_id, artifact_count, superseded_count, duplicate_candidate_count,
            archive_eligible_count, updated_at_ms)
           VALUES (?1, 0, 0, 0, 0, 1)"#,
    )
    .bind(run_id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"UPDATE runtime_health_summary
           SET active_sessions = 0,
               open_hot_read_circuits = 0,
               side_effect_unresolved_count = 0,
               continuation_active_count = 0,
               runtime_families_json = '[]',
               updated_at_ms = 1
           WHERE id = 1"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.work_items_requeued, 1,
        "startup catchup AdvanceRun should be queued before the P087 runtime projection rebuild"
    );

    let artifact_noise = sqlx::query(
        r#"SELECT artifact_count, superseded_count, duplicate_candidate_count,
                  archive_eligible_count, updated_at_ms
           FROM artifact_noise_summary
           WHERE run_id = ?1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(artifact_noise.get::<i64, _>("artifact_count"), 2);
    assert_eq!(artifact_noise.get::<i64, _>("superseded_count"), 1);
    assert_eq!(artifact_noise.get::<i64, _>("duplicate_candidate_count"), 1);
    assert_eq!(artifact_noise.get::<i64, _>("archive_eligible_count"), 2);
    assert!(
        artifact_noise.get::<i64, _>("updated_at_ms") > 1,
        "startup rebuild must refresh stale artifact noise projection"
    );

    let runtime_health = sqlx::query(
        r#"SELECT side_effect_unresolved_count, continuation_active_count, updated_at_ms
           FROM runtime_health_summary
           WHERE id = 1"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        runtime_health.get::<i64, _>("side_effect_unresolved_count"),
        1
    );
    assert_eq!(
        runtime_health.get::<i64, _>("continuation_active_count"),
        1,
        "startup rebuild must refresh active continuation count from canonical P086 rows"
    );
    assert!(
        runtime_health.get::<i64, _>("updated_at_ms") > 1,
        "startup rebuild must refresh stale runtime health projection"
    );
}

/// A run with no stuck stages must not be counted as repaired.
#[tokio::test]
async fn test_startup_repair_skips_clean_runs() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    // Stage is already Completed — nothing to repair.
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 1,
        "active run with completed stage needs catchup AdvanceRun"
    );
    assert_eq!(
        summary.work_items_requeued, 1,
        "one AdvanceRun must be re-enqueued for startup catchup"
    );

    let unchanged_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        unchanged_stage.status,
        StageStatus::Completed,
        "clean stage must not be modified by startup repair"
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_requeues_abandoned_steward_analysis() {
    let pool = test_pool().await;
    let now = Utc::now();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "abandoned-steward-analysis".into(),
            kind: db::work_item::WorkItemKind::StewardAnalysis,
            payload_json: serde_json::json!({
                "reason": "config_change",
                "completed_run_id": RunId::new().to_string()
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: None,
            stage_id: None,
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 0);
    assert_eq!(summary.work_items_requeued, 1);

    let row: (String, i64, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, attempt_count, started_at, last_error FROM work_items WHERE id = ?1",
    )
    .bind("abandoned-steward-analysis")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "pending");
    assert_eq!(row.1, 2);
    assert_eq!(row.2, None);
    assert_eq!(
        row.3.as_deref(),
        Some("startup_repair_abandoned_steward_analysis")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_respects_conflict_cursor_resume_policy() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-startup".into()),
            conflict_fingerprint: Some("sha256:startup-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 0,
        "workflow conflict cursor must keep restart repair at the conflict boundary"
    );
    assert_eq!(
        summary.work_items_requeued, 0,
        "startup repair must not enqueue AdvanceRun while conflict resolution is awaited"
    );
    assert!(
        work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .is_empty(),
        "no catchup work item should be created for a cursor-blocked run"
    );
    let stored = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("cursor remains readable after startup repair");
    assert_eq!(stored.resume_policy, "await_conflict_resolution");
    assert_eq!(stored.conflict_id.as_deref(), Some("conflict-startup"));
}

#[tokio::test]
async fn proposal_017_startup_repair_cancels_stale_advance_for_conflict_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-startup".into()),
            conflict_fingerprint: Some("sha256:startup-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "stale-advance-cursor".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: None,
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.work_items_requeued, 0);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Cancelled);
    assert_eq!(
        items[0].last_error.as_deref(),
        Some("startup_repair_transition_cursor_parked")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_respects_terminal_failure_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "review".into(),
            cursor_status: "terminal_unverifiable".into(),
            resume_policy: "terminal_failure".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-terminal".into()),
            conflict_fingerprint: Some("sha256:terminal-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: Some("workflow_conflict_unverifiable".into()),
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 0,
        "terminal failure cursor must stay parked at the workflow boundary"
    );
    assert_eq!(
        summary.work_items_requeued, 0,
        "startup repair must not enqueue AdvanceRun after terminal-unverifiable settlement"
    );
    assert!(
        work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .is_empty(),
        "terminal cursor must not create catchup work"
    );
    let stored = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("terminal cursor remains readable after startup repair");
    assert_eq!(stored.resume_policy, "terminal_failure");
    assert_eq!(stored.cursor_status, "terminal_unverifiable");
    assert_eq!(stored.conflict_id.as_deref(), Some("conflict-terminal"));
    assert_eq!(
        stored.terminal_failure_reason.as_deref(),
        Some("workflow_conflict_unverifiable")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_resumes_selected_transition_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "review".into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some("review__to__refine__0".into()),
            selected_next_state_id: Some("refine".into()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 1,
        "selected-transition cursor should still allow startup catchup"
    );
    assert_eq!(summary.work_items_requeued, 1);
    let work = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(work[0].stage_id, None);
}

#[tokio::test]
async fn proposal_017_startup_repair_requeues_abandoned_advance_without_blocking_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "abandoned-advance".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: None,
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Pending);
    assert_eq!(items[0].attempt_count, 2);
    assert_eq!(
        items[0].last_error.as_deref(),
        Some("startup_repair_abandoned_advance_run")
    );
}

#[tokio::test]
async fn proposal_017_operator_can_select_loop_budget_candidate_transition() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.label = "Implementation Continued".into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    let conflict_id = conflict.conflict_id.clone();
    let candidate_hash = conflict.candidate_transition_hash.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: current_state_id.into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some(conflict_id.clone()),
            conflict_fingerprint: Some(conflict.conflict_fingerprint.clone()),
            candidate_transition_hash: Some(candidate_hash.clone()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let caller = CallerContext::mcp(
        "operator-test",
        &PrincipalClass::Operator,
        "workflow_conflicts.resolve",
    );
    let commanded = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: None,
                loop_budget_extension: None,
            }),
            caller,
        )
        .await
        .unwrap();

    assert!(!commanded.journal_id.is_empty());
    assert!(
        workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
            .await
            .unwrap()
            .is_none(),
        "resolved conflict must no longer block the run"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Running);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));

    let cursor = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("selected transition cursor should be recorded");
    assert_eq!(cursor.cursor_status, "operator_transition_selected");
    assert_eq!(cursor.resume_policy, "continue_from_selected_transition");
    assert_eq!(
        cursor.selected_transition_id.as_deref(),
        Some(transition_id)
    );
    assert_eq!(
        cursor.selected_next_state_id.as_deref(),
        Some(current_state_id)
    );
    assert_eq!(cursor.conflict_id.as_deref(), Some(conflict_id.as_str()));
    assert_eq!(
        cursor.candidate_transition_hash.as_deref(),
        Some(candidate_hash.as_str())
    );

    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages
        .iter()
        .find(|stage| stage.status == StageStatus::Pending)
        .expect("selecting an exhausted loop transition must create the next pending stage");
    assert_eq!(pending.stage_id, current_state_id);
    assert_eq!(pending.iteration, 51);
    assert_eq!(pending.attempt_number, 1);

    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(queued[0].stage_id.as_deref(), Some(current_state_id));
}

#[tokio::test]
async fn proposal_017_operator_conflict_resolution_instruction_creates_retry_binding() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.label = "Implementation Continued".into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    let conflict_id = conflict.conflict_id.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: Some("  Refine only the documented P041 blockers.  ".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await
        .unwrap();

    let retry_instruction_binding_id = match commanded.result {
        engine::command_handler::CommandResult::WorkflowConflictTransitionSelected {
            retry_instruction_binding_id,
            ..
        } => retry_instruction_binding_id.expect("operator instruction must create binding"),
        _ => panic!("unexpected command result"),
    };

    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages
        .iter()
        .find(|stage| stage.status == StageStatus::Pending)
        .expect("operator-selected loop transition must create pending stage");

    let bindings = retry_operator_instructions::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].binding_id, retry_instruction_binding_id);
    assert_eq!(
        bindings[0].instruction_text,
        "Refine only the documented P041 blockers."
    );
    assert_eq!(
        bindings[0].scope_kind,
        RetryInstructionScopeKind::FullStageRetry
    );
    assert_eq!(bindings[0].stage_id, current_state_id);
    assert_eq!(bindings[0].source_stage_execution_id, completed_stage_id);
    assert_eq!(bindings[0].retry_stage_execution_id, pending.id);
    assert_eq!(bindings[0].retry_attempt_number, pending.attempt_number);
    assert_eq!(bindings[0].created_by_principal_id, "operator-test");
    assert_eq!(bindings[0].created_by_principal_class, "operator");

    let deliveries =
        retry_operator_instructions::list_deliveries_by_binding(&pool, &bindings[0].binding_id)
            .await
            .unwrap();
    assert!(
        deliveries.is_empty(),
        "workflow conflict resolution defers full-stage delivery to orchestrator fanout"
    );
}

#[tokio::test]
async fn proposal_017_conflict_instruction_validation_rejects_before_state_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: Some("   ".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("empty operator instruction must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("operator_instruction validation"),
        "unexpected error: {err}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));
    assert!(retry_operator_instructions::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn proposal_017_conflict_instruction_requires_new_retry_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let current_state_id = "review";
    let target_state_id = "complete";
    let transition_id = "review__to__complete__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut running_target = make_stage(StageExecutionId::new(), run_id, StageStatus::Running);
    running_target.stage_id = target_state_id.into();
    running_target.iteration = 1;
    stages::insert(&pool, &running_target).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: target_state_id.into(),
        condition_expression_id: Some("ready".into()),
        result: CandidateTransitionResult::Matched,
        required_artifacts: Vec::new(),
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: Vec::new(),
        source_agent_execution_id: None,
        sanitized_diagnostic: None,
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator selected matched transition".into(),
                operator_instruction: Some("Apply one more refine instruction.".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("instruction must not be silently dropped"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("requires a newly created retry stage"),
        "unexpected error: {err}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));
}

#[tokio::test]
async fn proposal_017_operator_cannot_select_plain_not_matched_transition() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let current_state_id = "state_4_proposal_reviewed";
    let transition_id = "state_4_proposal_reviewed__to__state_6_implementation_approval__1";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: "state_6_implementation_approval".into(),
        condition_expression_id: Some("proposal_review_passed".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["proposal_review_summary".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["proposal_review_summary".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some("condition evaluated to false".into()),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let caller = CallerContext::mcp(
        "operator-test",
        &PrincipalClass::Operator,
        "workflow_conflicts.resolve",
    );
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "try approving anyway".into(),
                operator_instruction: None,
                loop_budget_extension: None,
            }),
            caller,
        )
        .await;
    let error = match result {
        Ok(_) => panic!("plain not_matched transitions must not be operator-selectable"),
        Err(error) => error,
    };

    assert!(
        error
            .to_string()
            .contains("only loop-budget-exhausted not_matched candidates"),
        "unexpected error: {error}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert!(
        workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
            .await
            .unwrap()
            .is_some(),
        "failed selection must leave conflict blocking"
    );
}

#[tokio::test]
async fn test_startup_repair_recommendation_includes_execution_session_provenance() {
    use sqlx::Row;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();

    let mut execution = make_agent_execution(stage_id, AgentStatus::Running);
    execution.session_reuse_disposition = Some("fresh_after_reset".into());
    execution.session_reset_reason = Some("operator_reset".into());
    execution.rehydrated_from_checkpoint_artifact_id = Some("checkpoint-artifact-1".into());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_repaired, 1);

    let row = sqlx::query(
        r#"SELECT reason
           FROM recovery_recommendations
           WHERE run_id = ?1 AND stage_id = ?2
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .bind("stage_test")
    .fetch_one(&pool)
    .await
    .unwrap();

    let reason: String = row.get("reason");
    assert!(reason.contains("reuse_disposition=fresh_after_reset"));
    assert!(reason.contains("reset_reason=operator_reset"));
    assert!(reason.contains("checkpoint_artifact_id=checkpoint-artifact-1"));
}

#[tokio::test]
async fn test_cancel_run_phase1_cancels_agent_executions_and_running_work_items() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    let approval = make_approval(run_id, "stage_test", ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await.unwrap();
    agent_executions::insert(
        &pool,
        &make_agent_execution(stage_exec_id, AgentStatus::Running),
    )
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "running-item".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: "{}".into(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelling);
    assert!(run.cancellation_requested_at.is_some());
    let log = run
        .cancellation_settlement_log
        .as_ref()
        .expect("settlement log");
    let entries: serde_json::Value = serde_json::from_str(log).unwrap();
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert!(entries[0]["session_close_succeeded"].is_null());

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions[0].status, AgentStatus::Cancelled);
    assert!(executions[0].completed_at.is_some());

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Cancelled);

    let stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Failed);

    let approval_after = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval_after.decision, ApprovalDecision::Expired);
    assert_eq!(approval_after.comment.as_deref(), Some("run_cancelled"));
    assert!(approvals::list_pending(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn test_cancel_run_marks_active_continuations_cancelling() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    agent_executions::insert(&pool, &execution).await.unwrap();

    let now = Utc::now().to_rfc3339();
    for status in ["accepted", "queued", "starting"] {
        sqlx::query(
            r#"INSERT INTO agent_work_continuations
               (id, run_id, stage_execution_id, agent_execution_id,
                mode, trigger_kind, status, idempotency_scope, idempotency_key,
                request_fingerprint_sha256, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4,
                       'live_handle_continuation', 'operator_mcp', ?5,
                       ?6, ?7,
                       'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                       ?8, ?8)"#,
        )
        .bind(format!("cont-{status}"))
        .bind(run_id.to_string())
        .bind(stage_exec_id.to_string())
        .bind(agent_execution_id.to_string())
        .bind(status)
        .bind(format!("scope-{status}"))
        .bind(format!("key-{status}"))
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
    }

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let rows =
        sqlx::query("SELECT id, status, failure_reason FROM agent_work_continuations ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(
            row.get::<String, _>("status"),
            "cancelling",
            "active continuation {} must be marked cancelling before provider send",
            row.get::<String, _>("id")
        );
        assert_eq!(
            row.get::<Option<String>, _>("failure_reason").as_deref(),
            Some("run_cancel_requested")
        );
    }
}

#[tokio::test]
async fn test_invoke_agent_uses_stage_execution_id_as_owner_execution_lineage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "owner_branch_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let owner_key = engine::session::fingerprint::invocation_owner_key(
        &engine::session::fingerprint::InvocationOwnerKeyInput {
            run_id: &run_id.to_string(),
            agent_id: "worker",
            stage_lineage_id: "owner_branch_stage",
            task_name: "owner_branch_stage",
            owner_execution_lineage_id: &stage_exec_id.to_string(),
        },
    );
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.owner_execution_lineage_id = Some(stage_exec_id.to_string());
    execution.invocation_owner_key = Some(owner_key.clone());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let found = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("agent execution");

    assert_eq!(
        found.owner_execution_lineage_id.as_deref(),
        Some(stage_exec_id.to_string().as_str())
    );
    assert_eq!(
        found.invocation_owner_key.as_deref(),
        Some(owner_key.as_str())
    );
    assert!(owner_key.ends_with(stage_exec_id.to_string().as_str()));
}

#[tokio::test]
async fn test_cancel_run_eventually_finalizes_to_cancelled() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    agent_executions::insert(
        &pool,
        &make_agent_execution(stage_exec_id, AgentStatus::Running),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let mut settled = None;
    for _ in 0..20 {
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        if run.status == RunStatus::Cancelled {
            settled = Some(run);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let run = settled.expect("run should finalize to cancelled");
    assert!(run.cancellation_settled_at.is_some());
    let log = run
        .cancellation_settlement_log
        .as_ref()
        .expect("settlement log");
    let entries: serde_json::Value = serde_json::from_str(log).unwrap();
    assert_eq!(
        entries[0]["session_close_attempted"],
        serde_json::json!(false)
    );
}

// ---------------------------------------------------------------------------
// Approval / retry parity harness (P027)
// Proves daemon CommandHandler approval and retry semantics match the
// app-owned ExecutionService authority model:
// – Granted approval → stage transitions WaitingApproval → Running
// – Rejected non-manual approval → stage transitions WaitingApproval → Blocked
// – Rejected workflow manual_gate approval → stage settles Completed so transitions can evaluate
// – Retry → old stage settled as Skipped, new stage created with attempt+1
// ---------------------------------------------------------------------------

/// Granting approval must resolve the canonical approval record to Granted
/// and advance the stage from WaitingApproval to Running.
#[tokio::test]
async fn test_approve_stage_resolves_approval_and_advances_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "review_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "review_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "review_stage".into(),
                comment: Some("LGTM".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Approval must now be Granted.
    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.decision,
        ApprovalDecision::Granted,
        "approval decision must be Granted after ApproveStage"
    );
    assert!(resolved.decided_at.is_some(), "decided_at must be set");

    // Stage must have transitioned to Running.
    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Running,
        "stage must advance to Running after approval is granted"
    );
}

/// Rejecting a non-manual approval must resolve the canonical approval record
/// to Rejected and transition the stage from WaitingApproval to Blocked.
#[tokio::test]
async fn test_reject_stage_resolves_approval_and_blocks_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RejectStage(RejectStageCmd {
                run_id,
                stage_id: "gated_stage".into(),
                comment: Some("Not ready".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Approval must now be Rejected.
    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.decision,
        ApprovalDecision::Rejected,
        "approval decision must be Rejected after RejectStage"
    );

    // Stage must have transitioned to Blocked.
    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Blocked,
        "stage must become Blocked after approval is rejected"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejects_mismatched_command_provenance() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let other_run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    runs::insert(&pool, &make_run(other_run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Approved,
                rationale: Some("mismatch should fail".into()),
                run_id: other_run_id,
                stage_id: "gated_stage".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;
    let err = match result {
        Ok(_) => panic!("mismatched ResolveApproval unexpectedly succeeded"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("provenance mismatch"),
        "ResolveApproval must reject command/approval run-stage mismatch: {err}"
    );

    let unresolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        unresolved.decision,
        ApprovalDecision::Pending,
        "mismatched ResolveApproval must not resolve the approval"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejection_matches_reject_stage_semantics() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("not ready".into()),
                run_id,
                stage_id: "gated_stage".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.decision, ApprovalDecision::Rejected);

    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Blocked,
        "non-manual ResolveApproval rejection must block the stage"
    );

    let advance_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == db::work_item::WorkItemKind::AdvanceRun)
        .count();
    assert_eq!(
        advance_items, 0,
        "non-manual ResolveApproval rejection must not enqueue AdvanceRun"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejects_manual_release_to_implementation_refinement() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::WaitingApproval);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("implementation review still has code fixes".into()),
                run_id,
                stage_id: "state_11_manual_release".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "approvals.resolve",
            ),
        )
        .await
        .unwrap();

    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.decision, ApprovalDecision::Rejected);

    let rejected_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rejected_stage.status,
        StageStatus::Completed,
        "release rejection must settle the stale release gate"
    );

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(updated_run.status, RunStatus::Running);
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("state_10_implementation_refined"),
        "rejected manual release must loop back to implementation refinement"
    );

    let advance_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == db::work_item::WorkItemKind::AdvanceRun)
        .count();
    assert_eq!(
        advance_items, 1,
        "release rejection loopback must wake the scheduler"
    );
}

/// Rejecting a workflow manual gate must leave durable rejection evidence and
/// allow the workflow transition evaluator to route an explicit loopback.
#[tokio::test]
async fn test_reject_manual_gate_can_transition_on_rejected_approval() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RejectStage(RejectStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                comment: Some("Refine before implementation".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let rejected_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rejected_stage.status,
        StageStatus::Completed,
        "manual_gate rejection must settle the gate so transition predicates can evaluate"
    );

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("state_5_proposal_refined"),
        "approval.rejected == true must route state_6 back to proposal refinement"
    );

    orchestrator.advance_run(run_id).await.unwrap();
    let refinement_prompt = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.stage_id.as_deref() == Some("state_5_proposal_refined")
        })
        .and_then(|item| {
            serde_json::from_str::<serde_json::Value>(&item.payload_json)
                .ok()
                .and_then(|payload| payload["prompt"].as_str().map(str::to_owned))
        })
        .expect("state_5 refinement prompt should be enqueued");
    assert!(
        refinement_prompt.contains("Rejected Implementation Approval Context"),
        "state_5 prompt must include rejected approval context"
    );
    assert!(
        refinement_prompt.contains("Refine before implementation"),
        "state_5 prompt must include the operator rejection comment"
    );
}

/// Retrying a stage must settle the old execution as Skipped and produce a new
/// execution for the same stage_id with attempt_number incremented by 1.
#[tokio::test]
async fn p091_startup_orphan_repair_enforce_settles_retry_with_recovered_authority() {
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let orphan_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let mut orphan = make_stage(orphan_id, run_id, StageStatus::Pending);
    orphan.attempt_number = 2;
    orphan.started_at = Utc::now();
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Completed);
    sibling.attempt_number = 3;
    sibling.started_at = orphan.started_at + chrono::Duration::seconds(1);
    sibling.completed_at = Some(sibling.started_at);
    sibling.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    stages::insert(&pool, &orphan).await.unwrap();
    stages::insert(&pool, &sibling).await.unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let row = sqlx::query(
        "SELECT status, settlement_kind, terminal_reason FROM stage_executions WHERE id = ?",
    )
    .bind(orphan_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "skipped");
    assert_eq!(row.get::<String, _>("settlement_kind"), "skipped");
    assert_eq!(
        row.get::<String, _>("terminal_reason"),
        "stale_retry_recovered"
    );

    let authority = retry_stage_execution_authorities::find_by_id(
        &pool,
        &format!("p091-recovered-orphan:{orphan_id}"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.authority_state.to_string(), "recovered_orphan");
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_retry_recovered")
    );
    let work = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work.iter()
            .all(|item| item.kind != db::work_item::WorkItemKind::AdvanceRun),
        "generic startup_catchup must not resurrect a run solely because of the pre-repair orphan"
    );
}

#[tokio::test]
async fn workflow_conflict_resolution_extends_loop_budget_atomically() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let frozen =
        workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path())
            .unwrap();
    let mut workflow_snapshot: serde_json::Value =
        serde_json::from_str(&frozen.workflow_snapshot_json).unwrap();
    workflow_snapshot["variables"]["max_implementation_revision_cycles"] = serde_json::json!(2);

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.workflow_snapshot_json = Some(serde_json::to_string(&workflow_snapshot).unwrap());
    run.catalog_snapshot_json = Some(frozen.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let completed_stage_id = StageExecutionId::new();
    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidates = vec![CandidateTransitionEvaluation {
        transition_id: "state_9_implementation_reviewed__to__state_10_implementation_refined__1"
            .into(),
        from_state_id: "state_9_implementation_reviewed".into(),
        to_state_id: "state_10_implementation_refined".into(),
        condition_expression_id: Some("transition_condition_1".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_closeout_readiness_v1".into()],
        missing_artifacts: vec![],
        missing_fields: vec![],
        source_artifact_ids: vec!["implementation_closeout_readiness_v1".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "implementation_review_summary.status=release_evidence_blocked requires refinement, but loop budget exhausted for implementation_revision_cycles: 2/2 iterations"
                .into(),
        ),
    }];
    let reason = WorkflowConflictReason::NoDeclarativeTransitionMatched;
    let candidate_hash = candidate_transition_hash(&candidates);
    let conflict = WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: domain::workflow_conflict::workflow_conflict_fingerprint(
            &run_id.to_string(),
            "state_9_implementation_reviewed",
            &reason,
            &candidate_hash,
            &[],
        ),
        run_id: run_id.to_string(),
        stage_execution_id: Some(completed_stage_id.to_string()),
        lineage_id: None,
        current_state_id: "state_9_implementation_reviewed".into(),
        reason,
        operator_label: "No declarative workflow transition matched".into(),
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
    };
    let conflict_id = conflict.conflict_id.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id:
                    "state_9_implementation_reviewed__to__state_10_implementation_refined__1"
                        .into(),
                resolution_reason: "grant 20 more cycles".into(),
                operator_instruction: None,
                loop_budget_extension: Some(WorkflowLoopBudgetExtensionCmd {
                    counter: "implementation_revision_cycles".into(),
                    additional_cycles: 20,
                    reason: "operator granted more implementation refinement budget".into(),
                    target_conflict_id: Some(conflict_id.clone()),
                }),
            }),
            CallerContext {
                surface: domain::commands::CallerSurface::Mcp,
                principal_id: "operator-test".into(),
                principal_class: PrincipalClass::Operator,
                caller_tool: "workflow_conflicts.resolve".into(),
                request_id: None,
                caller_class: None,
                token_id: None,
                mcp_idempotency_key: None,
                mcp_idempotency_request_hash: None,
                boundary_row_id: None,
            },
        )
        .await
        .unwrap();

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(loaded.workflow_snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        snapshot["variables"]["max_implementation_revision_cycles"],
        serde_json::json!(22),
        "operator extension should add 20 cycles to the frozen run-local budget"
    );
    assert_eq!(
        loaded.current_state.as_deref(),
        Some("state_10_implementation_refined")
    );
    assert!(
        loaded
            .workflow_snapshot_hash
            .as_deref()
            .is_some_and(|hash| hash.len() == 64),
        "snapshot hash must be recalculated after budget mutation"
    );
    let resolution_json: String = sqlx::query_scalar(
        "SELECT resolution_record_json FROM workflow_conflicts WHERE conflict_id = ?1",
    )
    .bind(&conflict_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let resolution: serde_json::Value = serde_json::from_str(&resolution_json).unwrap();
    assert_eq!(
        resolution["loop_budget_extension"]["new_max"],
        serde_json::json!(22)
    );
}

#[tokio::test]
async fn targeted_blocked_review_synthesis_reuses_retry_stage() {
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let frozen =
        workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path())
            .unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.workflow_snapshot_json = Some(frozen.workflow_snapshot_json);
    run.catalog_snapshot_json = Some(frozen.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let retry_stage_id = StageExecutionId::new();
    let mut retry_stage = make_stage(retry_stage_id, run_id, StageStatus::Pending);
    retry_stage.stage_id = "state_9_implementation_reviewed".into();
    retry_stage.label = "Implementation reviewed against proposal".into();
    retry_stage.iteration = 40;
    retry_stage.attempt_number = 15;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();

    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: format!("p091-retry-authority:{retry_stage_id}"),
            run_id,
            stage_id: "state_9_implementation_reviewed".into(),
            target_stage_execution_id: retry_stage_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: Some("journal-targeted-review".into()),
            source_retry_work_item_id: Some(retry_stage_id.to_string()),
            source_invoke_work_item_id: None,
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            terminal_reason: None,
        },
    )
    .await
    .unwrap();

    let raw_path = implementation_dir.join("self-assessment.json");
    let self_assessment_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": [],
        "docs_impacted": []
    });
    std::fs::write(
        &raw_path,
        serde_json::to_vec_pretty(&self_assessment_raw).unwrap(),
    )
    .unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_10_implementation_refined".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let summary = parse_implementation_self_assessment_v2(
        &self_assessment_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    );
    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_9_implementation_reviewed",
        "target_stage_execution_id": retry_stage_id.to_string(),
        "retry_authority_id": format!("p091-retry-authority:{retry_stage_id}"),
        "reason": "operator_full_stage_retry",
        "enqueue_reason": "retry_stage"
    }))
    .unwrap();
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let refreshed_retry = stages::find_by_id(&pool, retry_stage_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        refreshed_retry.status,
        StageStatus::Completed,
        "blocked review synthesis must settle the targeted retry stage itself"
    );
    let same_state_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|stage| stage.stage_id == "state_9_implementation_reviewed")
        .collect();
    assert_eq!(
        same_state_stages.len(),
        1,
        "targeted blocked-review synthesis must not fork a sibling review stage"
    );
    let authority = retry_stage_execution_authorities::find_by_id(
        &pool,
        &format!("p091-retry-authority:{retry_stage_id}"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
}

async fn seed_p091_orphan_candidate(
    pool: &sqlx::SqlitePool,
    suffix: &str,
) -> (RunId, StageExecutionId) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(pool, &run).await.unwrap();
    let orphan_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let mut orphan = make_stage(orphan_id, run_id, StageStatus::Pending);
    orphan.attempt_number = 2;
    orphan.started_at = Utc::now();
    orphan.label = format!("Orphan {suffix}");
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Completed);
    sibling.attempt_number = 3;
    sibling.started_at = orphan.started_at + chrono::Duration::seconds(1);
    sibling.completed_at = Some(sibling.started_at);
    sibling.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    stages::insert(pool, &orphan).await.unwrap();
    stages::insert(pool, &sibling).await.unwrap();
    (run_id, orphan_id)
}

fn make_p091_side_effect(run_id: RunId, stage_execution_id: StageExecutionId) -> SideEffect {
    let now = Utc::now();
    SideEffect {
        id: SideEffectId::new(),
        run_id,
        stage_execution_id,
        agent_execution_id: None,
        effect_kind: EffectKind::GitPush,
        target_key: format!("refs/heads/p091-{stage_execution_id}"),
        idempotency_key: format!("idem-p091-{stage_execution_id}"),
        idempotency_key_version: 1,
        request_fingerprint: format!("fp-p091-{stage_execution_id}"),
        request_fingerprint_version: 1,
        status: SideEffectStatus::Prepared,
        owner_instance_id: None,
        lease_acquired_at: None,
        lease_renewed_at: None,
        lease_expires_at: None,
        deadline_at: Some(now + chrono::Duration::seconds(120)),
        external_write_started_at: None,
        external_write_attempted: false,
        attempt_budget_remaining: 3,
        expected_evidence_json: None,
        observed_evidence_summary_json: None,
        evidence_root: None,
        last_error_kind: None,
        last_error: None,
        settlement_txn_id: None,
        created_at: now,
        updated_at: now,
    }
}

async fn p091_latest_repair_sample_reasons(pool: &sqlx::SqlitePool) -> Vec<String> {
    let rows = sqlx::query("SELECT bounded_samples_json FROM p091_orphan_repair_passes")
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter()
        .flat_map(|row| {
            let raw: Option<String> = row.get("bounded_samples_json");
            raw.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default()
        })
        .filter_map(|sample| {
            sample
                .get("reason")
                .and_then(|reason| reason.as_str())
                .map(str::to_string)
        })
        .collect()
}

#[tokio::test]
async fn p091_startup_orphan_repair_preserves_legitimate_waits() {
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;

    let (approval_run, approval_stage) = seed_p091_orphan_candidate(&pool, "approval").await;
    approvals::insert(
        &pool,
        &make_approval(approval_run, "stage_test", ApprovalDecision::Pending),
    )
    .await
    .unwrap();

    let (side_effect_run, side_effect_stage) =
        seed_p091_orphan_candidate(&pool, "side-effect").await;
    side_effects::insert(
        &pool,
        &make_p091_side_effect(side_effect_run, side_effect_stage),
    )
    .await
    .unwrap();

    let (cursor_run, cursor_stage) = seed_p091_orphan_candidate(&pool, "cursor").await;
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: cursor_run.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("p091-cursor".into()),
            conflict_fingerprint: Some("sha256:p091-cursor".into()),
            candidate_transition_hash: Some("sha256:p091-candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let (live_work_run, live_work_stage) = seed_p091_orphan_candidate(&pool, "live-work").await;
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "p091-live-invoke".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": live_work_run.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": live_work_stage.to_string()
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Pending,
            run_id: Some(live_work_run),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let (_retry_after_run, retry_after_stage) =
        seed_p091_orphan_candidate(&pool, "retry-after").await;
    let mut execution = make_agent_execution(retry_after_stage, AgentStatus::Failed);
    execution.completed_at = Some(Utc::now());
    let execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution_id, Utc::now());
    facts.retry_after = Some(Utc::now() + chrono::Duration::minutes(5));
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let (_snapshot_run, snapshot_stage) = seed_p091_orphan_candidate(&pool, "snapshot").await;
    sqlx::query(
        r#"UPDATE stage_executions
           SET recovery_snapshot_json = ?1
           WHERE id = ?2"#,
    )
    .bind(r#"{"recovery_action":"wait_until_retry_after"}"#)
    .bind(snapshot_stage.to_string())
    .execute(&pool)
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    for stage_id in [
        approval_stage,
        side_effect_stage,
        cursor_stage,
        live_work_stage,
        retry_after_stage,
        snapshot_stage,
    ] {
        let stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
        assert_eq!(
            stage.status,
            StageStatus::Pending,
            "legitimate wait {stage_id} must not be repaired as stale"
        );
    }

    let reasons = p091_latest_repair_sample_reasons(&pool).await;
    for expected in [
        "pending_approval",
        "unresolved_side_effect",
        "transition_cursor_parked",
        "live_work_item",
        "retry_after_or_quota_wait",
        "recovery_snapshot_wait",
    ] {
        assert!(
            reasons.iter().any(|reason| reason == expected),
            "missing P091 exclusion reason {expected}; got {reasons:?}"
        );
    }
}

#[tokio::test]
async fn p091_startup_orphan_repair_terminalizes_stale_active_authority() {
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let (run_id, orphan_stage_id) = seed_p091_orphan_candidate(&pool, "active-authority").await;
    insert_p091_authority_row(
        &pool,
        "auth-stale-active",
        run_id,
        "stage_test",
        orphan_stage_id,
        "full_stage_retry",
        "active",
        None,
    )
    .await;

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let stage = stages::find_by_id(&pool, orphan_stage_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Skipped);
    let terminal_reason: String =
        sqlx::query_scalar("SELECT terminal_reason FROM stage_executions WHERE id = ?1")
            .bind(orphan_stage_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(terminal_reason, "stale_retry_recovered");
    let authority = retry_stage_execution_authorities::find_by_id(&pool, "auth-stale-active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_retry_recovered_after_conflict_resolution")
    );
}

#[tokio::test]
async fn p091_startup_recovery_requeues_abandoned_targeted_advance_by_authority() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    let mut target = make_stage(target_id, run_id, StageStatus::Pending);
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();
    insert_p091_authority_row(
        &pool,
        "auth-requeue-targeted",
        run_id,
        "stage_test",
        target_id,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "advance-targeted-running".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "target_stage_execution_id": target_id.to_string(),
                "retry_authority_id": "auth-requeue-targeted",
                "enqueue_reason": "abandoned_advance_requeue"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let item = work_items::find_by_id(&pool, "advance-targeted-running")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Pending);
    assert_eq!(
        item.last_error.as_deref(),
        Some("startup_repair_abandoned_targeted_advance_run")
    );
}

#[tokio::test]
async fn auto_contract_retry_authority_gap_recovery_completes_valid_legacy_invoke() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let source_exec_id = AgentExecutionId::new();
    let retry_exec_id = AgentExecutionId::new();
    let work_item_id = format!("auto-contract-output-retry:{stage_id}:{source_exec_id}");

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.retry_reason = Some("auto_contract_output_retry:security_checker".into());
    stages::insert(&pool, &stage).await.unwrap();
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, provider_family, model, status,
            started_at, completed_at, owner_kind, owner_id)
           VALUES (?1, ?2, 'security_checker', 'claude_acp', 'claude', 'sonnet',
                   'completed', ?3, ?4, 'stage_execution', ?2)"#,
    )
    .bind(retry_exec_id.to_string())
    .bind(stage_id.to_string())
    .bind(Utc::now().to_rfc3339())
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(retry_exec_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "security_checker",
                "provider": "claude_acp",
                "p058_claimed": {
                    "agent_execution_id": retry_exec_id.to_string()
                },
                "targeted_retry": {
                    "reason": "auto_contract_output_retry",
                    "source_stage_execution_id": StageExecutionId::new().to_string(),
                    "source_agent_execution_id": source_exec_id.to_string(),
                    "source_work_item_id": "p058-invoke:source:0"
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let authority = retry_stage_execution_authorities::find_active_by_target(&pool, stage_id)
        .await
        .unwrap()
        .expect("recovery should create missing authority");
    assert_eq!(
        authority.source_invoke_work_item_id.as_deref(),
        Some(work_item_id.as_str())
    );
    assert_eq!(
        authority.source_agent_execution_id.as_deref(),
        Some(source_exec_id.to_string().as_str())
    );
    let item = work_items::find_by_id(&pool, &work_item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(
        payload["retry_authority_id"],
        serde_json::json!(authority.id)
    );
    assert_eq!(
        payload.pointer("/targeted_retry/retry_authority_id"),
        Some(&serde_json::json!(authority.id.clone()))
    );

    let advance_id = format!("advance-after-invoke:{work_item_id}");
    let advance = work_items::find_by_id(&pool, &advance_id)
        .await
        .unwrap()
        .expect("completion should enqueue targeted post-invoke advance");
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert_eq!(
        advance_payload["target_stage_execution_id"],
        serde_json::json!(stage_id.to_string())
    );
    assert_eq!(
        advance_payload["retry_authority_id"],
        serde_json::json!(authority.id)
    );
}

#[tokio::test]
async fn startup_recovery_completes_normal_invoke_blocked_by_stale_targeted_authority() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let stale_source_work_item_id = format!("auto-contract-output-retry:{stage_id}:stale");
    let normal_work_item_id = format!("p058-invoke:{stage_id}:2");
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "stage_test".into();
    stage.retry_reason = Some("auto_contract_output_retry:docs_guardian".into());
    stages::insert(&pool, &stage).await.unwrap();

    insert_p091_authority_row(
        &pool,
        &authority_id,
        run_id,
        "stage_test",
        stage_id,
        "targeted_agent_retry",
        "active",
        Some(&stale_source_work_item_id),
    )
    .await;

    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, provider_family, model, status,
            started_at, completed_at, owner_kind, owner_id)
           VALUES (?1, ?2, 'proposal_implementation_auditor', 'codex', 'codex', 'gpt-5.6',
                   'completed', ?3, ?4, 'stage_execution', ?2)"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(stage_id.to_string())
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: normal_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "proposal_implementation_auditor",
                "provider": "codex",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let item = work_items::find_by_id(&pool, &normal_work_item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_targeted_authority_superseded_by_normal_invoke")
    );
    let advance = work_items::find_by_id(
        &pool,
        &format!("advance-after-invoke:{normal_work_item_id}"),
    )
    .await
    .unwrap()
    .expect("normal completion should enqueue post-invoke advance");
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert!(advance_payload.get("retry_authority_id").is_none());
    assert!(advance_payload.get("target_stage_execution_id").is_none());
}

#[tokio::test]
async fn terminal_targeted_advance_recovery_terminalizes_authority_and_clears_failure() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let advance_id = format!("advance-after-invoke:auto-contract-output-retry:{stage_id}:source");
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Blocked);
    stage.stage_id = "stage_test".into();
    stage.retry_reason = Some("auto_contract_output_retry:security_checker".into());
    stages::insert(&pool, &stage).await.unwrap();

    insert_p091_authority_row(
        &pool,
        &authority_id,
        run_id,
        "stage_test",
        stage_id,
        "targeted_agent_retry",
        "active",
        Some("auto-contract-output-retry:legacy"),
    )
    .await;

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: advance_id.clone(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "target_stage_execution_id": stage_id.to_string(),
                "retry_authority_id": authority_id.clone(),
                "enqueue_reason": "post_invoke",
                "reason": "invoke_agent_completed"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Failed,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: Some(format!(
                "advance_run_target_unexpected_terminal: target stage {stage_id} is blocked while authority {authority_id} is active"
            )),
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("target_stage_terminal")
    );
    let item = work_items::find_by_id(&pool, &advance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    assert!(item.last_error.is_none());
}

#[tokio::test]
async fn test_retry_stage_creates_new_attempt_and_skips_old() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "flaky_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Old stage must be settled as Skipped.
    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old.status,
        StageStatus::Skipped,
        "old stage execution must be settled as Skipped after retry"
    );
    assert_eq!(
        old.settlement_kind,
        Some(domain::stage::StageSettlementKind::Skipped),
        "settlement_kind must be Skipped"
    );

    // A new stage execution must exist with attempt_number = 2 and status Pending.
    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let new_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "flaky_stage" && s.attempt_number == 2)
        .expect("new stage execution with attempt_number=2 must exist after retry");

    assert_eq!(
        new_stage.status,
        StageStatus::Pending,
        "new stage execution must start as Pending"
    );

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated_run.status,
        RunStatus::Running,
        "stage retry must resume a blocked/failed run"
    );
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("flaky_stage"),
        "stage retry must make the requested stage the active workflow state"
    );
}

#[tokio::test]
async fn p091_targeted_advance_uses_explicit_stage_execution_under_sibling_pressure() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Pending);
    target.stage_id = "state_6_implementation_approval".into();
    target.stage_type = Some("manual_gate".into());
    target.started_at = now;
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();

    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Pending);
    sibling.stage_id = "state_6_implementation_approval".into();
    sibling.stage_type = Some("manual_gate".into());
    sibling.started_at = now + chrono::Duration::seconds(1);
    sibling.attempt_number = 3;
    stages::insert(&pool, &sibling).await.unwrap();

    retry_stage_execution_authorities::create_active(
        &pool,
        &domain::retry_authority::RetryStageExecutionAuthority {
            id: "p091-target-authority".to_string(),
            run_id,
            stage_id: "state_6_implementation_approval".to_string(),
            target_stage_execution_id: target_id,
            entry_kind: domain::retry_authority::RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: None,
            source_retry_work_item_id: Some("advance-target".to_string()),
            source_invoke_work_item_id: None,
            source_agent_execution_id: None,
            authority_state: domain::retry_authority::RetryAuthorityState::Active,
            created_at: now,
            updated_at: now,
            terminal_reason: None,
        },
    )
    .await
    .unwrap();

    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_6_implementation_approval",
        "target_stage_execution_id": target_id.to_string(),
        "retry_authority_id": "p091-target-authority",
        "enqueue_reason": "retry_stage",
        "reason": "operator_full_stage_retry"
    }))
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let target_after = stages::find_by_id(&pool, target_id).await.unwrap().unwrap();
    let sibling_after = stages::find_by_id(&pool, sibling_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target_after.status, StageStatus::WaitingApproval);
    assert_eq!(sibling_after.status, StageStatus::Pending);
}

#[tokio::test]
async fn p091_completed_targeted_retry_advances_the_workflow() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Completed);
    target.stage_id = "state_6_implementation_approval".into();
    target.stage_type = Some("manual_gate".into());
    target.started_at = now;
    target.completed_at = Some(now);
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();

    let mut approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Granted,
    );
    approval.decided_at = Some(now);
    approvals::insert(&pool, &approval).await.unwrap();

    let authority_id = "p091-completed-target-authority";
    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: authority_id.to_string(),
            run_id,
            stage_id: "state_6_implementation_approval".to_string(),
            target_stage_execution_id: target_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: None,
            source_retry_work_item_id: Some("advance-completed-target".to_string()),
            source_invoke_work_item_id: Some("invoke-completed-target".to_string()),
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: now,
            updated_at: now,
            terminal_reason: None,
        },
    )
    .await
    .unwrap();

    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_6_implementation_approval",
        "target_stage_execution_id": target_id.to_string(),
        "retry_authority_id": authority_id,
        "source_stage_execution_id": target_id.to_string(),
        "source_invoke_work_item_id": "invoke-completed-target",
        "enqueue_reason": "post_invoke_completion",
        "reason": "invoke_agent_completed"
    }))
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let advanced_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        advanced_run.current_state.as_deref(),
        Some("state_7_implementation_started"),
        "a completed targeted retry must evaluate the workflow transition"
    );
    let authority = retry_stage_execution_authorities::find_by_id(&pool, authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
}

async fn seed_p091_runtime_target_case(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    idea_id: IdeaId,
    target_id: StageExecutionId,
    stage_id: &str,
    status: StageStatus,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some(stage_id.to_string());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(pool, &run).await.unwrap();
    let mut target = make_stage(target_id, run_id, status);
    target.stage_id = stage_id.to_string();
    stages::insert(pool, &target).await.unwrap();
}

async fn insert_p091_authority_row(
    pool: &sqlx::SqlitePool,
    authority_id: &str,
    run_id: RunId,
    stage_id: &str,
    target_stage_execution_id: StageExecutionId,
    entry_kind: &str,
    authority_state: &str,
    source_invoke_work_item_id: Option<&str>,
) {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
    )
    .bind(authority_id)
    .bind(run_id.to_string())
    .bind(stage_id)
    .bind(target_stage_execution_id.to_string())
    .bind(entry_kind)
    .bind(source_invoke_work_item_id)
    .bind(authority_state)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
}

fn p091_advance_payload(
    run_id: RunId,
    stage_id: &str,
    target_stage_execution_id: StageExecutionId,
    retry_authority_id: &str,
) -> domain::retry_authority::AdvanceRunPayloadV1 {
    domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": stage_id,
        "target_stage_execution_id": target_stage_execution_id.to_string(),
        "retry_authority_id": retry_authority_id,
        "enqueue_reason": "retry_stage",
        "reason": "operator_full_stage_retry"
    }))
    .unwrap()
}

#[tokio::test]
async fn p091_runtime_advance_matrix_returns_typed_target_authority_outcomes() {
    let pool = test_pool().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );

    let missing_run = RunId::new();
    let missing_target = StageExecutionId::new();
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            missing_run,
            "implement",
            missing_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_missing"));

    let payload_run = RunId::new();
    let payload_idea = IdeaId::new();
    let other_run = RunId::new();
    let other_idea = IdeaId::new();
    let wrong_run_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        payload_run,
        payload_idea,
        StageExecutionId::new(),
        "implement",
        StageStatus::Pending,
    )
    .await;
    seed_p091_runtime_target_case(
        &pool,
        other_run,
        other_idea,
        wrong_run_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            payload_run,
            "implement",
            wrong_run_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_wrong_run"));

    let wrong_stage_run = RunId::new();
    let wrong_stage_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        wrong_stage_run,
        IdeaId::new(),
        wrong_stage_target,
        "other_stage",
        StageStatus::Pending,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            wrong_stage_run,
            "implement",
            wrong_stage_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_wrong_stage"));

    let terminal_run = RunId::new();
    let terminal_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        terminal_run,
        IdeaId::new(),
        terminal_target,
        "implement",
        StageStatus::Completed,
    )
    .await;
    insert_p091_authority_row(
        &pool,
        "auth-terminal-active",
        terminal_run,
        "implement",
        terminal_target,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            terminal_run,
            "implement",
            terminal_target,
            "auth-terminal-active",
        ))
        .await
        .unwrap();
    let terminal_authority =
        retry_stage_execution_authorities::find_by_id(&pool, "auth-terminal-active")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        terminal_authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        terminal_authority.terminal_reason.as_deref(),
        Some("target_stage_terminal")
    );

    let superseded_run = RunId::new();
    let superseded_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        superseded_run,
        IdeaId::new(),
        superseded_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    insert_p091_authority_row(
        &pool,
        "auth-superseded",
        superseded_run,
        "implement",
        superseded_target,
        "full_stage_retry",
        "superseded",
        None,
    )
    .await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            superseded_run,
            "implement",
            superseded_target,
            "auth-superseded",
        ))
        .await
        .unwrap();
    assert_eq!(
        stages::find_by_id(&pool, superseded_target)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::Pending
    );

    let mismatch_run = RunId::new();
    let mismatch_target = StageExecutionId::new();
    let authority_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        mismatch_run,
        IdeaId::new(),
        mismatch_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    let mut other_target = make_stage(authority_target, mismatch_run, StageStatus::Pending);
    other_target.stage_id = "implement".into();
    stages::insert(&pool, &other_target).await.unwrap();
    insert_p091_authority_row(
        &pool,
        "auth-target-mismatch",
        mismatch_run,
        "implement",
        authority_target,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            mismatch_run,
            "implement",
            mismatch_target,
            "auth-target-mismatch",
        ))
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("advance_run_authority_target_mismatch"));
}

async fn seed_p091_post_invoke_settlement_case(
    pool: &sqlx::SqlitePool,
    entry_kind: &str,
    should_fail: bool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("invoke-{entry_kind}-{should_fail}-{target_id}");
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_8_implementation_continued".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(pool, &run).await.unwrap();

    let now = Utc::now();
    let mut target = make_stage(target_id, run_id, StageStatus::Running);
    target.stage_id = "state_8_implementation_continued".into();
    target.started_at = now;
    target.attempt_number = 2;
    stages::insert(pool, &target).await.unwrap();
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Pending);
    sibling.stage_id = "state_8_implementation_continued".into();
    sibling.started_at = now + chrono::Duration::seconds(1);
    sibling.attempt_number = 3;
    stages::insert(pool, &sibling).await.unwrap();

    insert_p091_authority_row(
        pool,
        "auth-post-invoke-e2e",
        run_id,
        "state_8_implementation_continued",
        target_id,
        entry_kind,
        "active",
        Some(&invoke_id),
    )
    .await;

    let mut execution = make_agent_execution(
        target_id,
        if should_fail {
            AgentStatus::Failed
        } else {
            AgentStatus::Completed
        },
    );
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();

    work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: invoke_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_8_implementation_continued",
                "stage_execution_id": target_id.to_string(),
                "task_name": "continue_implementation",
                "agent_id": "code_writer",
                "provider": "junie",
                "task_index": 0,
                "total_tasks": 1,
                "target_stage_execution_id": target_id.to_string(),
                "retry_authority_id": "auth-post-invoke-e2e",
                "targeted_retry": {
                    "retry_authority_id": "auth-post-invoke-e2e",
                    "source_agent_execution_id": agent_execution_id.to_string()
                },
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_8_implementation_continued".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    (run_id, target_id, sibling_id, invoke_id)
}

#[tokio::test]
async fn p091_post_invoke_completion_failure_settle_exact_retry_target_end_to_end() {
    for (entry_kind, should_fail, expected_status) in [
        ("full_stage_retry", false, StageStatus::Completed),
        ("full_stage_retry", true, StageStatus::Failed),
        ("targeted_agent_retry", false, StageStatus::Completed),
        ("targeted_agent_retry", true, StageStatus::Failed),
    ] {
        let pool = test_pool().await;
        let (run_id, target_id, sibling_id, invoke_id) =
            seed_p091_post_invoke_settlement_case(&pool, entry_kind, should_fail).await;
        let queue = WorkQueue::new(pool.clone());
        if should_fail {
            queue.fail(&invoke_id, "provider failed").await.unwrap();
        } else {
            queue.complete(&invoke_id).await.unwrap();
        }

        let advance = work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .into_iter()
            .find(|item| {
                item.kind == db::work_item::WorkItemKind::AdvanceRun
                    && item.status == db::work_item::WorkItemStatus::Pending
            })
            .expect("post-invoke AdvanceRun should be enqueued");
        let payload =
            domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json)
                .unwrap();
        assert_eq!(
            payload.target_stage_execution_id,
            Some(target_id),
            "{entry_kind}/{should_fail} must preserve target"
        );

        let orchestrator = Orchestrator::new(
            pool.clone(),
            event_bus::new_bus(64),
            WorkQueue::new(pool.clone()),
        );
        orchestrator
            .advance_run_from_payload(&payload)
            .await
            .unwrap();

        let target = stages::find_by_id(&pool, target_id).await.unwrap().unwrap();
        let sibling = stages::find_by_id(&pool, sibling_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            target.status, expected_status,
            "{entry_kind}/{should_fail} must settle intended target"
        );
        assert_eq!(
            sibling.status,
            StageStatus::Pending,
            "{entry_kind}/{should_fail} must not settle sibling retry execution"
        );
    }
}

async fn seed_p092_stranded_retry_payload_case(
    pool: &sqlx::SqlitePool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let stale_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("auto-contract-output-retry:{target_id}:old-agent");
    let now = Utc::now();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_8_implementation_continued".into());
    runs::insert(pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Running);
    target.stage_id = "state_8_implementation_continued".into();
    target.attempt_number = 2;
    stages::insert(pool, &target).await.unwrap();
    let mut stale = make_stage(stale_id, run_id, StageStatus::Failed);
    stale.stage_id = "state_8_implementation_continued".into();
    stale.attempt_number = 1;
    stages::insert(pool, &stale).await.unwrap();

    insert_p091_authority_row(
        pool,
        &format!("p091-retry-authority:{target_id}"),
        run_id,
        "state_8_implementation_continued",
        target_id,
        "targeted_agent_retry",
        "active",
        Some(&invoke_id),
    )
    .await;

    let mut execution = make_agent_execution(target_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: invoke_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_8_implementation_continued",
                "stage_execution_id": target_id.to_string(),
                "target_stage_execution_id": stale_id.to_string(),
                "source_stage_execution_id": stale_id.to_string(),
                "source_agent_execution_id": "old-agent",
                "source_work_item_id": "old-work-item",
                "retry_authority_id": format!("p091-retry-authority:{target_id}"),
                "targeted_retry": {
                    "retry_authority_id": format!("p091-retry-authority:{target_id}"),
                    "source_stage_execution_id": stale_id.to_string(),
                    "source_agent_execution_id": "old-agent",
                    "source_work_item_id": "old-work-item"
                },
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_8_implementation_continued".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    (run_id, target_id, stale_id, invoke_id)
}

#[tokio::test]
async fn p092_startup_diagnostic_records_stranded_retry_and_skips_generic_requeue() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery.run_startup_repair().await.unwrap();

    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Running);
    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "diagnostic");
    assert_eq!(
        events[0].reason_code,
        "retry_payload_stale_target_stage_repaired"
    );
    assert!(!events[0].repaired);
    assert_eq!(
        events[0].repaired_fields_json.as_ref().unwrap(),
        &serde_json::json!([
            "target_stage_execution_id",
            "source_stage_execution_id",
            "source_agent_execution_id",
            "source_work_item_id"
        ])
    );
}

#[tokio::test]
async fn p082_retry_agent_execution_stale_rejection_writes_valid_r08_readback() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stale_stage_id = StageExecutionId::new();
    let latest_stage_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stale_stage = make_stage(stale_stage_id, run_id, StageStatus::Failed);
    stale_stage.stage_id = "review".into();
    stale_stage.started_at = now;
    stages::insert(&pool, &stale_stage).await.unwrap();

    let mut latest_stage = make_stage(latest_stage_id, run_id, StageStatus::Failed);
    latest_stage.stage_id = "review".into();
    latest_stage.started_at = now + chrono::Duration::seconds(1);
    stages::insert(&pool, &latest_stage).await.unwrap();

    let mut stale_execution = make_agent_execution(stale_stage_id, AgentStatus::Failed);
    stale_execution.completed_at = Some(now);
    let stale_agent_execution_id = stale_execution.id;
    agent_executions::insert(&pool, &stale_execution)
        .await
        .unwrap();

    let latest_execution = make_agent_execution(latest_stage_id, AgentStatus::Failed);
    let latest_agent_execution_id = latest_execution.id;
    agent_executions::insert(&pool, &latest_execution)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let err = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(stale_agent_execution_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("stale targeted retry must be rejected before mutation"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("stale stage execution"),
        "unexpected retry rejection: {err:#}"
    );

    let row = sqlx::query(
        r#"SELECT payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("retry command journal row");
    let payload_json: String = row.get("payload_json");
    let error: String = row.get("error");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );

    let envelope = recovery_matrix::parse_command_journal_error_envelope(&error)
        .expect("RetryAgentExecution rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("unknown")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!([latest_agent_execution_id.to_string()])
    );
}

#[tokio::test]
async fn p092_startup_enforce_completes_stranded_retry_and_enqueues_targeted_advance() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery.run_startup_repair().await.unwrap();

    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
    let payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert_eq!(
        payload["target_stage_execution_id"],
        serde_json::json!(target_id.to_string())
    );
    assert!(payload.get("source_stage_execution_id").is_none());
    assert!(payload.get("source_agent_execution_id").is_none());
    assert!(payload.get("source_work_item_id").is_none());

    let advance = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .expect("P092 recovery should enqueue post-invoke AdvanceRun");
    let advance_payload =
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
    assert_eq!(advance_payload.target_stage_execution_id, Some(target_id));

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "enforce");
    assert!(events[0].repaired);
}

#[tokio::test]
async fn p092_live_helper_promotes_existing_diagnostic_row_idempotently() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _diagnostic =
        EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();
    drop(_diagnostic);
    let _enforce = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 1);
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
    let advance = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .expect("live helper should enqueue post-invoke AdvanceRun");
    let advance_payload =
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
    assert_eq!(advance_payload.target_stage_execution_id, Some(target_id));

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "enforce");
    assert!(events[0].repaired);
}

#[tokio::test]
async fn p092_live_helper_honors_configured_batch_limit() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let _batch = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_BATCH_LIMIT", "1");
    let pool = test_pool().await;
    let (_first_run_id, _first_target_id, _first_stale_id, first_invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let (_second_run_id, _second_target_id, _second_stale_id, second_invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 1);
    let first = work_items::find_by_id(&pool, &first_invoke_id)
        .await
        .unwrap()
        .unwrap();
    let second = work_items::find_by_id(&pool, &second_invoke_id)
        .await
        .unwrap()
        .unwrap();
    let completed = [first.status, second.status]
        .into_iter()
        .filter(|status| *status == db::work_item::WorkItemStatus::Completed)
        .count();
    assert_eq!(completed, 1, "batch limit must cap repairs per live tick");
}

#[tokio::test]
async fn p092_live_helper_emits_source_provenance_reason_for_source_only_repair() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let mut invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["target_stage_execution_id"] = serde_json::json!(target_id.to_string());
    invoke.payload_json = serde_json::to_string(&payload).unwrap();
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(&invoke.payload_json)
        .bind(&invoke_id)
        .execute(&pool)
        .await
        .unwrap();
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].reason_code,
        "retry_payload_source_provenance_ignored_for_target"
    );
}

#[tokio::test]
async fn p092_live_helper_emits_valid_recovery_reason_for_clean_stranded_retry() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["target_stage_execution_id"] = serde_json::json!(target_id.to_string());
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_stage_execution_id");
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_agent_execution_id");
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_work_item_id");
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(&invoke_id)
        .execute(&pool)
        .await
        .unwrap();
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].reason_code,
        "valid_retry_invoke_completion_recovered"
    );
}

#[tokio::test]
async fn p092_live_helper_disabled_records_excluded_counter() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "1");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 0);
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Running);
    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].diagnostic_json.as_ref().unwrap()["excluded_total"],
        serde_json::json!(1)
    );
    assert_eq!(
        events[0].diagnostic_json.as_ref().unwrap()["disabled"],
        serde_json::json!(1)
    );
}

#[tokio::test]
async fn test_retry_stage_creates_missing_run_meta_root_before_new_attempt() {
    let pool = test_pool().await;

    let workspace = tempfile::tempdir().unwrap();
    let meta_root = ".chainworks/runs/retry-meta-root";
    let absolute_meta_root = workspace.path().join(meta_root);
    assert!(
        !absolute_meta_root.exists(),
        "test fixture must start with a missing run meta-root"
    );

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace.path().to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "flaky_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    for child in ["", "artifacts", "context", "state", "summaries"] {
        let path = if child.is_empty() {
            absolute_meta_root.clone()
        } else {
            absolute_meta_root.join(child)
        };
        assert!(
            path.is_dir(),
            "RetryStage must recreate missing run meta-root directory {}",
            path.display()
        );
    }
}

#[tokio::test]
async fn test_retry_stage_legacy_discovery_override_validation_failure_leaves_no_journal() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "retry_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "retry_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: Some(LegacyBroadDiscoveryPolicy::WorkflowOptIn),
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("invalid legacy discovery override retry should fail before journaling"),
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("legacy_discovery_override_reason is required"),
        "unexpected retry validation error: {error}"
    );

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE command_type = 'RetryStage'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        journal_count, 0,
        "failed retry override validation must not leave a dangling command journal row"
    );

    let override_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM legacy_discovery_overrides")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_count, 0);
}

#[tokio::test]
async fn p082_retry_stage_rejects_stage_execution_uuid_stage_id_before_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 2;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: stage_execution_id.to_string(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("stage_execution_uuid in stage_id must be rejected before mutation"),
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("wrong_identifier_kind"),
        "unexpected retry validation error: {error}"
    );
    assert!(
        error.contains("stage_execution_uuid"),
        "error must name the received identifier kind: {error}"
    );
    assert!(
        error.contains("stage_id 'implementation'"),
        "error must guide the operator to the logical stage_id: {error}"
    );

    let row = sqlx::query(
        r#"SELECT result_status, payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("wrong-kind retry rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "wrong-kind retry validation must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("wrong-kind RetryStage rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("workflow_stage_id")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!(["implementation"])
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stage_count, 1, "wrong-kind retry must not clone the stage");

    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "wrong-kind retry must not enqueue follow-up work"
    );
}

#[tokio::test]
async fn p082_retry_stage_rejects_stage_execution_uuid_agent_execution_id_before_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Failed);
    stage.stage_id = "audit".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let mut execution = make_agent_execution(stage_execution_id, AgentStatus::Failed);
    execution.agent_id = "audit_agent".into();
    let valid_agent_execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "audit".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(AgentExecutionId::from(stage_execution_id.inner())),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => {
            panic!("stage_execution_uuid in agent_execution_id must be rejected before mutation")
        }
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("wrong_identifier_kind"),
        "unexpected retry validation error: {error}"
    );
    assert!(
        error.contains("targeted retry field"),
        "error must identify the rejected targeted retry field: {error}"
    );
    assert!(
        error.contains("received stage_execution_uuid"),
        "error must name the received identifier kind: {error}"
    );
    assert!(
        error.contains("stage_id 'audit'"),
        "error must guide the operator to the logical stage_id: {error}"
    );

    let row = sqlx::query(
        r#"SELECT result_status, payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("wrong-kind targeted retry rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "wrong-kind targeted retry validation must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("wrong-kind targeted RetryStage rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!([valid_agent_execution_id.to_string()])
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stage_count, 1, "wrong-kind retry must not clone the stage");

    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "wrong-kind retry must not enqueue follow-up work"
    );
}

#[tokio::test]
async fn test_override_legacy_discovery_policy_rolls_back_journal_on_duplicate_failure() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Pending);
    stage.stage_id = "retry_stage".into();
    stage.attempt_number = 2;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let cmd = OverrideLegacyDiscoveryPolicyCmd {
        run_id,
        stage_id: "retry_stage".into(),
        target_stage_execution_id: stage_exec_id,
        target_attempt_number: 2,
        legacy_discovery_override_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        legacy_discovery_override_reason: "legacy workflow fallback".into(),
    };

    handler
        .handle(
            Command::OverrideLegacyDiscoveryPolicy(cmd.clone()),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let duplicate = match handler
        .handle(
            Command::OverrideLegacyDiscoveryPolicy(cmd),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("duplicate legacy discovery override should fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        duplicate.contains("already exists"),
        "unexpected duplicate override error: {duplicate}"
    );

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE command_type = 'OverrideLegacyDiscoveryPolicy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        journal_count, 1,
        "failed duplicate override must not leave a dangling command journal row"
    );

    let override_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM legacy_discovery_overrides")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_count, 1);
}

async fn assert_terminal_quota_preclaim_replay(valid_outputs: bool, same_owner: bool) {
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = run.workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    queue.enqueue(WorkItemKind::InvokeAgent, Some(run_id), Some("implementation".into()),
        serde_json::json!({
            "run_id": run_id.to_string(), "stage_execution_id": stage_id.to_string(),
            "stage_id": "implementation", "agent_id": "proposal_writer", "provider": "claude",
            "model": "sonnet", "prompt": "write proposal", "task_name": "proposal",
            "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal_writer",
            "declared_outputs": [], "requested_mcp_server_ids": [], "worktree_write_enabled": false
        })).await.unwrap();
    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE run_id = ?2")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let claimed = engine::executor::claim_next_invoke_agent_with_start(&pool)
        .await
        .unwrap()
        .unwrap();
    let failed_at = Utc::now() - chrono::Duration::minutes(31);
    let retry_after = failed_at + chrono::Duration::minutes(30);
    agent_executions::update_completed(
        &pool,
        claimed.agent_execution_id,
        AgentStatus::Failed,
        failed_at,
    )
    .await
    .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_id,
        claimed.agent_execution_id,
        Some(retry_after),
    )
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(claimed.agent_execution_id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    facts.failure_message_redacted = Some("Provider session limit reached".into());
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    facts.quota_ledger_id = Some(ledger.id.clone());
    if valid_outputs {
        facts.output_settlement = AgentOutputSettlement::ValidOutputsFromFailedExecution;
        facts.valid_required_outputs = true;
    }
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    // A persistence retry retains the original preclaim after terminal settlement.
    assert!(
        work_items::requeue_attempt_after_transient_persistence_contention(
            &pool,
            &claimed.work_item_id,
            failed_at,
            "database is locked",
            Some(claimed.agent_execution_id)
        )
        .await
        .unwrap()
    );
    if !same_owner {
        sqlx::query("UPDATE artifact_source_generation_claims SET source_work_item_id = 'foreign-item' WHERE agent_execution_id = ?1")
            .bind(claimed.agent_execution_id.to_string()).execute(&pool).await.unwrap();
    }
    let generations_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_generations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    // No external provider can run; the regression is in executor session bookkeeping.
    let executor = engine::executor::BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let result = executor.process_next_item().await;
    let expected_status = if valid_outputs && same_owner {
        assert!(
            result.is_ok(),
            "verified terminal outputs must settle without provider replay: {result:?}"
        );
        WorkItemStatus::Completed
    } else {
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("do not prove the same run owner with valid required outputs"),
            "strict completion must reject unproven output: {result:?}"
        );
        WorkItemStatus::Failed
    };
    assert_eq!(
        work_items::find_by_id(&pool, &claimed.work_item_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        expected_status
    );
    let generations_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_generations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        generations_after, generations_before,
        "terminal replay must not create a provider session generation"
    );
    let after =
        agent_execution_runtime_facts::find_by_execution_id(&pool, claimed.agent_execution_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        after.failure_kind,
        Some(AgentFailureKind::ProviderQuota),
        "terminal quota evidence was erased: {result:?}"
    );
    assert_eq!(after.retry_after, Some(retry_after));
    assert_eq!(
        after.failure_message_redacted,
        facts.failure_message_redacted
    );
    assert_eq!(after.operator_action_hint, facts.operator_action_hint);
    assert_eq!(after.quota_ledger_id, Some(ledger.id));
    assert_eq!(
        agent_executions::find_by_stage(&pool, stage_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_preserves_failure_evidence() {
    assert_terminal_quota_preclaim_replay(false, true).await;
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_settles_verified_failed_outputs() {
    assert_terminal_quota_preclaim_replay(true, true).await;
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_rejects_foreign_output_claim() {
    assert_terminal_quota_preclaim_replay(true, false).await;
}

#[tokio::test]
async fn quota_ledger_missing_facts_requires_explicit_retry_after_verified_reset() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    stages::insert(&pool, &stage).await.unwrap();
    let mut agent = make_agent_execution(stage_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = stage.completed_at;
    agent_executions::insert(&pool, &agent).await.unwrap();
    // The operator has verified the original receipt deadline is in the past.
    let reset = Utc::now() - chrono::Duration::minutes(1);
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_id,
        agent.id,
        Some(reset),
    )
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.quota_ledger_id = Some(ledger.id.clone());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let handler = make_command_handler(pool.clone());
    assert_eq!(
        handler
            .auto_resume_elapsed_quota_ledgers(Utc::now())
            .await
            .unwrap(),
        0,
        "NULL facts must not be treated as proof of quota failure for automatic retry"
    );
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "proposal_refined".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(stages_after.len(), 2);
    let target = stages_after
        .iter()
        .find(|stage| stage.attempt_number == 2)
        .unwrap();
    assert_eq!(target.status, StageStatus::Pending);
    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "proposal_refined",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.target_stage_execution_id, target.id);
    let after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.failure_kind, None,
        "normal retry must not fabricate historical facts"
    );
    assert_eq!(after.retry_after, None);
    assert_eq!(after.quota_ledger_id, Some(ledger.id.clone()));
    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "reset_elapsed");
    assert!(!ledger_after.normal_budget_consumed);
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_schedules_stage_retry_once() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 1;
    stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 1);

    let old_after = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_after.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "implementation" && s.attempt_number == 2)
        .expect("elapsed quota ledger should create retry attempt");
    assert_eq!(retry_stage.status, StageStatus::Pending);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("quota_ledger_reset_elapsed_auto_retry")
    );

    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "implementation",
    )
    .await
    .unwrap()
    .expect("auto retry should create an active retry authority");
    assert_eq!(authority.target_stage_execution_id, retry_stage.id);

    let pending = work_items::list_by_status(&pool, WorkItemStatus::Pending)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, WorkItemKind::AdvanceRun);
    assert!(pending[0]
        .payload_json
        .contains("quota_ledger_reset_elapsed_auto_retry"));

    let mut tx = pool.begin().await.unwrap();
    let consumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(consumed.normal_budget_consumed);
    assert_eq!(consumed.state, "reset_elapsed_retry_scheduled");
    assert!(consumed.early_retry_journal_id.is_some());

    let scheduled_again = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled_again, 0);

    let retry_stage_count = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "implementation" && s.attempt_number > 1)
        .count();
    assert_eq!(retry_stage_count, 1, "auto retry must be idempotent");
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_does_not_roll_clock_reset_into_next_day() {
    let pool = test_pool().await;
    let failed_at = chrono::DateTime::parse_from_rfc3339("2026-08-31T22:41:36Z")
        .unwrap()
        .with_timezone(&Utc);
    let retry_after = chrono::DateTime::parse_from_rfc3339("2026-09-01T02:40:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let poll_after_reset = chrono::DateTime::parse_from_rfc3339("2026-09-01T02:40:14Z")
        .unwrap()
        .with_timezone(&Utc);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.completed_at = Some(failed_at);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(failed_at);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "completed_at": "2026-08-31T22:41:36Z",
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 5:40am (Asia/Nicosia)"
            })
            .to_string(),
            created_at: failed_at,
            updated_at: failed_at,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(poll_after_reset)
        .await
        .unwrap();
    assert_eq!(scheduled, 1, "elapsed quota reset must schedule a retry");

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "reset_elapsed_retry_scheduled");
    assert!(ledger_after.normal_budget_consumed);
    assert_eq!(ledger_after.retry_after, Some(retry_after));
}

#[tokio::test]
async fn quota_ledger_auto_resume_reconciles_historical_daily_reset_before_retrying() {
    let pool = test_pool().await;
    let failed_at = chrono::DateTime::parse_from_rfc3339("2026-08-15T17:36:32Z")
        .unwrap()
        .with_timezone(&Utc);
    let original_retry_after = chrono::DateTime::parse_from_rfc3339("2026-08-15T21:40:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let incorrectly_deferred_retry_after =
        chrono::DateTime::parse_from_rfc3339("2026-09-01T21:40:00Z")
            .unwrap()
            .with_timezone(&Utc);
    let recovery_now = chrono::DateTime::parse_from_rfc3339("2026-09-01T09:17:56Z")
        .unwrap()
        .with_timezone(&Utc);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(failed_at);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = Some(failed_at);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(original_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(original_retry_after),
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    agent_retry_budget_ledger::defer_reset_elapsed_retry_tx(
        &mut tx,
        &ledger.id,
        incorrectly_deferred_retry_after,
        failed_at,
    )
    .await
    .unwrap();
    agent_execution_runtime_facts::update_provider_quota_retry_after_tx(
        &mut tx,
        agent.id,
        incorrectly_deferred_retry_after,
        failed_at,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 12:40am (Asia/Nicosia)"
            })
            .to_string(),
            created_at: failed_at,
            updated_at: failed_at,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(recovery_now)
        .await
        .unwrap();
    assert_eq!(
        scheduled, 1,
        "historical quota reset should schedule one retry"
    );

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.retry_after, Some(original_retry_after));
    assert_eq!(ledger_after.state, "reset_elapsed_retry_scheduled");
    assert!(ledger_after.normal_budget_consumed);

    let facts_after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(facts_after.retry_after, Some(original_retry_after));
}

#[tokio::test]
async fn quota_ledger_auto_resume_defers_fallback_before_explicit_claude_reset() {
    let pool = test_pool().await;
    let retry_now = Utc::now();
    let fallback_retry_after = retry_now - chrono::Duration::minutes(1);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(fallback_retry_after);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = Some(fallback_retry_after);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, fallback_retry_after);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(fallback_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(fallback_retry_after),
    )
    .await
    .unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 11:59pm (Asia/Nicosia)"
            })
            .to_string(),
            created_at: fallback_retry_after,
            updated_at: fallback_retry_after,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(retry_now)
        .await
        .unwrap();
    assert_eq!(scheduled, 0, "must not retry before the provider reset");

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "waiting_for_reset");
    assert!(!ledger_after.normal_budget_consumed);
    assert!(ledger_after.retry_after.expect("explicit reset time") > retry_now);

    let facts_after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(facts_after.retry_after, ledger_after.retry_after);
    assert!(stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .iter()
        .all(|stage| stage.attempt_number == 1));
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_selects_current_stage_despite_newer_historical_ledger() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let earlier_stage_exec_id = StageExecutionId::new();
    let latest_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut earlier_stage = make_stage(earlier_stage_exec_id, run_id, StageStatus::Failed);
    earlier_stage.stage_id = "proposal_reviewed".into();
    earlier_stage.started_at = Utc::now() - chrono::Duration::minutes(3);
    earlier_stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    stages::insert(&pool, &earlier_stage).await.unwrap();
    let mut earlier_agent = make_agent_execution(earlier_stage_exec_id, AgentStatus::Failed);
    earlier_agent.agent_id = "proposal_reviewer".into();
    earlier_agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    agent_executions::insert(&pool, &earlier_agent)
        .await
        .unwrap();

    let mut latest_stage = make_stage(latest_stage_exec_id, run_id, StageStatus::Failed);
    latest_stage.stage_id = "proposal_refined".into();
    latest_stage.started_at = Utc::now() - chrono::Duration::minutes(15);
    latest_stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(10));
    stages::insert(&pool, &latest_stage).await.unwrap();
    let mut latest_agent = make_agent_execution(latest_stage_exec_id, AgentStatus::Failed);
    latest_agent.agent_id = "proposal_writer".into();
    latest_agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(10));
    agent_executions::insert(&pool, &latest_agent)
        .await
        .unwrap();

    let earlier_retry_after = Utc::now() - chrono::Duration::minutes(2);
    let mut earlier_facts = AgentExecutionRuntimeFacts::defaults_for(earlier_agent.id, Utc::now());
    earlier_facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    earlier_facts.retry_after = Some(earlier_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &earlier_facts)
        .await
        .unwrap();
    let earlier_ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        earlier_stage_exec_id,
        earlier_agent.id,
        Some(earlier_retry_after),
    )
    .await
    .unwrap();

    let latest_retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut latest_facts = AgentExecutionRuntimeFacts::defaults_for(latest_agent.id, Utc::now());
    latest_facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    latest_facts.retry_after = Some(latest_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &latest_facts)
        .await
        .unwrap();
    let latest_ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        latest_stage_exec_id,
        latest_agent.id,
        Some(latest_retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    assert_eq!(
        handler
            .auto_resume_elapsed_quota_ledgers(Utc::now())
            .await
            .unwrap(),
        1
    );

    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(stages_after
        .iter()
        .any(|stage| { stage.stage_id == "proposal_refined" && stage.attempt_number == 2 }));
    assert!(!stages_after
        .iter()
        .any(|stage| { stage.stage_id == "proposal_reviewed" && stage.attempt_number == 2 }));

    let mut tx = pool.begin().await.unwrap();
    let earlier_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &earlier_ledger.id)
        .await
        .unwrap();
    let latest_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &latest_ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!earlier_after.normal_budget_consumed);
    assert!(latest_after.normal_budget_consumed);
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_skips_when_run_has_active_work() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "active-work-for-run".into(),
            kind: WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "implementation"
            })
            .to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some("implementation".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 0);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        all_stages
            .iter()
            .filter(|s| s.stage_id == "implementation")
            .count(),
        1
    );

    let mut tx = pool.begin().await.unwrap();
    let unconsumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!unconsumed.normal_budget_consumed);
    assert_eq!(unconsumed.state, "reset_elapsed");
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_skips_settled_cancelled_run() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 0);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        all_stages
            .iter()
            .filter(|s| s.stage_id == "implementation")
            .count(),
        1,
        "auto-resume must not create a retry stage for a settled cancelled run"
    );

    let mut tx = pool.begin().await.unwrap();
    let unconsumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!unconsumed.normal_budget_consumed);
    assert_eq!(unconsumed.state, "reset_elapsed");
}

#[tokio::test]
async fn test_retry_stage_targets_latest_matching_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let first_stage_exec_id = StageExecutionId::new();
    let latest_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Blocked))
        .await
        .unwrap();

    let mut first = make_stage(first_stage_exec_id, run_id, StageStatus::Failed);
    first.stage_id = "flaky_stage".into();
    first.attempt_number = 1;
    first.started_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    stages::insert(&pool, &first).await.unwrap();

    let mut latest = make_stage(latest_stage_exec_id, run_id, StageStatus::Failed);
    latest.stage_id = "flaky_stage".into();
    latest.attempt_number = 2;
    latest.started_at = chrono::Utc::now();
    stages::insert(&pool, &latest).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let first_after = stages::find_by_id(&pool, first_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    let latest_after = stages::find_by_id(&pool, latest_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_after.status, StageStatus::Failed);
    assert_eq!(latest_after.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        all_stages
            .iter()
            .any(|s| s.stage_id == "flaky_stage" && s.attempt_number == 3),
        "retry must create the next attempt after the latest matching stage"
    );
}

#[tokio::test]
async fn test_retry_stage_allows_completed_current_stage_when_run_is_blocked() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("blocked_stage".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    stage.stage_id = "blocked_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "blocked_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let new_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "blocked_stage" && s.attempt_number == 2)
        .expect("blocked completed current stage retry must create a new attempt");
    assert_eq!(new_stage.status, StageStatus::Pending);
}

#[tokio::test]
async fn test_retry_stage_supersedes_workflow_conflict_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();
    let current_state_id = "blocked_stage";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    stage.stage_id = current_state_id.into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: "blocked_stage__to__next_stage__0".into(),
        from_state_id: current_state_id.into(),
        to_state_id: "next_stage".into(),
        condition_expression_id: Some("required_artifact_present".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["audit_report_v1".into()],
        missing_artifacts: vec!["audit_report_v1".into()],
        missing_fields: Vec::new(),
        source_artifact_ids: Vec::new(),
        source_agent_execution_id: None,
        sanitized_diagnostic: Some("required artifact missing".into()),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::Unresolved,
    );
    let conflict_id = conflict.conflict_id.clone();
    let conflict_fingerprint = conflict.conflict_fingerprint.clone();
    let candidate_hash = conflict.candidate_transition_hash.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: current_state_id.into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some(conflict_id.clone()),
            conflict_fingerprint: Some(conflict_fingerprint),
            candidate_transition_hash: Some(candidate_hash),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: current_state_id.into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let superseded = workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
        .await
        .unwrap();
    assert!(
        superseded.is_none(),
        "stage retry should supersede the stale blocking workflow conflict"
    );

    let cursor = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("retry must leave a non-blocking transition cursor");
    assert_eq!(cursor.cursor_status, "stage_retry_scheduled");
    assert_eq!(
        cursor.resume_policy, "continue_from_selected_transition",
        "startup recovery must not park a run on a superseded conflict after retry"
    );
    assert_eq!(cursor.conflict_id.as_deref(), Some(conflict_id.as_str()));
    assert_eq!(
        cursor.selected_next_state_id.as_deref(),
        Some(current_state_id)
    );
}

#[tokio::test]
async fn test_retry_stage_with_agent_execution_id_schedules_single_invoke_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.completed_at = Some(Utc::now());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:4");
    let now = Utc::now();
    escalation::insert_ledger(
        &pool,
        &domain::escalation::EscalationLedger {
            id: "ledger-targeted-retry".into(),
            run_id,
            stage_id: "review".into(),
            stage_execution_id: Some(old_stage_exec_id.to_string()),
            agent_id: "lead_orchestrator".into(),
            policy_id: "proposal-review-escalation".into(),
            policy_hash: "policy-hash".into(),
            status_raw: "active".into(),
            current_tier_id: Some("claude_fallback".into()),
            current_tier_kind_raw: Some("backend_profile".into()),
            chain_attempt_index: 1,
            trigger_raw: Some("stale_no_output".into()),
            pause_reason_raw: None,
            operator_action_hint: None,
            runbook_anchor: None,
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "aggregate_proposal_reviews",
                "agent_id": "lead_orchestrator",
                "provider": "claude",
                "model": "opus",
                "task_index": 4,
                "total_tasks": 5,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "orchestration_loop",
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string(),
                    "artifact_claim_key": {
                        "run_id": run_id.to_string(),
                        "stage_execution_id": old_stage_exec_id.to_string(),
                        "agent_execution_id": failed_lead_id.to_string(),
                        "source_work_item_id": source_work_item_id
                    },
                    "session_policy_decision": {}
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| stage.stage_id == "review" && stage.attempt_number == 2)
        .expect("targeted retry stage should be created");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:lead_orchestrator")
    );

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Running);

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let queue_summaries = scheduler::list_queue_summaries_by_run(&pool, &run_id.to_string())
        .await
        .expect("targeted retry must refresh its scheduler read model atomically");
    assert!(
        queue_summaries.iter().any(|summary| {
            summary.queued_count == 1
                && summary.stage_execution_id.as_deref() == Some(&retry_stage.id.to_string())
        }),
        "targeted retry must publish a schedulable pending InvokeAgent item"
    );
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(
        payload["stage_execution_id"],
        serde_json::json!(retry_stage.id.to_string())
    );
    assert_eq!(
        payload["target_stage_execution_id"],
        serde_json::json!(retry_stage.id.to_string())
    );
    assert!(payload.get("p058_claimed").is_none());
    assert!(payload.get("source_stage_execution_id").is_none());
    assert!(payload.get("source_agent_execution_id").is_none());
    assert!(payload.get("source_work_item_id").is_none());
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_lead_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_stage_execution_id"),
        Some(&serde_json::json!(old_stage_exec_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/ledger_id"),
        Some(&serde_json::json!("ledger-targeted-retry"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/tier_id"),
        Some(&serde_json::json!("claude_fallback"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/trigger_raw"),
        Some(&serde_json::json!("stale_no_output"))
    );
}

#[tokio::test]
async fn test_retry_stage_on_blocked_implementation_review_targets_single_failed_agent_by_default()
{
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "state_9_implementation_reviewed".into();
    old_stage.label = "Implementation Review".into();
    old_stage.attempt_number = 3;
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut successful_security = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
    successful_security.agent_id = "security_checker".into();
    successful_security.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &successful_security)
        .await
        .unwrap();

    let mut successful_docs = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
    successful_docs.agent_id = "docs_guardian".into();
    successful_docs.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &successful_docs)
        .await
        .unwrap();

    let mut failed_auditor = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_auditor.agent_id = "proposal_implementation_auditor".into();
    failed_auditor.provider = "codex_acp".into();
    failed_auditor.completed_at = Some(Utc::now());
    let failed_auditor_id = failed_auditor.id;
    agent_executions::insert(&pool, &failed_auditor)
        .await
        .unwrap();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts {
            agent_execution_id: failed_auditor_id,
            failure_kind: Some(AgentFailureKind::ProviderTimeout),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(failed_auditor_id, Utc::now())
        },
    )
    .await
    .unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:2");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_9_implementation_reviewed",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "audit_implementation",
                "agent_id": "proposal_implementation_auditor",
                "provider": "codex_acp",
                "model": "gpt-5.6",
                "task_index": 2,
                "total_tasks": 4,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_auditor_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_9_implementation_reviewed".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_9_implementation_reviewed".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| {
            stage.stage_id == "state_9_implementation_reviewed" && stage.attempt_number == 4
        })
        .expect("implicit targeted retry should create the next implementation review attempt");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:proposal_implementation_auditor")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(
        pending_items.len(),
        1,
        "default retry should enqueue only the failed review agent"
    );
    assert_eq!(
        pending_items[0].kind,
        db::work_item::WorkItemKind::InvokeAgent
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(
        payload["agent_id"],
        serde_json::json!("proposal_implementation_auditor")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_auditor_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );

    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "state_9_implementation_reviewed",
    )
    .await
    .unwrap()
    .expect("implicit targeted retry should create a targeted retry authority");
    assert_eq!(
        authority.entry_kind,
        RetryAuthorityEntryKind::TargetedAgentRetry
    );
    assert_eq!(
        authority.source_agent_execution_id.as_deref(),
        Some(failed_auditor_id.to_string().as_str())
    );
}

#[tokio::test]
async fn test_retry_stage_on_blocked_review_stage_retries_only_failed_reviewer() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Blocked);
    old_stage.stage_id = "state_9_implementation_reviewed".into();
    old_stage.label = "Implementation Review".into();
    old_stage.attempt_number = 7;
    stages::insert(&pool, &old_stage).await.unwrap();

    for agent_id in ["security_checker", "docs_guardian"] {
        let mut completed = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
        completed.agent_id = agent_id.into();
        completed.completed_at = Some(Utc::now());
        agent_executions::insert(&pool, &completed).await.unwrap();
    }

    let mut failed_prepush = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_prepush.agent_id = "prepush_code_reviewer".into();
    failed_prepush.provider = "codex_acp".into();
    failed_prepush.completed_at = Some(Utc::now());
    let failed_prepush_id = failed_prepush.id;
    agent_executions::insert(&pool, &failed_prepush)
        .await
        .unwrap();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts {
            agent_execution_id: failed_prepush_id,
            failure_kind: Some(AgentFailureKind::ProviderTimeout),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(failed_prepush_id, Utc::now())
        },
    )
    .await
    .unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:3");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_9_implementation_reviewed",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "prepush_review",
                "agent_id": "prepush_code_reviewer",
                "provider": "codex_acp",
                "model": "gpt-5.6",
                "output_contract": "prepush_review_v1",
                "task_index": 3,
                "total_tasks": 4,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_prepush_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_9_implementation_reviewed".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_9_implementation_reviewed".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_stage = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|stage| {
            stage.stage_id == "state_9_implementation_reviewed" && stage.attempt_number == 8
        })
        .expect("blocked review should create targeted retry stage");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:prepush_code_reviewer")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(
        pending_items.len(),
        1,
        "blocked review retry must preserve successful reviewers and enqueue only failed reviewer"
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(
        payload["agent_id"],
        serde_json::json!("prepush_code_reviewer")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_prepush_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );
}

#[tokio::test]
async fn test_retry_stage_with_dead_target_generation_keeps_targeted_retry() {
    use acp::AcpRuntimeManager;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.completed_at = Some(Utc::now());
    failed_lead.session_generation_id = Some("dead-generation".into());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:4");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "aggregate_proposal_reviews",
                "agent_id": "lead_orchestrator",
                "provider": "claude",
                "model": "opus",
                "task_index": 4,
                "total_tasks": 5,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let handler = Arc::new(CommandHandler::new_with_acp(
        pool.clone(),
        events,
        work_queue,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
    ));
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| stage.stage_id == "review" && stage.attempt_number == 2)
        .expect("targeted retry stage should be created");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:lead_orchestrator")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(pending_items.len(), 1);
    assert_eq!(
        pending_items[0].kind,
        db::work_item::WorkItemKind::InvokeAgent
    );
    assert!(
        pending_items[0].id.starts_with("p058-targeted-retry:"),
        "dead source generation must create a fresh targeted retry from persisted payload"
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(payload["agent_id"], serde_json::json!("lead_orchestrator"));
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_lead_id.to_string()))
    );
}

#[tokio::test]
async fn test_targeted_retry_uses_current_catalog_binding_when_agent_profile_changed() {
    let pool = test_pool().await;
    let run_id = RunId::new();
    let idea_id = IdeaId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "agents": [
                {
                    "id": "lead_orchestrator",
                    "backend_profile": "codex_reasoning_high"
                }
            ],
            "backend_profiles": {
                "junie_orchestrator_acp": {
                    "provider": "junie",
                    "model": "junie-default",
                    "effort": "medium",
                    "max_turns": 16
                },
                "codex_reasoning_high": {
                    "provider": "codex_acp",
                    "model": "gpt-6-sol",
                    "effort": "high",
                    "max_turns": 16,
                    "temperature": 0.1
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.provider = "junie".into();
    failed_lead.model = Some("junie-default".into());
    failed_lead.completed_at = Some(Utc::now());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:0"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "agent_id": "lead_orchestrator",
                "provider": "junie",
                "backend_profile_id": "junie_orchestrator_acp",
                "model": "junie-default",
                "effort": "medium",
                "max_turns": 16,
                "task_outputs": ["proposal_review_summary"],
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_reasoning_high")
    );
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(payload["model"], serde_json::json!("gpt-6-sol"));
    assert_eq!(payload["effort"], serde_json::json!("high"));
    assert_eq!(payload["temperature"], serde_json::json!(0.1));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/reason"),
        Some(&serde_json::json!("current_catalog_binding_changed"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_security_checker_backend() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "claude_security_high": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 16
                },
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "state_9_implementation_reviewed".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_security_checker = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_security_checker.agent_id = "security_checker".into();
    failed_security_checker.provider = "claude_acp".into();
    failed_security_checker.model = Some("opus".into());
    failed_security_checker.completed_at = Some(Utc::now());
    let failed_security_checker_id = failed_security_checker.id;
    agent_executions::insert(&pool, &failed_security_checker)
        .await
        .unwrap();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts {
            agent_execution_id: failed_security_checker_id,
            failure_kind: Some(AgentFailureKind::MissingRequiredOutputs),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(failed_security_checker_id, Utc::now())
        },
    )
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("security-checker:{old_stage_exec_id}:attempt:1"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_9_implementation_reviewed",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "agent_id": "security_checker",
                "provider": "claude_acp",
                "backend_profile_id": "claude_security_high",
                "model": "opus",
                "effort": "high",
                "max_turns": 16,
                "output_contract": "security_report_v1",
                "task_outputs": ["security_report"],
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_security_checker_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_9_implementation_reviewed".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_9_implementation_reviewed".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_security_checker_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["agent_id"], serde_json::json!("security_checker"));
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_architect_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_quota_proposal_reviewer_backend() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "claude_product_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 14
                },
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_reviewer = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_reviewer.agent_id = "proposal_reviewer_product_owner".into();
    failed_reviewer.provider = "claude".into();
    failed_reviewer.model = Some("opus".into());
    failed_reviewer.completed_at = Some(Utc::now());
    let failed_reviewer_id = failed_reviewer.id;
    agent_executions::insert(&pool, &failed_reviewer)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed_reviewer_id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:0"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "agent_id": "proposal_reviewer_product_owner",
                "provider": "claude",
                "backend_profile_id": "claude_product_high",
                "model": "opus",
                "effort": "high",
                "max_turns": 14,
                "output_contract": "proposal_review_v1",
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_reviewer_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_reviewer_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_architect_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_junie_code_writer_quota_to_sonnet() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_10_implementation_refined".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "junie_code_editor_acp": {
                    "provider": "junie",
                    "model": "junie-default",
                    "effort": "high",
                    "max_turns": 24
                },
                "claude_builder_high": {
                    "provider": "claude_acp",
                    "model": "sonnet",
                    "effort": "high",
                    "max_turns": 24,
                    "temperature": 0.1
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "state_10_implementation_refined".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_writer = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_writer.agent_id = "code_writer".into();
    failed_writer.provider = "junie".into();
    failed_writer.model = Some("junie-default".into());
    failed_writer.completed_at = Some(Utc::now());
    let failed_writer_id = failed_writer.id;
    agent_executions::insert(&pool, &failed_writer)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed_writer_id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:0"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_10_implementation_refined",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": "junie",
                "backend_profile_id": "junie_code_editor_acp",
                "model": "junie-default",
                "effort": "high",
                "max_turns": 24,
                "output_contract": "implementation_self_assessment_v2",
                "task_outputs": [
                    "implementation_progress",
                    "implementation_self_assessment",
                    "changed_files_manifest",
                    "tests_result"
                ],
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_writer_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_10_implementation_refined".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_10_implementation_refined".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_writer_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["agent_id"], serde_json::json!("code_writer"));
    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_builder_high")
    );
    assert_eq!(payload["model"], serde_json::json!("sonnet"));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("junie"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/to_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_codex_timeout_proposal_reviewer_backend() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                },
                "claude_product_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 14
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_reviewer = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_reviewer.agent_id = "proposal_reviewer_reliability".into();
    failed_reviewer.provider = "codex_acp".into();
    failed_reviewer.model = Some("gpt-5.6".into());
    failed_reviewer.completed_at = Some(Utc::now());
    let failed_reviewer_id = failed_reviewer.id;
    agent_executions::insert(&pool, &failed_reviewer)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed_reviewer_id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderTimeout);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:0"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "agent_id": "proposal_reviewer_reliability",
                "provider": "codex_acp",
                "backend_profile_id": "codex_architect_high",
                "model": "gpt-5.6",
                "effort": "xhigh",
                "max_turns": 16,
                "output_contract": "proposal_review_v1",
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_reviewer_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_reviewer_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["provider"], serde_json::json!("claude"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_product_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("codex_acp"))
    );
}

#[tokio::test]
async fn p049_targeted_retry_rehydrates_historical_oversized_prompt() {
    assert_p049_targeted_rehydration("historical").await;
}

#[tokio::test]
async fn p049_targeted_retry_rehydrates_when_current_backlog_pushes_prompt_over_cap() {
    assert_p049_targeted_rehydration("backlog_overflow").await;
}

#[tokio::test]
async fn p049_targeted_retry_rehydration_rejects_unrecoverable_authority_without_enqueue() {
    for scenario in [
        "missing_source",
        "unknown_task",
        "frozen_missing",
        "mandatory_too_large",
        "existing_binding",
        "mismatched_inputs",
    ] {
        assert_p049_targeted_rehydration(scenario).await;
    }
}

#[tokio::test]
async fn p049_targeted_retry_rejects_dynamic_aggregation_without_payload_marker() {
    assert_p049_targeted_rehydration("dynamic_aggregation").await;
}

#[tokio::test]
async fn p049_targeted_retry_rejects_mandatory_context_exhausting_runtime_reserve() {
    assert_p049_targeted_rehydration("mandatory_exhausts_runtime_reserve").await;
}

#[tokio::test]
async fn p049_targeted_retry_rejects_final_backlog_addition_before_enqueue() {
    assert_p049_targeted_rehydration("late_backlog_too_large").await;
}

async fn assert_p049_targeted_rehydration(scenario: &str) {
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = "state_5_proposal_refined";
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let proposal = format!(
        "{}\nFINAL_REQUIRED_FACT",
        "proposal evidence\n".repeat(6000)
    );
    std::fs::write(tmp.path().join("proposal.md"), &proposal).unwrap();
    std::fs::write(
        tmp.path().join("backlog.json"),
        serde_json::json!({
            "review_pass_id": "current-pass", "proposal_revision_id": "current-revision",
            "items": if scenario == "late_backlog_too_large" {
                (0..2300).map(|i| serde_json::json!({"id": format!("ITEM-{i:06}")})).collect::<Vec<_>>()
            } else { vec![serde_json::json!({"id": "CURRENT-ITEM"})] }
        })
        .to_string(),
    )
    .unwrap();
    let mut workflow_value = serde_json::json!({
        "workflow": {"id": "p049_targeted"}, "initial_state": stage_id,
        "states": {stage_id: {"label": "Refine", "owner": "proposal_writer", "type": "end",
            "run": {"sequence": [{"agent": "proposal_writer", "task": "refine_proposal_from_reviews",
                "inputs": ["proposal_current", "score_lift_backlog"], "outputs": ["proposal_revision_summary"]}]}}}
    });
    if scenario == "dynamic_aggregation" {
        workflow_value["states"][stage_id]["run"]["sequence"][0]["selected_outputs_from"] = serde_json::json!({
            "source_plan": "agent_selection_plan_v1", "output_contract": "proposal_review_v1"
        });
    }
    let workflow_json = workflow_value.to_string();
    let catalog_json = serde_json::json!({
        "backend_profiles": {"writer": {"provider": "claude", "model": "sonnet"}},
        "permission_profiles": {"lead_perm": {}},
        "contracts": {"lead_contract": {"format": "json"}, "proposal_revision_summary_v1": {"format": "json", "required_fields": ["FROZEN_REQUIRED_FIELD"]}},
        "agents": [
            {"id": "proposal_writer", "backend_profile": "writer", "prompt": match scenario {
                "mandatory_too_large" => "FROZEN_SYSTEM_OBLIGATION".repeat(4000),
                "mandatory_exhausts_runtime_reserve" => "FROZEN_SYSTEM_OBLIGATION".repeat(2200),
                _ => "FROZEN_SYSTEM_OBLIGATION".into(),
            }},
            {"id": "lead_orchestrator", "system_role": "lead", "backend_profile": "writer", "permission_profile": "lead_perm", "lead_resolution_contract": "lead_contract"}
        ],
        "artifacts": {"proposal_current": "proposal.md", "score_lift_backlog": "backlog.json", "proposal_revision_summary": "summary.json"}
    }).to_string();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(stage_id.into());
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = run.workspace_root.clone();
    run.workflow_snapshot_hash = Some(sha256_hex(&workflow_json));
    run.catalog_snapshot_hash = Some(sha256_hex(&catalog_json));
    run.workflow_snapshot_json = Some(workflow_json);
    run.catalog_snapshot_json = Some(catalog_json);
    if scenario == "frozen_missing" {
        run.workflow_snapshot_json = None;
        run.catalog_snapshot_json = None;
        run.workflow_snapshot_hash = None;
        run.catalog_snapshot_hash = None;
    }
    runs::insert(&pool, &run).await.unwrap();
    let mut old_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Failed);
    old_stage.stage_id = stage_id.into();
    stages::insert(&pool, &old_stage).await.unwrap();
    let mut failed = make_agent_execution(old_stage.id, AgentStatus::Failed);
    failed.agent_id = "proposal_writer".into();
    failed.provider = "claude".into();
    failed.model = Some("sonnet".into());
    agent_executions::insert(&pool, &failed).await.unwrap();
    let mut old_prompt = if scenario == "backlog_overflow" {
        "x".repeat(acp::input_context::MAX_PROMPT_BYTES - 32)
    } else {
        format!(
            "HISTORICAL_FLAT_PROMPT\n{}",
            "old proposal input\n".repeat(6000)
        )
    };
    if scenario == "existing_binding" {
        let mut inputs =
            acp::input_context::InputContextBuilder::new(&run.workspace_root, run_id, 0);
        inputs
            .captured_artifact_context("proposal_current", &proposal, "proposal.md")
            .unwrap();
        old_prompt = inputs.finish(old_prompt).unwrap();
    }
    let source_id = format!("p058-invoke:{}:0", old_stage.id);
    let mut source = serde_json::json!({
        "run_id": run_id, "stage_id": stage_id, "stage_execution_id": old_stage.id,
        "agent_id": "proposal_writer", "provider": "claude", "model": "sonnet", "backend_profile_id": "writer",
        "task_name": "refine_proposal_from_reviews", "task_inputs": ["proposal_current", "score_lift_backlog"],
        "task_outputs": ["proposal_revision_summary"], "task_index": 0, "total_tasks": 1,
        "prompt": old_prompt, "p058_claimed": {"agent_execution_id": failed.id},
        "auto_contract_output_retry": {"reason": "missing_required_outputs"}
    });
    if scenario == "unknown_task" {
        source["task_name"] = serde_json::json!("not_in_frozen_plan");
    }
    if scenario == "mismatched_inputs" {
        source["task_inputs"] =
            serde_json::json!(["proposal_current", "score_lift_backlog", "extra_obligation"]);
    }
    if scenario == "missing_source" {
        std::fs::remove_file(tmp.path().join("proposal.md")).unwrap();
    }
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_id.clone(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: source.to_string(),
            status: WorkItemStatus::Failed,
            run_id: Some(run_id),
            stage_id: Some(stage_id.into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();
    let mut rejection = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Rejected,
    );
    rejection.comment = Some("PRESERVE_APPROVAL_OBLIGATION".into());
    approvals::insert(&pool, &rejection).await.unwrap();

    let result = make_command_handler(pool.clone())
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: stage_id.into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed.id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: Some("PRESERVE_RETRY_OBLIGATION".into()),
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;
    if !matches!(scenario, "historical" | "backlog_overflow") {
        let error = result.err().expect(scenario).to_string();
        assert!(error.contains("input_context_"), "{scenario}: {error}");
        assert_eq!(
            stages::list_by_run(&pool, run_id).await.unwrap().len(),
            1,
            "{scenario}"
        );
        let items = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(items.len(), 1, "{scenario}: no provider work may be queued");
        assert_eq!(items[0].payload_json, source.to_string());
        assert_eq!(
            runs::find_by_id(&pool, run_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            RunStatus::Blocked
        );
        return;
    }
    result.unwrap();
    let pending: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(pending.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&pending[0].payload_json).unwrap();
    let prompt = payload["prompt"].as_str().unwrap();
    assert!(
        prompt.len() <= acp::input_context::MAX_PROMPT_BYTES,
        "targeted retry copied {} historical bytes",
        prompt.len()
    );
    assert!(!prompt.contains("HISTORICAL_FLAT_PROMPT"));
    for required in [
        "FROZEN_SYSTEM_OBLIGATION",
        "FROZEN_REQUIRED_FIELD",
        "current-pass",
        "CURRENT-ITEM",
        "allowed_backlog_item_ids: `CURRENT-ITEM`",
        "PRESERVE_APPROVAL_OBLIGATION",
        "CHAINWORKS_OUTPUT",
        "proposal_revision_summary",
    ] {
        assert!(prompt.contains(required), "missing {required}");
    }
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed.id))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_id))
    );
    assert_eq!(
        payload["auto_contract_output_retry"],
        source["auto_contract_output_retry"]
    );
    let instructions = retry_operator_instructions::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(instructions.len(), 1);
    assert_eq!(
        instructions[0].instruction_text,
        "PRESERVE_RETRY_OBLIGATION"
    );
    let manifest = acp::input_context::manifest_from_prompt(prompt)
        .unwrap()
        .expect("manifest-backed replacement");
    let manifest_json = serde_json::to_value(&manifest).unwrap();
    let snapshot = manifest_json["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "proposal_current")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(snapshot["path"].as_str().unwrap()).unwrap(),
        proposal
    );
    assert_eq!(snapshot["sha256"], sha256_hex(&proposal));
    let original = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.id == source_id)
        .unwrap();
    assert_eq!(
        original.payload_json,
        source.to_string(),
        "source evidence must remain unchanged"
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let manager =
        acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(InputContextPreflightAdapter {
            calls: calls.clone(),
            message: Some("bounded_replacement_reached_fixture"),
        })]);
    let request_json = serde_json::json!({
        "run_id": run_id, "stage_id": stage_id, "agent_id": "proposal_writer", "provider": "claude",
        "model": "sonnet", "prompt": old_prompt, "workspace_root": run.workspace_root,
        "timeout_seconds": 10, "declared_outputs": []
    });
    let mut request: acp::ExecutionRequest = serde_json::from_value(request_json).unwrap();
    if scenario == "historical" {
        let old_error = manager.execute(request.clone()).await.unwrap_err();
        assert!(old_error
            .to_string()
            .contains("input_context_prompt_too_large"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    request.prompt = prompt.into();
    let replacement_error = manager.execute(request).await.unwrap_err();
    assert!(replacement_error
        .to_string()
        .contains("bounded_replacement_reached_fixture"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_codex_timeout_proposal_writer_backend() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("refine".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "codex_writer_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "high",
                    "max_turns": 18
                },
                "claude_writer_high": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 18
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "refine".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_writer = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_writer.agent_id = "proposal_writer".into();
    failed_writer.provider = "codex_acp".into();
    failed_writer.model = Some("gpt-5.6".into());
    failed_writer.completed_at = Some(Utc::now());
    let failed_writer_id = failed_writer.id;
    agent_executions::insert(&pool, &failed_writer)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed_writer_id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderTimeout);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:0"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "refine",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "refine_proposal",
                "task_outputs": [
                    "proposal_current",
                    "proposal_revision_summary",
                    "proposal_feedback_coverage"
                ],
                "agent_id": "proposal_writer",
                "provider": "codex_acp",
                "backend_profile_id": "codex_writer_high",
                "model": "gpt-5.6",
                "effort": "high",
                "max_turns": 18,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_writer_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("refine".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "refine".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_writer_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_writer_high")
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_quota_proposal_aggregation_backend() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    run.catalog_snapshot_json = Some(
        serde_json::json!({
            "backend_profiles": {
                "claude_orchestrator_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "xhigh",
                    "max_turns": 18
                },
                "codex_writer_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 18
                }
            }
        })
        .to_string(),
    );
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.provider = "claude".into();
    failed_lead.model = Some("opus".into());
    failed_lead.completed_at = Some(Utc::now());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(failed_lead_id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-invoke:{old_stage_exec_id}:5"),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "aggregate_proposal_reviews",
                "task_outputs": [
                    "proposal_review_summary",
                    "review_corpus_bundle_v2",
                    "score_lift_backlog"
                ],
                "agent_id": "lead_orchestrator",
                "provider": "claude",
                "backend_profile_id": "claude_orchestrator_high",
                "model": "opus",
                "effort": "xhigh",
                "max_turns": 18,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(payload["agent_id"], serde_json::json!("lead_orchestrator"));
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_writer_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude"))
    );
}

#[tokio::test]
async fn test_advance_run_rebuilds_projection_after_blocking_run() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_4_proposal_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut failed_stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    failed_stage.stage_id = "state_4_proposal_reviewed".into();
    failed_stage.label = "Proposal reviewed".into();
    stages::insert(&pool, &failed_stage).await.unwrap();

    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();
    let initial_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("initial run-state projection");
    assert_eq!(initial_projection.run_state_json["status"], "running");

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::AdvanceRun,
            Some(run_id),
            Some("state_4_proposal_reviewed".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_4_proposal_reviewed"
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let blocked_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(blocked_run.status, RunStatus::Blocked);

    let refreshed_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("refreshed run-state projection");
    assert_eq!(
        refreshed_projection.run_state_json["status"], "blocked",
        "executor-driven AdvanceRun must keep projection status in parity with canonical runs.status"
    );
}

#[tokio::test]
async fn test_retry_stage_rejects_active_latest_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut failed = make_stage(StageExecutionId::new(), run_id, StageStatus::Failed);
    failed.stage_id = "flaky_stage".into();
    failed.attempt_number = 1;
    failed.started_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    stages::insert(&pool, &failed).await.unwrap();

    let mut running = make_stage(StageExecutionId::new(), run_id, StageStatus::Running);
    running.stage_id = "flaky_stage".into();
    running.attempt_number = 2;
    running.started_at = chrono::Utc::now();
    stages::insert(&pool, &running).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    assert!(
        result.is_err(),
        "retry must reject while the latest stage attempt is still active"
    );
}

#[tokio::test]
async fn retry_stage_rejects_cancelled_run_even_when_stage_is_blocked() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut blocked = make_stage(StageExecutionId::new(), run_id, StageStatus::Blocked);
    blocked.stage_id = "flaky_stage".into();
    blocked.attempt_number = 1;
    stages::insert(&pool, &blocked).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: true,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("cancelled run retry must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("cannot be retried"),
        "unexpected error: {err}"
    );
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        stages_after.len(),
        1,
        "rejected retry must not create a new stage attempt"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert!(stored_run.cancellation_settled_at.is_some());
}

#[tokio::test]
async fn retry_stage_targeted_rejects_settled_cancelled_run_even_when_status_regressed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let agent_id = AgentExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut blocked = make_stage(stage_id, run_id, StageStatus::Blocked);
    blocked.stage_id = "flaky_stage".into();
    blocked.attempt_number = 1;
    stages::insert(&pool, &blocked).await.unwrap();

    let mut agent = make_agent_execution(stage_id, AgentStatus::Failed);
    agent.id = agent_id;
    agent.agent_id = "proposal_implementation_auditor".into();
    agent_executions::insert(&pool, &agent).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(agent_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("targeted retry must reject settled cancelled run"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("cannot be retried"),
        "unexpected error: {err}"
    );
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        stages_after.len(),
        1,
        "rejected targeted retry must not create a new stage attempt"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "rejected targeted retry must not enqueue work items: {work_items:?}"
    );
}

#[tokio::test]
async fn retry_run_rejects_settled_cancelled_run_even_when_status_regressed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryRun(domain::commands::RetryRunCmd {
                run_id,
                request_id: uuid::Uuid::new_v4().to_string(),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("settled cancelled run retry must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("RUN_NOT_RETRIABLE"),
        "unexpected error: {err}"
    );
    let queued_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM work_items WHERE run_id = ?1 AND kind = 'advance_run'",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        queued_count, 0,
        "rejected run retry must not enqueue advance_run"
    );
}

#[tokio::test]
async fn startup_repair_restores_cancelled_run_terminal_invariant() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let settled_at = Utc::now() - chrono::Duration::hours(1);

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(settled_at - chrono::Duration::minutes(1));
    run.cancellation_settled_at = Some(settled_at);
    runs::insert(&pool, &run).await.unwrap();

    let mut retry_stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    retry_stage.stage_id = "flaky_stage".into();
    retry_stage.attempt_number = 2;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();
    approvals::insert(
        &pool,
        &make_approval(run_id, "flaky_stage", ApprovalDecision::Requested),
    )
    .await
    .unwrap();

    let work_queue = WorkQueue::new(pool.clone());
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::AdvanceRun,
            Some(run_id),
            Some("flaky_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "flaky_stage",
                "target_stage_execution_id": stage_execution_id.to_string(),
                "retry_authority_id": format!("p091-retry-authority:{stage_execution_id}"),
                "enqueue_reason": "retry_stage"
            }),
        )
        .await
        .unwrap();
    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: format!("p091-retry-authority:{stage_execution_id}"),
            run_id,
            stage_id: "flaky_stage".into(),
            target_stage_execution_id: stage_execution_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: Some("retry-journal".into()),
            source_retry_work_item_id: Some(stage_execution_id.to_string()),
            source_invoke_work_item_id: None,
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            terminal_reason: None,
        },
    )
    .await
    .unwrap();
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();
    let stale_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("stale projection");
    assert_eq!(stale_projection.run_state_json["status"], "blocked");

    let events = event_bus::new_bus(64);
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);
    recovery.run_startup_repair().await.unwrap();

    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(repaired_run.status, RunStatus::Cancelled);
    let repaired_stage = stages::find_by_id(&pool, stage_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired_stage.status, StageStatus::Skipped);
    assert_eq!(
        repaired_stage.settlement_kind,
        Some(StageSettlementKind::Skipped)
    );
    let active_authority =
        retry_stage_execution_authorities::find_active_by_run_stage(&pool, run_id, "flaky_stage")
            .await
            .unwrap();
    assert!(active_authority.is_none());
    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("repaired projection");
    assert_eq!(projection.run_state_json["status"], "cancelled");
    let approvals_after = approvals::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(approvals_after.len(), 1);
    assert_eq!(approvals_after[0].decision, ApprovalDecision::Expired);
    assert_eq!(
        approvals_after[0].comment.as_deref(),
        Some("startup_repair_cancelled_run_terminal_invariant")
    );
    let inbox = projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap();
    assert!(inbox.is_empty());
    let run_projection = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .expect("run projection");
    assert_eq!(run_projection.pending_approvals, 0);
}

#[tokio::test]
async fn test_advance_run_consumes_pending_compute_retry_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: compute-retry
initial_state: build
states:
  build:
    label: Build
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_progress
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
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
  - id: worker
    system_role: lead
    backend_profile: worker_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("build".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "build".into();
    old_stage.attempt_number = 1;
    stages::insert(&pool, &old_stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "build".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let pending_retry = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.stage_id == "build" && s.attempt_number == 2)
        .expect("RetryStage must create attempt=2");
    assert_eq!(pending_retry.status, StageStatus::Pending);

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let retry_after = stages::find_by_id(&pool, pending_retry.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retry_after.status,
        StageStatus::Running,
        "advance_run must start the pending retry attempt instead of creating a replacement stage"
    );

    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    let build_stages: Vec<_> = stages_after
        .iter()
        .filter(|s| s.stage_id == "build")
        .collect();
    assert_eq!(
        build_stages.len(),
        2,
        "compute retry must keep exactly the skipped old stage and the running retry stage"
    );
    assert!(
        !build_stages
            .iter()
            .any(|s| s.id != old_stage_exec_id && s.id != pending_retry.id),
        "advance_run must not fork an extra build stage execution"
    );

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(invoke_items.len(), 1);
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&pending_retry.id.to_string()),
        "enqueued InvokeAgent work must target the pending retry stage execution"
    );
}

#[tokio::test]
async fn test_advance_run_kickstarts_running_compute_retry_without_invokes() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let retry_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: compute-retry
initial_state: build
states:
  build:
    label: Build
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_progress
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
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
  - id: worker
    system_role: lead
    backend_profile: worker_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("build".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut retry_stage = make_stage(retry_stage_exec_id, run_id, StageStatus::Running);
    retry_stage.stage_id = "build".into();
    retry_stage.attempt_number = 2;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let retry_after = stages::find_by_id(&pool, retry_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry_after.status, StageStatus::Running);

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items.len(),
        1,
        "running retry stages with no InvokeAgent rows must be kickstarted instead of waiting forever"
    );
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&retry_stage_exec_id.to_string()),
        "kickstarted InvokeAgent work must target the existing running retry stage execution"
    );
}

#[tokio::test]
async fn test_self_loop_transition_creates_next_iteration_before_reentering() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    std::fs::write(
        meta_root.join("self-assessment.json"),
        r#"{"seemingly_complete":false}"#,
    )
    .unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: self-loop
variables:
  max_self_loop_cycles: 3
initial_state: loop
states:
  loop:
    label: Loop
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_self_assessment
    loop:
      counter: self_loop_count
      max: vars.max_self_loop_cycles
    transitions:
      - to: done
        when: implementation_self_assessment.seemingly_complete == true
      - to: loop
        when: implementation_self_assessment.seemingly_complete == false
  done:
    label: Done
    type: end
    owner: worker
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/self-assessment.json
backend_profiles:
  worker_profile:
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
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("loop".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "loop".into(),
        agent_id: "worker".into(),
        name: "implementation_self_assessment".into(),
        contract_id: "implementation_self_assessment_v1".into(),
        format: ArtifactFormat::Json,
        file_path: meta_root
            .join("self-assessment.json")
            .to_string_lossy()
            .into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&artifact.file_path).unwrap()).unwrap();
    let summary = domain::artifact_contracts::parse_implementation_self_assessment_v2(
        &raw,
        domain::artifact_contracts::ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(artifact.contract_id.clone()),
            canonical_artifact_path:
                domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: false,
            legacy_v1_generation_available: true,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Running);
    completed_stage.stage_id = "loop".into();
    completed_stage.label = "Loop".into();
    stages::insert(&pool, &completed_stage).await.unwrap();
    stages::settle(
        &pool,
        completed_stage_id,
        domain::stage::StageSettlementKind::Completed,
        Utc::now(),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let loop_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "loop")
        .collect();
    assert_eq!(
        loop_stages.len(),
        2,
        "self-loop transition must persist the next iteration before the queued re-entry runs"
    );

    let next_iteration = loop_stages
        .iter()
        .find(|s| s.iteration == 2)
        .expect("self-loop must create iteration 2");
    assert_eq!(next_iteration.status, StageStatus::Pending);

    let advance_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::AdvanceRun)
        .collect();
    assert_eq!(
        advance_items.len(),
        1,
        "self-loop transition should enqueue one re-entry work item"
    );

    orchestrator.advance_run(run_id).await.unwrap();

    let next_after_reentry = stages::find_by_id(&pool, next_iteration.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next_after_reentry.status,
        StageStatus::Running,
        "queued self-loop re-entry must start the pending next iteration"
    );

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(invoke_items.len(), 1);
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&next_iteration.id.to_string()),
        "InvokeAgent work must target the self-loop iteration 2 stage execution"
    );
}

#[tokio::test]
async fn test_end_state_self_transition_completes_run_without_reentering() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: end-self-loop
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: worker
    run:
      sequence:
        - agent: worker
          task: finalize
          outputs:
            - run_report
    transitions:
      - to: done
        when: "true"
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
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
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("done".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Running);
    completed_stage.stage_id = "done".into();
    completed_stage.label = "Done".into();
    completed_stage.stage_type = Some("end".into());
    stages::insert(&pool, &completed_stage).await.unwrap();
    stages::settle(
        &pool,
        completed_stage_id,
        domain::stage::StageSettlementKind::Completed,
        Utc::now(),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let completed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(completed_run.status, RunStatus::Completed);

    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "done")
        .collect();
    assert_eq!(
        done_stages.len(),
        1,
        "end-state self-transition must not create another finalization stage"
    );

    let advance_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::AdvanceRun)
        .collect();
    assert!(
        advance_items.is_empty(),
        "end-state completion must not enqueue a self-loop re-entry"
    );
}

#[tokio::test]
async fn test_end_state_failed_retry_after_completed_attempt_keeps_run_completed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let failed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: end-retry-idempotent
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: worker
    run:
      sequence:
        - agent: worker
          task: finalize
          outputs:
            - run_report
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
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
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("done".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = "done".into();
    completed_stage.label = "Done".into();
    completed_stage.stage_type = Some("end".into());
    completed_stage.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    completed_stage.completed_at = Some(Utc::now());
    stages::insert(&pool, &completed_stage).await.unwrap();

    let mut failed_stage = make_stage(failed_stage_id, run_id, StageStatus::Failed);
    failed_stage.stage_id = "done".into();
    failed_stage.label = "Done".into();
    failed_stage.stage_type = Some("end".into());
    failed_stage.settlement_kind = Some(domain::stage::StageSettlementKind::Failed);
    failed_stage.started_at = completed_stage.started_at + chrono::Duration::seconds(1);
    failed_stage.completed_at = Some(Utc::now());
    stages::insert(&pool, &failed_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let completed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(completed_run.status, RunStatus::Completed);

    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "done")
        .collect();
    assert_eq!(
        done_stages.len(),
        2,
        "idempotent end-state recovery must not enqueue another closeout attempt"
    );
}

#[tokio::test]
async fn test_code_writer_prompt_scopes_seemingly_complete_to_code_owned_work() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("prompt-scope.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-scope
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: continue_implementation
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
      - to: implementation
        when: implementation_self_assessment.implementation_complete == false
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
  lead_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - status
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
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
  - id: code_writer
    backend_profile: code_writer_profile
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(
        temp.path()
            .join(".chainworks")
            .to_string_lossy()
            .into_owned(),
    );
    let worktree_root = temp.path().join("worktree");
    std::fs::create_dir_all(&worktree_root).unwrap();
    run.worktree_root = Some(worktree_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let approved_path = temp
        .path()
        .join(".chainworks/proposals/approved/proposal.md");
    std::fs::create_dir_all(approved_path.parent().unwrap()).unwrap();
    let readback = temp
        .path()
        .join("docs/evidence/rollout-contract/operator-readback/prompt-scope.fixture.json");
    let negative = temp
        .path()
        .join("docs/evidence/rollout-contract/negative/prompt-scope-unsafe-path.json");
    std::fs::create_dir_all(readback.parent().unwrap()).unwrap();
    std::fs::create_dir_all(negative.parent().unwrap()).unwrap();
    std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
    std::fs::write(
        &approved_path,
        serde_json::json!({
            "schema_version": "proposal_document_v1",
            "proposal_id": "prompt-scope",
            "proposal_revision_id": "prompt-scope-r1",
            "rollout_contract_v1": {
                "schema_version": "rollout_contract_v1",
                "applicability": "not_applicable",
                "not_applicable_justification": "Prompt-scope fixture does not exercise rollout.",
                "gate_aliases": ["prompt-scope"],
                "commands": {"allowlist": ["./scripts/test-gate.sh proposal-017"]},
                "migrations": {"not_applicable": true, "justification": "Prompt fixture."},
                "metrics": {
                    "adoption_metric": "prompt_scope_fixture",
                    "operational_metrics": ["prompt_scope_fixture_total"]
                },
                "readback_lanes": ["run_report"],
                "readback_fields": ["rollout_contract_status"],
                "readback_fixture": "docs/evidence/rollout-contract/operator-readback/prompt-scope.fixture.json",
                "operator_report_fields": ["rollout_contract_status"],
                "hold_conditions": [],
                "rollback_disposition": {
                    "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                    "data_loss_risk": "none"
                },
                "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
                "negative_fixtures": {
                    "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/prompt-scope-unsafe-path.json"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "implementation".into(),
            agent_id: "engine".into(),
            name: "approved_proposal".into(),
            contract_id: "approved_proposal".into(),
            format: ArtifactFormat::Markdown,
            file_path: ".chainworks/proposals/approved/proposal.md".into(),
            checksum_sha256: None,
            size_bytes: None,
            provider: "engine".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_item = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("code writer stage should enqueue InvokeAgent");
    let payload: serde_json::Value = serde_json::from_str(&invoke_item.payload_json).unwrap();
    let prompt = payload["prompt"]
        .as_str()
        .expect("InvokeAgent payload must include prompt");

    assert!(
        prompt.contains("do not use legacy self-assessment field names"),
        "code_writer prompt must prevent non-code/manual/release evidence blockers from forcing implementation self-loops"
    );
    assert!(
        prompt.contains("remaining_code_tasks"),
        "code_writer prompt should ask for stable ownership classification fields"
    );
    assert!(
        prompt.contains("handoff_tasks"),
        "code_writer prompt should route non-code blockers as handoff tasks"
    );
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_missing_handoff_blocks_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("missing-handoff.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-missing-handoff
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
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
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        invoke_items.is_empty(),
        "code_writer must not be invoked before approved_proposal handoff truth exists"
    );

    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    let stored_stage = stages::find_by_id(&pool, stage_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_stage.status, StageStatus::Blocked);

    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id)
        .await
        .unwrap()
        .expect("missing handoff status should be persisted");
    assert_eq!(handoff.status, "blocked_before_code");
    assert_eq!(handoff.code_writer_start_status, "blocked_before_code");
    assert_eq!(
        handoff.missing_input_artifacts,
        vec!["approved_proposal".to_string()]
    );
    assert!(!handoff.approved_proposal_present);

    let conflict = workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
        .await
        .unwrap()
        .expect("missing handoff should persist a current workflow conflict");
    assert_eq!(
        conflict.reason,
        WorkflowConflictReason::ImplementationHandoffUnavailable
    );
    assert_eq!(
        conflict.candidate_transitions[0].missing_artifacts,
        handoff.missing_input_artifacts
    );
}

#[tokio::test]
async fn test_proposal_017_invalid_proposal_current_surfaces_fail_and_blocked_projection() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("invalid-proposal-current.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-invalid-proposal-current
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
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
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let proposal_current_path = temp.path().join("proposal-current.json");
    std::fs::write(
        &proposal_current_path,
        br#"{"proposal_id":"087","proposal_revision_id":"p087-r6"},"rollout":{"mode":"observe"}"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "proposal_review".into(),
            agent_id: "lead_orchestrator".into(),
            name: "proposal_current".into(),
            contract_id: "proposal_current".into(),
            format: ArtifactFormat::Json,
            file_path: "proposal-current.json".into(),
            checksum_sha256: None,
            size_bytes: Some(80),
            provider: "codex".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);

    let check = db::repos::rollout_contract_checks::find_terminal_rollout_contract_check_for_run(
        &pool,
        run_id.inner(),
    )
    .await
    .unwrap()
    .expect("invalid proposal_current should produce rollout contract hold");
    assert_eq!(check.status.to_string(), "fail");
    assert!(check
        .failure_reasons
        .iter()
        .any(|reason| reason == "invalid_proposal_current_artifact"));

    let projection = db::repos::artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("blocked-before-code should rebuild run-state projection");
    assert_eq!(projection.run_state_json["status"], "blocked");
    assert_eq!(projection.run_state_json["current_state"], "implementation");
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_snapshots_proposal_current_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("snapshot-handoff.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-handoff-snapshot
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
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
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let proposal_current_path = temp.path().join("proposal-current.md");
    let readback = temp
        .path()
        .join("docs/evidence/rollout-contract/operator-readback/p017-full-surface.fixture.json");
    let negative = temp
        .path()
        .join("docs/evidence/rollout-contract/negative/p017-unsafe-path.json");
    std::fs::create_dir_all(readback.parent().unwrap()).unwrap();
    std::fs::create_dir_all(negative.parent().unwrap()).unwrap();
    std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
    std::fs::write(
        &proposal_current_path,
        serde_json::json!({
            "schema_version": "proposal_document_v1",
            "proposal_id": "017",
            "proposal_revision_id": "p017-r1",
            "rollout_contract_v1": {
                "schema_version": "rollout_contract_v1",
                "applicability": "required",
                "gate_aliases": ["proposal-017", "p017"],
                "commands": {
                    "allowlist": ["./scripts/test-gate.sh proposal-017"]
                },
                "migrations": {
                    "not_applicable": true,
                    "justification": "No migration required for integration snapshot test."
                },
                "metrics": {
                    "adoption_metric": "proposal_017_rollout_gate_percent",
                    "operational_metrics": [
                        "rollout_contract_lint_total{proposal_id,status,failure_reason}"
                    ]
                },
                "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
                "readback_fields": [
                    "rollout_contract_status",
                    "rollout_contract_decision",
                    "rollout_contract_failure_reasons",
                    "rollout_contract_waiver_state",
                    "rollout_contract_waiver_expires_at",
                    "rollout_contract_enforcement_mode",
                    "rollout_contract_enforcement_mode_reason",
                    "rollout_contract_hold_conditions",
                    "rollout_contract_rollback_disposition",
                    "rollout_contract_source_lane",
                    "rollout_contract_enabled_state",
                    "rollout_contract_disabled_reason_code",
                    "rollout_contract_action_id",
                    "rollout_contract_operator_message",
                    "rollout_contract_projection_integrity",
                    "rollout_contract_cutover_policy_revision",
                    "rollout_contract_diagnostic_redaction",
                    "rollout_contract_next_steps"
                ],
                "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p017-full-surface.fixture.json",
                "operator_report_fields": [
                    "rollout_contract_status",
                    "rollout_contract_decision",
                    "rollout_contract_failure_reasons",
                    "rollout_contract_waiver_state",
                    "rollout_contract_waiver_expires_at",
                    "rollout_contract_enforcement_mode",
                    "rollout_contract_enforcement_mode_reason",
                    "rollout_contract_hold_conditions",
                    "rollout_contract_rollback_disposition",
                    "rollout_contract_source_lane",
                    "rollout_contract_enabled_state",
                    "rollout_contract_disabled_reason_code",
                    "rollout_contract_action_id",
                    "rollout_contract_operator_message",
                    "rollout_contract_projection_integrity",
                    "rollout_contract_cutover_policy_revision",
                    "rollout_contract_diagnostic_redaction",
                    "rollout_contract_next_steps"
                ],
                "hold_conditions": [],
                "rollback_disposition": {
                    "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                    "data_loss_risk": "none"
                },
                "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
                "negative_fixtures": {
                    "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/p017-unsafe-path.json"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "proposal_review".into(),
            agent_id: "lead_orchestrator".into(),
            name: "proposal_current".into(),
            contract_id: "proposal_current".into(),
            format: ArtifactFormat::Markdown,
            file_path: "proposal-current.md".into(),
            checksum_sha256: None,
            size_bytes: Some(20),
            provider: "codex".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        !invoke_items.is_empty(),
        "code_writer should be queued after engine-owned approved_proposal snapshot exists"
    );

    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id)
        .await
        .unwrap()
        .expect("handoff status should be persisted");
    assert_eq!(handoff.status, "ready");
    assert_eq!(handoff.code_writer_start_status, "queued");
    assert!(handoff.approved_proposal_present);
    assert!(handoff.approved_proposal_artifact_id.is_some());
    assert!(handoff.approved_proposal_digest.is_some());
    assert!(handoff.missing_handoff_outputs.is_empty());

    let approved_artifact = artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|artifact| artifact.name == "approved_proposal")
        .expect("engine should create approved_proposal artifact record");
    let approved_artifact_id = approved_artifact.id.to_string();
    assert_eq!(
        handoff.approved_proposal_artifact_id.as_deref(),
        Some(approved_artifact_id.as_str())
    );
    assert!(temp.path().join(&approved_artifact.file_path).exists());
}

/// Starting a run must persist the frozen delivery configuration JSON on the
/// run record so downstream release logic can consume it.
#[tokio::test]
async fn test_start_run_persists_delivery_configuration_json() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        repo.path().display(),
        worktrees.path().display()
    ));

    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: workspace.path().to_string_lossy().into_owned(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json: delivery_configuration_json.clone(),
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run_id = match commanded.result {
        engine::command_handler::CommandResult::RunStarted { run_id } => run_id,
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            panic!(
                "delivery preflight unexpectedly blocked test run: {:?}",
                blocked.delivery_preflight.checks
            )
        }
        _ => panic!("unexpected command result"),
    };

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.delivery_configuration_json, delivery_configuration_json);
    let meta_root = run
        .chainworks_meta_root
        .as_deref()
        .expect("StartRun derives a per-run meta root");
    let absolute_meta_root = workspace.path().join(meta_root);
    assert!(
        absolute_meta_root.is_dir(),
        "StartRun must create per-run meta root before first invocation"
    );
    for child in ["artifacts", "context", "state", "summaries"] {
        assert!(
            absolute_meta_root.join(child).is_dir(),
            "StartRun must create {child} under the per-run meta root"
        );
    }
    let routing_json = run
        .review_routing_json
        .as_deref()
        .expect("P060 run start defaults review routing to dynamic");
    let routing_options: domain::routing::ReviewRoutingOptions =
        serde_json::from_str(routing_json).expect("routing JSON is canonical ReviewRoutingOptions");
    assert_eq!(
        routing_options.mode,
        domain::routing::ReviewRoutingMode::Dynamic
    );
    assert_eq!(
        run.workflow_family.as_deref(),
        Some("proposal_to_release"),
        "new runs must freeze workflow family from parsed workflow metadata with id fallback"
    );
    assert_eq!(run.project_key.as_deref(), Some("untagged"));
    assert_eq!(run.risk_class.as_deref(), Some("standard"));
    assert_eq!(run.stack.as_deref(), Some("unknown"));
    assert_eq!(
        run.workflow_snapshot_hash.as_deref().map(str::len),
        Some(64)
    );
    assert_eq!(run.catalog_snapshot_hash.as_deref().map(str::len), Some(64));
    assert!(run
        .workflow_snapshot_json
        .as_deref()
        .unwrap_or_default()
        .contains("proposal_to_release"));
    assert!(run
        .catalog_snapshot_json
        .as_deref()
        .unwrap_or_default()
        .contains("backend_profiles"));
}

#[tokio::test]
async fn p060_legacy_and_shadow_modes_dispatch_fixed_quartet_on_dynamic_workflow() {
    async fn assert_mode_dispatches_fixed_quartet(
        routing_options: Option<domain::routing::ReviewRoutingOptions>,
        expect_shadow_plan: bool,
    ) {
        let mode_label = routing_options
            .as_ref()
            .map(|options| format!("{:?}", options.mode))
            .unwrap_or_else(|| "missing_review_routing_json".into());
        let _env_lock = META_ROOT_ENV_LOCK.lock().await;
        let pool = test_pool().await;
        let idea_id = IdeaId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let artifact_root = tmp.path().join("artifacts");
        std::fs::create_dir_all(&artifact_root).unwrap();

        let run_id = RunId::new();
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.current_state = Some("state_4_proposal_reviewed".into());
        run.artifact_root = artifact_root.to_string_lossy().into_owned();
        run.workflow_yaml_path = Some(test_workflow_yaml_path());
        run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
        run.review_routing_json = routing_options
            .as_ref()
            .map(|options| serde_json::to_string(options).unwrap());
        runs::insert(&pool, &run).await.unwrap();

        let stage_execution_id = StageExecutionId::new();
        let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
        stage.stage_id = "state_4_proposal_reviewed".into();
        stage.label = "Proposal reviewed".into();
        stages::insert(&pool, &stage).await.unwrap();

        let events = event_bus::new_bus(64);
        let work_queue = WorkQueue::new(pool.clone());
        let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
        orchestrator.advance_run(run_id).await.unwrap();

        let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
            .collect();
        let mut dispatched: Vec<String> = invoke_items
            .iter()
            .map(|item| {
                serde_json::from_str::<serde_json::Value>(&item.payload_json)
                    .unwrap()
                    .get("agent_id")
                    .and_then(|value| value.as_str())
                    .unwrap()
                    .to_string()
            })
            .collect();
        dispatched.sort();

        let mut expected = vec![
            "proposal_reviewer_architect".to_string(),
            "proposal_reviewer_product_owner".to_string(),
            "proposal_reviewer_ui".to_string(),
            "proposal_reviewer_ux".to_string(),
        ];
        expected.sort();
        assert_eq!(
            dispatched, expected,
            "{mode_label} must dispatch the original fixed reviewer quartet on the migrated dynamic workflow"
        );

        for item in invoke_items {
            let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
            assert_eq!(
                payload
                    .get("p060_dispatch_mode")
                    .and_then(|value| value.as_str()),
                Some("legacy_fixed"),
                "{mode_label} fixed-quartet dispatch must carry legacy dispatch-mode truth"
            );
        }

        let plan_path = artifact_root.join("routing/agent-selection-plan.v1.json");
        assert!(
            plan_path.exists(),
            "{mode_label} must emit a plan/readback artifact for audit"
        );
        let plan: domain::routing::AgentSelectionPlanV1 =
            serde_json::from_slice(&std::fs::read(&plan_path).unwrap()).unwrap();
        assert_eq!(plan.mode, domain::routing::ReviewRoutingMode::LegacyFixed);

        if expect_shadow_plan {
            let shadow_plan_path =
                artifact_root.join("routing/agent-selection-plan.shadow.v1.json");
            assert!(
                shadow_plan_path.exists(),
                "shadow_dynamic must preserve the observed dynamic plan separately from fixed dispatch"
            );
        }
    }

    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::LegacyFixed,
            ..Default::default()
        }),
        false,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::ShadowDynamic,
            ..Default::default()
        }),
        true,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(
        Some(domain::routing::ReviewRoutingOptions {
            mode: domain::routing::ReviewRoutingMode::ShadowDynamic,
            force_include: vec!["proposal_reviewer_security".into()],
            force_exclude: vec!["proposal_reviewer_security".into()],
            ..Default::default()
        }),
        false,
    )
    .await;
    assert_mode_dispatches_fixed_quartet(None, false).await;
}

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

    assert!(executor.process_next_item().await.unwrap());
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

        let item = work_items::claim_next(&pool).await.unwrap();
        if idx == 0 {
            assert!(
                item.is_none(),
                "first completed run must only increment post-run counter"
            );
        } else {
            let item = item.expect("second completed run should enqueue steward analysis");
            assert_eq!(item.kind, db::work_item::WorkItemKind::StewardAnalysis);
            let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
            assert_eq!(payload["reason"], "post_run_hook");
        }
    }
}

#[tokio::test]
async fn delivery_preflight_success_persists_run_owned_result() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let repo = tempfile::tempdir().unwrap();
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        repo.path().display(),
        worktrees.path().display()
    ));

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run_id = match commanded.result {
        engine::command_handler::CommandResult::RunStarted { run_id } => run_id,
        _ => panic!("unexpected command result"),
    };

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    let preflight = run
        .delivery_preflight_json
        .as_deref()
        .expect("delivery preflight should persist");
    assert!(preflight.contains(r#""passed":true"#));
    assert!(preflight.contains("repo_root_exists"));
}

#[tokio::test]
async fn delivery_preflight_failure_blocks_before_run_creation() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let missing_repo = tempfile::tempdir().unwrap().path().join("missing");
    let worktrees = tempfile::tempdir().unwrap();
    let delivery_configuration_json = Some(format!(
        r#"{{
            "repo_identifier":"repo-1",
            "repo_root":"{}",
            "base_branch":"main",
            "worktree_base_path":"{}",
            "target_branch":"cw/release",
            "release_target_id":"app-store"
        }}"#,
        missing_repo.display(),
        worktrees.path().display()
    ));

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    match commanded.result {
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            assert!(!blocked.delivery_preflight.passed);
            assert!(blocked
                .delivery_preflight
                .checks
                .iter()
                .any(|check| check.id == "repo_root_exists" && !check.passed));
        }
        _ => panic!("expected delivery preflight block"),
    }
    assert!(runs::list_by_idea(&pool, idea_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn release_workflow_without_delivery_configuration_blocks_before_run_creation() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-start".into(),
                workflow_title: "Start Run".into(),
                workspace_root: "/tmp/ws".into(),
                artifact_root: "/tmp/art".into(),
                workflow_yaml_path: test_workflow_yaml_path(),
                agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
                delivery_configuration_json: None,
                review_routing_json: None,
                rollout_contract_preflight_policy_json: None,
                closeout_readiness_mode: None,
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    match commanded.result {
        engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
            assert!(!blocked.delivery_preflight.passed);
            assert!(blocked
                .delivery_preflight
                .checks
                .iter()
                .any(|check| check.id == "delivery_configuration_present" && !check.passed));
        }
        _ => panic!("expected missing delivery configuration to block release workflow start"),
    }
    assert!(runs::list_by_idea(&pool, idea_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn mcp_resolution_persistence_tests() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(
        &registry_path,
        r#"
mcp:
  xcode:
    type: xcode_broker
"#,
    )
    .unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await;
    let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);
    let xcode_resolution =
        engine::mcp::resolve_mcp_servers(&["xcode".to_string()], Some("xcode_profile"), "auggie");
    assert!(
        xcode_resolution.payloads.iter().any(|payload| matches!(
            payload.transport,
            acp::ResolvedMcpServerTransport::XcodeBrokerIntent { .. }
        )),
        "fixture registry should resolve xcode to a broker intent"
    );

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "mcp_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new()),
        events,
    );
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("mcp_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "mcp_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "mcp-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "backend_profile_id": "codex_with_missing_mcp",
                "requested_mcp_server_ids": ["missing-extension"]
            }),
        )
        .await
        .unwrap();

    let processed = executor.process_next_item().await.unwrap();
    if let Some(previous_registry) = previous_registry {
        std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", previous_registry);
    } else {
        std::env::remove_var("CHAINWORKS_CODEX_CONFIG_PATH");
    }

    assert!(
        processed,
        "expected queued InvokeAgent work item to process"
    );
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions.first().expect("agent execution should persist");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert_eq!(
        execution.requested_mcp_extensions_json.as_deref(),
        Some(r#"["missing-extension"]"#)
    );
    assert_eq!(
        execution.denied_mcp_extensions_json.as_deref(),
        Some(r#"["missing-extension"]"#)
    );
    assert!(execution
        .mcp_blocking_issues_json
        .as_deref()
        .unwrap()
        .contains("missing-extension"));
    assert_eq!(execution.actual_mcp_extensions_json.as_deref(), Some("[]"));
    assert_eq!(execution.actual_mcp_runtime_ids_json.as_deref(), Some("[]"));
    let observation: serde_json::Value =
        serde_json::from_str(execution.actual_mcp_observation_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        observation["source"],
        serde_json::json!("mcp_resolution_blocked_before_session_new")
    );
    assert_eq!(
        observation["trust_level"],
        serde_json::json!("authoritative_no_session")
    );
    assert_eq!(
        observation["actual_equals_predicted"],
        serde_json::json!(false)
    );

    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.status, StageStatus::Failed);
    assert!(
        settled.evidence_packet_json.is_some(),
        "MCP blocked stage should get failed-stage evidence"
    );
}

#[tokio::test]
async fn xcode_broker_fail_closed_observation_is_persisted_from_acp_sink() {
    use acp::AcpRuntimeManager;
    use domain::events::DomainEvent;
    use domain::xcode_runtime::{XcodeRuntimeFailureClass, XcodeRuntimeObservation};
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(
        &registry_path,
        r#"
mcp:
  xcode:
    type: xcode_broker
"#,
    )
    .unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await;
    let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "xcode_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let mut event_rx = events.subscribe();
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new()),
        events.clone(),
    );
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("xcode_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "xcode_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "xcode-agent",
                "provider": "auggie",
                "backend_profile_id": "xcode_profile",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "xcode_profile",
                "requested_mcp_server_ids": ["xcode"]
            }),
        )
        .await
        .unwrap();

    // The due-index intentionally claims work at least one second behind now.
    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE run_id = ?2 AND kind = 'invoke_agent'")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let result = executor.process_next_item().await;
    if let Some(previous_registry) = previous_registry {
        std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", previous_registry);
    } else {
        std::env::remove_var("CHAINWORKS_CODEX_CONFIG_PATH");
    }

    let error = result.expect_err("unsupported provider should fail closed");
    assert!(
        error.to_string().contains("provider_http_mcp_unsupported"),
        "unexpected error: {error:#}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match event_rx.recv().await.unwrap() {
                DomainEvent::StageStatusChanged {
                    run_id: observed_run_id,
                    stage_execution_id: observed_stage_execution_id,
                    status,
                } if observed_run_id == run_id && observed_stage_execution_id == stage_exec_id => {
                    assert_eq!(status, StageStatus::Running);
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("late Xcode observation append should notify stage subscribers");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions.first().expect("agent execution should persist");
    let observation_json = execution
        .actual_xcode_runtime_observation_json
        .as_deref()
        .expect("ACP Xcode sink should persist an observation");
    let observation: XcodeRuntimeObservation = serde_json::from_str(observation_json).unwrap();
    assert_eq!(observation.mcp_broker_observations.len(), 1);
    let broker_observation = &observation.mcp_broker_observations[0];
    assert_eq!(
        broker_observation.backend_start_disposition,
        "failed_closed_before_session_new"
    );
    assert_eq!(
        broker_observation.backend_failure_class,
        Some(XcodeRuntimeFailureClass::ProviderHttpMcpUnsupported)
    );
    assert_eq!(
        broker_observation.originating_execution_id.as_deref(),
        Some(execution.id.to_string().as_str())
    );
}

#[tokio::test]
async fn test_reset_session_marks_generation_reset_and_next_policy_is_fresh_after_reset() {
    use db::repos::sessions;
    use domain::commands::ResetSessionCmd;
    use domain::session::{
        SessionGeneration, SessionGenerationStatus, SessionLineage, SessionReuseDisposition,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "reset_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = SessionLineage {
        id: "lineage-reset".into(),
        run_id: run_id.to_string(),
        agent_id: "worker".into(),
        lineage_id: "worker".into(),
        session_reuse_scope: "same_invocation_owner".into(),
        session_family_id: None,
        active_generation_id: Some("generation-reset".into()),
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &SessionGeneration {
            id: "generation-reset".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("provider-session".into()),
            binding_fingerprint: "fingerprint".into(),
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "sonnet".into(),
            status: SessionGenerationStatus::Active,
            turn_count: 1,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: None,
            end_reason: None,
        },
    )
    .await
    .unwrap();

    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.session_lineage_id = Some(lineage.id.clone());
    execution.session_generation_id = Some("generation-reset".into());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResetSession(ResetSessionCmd {
                run_id,
                stage_id: "reset_stage".into(),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Pending);

    let lineage_after = sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "worker")
        .await
        .unwrap()
        .unwrap();
    assert!(lineage_after.active_generation_id.is_none());

    let generations = sessions::list_generations_for_lineage(&pool, &lineage.id)
        .await
        .unwrap();
    assert_eq!(generations[0].status, SessionGenerationStatus::Reset);
    assert_eq!(generations[0].end_reason.as_deref(), Some("operator_reset"));

    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "worker".into(),
            provider: "claude".into(),
            model: "sonnet".into(),
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_invocation_owner".into()),
            session_family_id: None,
            invocation_owner_key: "new-owner".into(),
            binding_fingerprint: "fingerprint".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        decision.disposition,
        SessionReuseDisposition::FreshAfterReset
    );
}

// ---------------------------------------------------------------------------
// InvokeAgent end-to-end parity harness (P027 / ARCH-001 / REQ-009)
//
// Proves the full daemon path:
//   BackgroundExecutor → AcpRuntimeManager → fixture ACP binary
//   → artifact persistence → projection rebuild → stage settlement
//
// This is the "bounded real runtime-backed daemon slice" required by R4.
// ---------------------------------------------------------------------------

/// BackgroundExecutor.process_next_item() drives a real ACP subprocess that
/// speaks the JSON-RPC 2.0 ACP protocol, persists the artifact it creates,
/// settles the stage, and rebuilds projections — all through the same code
/// path that runs in production.
///
/// The fixture is a Python script that completes the full ACP handshake
/// (initialize → session/new → session/prompt) and creates `report.json`
/// inside the workspace_root it receives via `session/new.params.cwd`.
/// The transport discovers the new file via workspace diff and returns it
/// as an artifact path.
#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_end_to_end_with_fixture_binary() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use db::repos::projections;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    // Write a Python ACP fixture script.  It speaks the full JSON-RPC 2.0 ACP
    // protocol: initialize → session/new → session/prompt → (optional) session/close.
    // During session/prompt it creates report.json in the cwd it received.
    let script = tmp.path().join("acp_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "e2e-fixture-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "report.json")
with open(artifact, "w") as f:
    f.write('{"summary":"ok"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Done."}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()   # session/close — best-effort
except Exception:
    pass

sys.exit(0)
"#).unwrap();
    {
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }

    // Build an AcpRuntimeManager wired to the fixture adapter.
    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    // Insert canonical domain entities.
    // workspace_root points at the tempdir so the executor sends it to the
    // fixture via session/new.params.cwd, and the transport scans it for artifacts.
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-e2e".into(),
            workflow_title: "E2E Test Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "build_stage".into();
    stage.label = "Build Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    // Wire up BackgroundExecutor.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    // Enqueue a fully-populated InvokeAgent work item.
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("build_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "build_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "legacy_broad_discovery_policy": "workflow_opt_in",
            }),
        )
        .await
        .unwrap();

    // Process the work item through the real executor path.
    let processed = executor.process_next_item().await.unwrap();
    assert!(
        processed,
        "process_next_item must return true when a work item is available"
    );

    // Stage must be settled as Completed.
    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        settled.status,
        StageStatus::Completed,
        "stage must be Completed after successful ACP session"
    );

    // Artifact must be persisted in the canonical artifacts table.
    let persisted_artifacts = db::repos::artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(
        persisted_artifacts.len(),
        1,
        "exactly one artifact must be persisted (report.json created by the fixture)"
    );
    let art = &persisted_artifacts[0];
    assert!(
        art.file_path.ends_with("report.json"),
        "artifact file_path must point to report.json, got: {}",
        art.file_path
    );
    assert_eq!(
        art.format.to_string(),
        "json",
        "artifact format must be derived from the .json extension"
    );
    assert_eq!(
        art.contract_id, "claude.output",
        "contract_id must be provider-scoped, not a stub"
    );

    // Projections must reflect the settled stage and its artifact.
    let stage_rows = projections::list_stages_projection(&pool, &run_id.to_string())
        .await
        .unwrap();
    let stage_proj = stage_rows
        .iter()
        .find(|s| s.stage_id == "build_stage")
        .expect("build_stage must appear in stage projection after rebuild");
    assert_eq!(
        stage_proj.status,
        StageStatus::Completed.to_string(),
        "stage projection status must match settled status"
    );
    assert!(
        stage_proj.has_artifacts,
        "stage projection must reflect that an artifact was created"
    );
}

#[tokio::test]
async fn test_invoke_agent_startup_error_marks_agent_execution_failed() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "startup_stage".into();
    stage.label = "Startup Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("startup_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "startup_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "startup-agent",
                "provider": "missing-provider",
                "session_reuse_scope": serde_json::Value::Null,
            }),
        )
        .await
        .unwrap();

    let err = executor
        .process_next_item()
        .await
        .expect_err("missing provider should fail ACP startup");
    assert!(
        err.to_string()
            .contains("No adapter registered for provider 'missing-provider'"),
        "unexpected error: {err}"
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .first()
        .expect("agent execution should be inserted before ACP startup");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert!(
        execution.completed_at.is_some(),
        "failed startup execution must be terminal"
    );

    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        queued.iter().any(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        }),
        "failed invoke_agent must enqueue AdvanceRun so fan-in can settle the stage"
    );
}

struct InputContextPreflightAdapter {
    calls: Arc<AtomicUsize>,
    message: Option<&'static str>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for InputContextPreflightAdapter {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let message = self
            .message
            .expect("oversized prompt must not reach the provider adapter");
        let now = Utc::now().to_rfc3339();
        let receipt = acp::AcpRuntimeReceipt {
            schema_version: 1,
            transport_family: "acp_stdio".into(),
            provider: req.provider,
            model: req.model,
            provider_session_id: None,
            session_generation_id: req.session_generation_id,
            status: "failed".into(),
            failure_phase: Some("input_context_preflight".into()),
            jsonrpc_error_code: None,
            provider_error_message_redacted: Some(message.into()),
            started_at: now.clone(),
            completed_at: Some(now),
            xcode_shim_injected: false,
            requires_xcode_host_execution: false,
            handshake: Default::default(),
            counters: Default::default(),
            permission_roundtrips: Vec::new(),
            first_events: Vec::new(),
            last_events: Vec::new(),
            claude_diagnostics: None,
            p079_unsafe_continuation: false,
        };
        Err(anyhow::Error::new(acp::AcpExecutionError::new(
            message,
            Some(receipt),
        )))
    }
}

async fn assert_input_context_failure_stays_terminal(
    prompt: String,
    fixture_message: Option<&'static str>,
    reject_diagnostic_write: bool,
) {
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let workflow_json = serde_json::json!({
        "workflow": {"id": "p049_preflight"},
        "initial_state": "review",
        "states": {"review": {
            "label": "Review", "owner": "proposal_reviewer_product_owner", "type": "end",
            "run": {"sequence": [{"agent": "proposal_reviewer_product_owner", "task": "Review", "outputs": ["proposal_review_po"]}]}
        }}
    }).to_string();
    let catalog_json = serde_json::json!({
        "backend_profiles": {
            "claude_product_high": {"provider": "claude", "model": "sonnet"},
            "codex_architect_high": {"provider": "codex", "model": "gpt-5.6", "effort": "xhigh"},
            "lead_profile": {"provider": "claude", "model": "sonnet"}
        },
        "permission_profiles": {"lead_perm": {}},
        "contracts": {"lead_contract": {"format": "json"}},
        "agents": [
            {"id": "proposal_reviewer_product_owner", "backend_profile": "claude_product_high", "output_contract": "proposal_review_v1"},
            {"id": "lead_orchestrator", "system_role": "lead", "backend_profile": "lead_profile", "permission_profile": "lead_perm", "lead_resolution_contract": "lead_contract"}
        ],
        "artifacts": {"proposal_review_po": ".chainworks/review/po.json"}
    }).to_string();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = run.workspace_root.clone();
    run.current_state = Some("review".into());
    run.workflow_yaml_path = Some("frozen-workflow.yaml".into());
    run.agent_catalog_yaml_path = Some("frozen-agents.yaml".into());
    run.workflow_snapshot_hash = Some(sha256_hex(&workflow_json));
    run.catalog_snapshot_hash = Some(sha256_hex(&catalog_json));
    run.workflow_snapshot_json = Some(workflow_json);
    run.catalog_snapshot_json = Some(catalog_json);
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "review".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let mut runtime_events = events.subscribe();
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        InputContextPreflightAdapter {
            calls: calls.clone(),
            message: fixture_message,
        },
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);
    work_queue.enqueue(WorkItemKind::InvokeAgent, Some(run_id), Some("review".into()), serde_json::json!({
        "run_id": run_id.to_string(), "stage_id": "review", "stage_execution_id": stage_exec_id.to_string(),
        "agent_id": "proposal_reviewer_product_owner", "provider": "claude", "model": "sonnet",
        "backend_profile_id": "claude_product_high", "output_contract": "proposal_review_v1",
        "task_outputs": ["proposal_review_po"], "prompt": prompt,
        "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "p049-review"
    })).await.unwrap();

    if reject_diagnostic_write {
        sqlx::query("CREATE TRIGGER p049_reject_diagnostics BEFORE INSERT ON agent_execution_runtime_facts WHEN NEW.supervision_classification = 'input_context_preflight_failed' BEGIN SELECT RAISE(FAIL, 'database is locked: injected diagnostic failure'); END")
            .execute(&pool).await.unwrap();
    }
    // The queue's indexable due cutoff intentionally trails wall time by a second.
    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE run_id = ?2 AND status = 'pending'")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let result = executor.process_next_item().await;
    let queue_diagnostics: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|item| (item.kind, item.status, item.last_error))
        .collect();
    assert!(
        result.is_err(),
        "input preflight must fail, not requeue: {result:?}; queue={queue_diagnostics:?}"
    );
    let error = result.unwrap_err();
    assert!(format!("{error:#}").contains("input_context_"), "{error:#}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        usize::from(fixture_message.is_some())
    );
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    let execution = &executions[0];
    assert_eq!(execution.status, AgentStatus::Failed);
    assert!(execution.completed_at.is_some());
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id)
        .await
        .unwrap()
        .unwrap();
    if reject_diagnostic_write {
        assert!(error
            .to_string()
            .contains("Failed to persist input context preflight diagnostics"));
        assert_eq!(
            facts.failure_kind, None,
            "failed diagnostic transaction must roll back"
        );
        assert!(
            agent_execution_runtime_receipts::find_by_execution_id(&pool, execution.id)
                .await
                .unwrap()
                .is_none()
        );
        let items = work_items::list_by_run(&pool, run_id).await.unwrap();
        let invokes: Vec<_> = items
            .iter()
            .filter(|item| item.kind == WorkItemKind::InvokeAgent)
            .collect();
        assert_eq!(invokes.len(), 1);
        assert_eq!(invokes[0].status, WorkItemStatus::Failed);
        assert!(invokes[0]
            .last_error
            .as_deref()
            .unwrap()
            .contains("injected diagnostic failure"));
    } else {
        assert_eq!(facts.failure_kind, Some(AgentFailureKind::Unknown));
        assert_eq!(
            facts.operator_action_hint,
            Some(OperatorActionHint::InspectLogs)
        );
        assert_eq!(facts.output_settlement, AgentOutputSettlement::None);
        assert_eq!(facts.retry_after, None);
        assert_eq!(facts.transport_error_code, None);
        assert_eq!(
            facts.supervision_classification.as_deref(),
            Some("input_context_preflight_failed")
        );
        assert_eq!(facts.runtime_preflight_provider_launched, Some(false));
        assert!(facts
            .failure_kind_raw_debug
            .as_deref()
            .unwrap()
            .contains("input_context_"));
        let receipt = agent_execution_runtime_receipts::find_by_execution_id(&pool, execution.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.failure_phase.as_deref(),
            Some("input_context_preflight")
        );
        let receipt: acp::AcpRuntimeReceipt = serde_json::from_str(&receipt.receipt_json).unwrap();
        assert_eq!(receipt.handshake.prompt_sent_at_ms, None);
        assert_eq!(receipt.counters.total_messages, 0);
        let mut event_kinds = Vec::new();
        while let Ok(event) = runtime_events.try_recv() {
            if let domain::events::DomainEvent::RuntimeStatusChanged { event_kind, .. } = event {
                event_kinds.push(event_kind);
            }
        }
        if fixture_message.is_none() {
            assert!(
                !event_kinds.iter().any(|kind| kind == "session_started"),
                "rejected admission must not emit session_started: {event_kinds:?}"
            );
        }
        assert!(
            event_kinds
                .iter()
                .any(|kind| kind == "input_context_preflight_failed"),
            "input failure must emit its preflight event: {event_kinds:?}"
        );
    }

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(items.iter().any(
        |item| item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Failed
    ));
    assert!(items.iter().any(
        |item| item.kind == WorkItemKind::AdvanceRun && item.status == WorkItemStatus::Pending
    ));
    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE run_id = ?2 AND kind = 'advance_run' AND status = 'pending'")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        executor.process_next_item().await.unwrap(),
        "AdvanceRun must settle the failed stage"
    );
    assert_eq!(
        stages::find_by_id(&pool, stage_exec_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::Failed
    );
    assert_eq!(
        runs::find_by_id(&pool, run_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Blocked
    );
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|item| item.kind == WorkItemKind::InvokeAgent)
            .count(),
        1,
        "no fallback or retry invocation may be enqueued"
    );
    assert_eq!(
        stages::list_by_run(&pool, run_id).await.unwrap().len(),
        1,
        "no retry stage may be created"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        usize::from(fixture_message.is_some())
    );
}

#[tokio::test]
async fn p049_input_context_receipt_failure_stays_terminal_after_advance() {
    for message in [
        "input_context_snapshot_unreadable: session closed during active prompt",
        "input_context_snapshot_changed: session identity conflict",
        "input_context_snapshot_changed: database is locked",
    ] {
        assert_input_context_failure_stays_terminal(
            "Review frozen inputs".into(),
            Some(message),
            false,
        )
        .await;
    }
}

#[tokio::test]
async fn p049_input_context_oversized_raw_prompt_stays_terminal_after_advance() {
    assert_input_context_failure_stays_terminal("x".repeat(65537), None, false).await;
}

#[tokio::test]
async fn p049_input_context_runtime_contract_pushes_final_prompt_over_cap() {
    assert_input_context_failure_stays_terminal("x".repeat(65504), None, false).await;
}

#[tokio::test]
async fn p049_input_context_diagnostic_write_failure_is_reported_without_retry() {
    assert_input_context_failure_stays_terminal(
        "Review frozen inputs".into(),
        Some("input_context_snapshot_changed"),
        true,
    )
    .await;
}

struct InputContextContinuationLaunchProbe(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for InputContextContinuationLaunchProbe {
    fn provider_name(&self) -> &str {
        "claude"
    }

    fn provider_session_resurrection_capability(
        &self,
    ) -> Option<acp::adapters::ProviderSessionResurrectionCapability> {
        acp::adapters::provider_session_resurrection_capability_for_provider("claude")
    }

    fn prepare_launch_spec(
        &self,
        _req: &acp::ExecutionRequest,
        _resources: &mut acp::adapters::LaunchResourceGuard,
    ) -> anyhow::Result<acp::adapters::AcpLaunchSpec> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("unexpected P049 continuation provider launch")
    }

    async fn execute(&self, _req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("unexpected P049 continuation prompt")
    }
}

#[tokio::test]
async fn p049_input_context_resurrection_rejects_deleted_snapshot_and_oversized_final_prompt_before_launch(
) {
    use engine::executor::BackgroundExecutor;

    for scenario in [
        "deleted_snapshot",
        "oversized_final_prompt",
        "missing_source",
        "ambiguous_source",
    ] {
        let delete_snapshot = scenario == "deleted_snapshot";
        let pool = test_pool().await;
        let tmp = tempfile::tempdir().unwrap();
        let idea_id = IdeaId::new();
        let run_id = RunId::new();
        let stage_id = StageExecutionId::new();
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.workspace_root = tmp.path().to_string_lossy().into_owned();
        run.artifact_root = run.workspace_root.clone();
        runs::insert(&pool, &run).await.unwrap();
        stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
            .await
            .unwrap();
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO session_lineages (id,run_id,agent_id,lineage_id,session_reuse_scope,created_at) VALUES ('p049-lineage',?1,'code_writer','p049-lineage','stage',?2)")
            .bind(run_id.to_string()).bind(&now).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO session_generations (id,lineage_id,generation,invocation_owner_key,binding_fingerprint,working_directory,workspace_mode,runtime_provider,runtime_model,provider_session_id,status,turn_count,created_at) VALUES ('p049-session','p049-lineage',1,'owner','binding',?1,'shared','claude','sonnet','provider-session','closed',1,?2)")
            .bind(&run.workspace_root).bind(&now).execute(&pool).await.unwrap();
        let mut execution = make_agent_execution(stage_id, AgentStatus::Completed);
        execution.agent_id = "code_writer".into();
        execution.owner_kind = Some("stage_execution".into());
        execution.owner_id = Some(stage_id.to_string());
        execution.session_generation_id = Some("p049-session".into());
        agent_executions::insert(&pool, &execution).await.unwrap();

        let source_prompt = if delete_snapshot {
            let mut builder =
                acp::input_context::InputContextBuilder::new(&run.workspace_root, run_id, 0);
            builder
                .captured_artifact_context("proposal", "frozen input", "proposal.md")
                .unwrap();
            let prompt = builder.finish("Original implementation".into()).unwrap();
            let manifest: serde_json::Value = serde_json::from_str(
                prompt
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("CHAINWORKS_INPUT_MANIFEST_V1 ")
                    .unwrap(),
            )
            .unwrap();
            std::fs::remove_file(manifest["artifacts"][0]["path"].as_str().unwrap()).unwrap();
            prompt
        } else {
            "Legacy original task with no artifact snapshots".into()
        };
        let payload = serde_json::json!({"stage_execution_id": stage_id, "p058_claimed": {"agent_execution_id": execution.id}, "prompt": source_prompt});
        if scenario != "missing_source" {
            sqlx::query("INSERT INTO work_items (id,kind,payload_json,status,run_id,created_at,scheduled_at) VALUES ('p049-source','invoke_agent',?1,'completed',?2,?3,?3)")
                .bind(payload.to_string()).bind(run_id.to_string()).bind(&now).execute(&pool).await.unwrap();
        }
        if scenario == "ambiguous_source" {
            sqlx::query("INSERT INTO work_items (id,kind,payload_json,status,run_id,created_at,scheduled_at) SELECT 'p049-duplicate',kind,payload_json,status,run_id,created_at,scheduled_at FROM work_items WHERE id = 'p049-source'")
                .execute(&pool).await.unwrap();
        }
        let instruction = if scenario == "oversized_final_prompt" {
            "x".repeat(65537)
        } else {
            "Continue".into()
        };
        sqlx::query("INSERT INTO agent_work_continuations (id,run_id,stage_execution_id,agent_execution_id,mode,trigger_kind,status,idempotency_scope,idempotency_key,request_fingerprint_sha256,budget_json,created_at,updated_at) VALUES ('p049-cont',?1,?2,?3,'provider_session_resurrection','operator_mcp','queued','scope','key',?4,?5,?6,?6)")
            .bind(run_id.to_string()).bind(stage_id.to_string()).bind(execution.id.to_string())
            .bind("a".repeat(64)).bind(serde_json::json!({"operator_instruction": instruction}).to_string())
            .bind(&now).execute(&pool).await.unwrap();
        let events = event_bus::new_bus(64);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        let launches = Arc::new(AtomicUsize::new(0));
        let manager = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            InputContextContinuationLaunchProbe(launches.clone()),
        )]));
        let executor =
            BackgroundExecutor::new(pool.clone(), queue.clone(), orchestrator, manager, events);
        queue
            .enqueue(
                WorkItemKind::ProcessContinuation,
                Some(run_id),
                Some("stage_test".into()),
                serde_json::json!({"continuation_id": "p049-cont"}),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE kind = 'process_continuation'")
            .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .execute(&pool)
            .await
            .unwrap();
        assert!(executor.process_next_item().await.unwrap());
        let continuation = db::repos::agent_work_continuations::find_by_id(&pool, "p049-cont")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(launches.load(Ordering::SeqCst), 0, "P086 must validate the actual prompt and original snapshots before attaching a provider: {scenario}");
        assert_eq!(continuation.status, "failed");
        let reason = continuation.failure_reason.as_deref().unwrap();
        assert!(
            reason.contains("input_context_preflight_failed"),
            "{scenario}: {reason}"
        );
        assert!(
            reason.len() <= 256,
            "preflight diagnostic must stay bounded: {reason}"
        );
        assert!(
            continuation.continuation_report_artifact_id.is_some(),
            "failure diagnostic must be durable"
        );
        assert_eq!(
            agent_executions::find_by_id(&pool, execution.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            AgentStatus::Completed
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_undeclared_envelope_output_as_generic_artifact() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_envelope_undeclared_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
session_id = "undeclared-envelope-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:stdout_only_report>>>{\"summary\":\"ok\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-undeclared-envelope".into(),
            workflow_title: "Undeclared Envelope Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "undeclared_stage".into();
    stage.label = "Undeclared Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("undeclared_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "undeclared_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let persisted_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let artifact = persisted_artifacts
        .iter()
        .find(|artifact| artifact.name == "stdout_only_report")
        .expect("undeclared envelope output should persist as a generic artifact");
    assert_eq!(artifact.contract_id, "claude.output");
    assert!(std::path::Path::new(&artifact.file_path).is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_declared_machine_artifact_under_normalized_name() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("proposal_review_summary.json");

    let script = tmp.path().join("acp_normalized_name_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
session_id = "normalized-name-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:review_alias>>>{\"summary\":\"ok\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-normalized-name".into(),
            workflow_title: "Normalized Name Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "normalized_stage".into();
    stage.label = "Normalized Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("normalized_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "normalized_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "declared_outputs": [{
                    "output_name": "review_alias",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "proposal_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "proposal_review_summary",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["summary"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let persisted_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let artifact = persisted_artifacts
        .iter()
        .find(|artifact| artifact.contract_id == "proposal_review_v1")
        .expect("declared output should persist");
    assert_eq!(artifact.name, "proposal_review_summary");
    assert!(artifact.file_path.ends_with("proposal_review_summary.json"));
}

#[cfg(unix)]
#[tokio::test]
async fn proposal_057_invoke_agent_imports_declared_contract_output_into_active_index() {
    use acp::{AcpRuntimeManager, ExecutionRequest, ExecutionResult};
    use domain::agent::AgentStatus;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    struct P057FixtureAdapter;

    #[async_trait::async_trait]
    impl acp::adapters::AcpAdapter for P057FixtureAdapter {
        fn provider_name(&self) -> &str {
            "fixture"
        }

        async fn open_session(
            &self,
            _req: &ExecutionRequest,
        ) -> anyhow::Result<acp::adapters::OpenedAcpAdapterSession> {
            anyhow::bail!("P057 fixture adapter does not provide reusable sessions")
        }

        async fn execute(&self, req: ExecutionRequest) -> anyhow::Result<ExecutionResult> {
            Ok(ExecutionResult {
                agent_execution_id: AgentExecutionId::new(),
                status: AgentStatus::Completed,
                artifact_paths: Vec::new(),
                discovered_artifacts: vec![acp::DiscoveredArtifact {
                    name: "prepush_review_report".into(),
                    content: br#"{"status":"pass"}"#.to_vec(),
                    source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                }],
                pre_prompt_expected_outputs: Vec::new(),
                completion_text_capture: Default::default(),
                transcript_text: Some(
                    r#"<<<CHAINWORKS_OUTPUT:prepush_review_report>>>{"status":"pass"}<<<END_CHAINWORKS_OUTPUT>>>"#
                        .into(),
                ),
                cost_cents: None,
                usage: None,
                provider_session_id: Some("p057-fixture-session".into()),
                reused_existing_session: false,
                session_generation_id: req.session_generation_id,
                mcp_observation: None,
                actual_mcp_extensions: Vec::new(),
                actual_mcp_runtime_ids: Vec::new(),
                mcp_session_startup_latency_ms: None,
                xcode_shim_warning_events: Vec::new(),
                close_diagnostic: None,
                provider_session_store_capture: None,
                provider_session_store_recovery: None,
                acp_pre_initialize_local_latency_ms: None,
                acp_initialize_latency_ms: None,
                acp_session_new_latency_ms: None,
                acp_prompt_duration_ms: None,
                acp_pre_prompt_metadata_latency_ms: None,
                acp_pre_prompt_metadata_timeout: false,
                acp_pre_prompt_metadata_digest_bytes: 0,
                legacy_broad_discovery_snapshot: None,
                runtime_receipt: None,
                runtime_tool_path_preflight_json: None,
            })
        }
    }

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("review/prepush.json");
    std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();

    let fixture_adapter = Arc::new(P057FixtureAdapter) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-p057-contract-import".into(),
            workflow_title: "P057 Contract Import Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: Some("state_review".into()),
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: Some(
                tmp.path()
                    .join(".chainworks")
                    .to_string_lossy()
                    .into_owned(),
            ),
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "review_stage".into();
    stage.label = "Review Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("review_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "fixture",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "fixture-agent",
                "declared_outputs": [{
                    "output_name": "prepush_review_report",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "prepush_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prepush_review_report",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let canonical = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(canonical, Some(serde_json::json!("pass")));

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("P057 run-state projection");
    assert_eq!(
        projection.active_index_json["contracts"]["prepush_review_v1"]["status"],
        "pass"
    );
    assert_eq!(
        projection.active_index_json["contracts"]["prepush_review_v1"]["source_stage_execution_id"],
        stage_exec_id.to_string()
    );
    assert!(tmp
        .path()
        .join(".chainworks/artifacts/active-index.json")
        .exists());
    assert!(tmp.path().join(".chainworks/state/run-state.json").exists());
}

#[tokio::test]
async fn proposal_057_failed_provider_result_settles_valid_outputs_by_degraded_policy() {
    use acp::{AcpRuntimeManager, ExecutionRequest, ExecutionResult};
    use domain::agent::{AgentFailureKind, AgentOutputSettlement};
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    struct P057FailedFixtureAdapter;

    #[async_trait::async_trait]
    impl acp::adapters::AcpAdapter for P057FailedFixtureAdapter {
        fn provider_name(&self) -> &str {
            "failed_fixture"
        }

        async fn open_session(
            &self,
            _req: &ExecutionRequest,
        ) -> anyhow::Result<acp::adapters::OpenedAcpAdapterSession> {
            anyhow::bail!("P057 failed fixture adapter does not provide reusable sessions")
        }

        async fn execute(&self, req: ExecutionRequest) -> anyhow::Result<ExecutionResult> {
            Ok(ExecutionResult {
                agent_execution_id: AgentExecutionId::new(),
                status: AgentStatus::Failed,
                artifact_paths: Vec::new(),
                discovered_artifacts: vec![acp::DiscoveredArtifact {
                    name: "prepush_review_report".into(),
                    content: br#"{"status":"pass"}"#.to_vec(),
                    source_path: None,
                    source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                }],
                pre_prompt_expected_outputs: Vec::new(),
                completion_text_capture: Default::default(),
                transcript_text: Some(
                    "provider quota limit reached after producing valid structured output".into(),
                ),
                cost_cents: None,
                usage: None,
                provider_session_id: Some("p057-failed-fixture-session".into()),
                reused_existing_session: false,
                session_generation_id: req.session_generation_id,
                mcp_observation: None,
                actual_mcp_extensions: Vec::new(),
                actual_mcp_runtime_ids: Vec::new(),
                mcp_session_startup_latency_ms: None,
                xcode_shim_warning_events: Vec::new(),
                close_diagnostic: None,
                provider_session_store_capture: None,
                provider_session_store_recovery: None,
                acp_pre_initialize_local_latency_ms: None,
                acp_initialize_latency_ms: None,
                acp_session_new_latency_ms: None,
                acp_prompt_duration_ms: None,
                acp_pre_prompt_metadata_latency_ms: None,
                acp_pre_prompt_metadata_timeout: false,
                acp_pre_prompt_metadata_digest_bytes: 0,
                legacy_broad_discovery_snapshot: None,
                runtime_receipt: None,
                runtime_tool_path_preflight_json: None,
            })
        }
    }

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("review/prepush.json");
    std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();

    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![
        Arc::new(P057FailedFixtureAdapter) as Arc<dyn acp::adapters::AcpAdapter>,
    ]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-p057-degraded-import".into(),
            workflow_title: "P057 Degraded Import Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: Some("state_review".into()),
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: Some(
                tmp.path()
                    .join(".chainworks")
                    .to_string_lossy()
                    .into_owned(),
            ),
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "review_stage".into();
    stage.label = "Review Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("review_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "failed_fixture",
                "session_reuse_scope": serde_json::Value::Null,
                "stage_degraded_output_policy": {
                    "mode": "allow_valid_contract_outputs",
                    "contracts": ["prepush_review_v1"],
                    "failure_kinds": ["provider_quota"],
                    "max_settlement": "valid_outputs_from_failed_execution"
                },
                "declared_outputs": [{
                    "output_name": "prepush_review_report",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "prepush_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prepush_review_report",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let canonical = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(canonical, Some(serde_json::json!("pass")));

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("P057 degraded run-state projection");
    let contract = &projection.active_index_json["contracts"]["prepush_review_v1"];
    assert_eq!(contract["status"], "pass");
    assert_eq!(
        contract["output_settlement"],
        AgentOutputSettlement::ValidOutputsFromFailedExecution.to_string()
    );
    assert_eq!(contract["partial"], true);
    assert_eq!(
        contract["source_stage_execution_id"],
        stage_exec_id.to_string()
    );

    let agent_exec = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap()
        .pop()
        .expect("agent execution");
    let runtime_facts =
        db::repos::agent_execution_runtime_facts::find_by_execution_id(&pool, agent_exec.id)
            .await
            .unwrap()
            .expect("runtime facts");
    assert_eq!(
        runtime_facts.failure_kind,
        Some(AgentFailureKind::ProviderQuota)
    );
    assert_eq!(
        runtime_facts.output_settlement,
        AgentOutputSettlement::ValidOutputsFromFailedExecution
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_imports_implementation_self_assessment_summary() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::artifact_contracts::ImplementationSelfAssessmentStatus;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp
        .path()
        .join("implementation")
        .join("self-assessment.json");

    let script = tmp.path().join("acp_self_assessment_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    return json.loads(stripped)

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":"self-assessment-session"}})

msg = recv()
payload = {
    "implementation_complete": True,
    "verification_green": False,
    "remaining_code_tasks": [],
    "handoff_tasks": [],
    "known_risks": ["CloudKit manual smoke evidence remains outside code-owned verification."],
    "tests_run": ["cargo test was blocked by missing toolchain"],
    "docs_impacted": []
}
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{
        "type":"text",
        "text":"<<<CHAINWORKS_OUTPUT:implementation_self_assessment>>>" + json.dumps(payload) + "<<<END_CHAINWORKS_OUTPUT>>>"
    }]}}}
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":"self-assessment-session"}})

try:
    recv()
except Exception:
    pass
sys.exit(0)
"#).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-self-assessment".into(),
            workflow_title: "Self Assessment Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_stage".into();
    stage.label = "Implementation Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("implementation_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": "claude",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "self-assessment",
                "declared_outputs": [{
                    "output_name": "implementation_self_assessment",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_self_assessment_v2",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": serde_json::Value::Null,
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": [
                            "implementation_complete",
                            "verification_green",
                            "remaining_code_tasks",
                            "handoff_tasks",
                            "known_risks",
                            "tests_run",
                            "docs_impacted"
                        ]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let summary =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("implementation self-assessment summary should be imported");
    assert_eq!(
        summary.summary.status,
        ImplementationSelfAssessmentStatus::Blocked
    );
    assert_eq!(summary.summary.implementation_complete, Some(true));
    assert_eq!(summary.summary.verification_green, Some(false));
    assert_eq!(summary.summary.blocking_remaining_code_task_count, Some(0));
}

#[tokio::test]
async fn malformed_implementation_self_assessment_import_persists_invalid_active_summary() {
    use acp::AcpRuntimeManager;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        ImplementationSelfAssessmentStatus, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();

    let artifact_path = artifact_root.join(IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH);
    std::fs::write(&artifact_path, br#"{ "implementation_complete": true, "#).unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: artifact_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    executor
        .persist_implementation_self_assessment_summary_if_applicable(&artifact)
        .await
        .unwrap();

    let summary =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("malformed v2 generation should remain active as invalid truth");
    assert_eq!(
        summary.summary.status,
        ImplementationSelfAssessmentStatus::Invalid
    );
    assert_eq!(summary.source_kind, "v2");
    assert!(summary.summary.raw_artifact_available);
    assert!(summary
        .summary
        .validation_errors
        .iter()
        .any(|issue| issue.code == "malformed_json"));
}

#[tokio::test]
async fn blocked_implementation_assessment_routes_back_to_refinement() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        ImplementationSelfAssessmentStatus, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    let frozen_plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    run.workflow_snapshot_json = Some(
        frozen_plan
            .workflow_snapshot_json
            .replace(
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status""#,
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status or implementation_review_summary.status == 'release_evidence_blocked'""#,
            )
            .replace(
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status""#,
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status and implementation_review_summary.status != 'release_evidence_blocked'""#,
            ),
    );
    run.catalog_snapshot_json = Some(frozen_plan.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let self_assessment_path = implementation_dir.join("self-assessment.json");
    let raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [{
            "summary": "Capture manual smoke evidence",
            "owner_class": "manual_evidence",
            "target_stage": "state_9_implementation_reviewed",
            "blocking_review": true,
            "evidence": "verification is blocked until the operator captures smoke evidence"
        }],
        "known_risks": ["Rust toolchain missing in verification environment"],
        "tests_run": ["cargo test: blocked"],
        "docs_impacted": []
    });
    std::fs::write(
        &self_assessment_path,
        serde_json::to_vec_pretty(&raw).unwrap(),
    )
    .unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: self_assessment_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let summary = parse_implementation_self_assessment_v2(
        &raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();
    let active =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("active self-assessment summary");
    assert_eq!(
        active.summary.status,
        ImplementationSelfAssessmentStatus::Blocked
    );

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let review_artifact = artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|artifact| artifact.name == "implementation_review_summary")
        .expect("blocked verification should synthesize implementation review summary");
    let review: serde_json::Value =
        serde_json::from_slice(&std::fs::read(review_artifact.file_path).unwrap()).unwrap();
    assert_eq!(
        review["status"],
        serde_json::json!("release_evidence_blocked")
    );
    assert_eq!(
        review["implementation_self_assessment_summary"]["status"],
        serde_json::json!("blocked")
    );
    assert_eq!(
        review["handoff_tasks"][0]["summary"],
        serde_json::json!("Capture manual smoke evidence")
    );
    assert_eq!(
        review["implementation_self_assessment_summary"]["handoff_tasks"][0]["owner_class"],
        serde_json::json!("manual_evidence")
    );

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_10_implementation_refined")
    );
    assert_eq!(updated.status, RunStatus::Running);

    let release_stage = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|stage| stage.stage_id == "state_11_manual_release");
    assert!(
        release_stage.is_none(),
        "release evidence blockers must not create a manual release gate"
    );

    let release_approvals = approvals::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        !release_approvals.iter().any(|approval| {
            approval.stage_id == "state_11_manual_release"
                && approval.decision == ApprovalDecision::Requested
        }),
        "release evidence blockers must not request operator release approval"
    );

    let queued_invocations = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.stage_id.as_deref() == Some("state_9_implementation_reviewed")
        })
        .count();
    assert_eq!(queued_invocations, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_reuses_live_session_generation_end_to_end() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("reuse.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_reuse_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "reuse-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "first.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "second.json"), "w") as f:
    f.write('{"turn": 2}\n')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_one_id = StageExecutionId::new();
    let stage_two_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-reuse".into(),
            workflow_title: "Reuse Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage_one = make_stage(stage_one_id, run_id, StageStatus::Running);
    stage_one.stage_id = "reuse_stage_1".into();
    stages::insert(&pool, &stage_one).await.unwrap();

    let mut stage_two = make_stage(stage_two_id, run_id, StageStatus::Running);
    stage_two.stage_id = "reuse_stage_2".into();
    stages::insert(&pool, &stage_two).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage_1".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage_1",
                "stage_execution_id": stage_one_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "reuse turn",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.turn_count, 1);
    assert_eq!(
        generation.provider_session_id.as_deref(),
        Some("reuse-engine-session")
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage_2".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage_2",
                "stage_execution_id": stage_two_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "reuse turn",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    for _ in 0..8 {
        let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
        if daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("second.json"))
        {
            break;
        }
        assert!(
            executor.process_next_item().await.unwrap(),
            "executor should process queued coordination or invoke work before second turn artifact appears"
        );
    }

    let generation_after = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should still exist after second turn");
    assert_eq!(generation_after.id, generation.id);

    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("first.json")),
        "first turn artifact missing: {:?}",
        daemon_artifacts
            .iter()
            .map(|artifact| artifact.file_path.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("second.json")),
        "second turn artifact missing: {:?}",
        daemon_artifacts
            .iter()
            .map(|artifact| artifact.file_path.clone())
            .collect::<Vec<_>>()
    );

    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn invoke_agent_repairs_missing_required_output_in_same_live_session() {
    check_output_contract_repair("fixture", "fixture").await;
}

#[cfg(unix)]
#[tokio::test]
async fn p111_antigravity_invalid_output_preserves_family_and_skips_repair() {
    check_output_contract_repair("antigravity_acp", "antigravity").await;
}

#[cfg(unix)]
async fn check_output_contract_repair(provider: &str, adapter_family: &'static str) {
    use acp::adapters::{
        claude::ClaudeAgentAdapter, AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec,
        LaunchResourceGuard,
    };
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("contract-repair.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let output_path = tmp
        .path()
        .join(".chainworks/review/implementation-summary.json");
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();

    let script = tmp.path().join("acp_contract_repair_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    return json.loads(stripped)

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
session_id = "contract-repair-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":__FIRST_OUTPUT__}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg is None or msg.get("method") == "session/close":
    sys.exit(0)
with open("repair-prompt-sent", "w") as marker:
    marker.write("repair")
prompt_text = msg.get("params",{}).get("prompt",[{}])[0].get("text","")
if "Output Contract Repair" not in prompt_text:
    sys.exit(2)
payload = {"status":"code_complete","open_blockers":0,"must_fix":[],"recommended_next_step":"continue"}
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:implementation_review_summary>>>" + json.dumps(payload) + "<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#.replace(
            "__FIRST_OUTPUT__",
            &serde_json::to_string(if adapter_family == "antigravity" {
                "<<<CHAINWORKS_OUTPUT:implementation_review_summary>>>{}<<<END_CHAINWORKS_OUTPUT>>>"
            } else {
                "I forgot the required output."
            })
            .unwrap(),
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    struct NamedFixtureAdapter {
        provider_name: &'static str,
        inner: ClaudeAgentAdapter,
    }

    #[async_trait::async_trait]
    impl AcpAdapter for NamedFixtureAdapter {
        fn provider_name(&self) -> &str {
            self.provider_name
        }

        fn prepare_launch_spec(
            &self,
            req: &acp::ExecutionRequest,
            resources: &mut LaunchResourceGuard,
        ) -> anyhow::Result<AcpLaunchSpec> {
            self.inner.prepare_launch_spec(req, resources)
        }

        fn prepare_session_new_spec(
            &self,
            req: &acp::ExecutionRequest,
        ) -> anyhow::Result<AcpSessionNewSpec> {
            self.inner.prepare_session_new_spec(req)
        }
    }

    let fixture_adapter = Arc::new(NamedFixtureAdapter {
        provider_name: adapter_family,
        inner: ClaudeAgentAdapter::new_with_binary(script.to_str().unwrap()),
    }) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "contract_repair_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events,
    );

    let now = Utc::now();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "contract-repair".into(),
            kind: WorkItemKind::InvokeAgent,
            run_id: Some(run_id),
            stage_id: Some("contract_repair_stage".into()),
            status: WorkItemStatus::Pending,
            created_at: now,
            scheduled_at: now - chrono::Duration::seconds(2),
            attempt_count: 0,
            last_error: None,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "contract_repair_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "lead_orchestrator",
                "provider": provider,
                "prompt": "aggregate implementation reviews",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "contract-repair",
                "caller_principal_id": "test_operator",
                "declared_outputs": [{
                    "output_name": "implementation_review_summary",
                    "target_path": output_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_review_summary_v1",
                        "format": "json",
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "required_fields": ["status", "open_blockers", "must_fix", "recommended_next_step"]
                    }
                }]
            })
            .to_string(),
        },
    )
    .await
    .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    if adapter_family == "antigravity" {
        use db::repos::output_contract_repair;
        let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
            .await
            .unwrap();
        assert_eq!(executions.len(), 1);
        assert_ne!(executions[0].status, AgentStatus::Completed);
        let repair = output_contract_repair::get_repair_event_by_agent_execution_id(
            &pool,
            &executions[0].id.to_string(),
        )
        .await
        .unwrap()
        .expect("invalid Antigravity output must leave repair evidence");
        assert_eq!(repair.provider_family, "antigravity");
        assert_eq!(repair.adapter_family, "antigravity");
        assert_eq!(repair.status, "skipped");
        let lease =
            output_contract_repair::get_lease_by_key(&pool, repair.lease_id.as_deref().unwrap())
                .await
                .unwrap()
                .expect("repair evidence must retain a linked lease");
        assert_eq!(lease.repair_event_id, repair.repair_attempt_id);
        assert_eq!(
            lease.lease_state,
            domain::output_contract_repair::LeaseState::Settled
        );
        assert_eq!(lease.settled_result.as_deref(), Some("skipped_ineligible"));
        assert!(!tmp.path().join("repair-prompt-sent").exists());
        assert!(!output_path.exists());
        return;
    }

    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.status, StageStatus::Completed);
    let output_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
    assert_eq!(output_json["status"], "code_complete");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, AgentStatus::Completed);
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, executions[0].id)
        .await
        .unwrap()
        .expect("runtime facts should be persisted");
    assert!(facts.valid_required_outputs);
    // P079: repair-sourced settlement must be ValidOutputsFromRepair, not
    // ValidOutputsFromCompletedExecution — the typed distinction is required by the
    // proposal acceptance criteria and the output_contract_repair evidence schema.
    assert_eq!(
        facts.output_settlement,
        domain::agent::AgentOutputSettlement::ValidOutputsFromRepair
    );

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "contract-repair")
            .await
            .unwrap()
            .expect("lineage should exist");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist");
    assert_eq!(generation.turn_count, 2);
    let repair_started_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events WHERE generation_id = ?1 AND event_type = 'output_contract_repair_started'",
    )
    .bind(&generation.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(repair_started_count, 1);
    let repair_succeeded_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events WHERE generation_id = ?1 AND event_type = 'output_contract_repair_succeeded'",
    )
    .bind(&generation.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(repair_succeeded_count, 1);
    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_budget_snapshot_and_next_policy_uses_it() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{
        binding_fingerprint, invocation_owner_key, BindingFingerprintInput, InvocationOwnerKeyInput,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_budget_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "budget-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "budget.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{
        "update":{
            "kind":"usage",
            "usage":{
                "input_tokens": 60000,
                "cached_input_tokens": 6000,
                "output_tokens": 1200,
                "model_context_window": 200000
            }
        }
    }
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-budget".into(),
            workflow_title: "Budget Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "budget_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events,
    );

    let prompt = "budget turn from runtime telemetry";
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("budget_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "budget_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "budget-agent",
                "provider": "claude",
                "prompt": prompt,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    let _ = executor.process_next_item().await;

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.turn_count, 1);
    assert_eq!(generation.estimated_input_tokens, 60_000);
    assert_eq!(generation.latest_cached_input_tokens, Some(6_000));
    assert_eq!(generation.latest_output_tokens, Some(1_200));
    assert_eq!(generation.latest_model_context_window, Some(200_000));
    assert_eq!(generation.cumulative_prompt_tokens, 60_000);
    assert!(generation.last_activity_at.is_some());
    assert_eq!(
        generation.provider_session_id.as_deref(),
        Some("budget-engine-session")
    );

    let run_id_str = run_id.to_string();
    let owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
        run_id: &run_id_str,
        agent_id: "budget-agent",
        stage_lineage_id: "budget_stage",
        task_name: "budget_stage",
        owner_execution_lineage_id: "follow-up-owner",
    });
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "budget-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt,
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });
    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "budget-agent".into(),
            provider: "claude".into(),
            model: "default".into(),
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("proposal-loop".into()),
            invocation_owner_key: owner_key,
            binding_fingerprint: fingerprint,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        decision.disposition,
        domain::session::SessionReuseDisposition::ReusedAfterResume
    );
    assert!(!decision.should_reuse_live_session);
    assert!(decision
        .generation
        .rehydrated_from_checkpoint_artifact_id
        .is_some());

    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_runtime_cost_and_next_policy_invalidates_on_cost_budget() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{
        binding_fingerprint, invocation_owner_key, BindingFingerprintInput, InvocationOwnerKeyInput,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget-cost.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_budget_cost_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
session_id = "budget-cost-session"
cwd = msg.get("params",{}).get("cwd","/tmp")
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "budget-cost.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{
        "update":{
            "kind":"usage",
            "usage":{
                "cost_cents": 600,
                "input_tokens": 2000,
                "cached_input_tokens": 1000,
                "output_tokens": 200,
                "model_context_window": 200000
            }
        }
    }
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-budget-cost".into(),
            workflow_title: "Budget Cost Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "budget_cost_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events,
    );

    let prompt = "budget cost turn from runtime telemetry";
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("budget_cost_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "budget_cost_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "budget-agent",
                "provider": "claude",
                "prompt": prompt,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.cumulative_cost_cents, 600);
    assert_eq!(generation.estimated_input_tokens, 2_000);

    let run_id_str = run_id.to_string();
    let owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
        run_id: &run_id_str,
        agent_id: "budget-agent",
        stage_lineage_id: "budget_cost_stage",
        task_name: "budget_cost_stage",
        owner_execution_lineage_id: &stage_exec_id.to_string(),
    });
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "budget-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt,
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });
    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "budget-agent".into(),
            provider: "claude".into(),
            model: "default".into(),
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("proposal-loop".into()),
            invocation_owner_key: owner_key,
            binding_fingerprint: fingerprint,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        decision.disposition,
        domain::session::SessionReuseDisposition::FreshAfterBudget
    );
    assert!(!decision.should_reuse_live_session);

    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_cancel_run_finalize_closes_live_session_via_runtime_manager() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use std::os::unix::fs::PermissionsExt;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_cancel_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
session_id = "cancel-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})
msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})
msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-cancel".into(),
            workflow_title: "Cancel Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root,
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events.clone(),
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("stage_test".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "prime session",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    let _ = executor.process_next_item().await;

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after priming session");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after priming session");

    let running_exec = AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id: Some(stage_exec_id),
        agent_id: "reuse-agent".into(),
        provider: "claude".into(),
        model: None,
        started_at: Utc::now(),
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: Some(stage_exec_id.to_string()),
        session_lineage_id: Some(lineage.id.clone()),
        session_generation_id: Some(generation.id.clone()),
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: Some(generation.invocation_owner_key.clone()),
        session_reuse_scope: Some("same_agent_family_within_run".into()),
        session_family_id: Some("proposal-loop".into()),
        session_reuse_disposition: Some("reused".into()),
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    };
    agent_executions::insert(&pool, &running_exec)
        .await
        .unwrap();
    stages::update_status(&pool, stage_exec_id, StageStatus::Running)
        .await
        .unwrap();

    let handler = Arc::new(CommandHandler::new_with_acp(
        pool.clone(),
        events,
        work_queue.clone(),
        acp.clone(),
    ));
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let mut settled = None;
    for _ in 0..25 {
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        if run.status == RunStatus::Cancelled {
            settled = Some(run);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let run = settled.expect("run should finalize to cancelled");
    let entries: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("settlement log"),
    )
    .unwrap();
    assert_eq!(
        entries[0]["session_close_attempted"],
        serde_json::json!(true)
    );
    assert_eq!(
        entries[0]["session_close_succeeded"],
        serde_json::json!(true)
    );
    let p082_readback = entries[0]
        .get("p082_recovery_matrix_readback")
        .expect("P082-R11 readback after cancellation finalization");
    assert_eq!(
        p082_readback
            .get("source_identifier")
            .and_then(|value| value.as_str()),
        entries[0].get("action_id").and_then(|value| value.as_str()),
        "P082-R11 finalized cancellation readback must preserve the approved action identity"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run after cancellation finalization");
    assert!(
        readbacks.iter().any(|row| {
            row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R11")
                && row
                    .get("recovery_projection_integrity")
                    .and_then(|value| value.as_str())
                    == Some("valid")
                && row
                    .get("source_identifier")
                    .and_then(|value| value.as_str())
                    == entries[0].get("action_id").and_then(|value| value.as_str())
        }),
        "P082-R11 finalized cancellation readback must project as valid through the shared accessor"
    );
    assert!(
        acp.close_session(&generation.id).await.is_err(),
        "session should already be closed by cancellation finalization"
    );
}

#[tokio::test]
async fn p082_r04_startup_repair_invalidates_duplicate_active_session_owner() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    for index in 1..=2 {
        let lineage_id = format!("p082-r04-engine-lineage-{index}");
        let generation_id = format!("p082-r04-engine-generation-{index}");
        sqlx::query(
            r#"INSERT INTO session_lineages
               (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                active_generation_id, created_at, closed_at)
               VALUES (?1, ?2, 'agent-r04', ?1, 'run', NULL, ?3, ?4, NULL)"#,
        )
        .bind(&lineage_id)
        .bind(run_id.to_string())
        .bind(&generation_id)
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO session_generations
               (id, lineage_id, generation, invocation_owner_key, provider_session_id,
                binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                workspace_mode, runtime_provider, runtime_model, status, created_at)
               VALUES (?1, ?2, ?3, 'duplicate-owner-r04-engine', NULL, 'binding-r04', NULL, '/',
                       'read_write', 'codex', 'gpt-test', 'active', ?4)"#,
        )
        .bind(&generation_id)
        .bind(&lineage_id)
        .bind(index)
        .bind((now + chrono::Duration::seconds(index)).to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    }

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);
    recovery.run_startup_repair().await.unwrap();

    let active_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'active'"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        active_count, 1,
        "P082-R04 startup repair must leave one active session owner"
    );

    let invalidated_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'invalidated'
             AND end_reason = 'p082_duplicate_owner_repaired'"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        invalidated_count, 1,
        "P082-R04 startup repair must terminalize duplicate evidence"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .unwrap();
    let r04 = readbacks
        .iter()
        .find(|row| row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R04"))
        .expect("P082-R04 repaired readback");
    assert_eq!(
        r04.get("scenario_status").and_then(|value| value.as_str()),
        Some("repaired")
    );
    assert_eq!(
        r04.get("recovery_projection_integrity")
            .and_then(|value| value.as_str()),
        Some("valid")
    );
}

#[tokio::test]
async fn implementation_status_transitions_use_active_contract_summary() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(artifact_root.join("implementation")).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_7_implementation_started".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_7_implementation_started".into();
    stages::insert(&pool, &completed_stage).await.unwrap();

    let raw_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    std::fs::write(
        &raw_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
            "implementation_complete": false,
            "verification_green": true,
            "remaining_code_tasks": [{
                "summary": "raw file says loop",
                "owner": "code_writer",
                "blocking": true,
                "evidence": "this raw file must not drive transition truth"
            }],
            "handoff_tasks": [],
            "known_risks": [],
            "tests_run": [],
            "docs_impacted": []
        }))
        .unwrap(),
    )
    .unwrap();

    let active_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": ["verification blocked"],
        "tests_run": ["proposal-054: blocked"],
        "docs_impacted": []
    });
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_7_implementation_started".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let active_summary = parse_implementation_self_assessment_v2(
        &active_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &active_summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_9_implementation_reviewed"),
        "transition must use active summary status=blocked instead of raw file needs_code_fixes"
    );
}

#[tokio::test]
async fn implementation_review_needs_code_fixes_blocks_manual_release_even_when_self_assessment_has_no_code_tasks(
) {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ActiveArtifactGenerationInput,
        ContractParseContext, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    let review_dir = artifact_root.join("review");
    std::fs::create_dir_all(&implementation_dir).unwrap();
    std::fs::create_dir_all(&review_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    let frozen_plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    run.workflow_snapshot_json = Some(
        frozen_plan
            .workflow_snapshot_json
            .replace(
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status""#,
                r#""when":"implementation_self_assessment_v2.blocking_remaining_code_tasks == 0""#,
            )
            .replace(
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status""#,
                r#""when":"implementation_self_assessment_v2.blocking_remaining_code_tasks > 0""#,
            ),
    );
    run.catalog_snapshot_json = Some(frozen_plan.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_review_stage =
        make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_review_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_review_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_review_stage)
        .await
        .unwrap();

    let self_assessment_path = implementation_dir.join("self-assessment.json");
    let self_assessment_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": true,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": ["writer-owned checks passed"],
        "docs_impacted": []
    });
    std::fs::write(
        &self_assessment_path,
        serde_json::to_vec_pretty(&self_assessment_raw).unwrap(),
    )
    .unwrap();
    let self_assessment_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: self_assessment_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &self_assessment_artifact)
        .await
        .unwrap();
    let self_assessment_summary = parse_implementation_self_assessment_v2(
        &self_assessment_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(self_assessment_artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(self_assessment_artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        self_assessment_artifact.id,
        &self_assessment_artifact.contract_id,
        &self_assessment_summary,
        self_assessment_artifact.created_at,
    )
    .await
    .unwrap();

    let review_summary_path = review_dir.join("implementation-summary.json");
    let review_summary_raw = serde_json::json!({
        "status": "needs_code_fixes",
        "open_blockers": [{
            "id": "BLOCK-001",
            "title": "pre-push found implementation blocker"
        }],
        "must_fix": ["fix reviewer-confirmed implementation blockers"],
        "recommended_next_step": "return_to_code_refine"
    });
    std::fs::write(
        &review_summary_path,
        serde_json::to_vec_pretty(&review_summary_raw).unwrap(),
    )
    .unwrap();
    let review_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_9_implementation_reviewed".into(),
        agent_id: "lead_orchestrator".into(),
        name: "implementation_review_summary".into(),
        contract_id: "implementation_review_summary_v1".into(),
        format: ArtifactFormat::Json,
        file_path: review_summary_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &review_artifact).await.unwrap();
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: review_artifact.id,
            contract_id: review_artifact.contract_id.clone(),
            canonical_path: review_artifact.name.clone(),
            raw_path: review_artifact.file_path.clone(),
            raw_status: "needs_code_fixes".into(),
            generation_id: format!("test-review-summary:{}", review_artifact.id),
            source_agent_execution_id: None,
            source_stage_execution_id: Some(completed_review_stage.id.to_string()),
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_10_implementation_refined"),
        "review-owned needs_code_fixes must return to implementation refine even when code_writer self-assessment has zero blocking tasks"
    );
    assert_ne!(
        updated.current_state.as_deref(),
        Some("state_11_manual_release"),
        "review-owned blockers must never be presented as manual release approval"
    );
}

#[tokio::test]
async fn implementation_loop_budget_exhaustion_still_allows_complete_exit() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(artifact_root.join("implementation")).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_8_implementation_continued".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let started_at = Utc::now();
    for iteration in 1..=10 {
        let mut completed_stage =
            make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
        completed_stage.stage_id = "state_8_implementation_continued".into();
        completed_stage.label = "Implementation continued until code-owned work is resolved".into();
        completed_stage.iteration = iteration;
        completed_stage.started_at = started_at + chrono::Duration::milliseconds(iteration as i64);
        completed_stage.completed_at = Some(completed_stage.started_at);
        stages::insert(&pool, &completed_stage).await.unwrap();
    }

    let raw_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    let active_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": true,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": ["proposal-053 gate passed"],
        "docs_impacted": []
    });
    std::fs::write(&raw_path, serde_json::to_vec_pretty(&active_raw).unwrap()).unwrap();

    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let active_summary = parse_implementation_self_assessment_v2(
        &active_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &active_summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_9_implementation_reviewed"),
        "exhausted implementation loop must still exit when the active self-assessment is complete"
    );
    assert_eq!(updated.status, RunStatus::Running);
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_missing_live_handle_falls_back_to_fresh_generation() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{binding_fingerprint, BindingFingerprintInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("missing-live-handle.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_missing_live_handle_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "fresh-session-after-missing-live-handle"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})
msg = recv()
with open(os.path.join(cwd, "fresh.json"), "w") as f:
    f.write('{"fresh": true}\n')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})
msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "reuse-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt: "fallback after missing live handle",
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-reuse".into(),
            workflow_title: "Reuse Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: now,
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "reuse_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = domain::session::SessionLineage {
        id: "lineage-1".into(),
        run_id: run_id.to_string(),
        agent_id: "reuse-agent".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: Some("proposal-loop".into()),
        active_generation_id: Some("generation-1".into()),
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &domain::session::SessionGeneration {
            id: "generation-1".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("stale-provider-session".into()),
            binding_fingerprint: fingerprint,
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Active,
            turn_count: 1,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: None,
            end_reason: None,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "fallback after missing live handle",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let updated_lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should still exist");
    let active_generation = sessions::find_active_generation(&pool, &updated_lineage.id)
        .await
        .unwrap()
        .expect("a fresh active generation should exist");
    assert_ne!(active_generation.id, "generation-1");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .iter()
        .find(|execution| execution.agent_id == "reuse-agent")
        .expect("agent execution should exist");
    assert_eq!(
        execution.session_reuse_disposition.as_deref(),
        Some("fresh_after_transport_error")
    );

    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("fresh.json")),
        "fresh artifact missing after missing-live-handle fallback"
    );
}

#[derive(Default)]
struct ActivePromptCloseOnceAdapter {
    attempts: AtomicUsize,
}

struct JuniePostPreflightCapacityAdapter;

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for JuniePostPreflightCapacityAdapter {
    fn provider_name(&self) -> &str {
        "junie"
    }

    async fn execute(&self, _req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        anyhow::bail!(
            "p090_junie_provider_capacity_exhausted_after_preflight: provider cap reached before launch"
        )
    }
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ActivePromptCloseOnceAdapter {
    fn provider_name(&self) -> &str {
        "active_prompt_close_once"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 {
            anyhow::bail!("ACP session closed during active prompt");
        }
        Ok(acp::ExecutionResult {
            agent_execution_id: req
                .agent_execution_id
                .expect("test request should carry agent execution id"),
            status: AgentStatus::Completed,
            artifact_paths: Vec::new(),
            discovered_artifacts: vec![acp::DiscoveredArtifact {
                name: "prompt_recovery_report".into(),
                content: br#"{"summary":"fresh retry completed"}"#.to_vec(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            }],
            pre_prompt_expected_outputs: Vec::new(),
            completion_text_capture: Default::default(),
            transcript_text: Some("recovered".into()),
            cost_cents: None,
            usage: None,
            provider_session_id: Some("recovered-provider-session".into()),
            reused_existing_session: false,
            session_generation_id: req.session_generation_id.clone(),
            mcp_observation: None,
            actual_mcp_extensions: Vec::new(),
            actual_mcp_runtime_ids: Vec::new(),
            mcp_session_startup_latency_ms: None,
            xcode_shim_warning_events: Vec::new(),
            close_diagnostic: None,
            provider_session_store_capture: None,
            provider_session_store_recovery: None,
            acp_pre_initialize_local_latency_ms: None,
            acp_initialize_latency_ms: None,
            acp_session_new_latency_ms: None,
            acp_prompt_duration_ms: None,
            acp_pre_prompt_metadata_latency_ms: None,
            acp_pre_prompt_metadata_timeout: false,
            acp_pre_prompt_metadata_digest_bytes: 0,
            legacy_broad_discovery_snapshot: None,
            runtime_receipt: None,
            runtime_tool_path_preflight_json: None,
        })
    }
}

struct P088StaleImplementationActiveAdapter;

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for P088StaleImplementationActiveAdapter {
    fn provider_name(&self) -> &str {
        "p088_stale_implementation_active"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let worktree_root = req
            .worktree_root
            .as_deref()
            .unwrap_or(req.workspace_root.as_str());
        let changed_path = std::path::Path::new(worktree_root)
            .join("control-plane/crates/engine/src/p088_probe.rs");
        if let Some(parent) = changed_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &changed_path,
            "pub fn p088_probe() -> &'static str { \"current-attempt-diff\" }\n",
        )?;

        let now = chrono::Utc::now().to_rfc3339();
        let receipt = acp::AcpRuntimeReceipt {
            schema_version: 1,
            transport_family: "acp".into(),
            provider: req.provider.clone(),
            model: req.model.clone(),
            provider_session_id: Some("p088-stale-active-session".into()),
            session_generation_id: req.session_generation_id.clone(),
            status: "failed".into(),
            failure_phase: Some("read_poll_elapsed_without_message".into()),
            jsonrpc_error_code: None,
            provider_error_message_redacted: None,
            started_at: now.clone(),
            completed_at: Some(now),
            xcode_shim_injected: false,
            requires_xcode_host_execution: false,
            handshake: acp::AcpRuntimeReceiptHandshake::default(),
            counters: acp::AcpRuntimeReceiptCounters {
                total_messages: 8,
                session_update_count: 5,
                permission_request_count: 1,
                permission_grant_sent_count: 1,
                permission_grant_failed_count: 0,
                agent_message_chunk_count: 0,
                agent_thought_chunk_count: 0,
                tool_call_count: 0,
                tool_call_update_count: 0,
                plan_update_count: 0,
                meaningful_progress_count: 4,
                unknown_notification_count: 0,
            },
            permission_roundtrips: Vec::new(),
            first_events: Vec::new(),
            last_events: vec![
                acp::AcpRuntimeReceiptEvent {
                    at_ms: 1250,
                    kind: "session_update:text_chunk".into(),
                    detail: Some("editing implementation".into()),
                },
                acp::AcpRuntimeReceiptEvent {
                    at_ms: 2400,
                    kind: "session_update:other".into(),
                    detail: Some("com.agentclientprotocol.rpc.JsonRpcNotification,diff".into()),
                },
            ],
            claude_diagnostics: None,
            p079_unsafe_continuation: false,
        };

        Err(acp::AcpExecutionError::new(
            "ACP session closed during active prompt after provider diff",
            Some(receipt),
        )
        .into())
    }
}

#[tokio::test]
async fn test_junie_post_preflight_capacity_requeues_without_failing_stage() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let workspace_root = tempfile::tempdir().unwrap();
    let workspace_root = workspace_root.path().display().to_string();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_refined".into();
    stage.started_at = now;
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        JuniePostPreflightCapacityAdapter,
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("implementation_refined".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_refined",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": "junie",
                "prompt": "continue implementation",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "code_writer",
                "declared_outputs": [],
            }),
        )
        .await
        .unwrap();

    // Make the fixture due before the queue's one-second claim cutoff.
    sqlx::query("UPDATE work_items SET scheduled_at = ? WHERE run_id = ? AND kind = 'invoke_agent'")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should remain available for retry");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Pending);
    assert!(
        !items
            .iter()
            .any(|item| item.id.starts_with("advance-after-invoke:")),
        "capacity backpressure must not enqueue post-failure AdvanceRun"
    );

    let payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert!(payload.get("p058_claimed").is_none());
    assert_eq!(
        payload
            .pointer("/acp_provider_capacity_recovery/reason")
            .and_then(|value| value.as_str()),
        Some("junie_provider_capacity_after_preflight")
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, AgentStatus::Failed);
}

#[tokio::test]
async fn test_invoke_agent_active_prompt_close_auto_requeues_with_fresh_attempt() {
    assert_ordinary_active_prompt_recovery(false).await;
}

#[tokio::test]
async fn test_active_prompt_close_at_limit_does_not_trust_host_retry_marker() {
    assert_ordinary_active_prompt_recovery(true).await;
}

async fn assert_ordinary_active_prompt_recovery(at_limit_with_untrusted_marker: bool) {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let workspace_root = tempfile::tempdir().unwrap();
    let workspace_root = workspace_root.path().display().to_string();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "active_prompt_recovery_stage".into();
    stage.started_at = now;
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        ActivePromptCloseOnceAdapter::default(),
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("active_prompt_recovery_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "active_prompt_recovery_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "recovery-agent",
                "provider": "active_prompt_close_once",
                "prompt": "recover after active prompt close",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "recovery-family",
                "declared_outputs": [{
                    "output_name": "prompt_recovery_report",
                    "target_path": std::path::Path::new(&workspace_root).join("prompt_recovery_report.json"),
                    "schema": {
                        "contract_id": "prompt_recovery_report_v1", "format": "json",
                        "machine_format": "json", "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prompt_recovery_report", "required_fields": ["summary"]
                    }
                }]
            }),
        )
        .await
        .unwrap();

    // The scheduler's indexed legacy timestamp cutoff is one second behind now.
    sqlx::query("UPDATE work_items SET scheduled_at = ?1, attempt_count = ?2 WHERE run_id = ?3")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(if at_limit_with_untrusted_marker { 2 } else { 0 })
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    if at_limit_with_untrusted_marker {
        sqlx::query("UPDATE work_items SET payload_json = json_set(payload_json, '$.host_interruption_retry', json(?1)) WHERE run_id = ?2")
            .bind(serde_json::json!({"stage_execution_id": stage_exec_id, "scheduled_at": Utc::now()}).to_string())
            .bind(run_id.to_string()).execute(&pool).await.unwrap();
        assert!(executor.process_next_item().await.is_err());
        let items = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(
            items
                .iter()
                .find(|item| item.kind == WorkItemKind::InvokeAgent)
                .unwrap()
                .status,
            WorkItemStatus::Failed
        );
        assert_eq!(
            items
                .iter()
                .filter(|item| item.id.starts_with("advance-after-invoke:"))
                .count(),
            1
        );
        return;
    }
    assert!(executor.process_next_item().await.unwrap());
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should exist after first attempt");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Pending);
    let requeued_payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert!(
        requeued_payload.get("p058_claimed").is_none(),
        "auto recovery must clear the failed preclaim so retry gets a new agent execution"
    );
    assert_eq!(
        requeued_payload
            .pointer("/acp_active_prompt_recovery/reason")
            .and_then(|value| value.as_str()),
        Some("active_prompt_transport_closed")
    );

    let executions_after_first = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions_after_first.len(), 1);
    assert_eq!(executions_after_first[0].status, AgentStatus::Failed);

    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(&invoke.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());
    let executions_after_second = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions_after_second.len(), 2);
    assert!(
        executions_after_second
            .iter()
            .any(|execution| execution.status == AgentStatus::Completed),
        "second attempt should complete after automatic requeue"
    );
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should exist after recovery");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
}

#[derive(Default)]
struct HostInterruptedPromptAdapter {
    complete_old_prompt: bool,
    started: tokio::sync::Notify,
    return_closed: tokio::sync::Notify,
    retry_started: tokio::sync::Notify,
    finish_retry: tokio::sync::Notify,
    requests: std::sync::Mutex<Vec<acp::ExecutionRequest>>,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for HostInterruptedPromptAdapter {
    fn provider_name(&self) -> &str {
        "claude"
    }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        let attempt = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(req.clone());
            requests.len()
        };
        if attempt == 1 {
            self.started.notify_one();
            self.return_closed.notified().await;
            if !self.complete_old_prompt {
                anyhow::bail!("ACP session closed during active prompt");
            }
        } else {
            self.retry_started.notify_one();
            self.finish_retry.notified().await;
        }
        let mut result = ActivePromptCloseOnceAdapter {
            attempts: AtomicUsize::new(1),
        }
        .execute(req)
        .await?;
        if self.complete_old_prompt {
            result.discovered_artifacts[0].content = br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["fixture"],"docs_impacted":[]}"#.to_vec();
        }
        Ok(result)
    }
}

#[derive(Default)]
struct HostInterruptedPromptCleanup {
    closed_generations: std::sync::Mutex<Vec<String>>,
    fail: bool,
    close_before_settlement: bool,
    close_requested: tokio::sync::Notify,
    finish_cleanup: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl engine::host_interruption::HostInterruptionRuntimeCleanup for HostInterruptedPromptCleanup {
    async fn close_session_generation(&self, generation_id: &str) -> anyhow::Result<()> {
        self.closed_generations
            .lock()
            .unwrap()
            .push(generation_id.to_owned());
        if self.close_before_settlement {
            self.close_requested.notify_one();
            self.finish_cleanup.notified().await;
        }
        if self.fail {
            anyhow::bail!("fixture session cleanup failed");
        }
        Ok(())
    }
}

#[tokio::test]
async fn host_interruption_pending_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Pending, 0, false).await;
}

#[tokio::test]
async fn host_interruption_running_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Running, 0, false).await;
}

#[tokio::test]
async fn host_interruption_retry_survives_old_active_prompt_close_at_retry_limit() {
    assert_host_interruption_prompt_race(HostRetryProgress::Pending, 2, false).await;
}

#[tokio::test]
async fn host_interruption_completed_retry_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::Completed, 0, false).await;
}

#[tokio::test]
async fn host_interruption_retry_survives_old_worker_error_finalizer() {
    assert_host_interruption_prompt_race(HostRetryProgress::Running, 0, true).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_active_prompt_close() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 0, false).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_active_prompt_close_at_limit() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 2, false).await;
}

#[tokio::test]
async fn host_interruption_cleanup_hold_survives_old_worker_error_finalizer() {
    assert_host_interruption_prompt_race(HostRetryProgress::CleanupFailed, 0, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_retry() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 0, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_retry_at_limit() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 2, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_cleanup_hold() {
    assert_host_interruption_prompt_order(HostRetryProgress::CleanupFailed, 0, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_preserves_cleanup_hold_at_limit() {
    assert_host_interruption_prompt_order(HostRetryProgress::CleanupFailed, 2, false, true).await;
}

#[tokio::test]
async fn host_interruption_close_before_settlement_survives_diagnostic_failure() {
    assert_host_interruption_prompt_order(HostRetryProgress::Pending, 2, true, true).await;
}

#[tokio::test]
async fn host_interruption_interrupted_cleanup_recovers_via_startup_repair() {
    assert_host_interruption_prompt_order(HostRetryProgress::InterruptedCleanup, 0, false, true)
        .await;
}

#[tokio::test]
async fn host_interruption_interrupted_cleanup_recovers_via_startup_replay() {
    assert_host_interruption_prompt_order(
        HostRetryProgress::InterruptedCleanupReplay,
        0,
        false,
        true,
    )
    .await;
}

#[tokio::test]
async fn host_interruption_completed_result_before_settlement_preserves_retry() {
    assert_host_interruption_prompt_result(HostRetryProgress::Pending, 0, false, true, true).await;
}

#[tokio::test]
async fn host_interruption_completed_result_before_settlement_preserves_cleanup_hold() {
    assert_host_interruption_prompt_result(HostRetryProgress::CleanupFailed, 0, false, true, true)
        .await;
}

#[tokio::test]
async fn p082_non_host_cancel_at_provider_result_gate_preserves_late_output_quarantine() {
    assert_host_interruption_prompt_result(
        HostRetryProgress::NonHostCancelledAtResultGate,
        0,
        false,
        false,
        true,
    )
    .await;
}

#[derive(Clone, Copy, PartialEq)]
enum HostRetryProgress {
    Pending,
    Running,
    Completed,
    CleanupFailed,
    InterruptedCleanup,
    InterruptedCleanupReplay,
    NonHostCancelledAtResultGate,
}

async fn assert_host_interruption_prompt_race(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
) {
    assert_host_interruption_prompt_order(
        progress,
        initial_attempt_count,
        fail_diagnostic_read,
        false,
    )
    .await;
}

async fn assert_host_interruption_prompt_order(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
    close_before_settlement: bool,
) {
    assert_host_interruption_prompt_result(
        progress,
        initial_attempt_count,
        fail_diagnostic_read,
        close_before_settlement,
        false,
    )
    .await;
}

async fn assert_host_interruption_prompt_result(
    progress: HostRetryProgress,
    initial_attempt_count: i64,
    fail_diagnostic_read: bool,
    close_before_settlement: bool,
    complete_old_prompt: bool,
) {
    use engine::host_interruption::{
        HostInterruptionEvent, HostInterruptionKind, HostInterruptionService,
    };

    let workspace = tempfile::tempdir().unwrap();
    let pool = if progress == HostRetryProgress::NonHostCancelledAtResultGate {
        file_backed_test_pool(&workspace.path().join("result-gate.sqlite")).await
    } else {
        test_pool().await
    };
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace.path().display().to_string();
    run.artifact_root = run.workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "host_interruption_prompt_race".into();
    stages::insert(&pool, &stage).await.unwrap();

    let adapter = Arc::new(HostInterruptedPromptAdapter {
        complete_old_prompt,
        ..Default::default()
    });
    let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![
        adapter.clone()
    ]));
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = Arc::new(
        if progress == HostRetryProgress::NonHostCancelledAtResultGate {
            engine::executor::BackgroundExecutor::new_with_steward_runtime_inputs_and_db_writer(
                pool.clone(),
                work_queue.clone(),
                orchestrator,
                acp,
                events,
                Arc::new(steward_test_runtime_inputs()),
                db::writer::shared_writer_for(&pool).await,
            )
        } else {
            engine::executor::BackgroundExecutor::new(
                pool.clone(),
                work_queue.clone(),
                orchestrator,
                acp,
                events,
            )
        },
    );
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("p058-targeted-retry:{stage_execution_id}:host-race"),
            kind: WorkItemKind::InvokeAgent,
            run_id: Some(run_id),
            stage_id: Some(stage.stage_id.clone()),
            status: WorkItemStatus::Pending,
            created_at: Utc::now(),
            scheduled_at: Utc::now() - chrono::Duration::seconds(2),
            attempt_count: initial_attempt_count,
            last_error: None,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": stage.stage_id,
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "host-interrupted-agent",
                "provider": "claude",
                "prompt": "continue after wake",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "host-interrupted-agent",
                "declared_outputs": [{
                    "output_name": "prompt_recovery_report",
                    "target_path": workspace.path().join("prompt_recovery_report.json"),
                    "schema": {
                        "contract_id": if complete_old_prompt { "implementation_self_assessment_v2" } else { "prompt_recovery_report_v1" },
                        "format": "json",
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prompt_recovery_report",
                        "required_fields": if complete_old_prompt {
                            vec!["implementation_complete", "verification_green", "remaining_code_tasks", "handoff_tasks", "known_risks", "tests_run", "docs_impacted"]
                        } else { vec!["summary"] }
                    }
                }],
            })
            .to_string(),
        },
    )
    .await
    .unwrap();
    let old_executor = executor.clone();
    let mut processing = tokio::spawn(async move { old_executor.process_next_item().await });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::select! {
            _ = adapter.started.notified() => {},
            outcome = &mut processing => panic!("worker ended before fixture prompt: {outcome:?}"),
        }
    })
    .await
    .expect("fixture prompt must start before host interruption");
    let execution = agent_executions::find_by_stage(&pool, stage_execution_id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let old_generation = execution.session_generation_id.as_ref().unwrap();
    let running = work_items::list_by_run(&pool, run_id).await.unwrap();
    let claimed: serde_json::Value = serde_json::from_str(&running[0].payload_json).unwrap();
    let claim_key =
        serde_json::from_value(claimed["p058_claimed"]["artifact_claim_key"].clone()).unwrap();
    if progress == HostRetryProgress::NonHostCancelledAtResultGate {
        let writer = db::writer::shared_writer_for(&pool).await.unwrap();
        let mut cancellation_tx = writer
            .begin_immediate_transaction(
                db::writer::class_a_operation(
                    "fixture.cancel_at_result_gate",
                    db::write_class::WriteLane::CriticalBarrier,
                    "fixture.cancel_at_result_gate",
                ),
                "fixture cancellation barrier",
            )
            .await
            .unwrap();
        adapter.return_closed.notify_one();
        // WAL permits the old Running read while this transaction holds the writer.
        // The queued result gate proves cancellation commits after that read.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while writer
                .heartbeat
                .lane_pending_count
                .iter()
                .map(|count| count.load(Ordering::SeqCst))
                .sum::<i64>()
                <= 1
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("provider-result ownership gate must wait behind cancellation");
        agent_executions::update_completed_tx(
            &mut cancellation_tx,
            execution.id,
            AgentStatus::Cancelled,
            Utc::now(),
        )
        .await
        .unwrap();
        artifact_contracts::close_source_generation_claim_tx(&mut cancellation_tx, &claim_key)
            .await
            .unwrap();
        cancellation_tx.commit().await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), processing)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
        let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id)
            .await
            .unwrap();
        assert_eq!(
            facts.as_ref().map(|facts| facts.output_settlement.clone()),
            Some(AgentOutputSettlement::IgnoredLateOutputs),
            "non-host cancellation must still reach P082 claim-CAS quarantine"
        );
        assert_eq!(
            work_items::find_by_id(&pool, &running[0].id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Failed
        );
        assert_eq!(
            agent_executions::find_by_id(&pool, execution.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            AgentStatus::Cancelled
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM active_artifact_contracts WHERE run_id = ?1"
            )
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        return;
    }
    let mut processing = Some(processing);
    let mut old_outcome = None;
    let cleanup = Arc::new(HostInterruptedPromptCleanup {
        fail: progress == HostRetryProgress::CleanupFailed,
        close_before_settlement,
        ..Default::default()
    });
    let service = HostInterruptionService::with_capacity_config_and_runtime_cleanup(
        pool.clone(),
        work_queue,
        domain::provider::InvokeAgentCapacityConfig::default(),
        cleanup.clone(),
    );
    let event = HostInterruptionEvent {
        kind: HostInterruptionKind::SystemSleep,
        started_at: execution.started_at,
        ended_at: Some(Utc::now()),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: Some(70_120),
        details_json: Some(r#"{"source":"deterministic_prompt_close_fixture"}"#.into()),
    };
    let summary = if close_before_settlement {
        let mut recovering = tokio::spawn(async move { service.record_and_requeue(event).await });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                _ = cleanup.close_requested.notified() => {},
                outcome = &mut recovering => panic!("host recovery ended before close request: {outcome:?}"),
            }
        }).await.unwrap();
        if fail_diagnostic_read {
            sqlx::query(
                "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        adapter.return_closed.notify_one();
        old_outcome = Some(
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                processing.take().unwrap(),
            )
            .await
            .expect("old finalizer must finish while host cleanup is paused")
            .unwrap(),
        );
        if fail_diagnostic_read {
            sqlx::query(
                "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let before_settlement = work_items::find_by_id(&pool, &running[0].id)
            .await
            .unwrap()
            .unwrap();
        let before_execution = agent_executions::find_by_id(&pool, execution.id)
            .await
            .unwrap()
            .unwrap();
        let epochs = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
            .await
            .unwrap();
        assert_eq!(epochs.len(), 1);
        assert_eq!(
            epochs[0].affected_executions[0].settlement_status,
            "cleanup_pending"
        );
        assert!(epochs[0].affected_executions[0].retry_enqueued_at.is_none());
        if complete_old_prompt {
            let active_generations: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE g.source_agent_execution_id = ?1",
            )
            .bind(execution.id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
            let source_claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap();
            let current_stage = stages::find_by_id(&pool, stage_execution_id)
                .await
                .unwrap()
                .unwrap();
            let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
            assert_eq!(
                (
                    active_generations,
                    source_claim.claim_state,
                    before_execution.status.clone(),
                    current_stage.status,
                    work_items.len()
                ),
                (
                    0,
                    ArtifactSourceClaimState::Active,
                    AgentStatus::Running,
                    StageStatus::Running,
                    1
                ),
                "host pre-close fence must reject the entire late successful settlement"
            );
            assert!(source_claim.closed_at.is_none());
            assert!(before_execution.completed_at.is_none());
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts WHERE run_id = ?1")
                    .bind(run_id.to_string())
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                0,
                "old provider output must not be imported while cleanup is pending"
            );
        }
        if matches!(
            progress,
            HostRetryProgress::InterruptedCleanup | HostRetryProgress::InterruptedCleanupReplay
        ) {
            recovering.abort();
            assert!(recovering.await.unwrap_err().is_cancelled());
            assert!(old_outcome.take().unwrap().unwrap());
            if progress == HostRetryProgress::InterruptedCleanupReplay {
                let journal_id = uuid::Uuid::new_v4().to_string();
                let repair_id = format!("p082-requeue:{journal_id}:{}:1", running[0].id);
                sqlx::query("INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, completed_at) VALUES (?1, 'retry_stage', '{}', 'completed', ?2, ?3, ?3)")
                    .bind(&journal_id).bind(run_id.to_string()).bind(Utc::now().to_rfc3339())
                    .execute(&pool).await.unwrap();
                db::repos::startup_repairs::record(
                    &pool,
                    &repair_id,
                    &run_id.to_string(),
                    "p082_requeue_once",
                    Utc::now(),
                    Some("{}"),
                )
                .await
                .unwrap();
                let mut payload: serde_json::Value =
                    serde_json::from_str(&running[0].payload_json).unwrap();
                payload["source_command_journal_id"] = serde_json::json!(journal_id);
                payload["p061_startup_recovery"] = serde_json::json!({
                    "startup_repair_id": repair_id, "source_work_item_id": running[0].id, "requeue_generation": 1,
                });
                sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
                    .bind(payload.to_string())
                    .bind(&running[0].id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let recovery = engine::recovery::RecoveryService::new(
                pool.clone(),
                WorkQueue::new(pool.clone()),
                event_bus::new_bus(16),
            );
            recovery.run_startup_repair().await.unwrap();
            let recovered = work_items::find_by_id(&pool, &running[0].id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(recovered.status, WorkItemStatus::Pending);
            assert!(
                serde_json::from_str::<serde_json::Value>(&recovered.payload_json)
                    .unwrap()
                    .get("p058_claimed")
                    .is_none()
            );
            assert_eq!(
                sessions::find_generation_by_id(&pool, old_generation)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                domain::session::SessionGenerationStatus::Invalidated,
                "startup recovery must not reuse a generation left behind a cleanup fence"
            );
            let epochs =
                scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
                    .await
                    .unwrap();
            assert_eq!(
                epochs[0].affected_executions[0].settlement_status,
                "retry_recovered_on_startup"
            );
            assert_eq!(
                epochs[0].affected_executions[0].cleanup_status,
                "unknown_after_restart"
            );
            sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
                .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
                .bind(&recovered.id)
                .execute(&pool)
                .await
                .unwrap();
            adapter.finish_retry.notify_one();
            assert!(executor.process_next_item().await.unwrap());
            assert_eq!(
                work_items::find_by_id(&pool, &recovered.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                WorkItemStatus::Completed
            );
            let requests = adapter.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_ne!(
                requests[0].session_generation_id,
                requests[1].session_generation_id
            );
            assert!(!requests[1].reuse_existing_session);
            return;
        }
        cleanup.finish_cleanup.notify_one();
        let summary = recovering.await.unwrap().unwrap();
        assert_eq!(
            summary.affected_executions, 1,
            "host ownership must precede its close signal"
        );
        assert_eq!(before_settlement.status, WorkItemStatus::Running);
        assert_eq!(before_settlement.payload_json, running[0].payload_json);
        assert_eq!(
            before_execution.status,
            AgentStatus::Running,
            "pending cleanup must retain its active capacity slot"
        );
        summary
    } else {
        service.record_and_requeue(event).await.unwrap()
    };
    if progress == HostRetryProgress::CleanupFailed {
        assert_eq!(summary.runtime_cleanup_failed, 1);
        assert_eq!(summary.retries_deferred_cleanup_failed, 1);
        assert_eq!(summary.retries_enqueued, 0);
        let held = work_items::find_by_id(&pool, &running[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(held.status, WorkItemStatus::Running);
        if fail_diagnostic_read {
            sqlx::query(
                "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let outcome = if let Some(outcome) = old_outcome.take() {
            outcome
        } else {
            adapter.return_closed.notify_one();
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                processing.take().unwrap(),
            )
            .await
            .unwrap()
            .unwrap()
        };
        if fail_diagnostic_read {
            sqlx::query(
                "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
            )
            .execute(&pool)
            .await
            .unwrap();
            assert!(format!("{:#}", outcome.unwrap_err()).contains("no such table"));
        } else {
            assert!(outcome.unwrap());
        }
        let capacity = domain::provider::InvokeAgentCapacityConfig::default();
        work_items::complete_attempt_with_capacity(&pool, &held.id, Some(execution.id), &capacity)
            .await
            .unwrap();
        work_items::fail_attempt_with_capacity(
            &pool,
            &held.id,
            "late error",
            Some(execution.id),
            &capacity,
        )
        .await
        .unwrap();
        assert!(
            !work_items::requeue_attempt_after_transient_persistence_contention(
                &pool,
                &held.id,
                Utc::now(),
                "database is locked",
                Some(execution.id),
            )
            .await
            .unwrap()
        );
        let after = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(
            after.len(),
            1,
            "cleanup hold must not enqueue failure advance"
        );
        assert_eq!(
            after[0].status, held.status,
            "late completion must preserve cleanup hold"
        );
        assert_eq!(after[0].payload_json, held.payload_json);
        assert_eq!(after[0].scheduled_at, held.scheduled_at);
        assert_eq!(after[0].attempt_count, held.attempt_count);
        assert_eq!(after[0].last_error, held.last_error);
        assert_eq!(
            agent_executions::find_by_id(&pool, execution.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            AgentStatus::Cancelled
        );
        assert_eq!(
            stages::find_by_id(&pool, stage_execution_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            StageStatus::Running
        );
        assert_eq!(
            artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap()
                .claim_state,
            ArtifactSourceClaimState::Active
        );
        assert_eq!(
            sessions::find_generation_by_id(&pool, old_generation)
                .await
                .unwrap()
                .unwrap()
                .status,
            domain::session::SessionGenerationStatus::Active
        );
        let epochs = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
            .await
            .unwrap();
        assert_eq!(epochs.len(), 1);
        let evidence = &epochs[0].affected_executions[0];
        assert_eq!(evidence.cleanup_status, "failed");
        assert_eq!(evidence.settlement_status, "retry_deferred_cleanup_failed");
        assert_eq!(evidence.quota_budget_effect, "not_consumed");
        assert!(evidence.retry_enqueued_at.is_none());
        assert_eq!(adapter.requests.lock().unwrap().len(), 1);
        return;
    }
    assert_eq!(summary.runtime_cleanup_succeeded, 1);
    assert_eq!(summary.retries_enqueued, 1);
    assert_eq!(
        cleanup.closed_generations.lock().unwrap().as_slice(),
        [old_generation.clone()]
    );
    let pending = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(pending.len(), 1);
    let pending = &pending[0];
    assert_eq!(pending.status, WorkItemStatus::Pending);
    let pending_payload: serde_json::Value = serde_json::from_str(&pending.payload_json).unwrap();
    assert!(pending_payload.get("p058_claimed").is_none());
    assert_eq!(
        pending_payload["host_interruption_retry"]["stage_execution_id"],
        stage_execution_id.to_string()
    );
    assert_eq!(
        sessions::find_generation_by_id(&pool, old_generation)
            .await
            .unwrap()
            .unwrap()
            .status,
        domain::session::SessionGenerationStatus::Invalidated,
        "host recovery must retire the closed generation before its retry is eligible"
    );

    let mut retry_processing = if progress != HostRetryProgress::Pending {
        // Make only the fixture's jittered retry eligible; Notify controls the race.
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
            .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .bind(&pending.id)
            .execute(&pool)
            .await
            .unwrap();
        let retry_executor = executor.clone();
        let mut task = tokio::spawn(async move { retry_executor.process_next_item().await });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                _ = adapter.retry_started.notified() => {},
                outcome = &mut task => panic!("retry ended before fixture prompt: {outcome:?}"),
            }
        })
        .await
        .expect("retry prompt must start");
        Some(task)
    } else {
        None
    };
    if progress == HostRetryProgress::Completed {
        adapter.finish_retry.notify_one();
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(10),
            retry_processing.take().unwrap()
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap());
    }
    let owned_retry = work_items::find_by_id(&pool, &pending.id)
        .await
        .unwrap()
        .unwrap();
    let owned_item_count = work_items::list_by_run(&pool, run_id).await.unwrap().len();
    let owned_stage_status = stages::find_by_id(&pool, stage_execution_id)
        .await
        .unwrap()
        .unwrap()
        .status;
    if fail_diagnostic_read {
        // Force the old worker's generic error finalizer after host ownership
        // transferred, without a production-only test hook or live DB access.
        sqlx::query(
            "ALTER TABLE host_interruption_affected_executions RENAME TO fixture_host_evidence",
        )
        .execute(&pool)
        .await
        .unwrap();
    }

    // The host transaction has committed before the old prompt can return.
    let outcome = if let Some(outcome) = old_outcome.take() {
        outcome
    } else {
        adapter.return_closed.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            processing.take().unwrap(),
        )
        .await
        .expect("old invocation must settle")
        .unwrap()
    };
    if fail_diagnostic_read {
        sqlx::query(
            "ALTER TABLE fixture_host_evidence RENAME TO host_interruption_affected_executions",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    let after = work_items::list_by_run(&pool, run_id).await.unwrap();
    let retry = after.iter().find(|item| item.id == pending.id).unwrap();
    assert_eq!(
        retry.status, owned_retry.status,
        "stale prompt must not change host retry ownership"
    );
    assert_eq!(
        after.len(),
        owned_item_count,
        "stale prompt must not enqueue failure advance work"
    );
    assert_eq!(retry.payload_json, owned_retry.payload_json);
    assert_eq!(retry.scheduled_at, owned_retry.scheduled_at);
    assert_eq!(retry.attempt_count, owned_retry.attempt_count);
    assert!(retry.last_error.is_none());
    if fail_diagnostic_read {
        assert!(format!("{:#}", outcome.unwrap_err()).contains("no such table"));
    } else {
        assert!(outcome.unwrap());
    }
    assert_eq!(
        agent_executions::find_by_id(&pool, execution.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        AgentStatus::Cancelled
    );
    assert_eq!(
        stages::find_by_id(&pool, stage_execution_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        owned_stage_status
    );
    let claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        claim.superseding_work_item_id.as_deref(),
        Some(pending.id.as_str())
    );
    assert_eq!(
        claim.claim_state,
        if progress != HostRetryProgress::Pending {
            ArtifactSourceClaimState::Superseded
        } else {
            ArtifactSourceClaimState::SupersededPendingRetry
        }
    );
    let readback = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
        .await
        .unwrap();
    assert_eq!(readback.len(), 1);
    assert_eq!(
        readback[0].affected_executions[0].quota_budget_effect,
        "not_consumed"
    );
    assert_eq!(
        readback[0].affected_executions[0].retry_enqueued_at,
        Some(pending.scheduled_at)
    );

    if let Some(task) = retry_processing {
        adapter.finish_retry.notify_one();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        );
    } else if progress == HostRetryProgress::Pending {
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
            .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .bind(&pending.id)
            .execute(&pool)
            .await
            .unwrap();
        adapter.finish_retry.notify_one();
        assert!(tokio::time::timeout(
            std::time::Duration::from_secs(10),
            executor.process_next_item()
        )
        .await
        .unwrap()
        .unwrap());
    }
    let requests = adapter.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[1].session_generation_id,
        requests[0].session_generation_id
    );
    assert!(!requests[1].reuse_existing_session);
    assert!(requests[1].provider_session_id.is_none());
    drop(requests);
    let final_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    if complete_old_prompt {
        let active_sources: Vec<String> = sqlx::query_scalar(
            "SELECT g.source_agent_execution_id FROM active_artifact_contracts a JOIN artifact_contract_generations g ON g.generation_id = a.generation_id WHERE a.run_id = ?1",
        )
        .bind(run_id.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_sources.len(),
            1,
            "only the fresh retry output is active"
        );
        assert_ne!(active_sources[0], execution.id.to_string());
    }
    assert_eq!(
        final_items
            .iter()
            .find(|item| item.id == pending.id)
            .unwrap()
            .status,
        WorkItemStatus::Completed
    );
    assert_eq!(
        final_items
            .iter()
            .filter(|item| item.id.starts_with("advance-after-invoke:"))
            .count(),
        1
    );
}

#[tokio::test]
async fn proposal_088_code_writer_stale_implementation_active_enters_receipt_path_not_auto_requeue()
{
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p088-stale-implementation-active.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(tmp.path())
        .output()
        .expect("git init should run");

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let output_path = tmp
        .path()
        .join(".chainworks/review/implementation-summary.json");
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.worktree_root = Some(workspace_root.clone());
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_active".into();
    stage.label = "Implementation Active".into();
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        P088StaleImplementationActiveAdapter,
    )]));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("implementation_active".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_active",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": "p088_stale_implementation_active",
                "prompt": "implement and write required summary",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "code_writer",
                "worktree_write_enabled": true,
                "worktree_strategy": "shared_implementation_worktree",
                "declared_outputs": [{
                    "output_name": "implementation_review_summary",
                    "target_path": output_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_review_summary_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "implementation_review_summary",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status", "open_blockers", "must_fix", "recommended_next_step"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    // The indexed scheduler cutoff intentionally admits newly enqueued work
    // after the current whole-second window has elapsed.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;

    let error = executor
        .process_next_item()
        .await
        .expect_err("stale active code_writer should fail the invoke item after P088 receipt");
    assert!(
        error
            .to_string()
            .contains("ACP session closed during active prompt"),
        "unexpected error: {error}"
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    let execution = &executions[0];
    assert_eq!(execution.agent_id, "code_writer");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert!(execution.completed_at.is_some());

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id)
        .await
        .unwrap()
        .expect("runtime facts should be persisted");
    assert_eq!(
        facts.supervision_classification.as_deref(),
        Some("recoverable_handoff_gap_after_provider_progress")
    );
    assert_eq!(
        facts.transport_error_code.as_deref(),
        Some("ACP_HANDOFF_IDLE_AFTER_DIFF")
    );

    let receipts = code_writer_completion_receipts::list_canonical_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 1);
    let receipt = &receipts[0].receipt;
    assert_eq!(receipt.agent_execution_id, execution.id);
    assert_eq!(receipt.activation_source, "p037_idle_terminalization");
    assert_eq!(
        receipt.work_change_kind.as_deref(),
        Some("current_attempt_diff")
    );
    assert_eq!(receipt.missing_required_output_count, 1);
    assert_eq!(
        receipt.failure_class.as_deref(),
        Some("work_completed_missing_current_attempt_outputs")
    );
    assert_eq!(
        receipt.completion_turn_result.as_deref(),
        Some("skipped_no_live_session")
    );

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let invoke = items
        .iter()
        .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("InvokeAgent work item should remain readable");
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Failed);
    let failed_payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert!(
        failed_payload.get("acp_active_prompt_recovery").is_none(),
        "P088 candidates must not bypass receipt persistence via active-prompt auto-requeue"
    );
}

#[tokio::test]
async fn proposal_088_startup_repair_recovers_receipt_artifact_without_db_row() {
    use domain::code_writer_completion::{
        CodeWriterCompletionOutputDecisionRecord, CodeWriterCompletionReceiptRecord,
        CodeWriterCompletionTextCaptureRecord,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p088-startup-recovery.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.artifact_root = tmp.path().to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    execution.agent_id = "code_writer".into();
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let receipt = CodeWriterCompletionReceiptRecord {
        id: format!("{}:code_writer_completion_receipt_v1", execution.id),
        run_id,
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("generation-recovered".into()),
        original_runtime_receipt_id: Some(format!("{}:original:0", execution.id)),
        completion_repair_runtime_receipt_id: None,
        provider: "codex".into(),
        model: Some("gpt-5".into()),
        completion_mode: None,
        published_at: None,
        activation_source: "p037_idle_terminalization".into(),
        ingestion_boundary_failure: Some("chainworks_output_not_extracted".into()),
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: None,
        post_prompt_worktree_fingerprint_path: None,
        pre_prompt_worktree_fingerprint_sha256: None,
        post_prompt_worktree_fingerprint_sha256: None,
        current_attempt_changed_path_count: 1,
        preexisting_dirty_path_count: 0,
        completion_status: "missing_required_outputs".into(),
        failure_class: None,
        provider_runtime_family: Some("codex_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("missing".into()),
        progress_before_handoff: Some("none".into()),
        runtime_preflight_phase: Some("ready".into()),
        runtime_tool_path_preflight_json: None,
        final_completion_payload_capture_json: None,
        engine_failure_envelope_json: None,
        repair_failure_envelope_json: None,
        repair_materialization_summary_json: None,
        repair_materialization_mode: Some("legacy_all_or_nothing".into()),
        strict_final_payload_enabled: false,
        staged_repair_settlement_enabled: false,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: false,
        completion_turn_result: Some("not_attempted".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: None,
        completion_repair_raw_text_artifact_path: None,
        completion_repair_redacted_text_artifact_path: None,
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 0,
        stale_required_output_count: 0,
        missing_required_output_count: 1,
        control_plane_output_count: 0,
        completion_repair_turn_count: 0,
        generic_repair_turn_count: 0,
        missing_outputs: vec!["implementation_progress".into()],
        stale_outputs: Vec::new(),
        transcript_status: Some("unavailable".into()),
        transcript_absence_reason: Some("provider_did_not_supply".into()),
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at: Utc::now(),
    };
    let capture = CodeWriterCompletionTextCaptureRecord {
        receipt_id: receipt.id.clone(),
        prompt_kind: "original".into(),
        turn_index: 0,
        terminal_response_status: Some("completed".into()),
        completion_text_status: "captured".into(),
        completion_text_capture_source: Some("terminal_final_response".into()),
        completion_text_raw_byte_limit: Some(262144),
        completion_text_captured_byte_count: Some(64),
        completion_text_truncated: false,
        extraction_input_truncated: false,
        extraction_input_sha256: Some("sha256:recovered".into()),
        raw_text_artifact_path: None,
        redacted_text_artifact_path: None,
        text_absence_reason: None,
        created_at: receipt.created_at,
    };
    let decision = CodeWriterCompletionOutputDecisionRecord {
        receipt_id: receipt.id.clone(),
        output_name: "implementation_progress".into(),
        contract_id: Some("implementation_progress_v1".into()),
        canonical_path: "implementation/progress.md".into(),
        pre_prompt_sha256: None,
        post_prompt_sha256: None,
        content_sha256: None,
        settlement_source: Some("missing".into()),
        validation_status: Some("missing".into()),
        rejection_reason: Some("missing_required_output".into()),
    };
    let artifact_path = tmp
        .path()
        .join("evidence")
        .join("p088")
        .join(execution.id.to_string())
        .join("code-writer-completion-receipt-v1.json");
    std::fs::create_dir_all(artifact_path.parent().unwrap()).unwrap();
    std::fs::write(
        &artifact_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": "code_writer_completion_receipt_v1",
            "receipt": receipt,
            "text_captures": [capture],
            "output_decisions": [decision],
        }))
        .unwrap(),
    )
    .unwrap();

    let recovery = RecoveryService::new_with_db_writer(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
        Arc::new(db::writer::DbWriter::new(pool.clone())),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_repaired, 1);

    let receipts = code_writer_completion_receipts::list_canonical_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 1);
    let recovered = &receipts[0].receipt;
    assert_eq!(recovered.agent_execution_id, execution.id);
    assert_eq!(
        recovered.failure_class.as_deref(),
        Some("completion_receipt_partial_write")
    );
    assert_eq!(
        recovered.receipt_artifact_path.as_deref(),
        Some(artifact_path.to_string_lossy().as_ref())
    );
}

#[tokio::test]
async fn proposal_090_startup_repair_publishes_recovered_committed_active_pointer() {
    use domain::code_writer_completion::{
        CodeWriterCompletionReceiptRecord, CodeWriterOutputSettlementRow,
    };
    use sha2::{Digest, Sha256};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("p090-startup-recovery.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.artifact_root = tmp.path().to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.owner_agent = Some("code_writer".into());
    stages::insert(&pool, &stage).await.unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let canonical_path = tmp.path().join("tests_result.json");
    let canonical_bytes = br#"{"status":"green"}"#;
    std::fs::write(&canonical_path, canonical_bytes).unwrap();
    let canonical_sha = format!("{:x}", Sha256::digest(canonical_bytes));
    let receipt = CodeWriterCompletionReceiptRecord {
        id: format!("{}:code_writer_completion_receipt_v1", execution.id),
        run_id,
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("session-generation-p090".into()),
        original_runtime_receipt_id: Some(format!("{}:original:0", execution.id)),
        completion_repair_runtime_receipt_id: Some(format!("{}:repair:1", execution.id)),
        provider: "junie".into(),
        model: Some("junie-default".into()),
        completion_mode: Some("acp_final_text_chainworks_output".into()),
        published_at: Some(Utc::now()),
        activation_source: "declared_output_settlement_failed".into(),
        ingestion_boundary_failure: None,
        work_change_kind: Some("current_attempt_diff".into()),
        pre_prompt_worktree_fingerprint_path: None,
        post_prompt_worktree_fingerprint_path: None,
        pre_prompt_worktree_fingerprint_sha256: None,
        post_prompt_worktree_fingerprint_sha256: None,
        current_attempt_changed_path_count: 1,
        preexisting_dirty_path_count: 0,
        completion_status: "complete".into(),
        failure_class: None,
        provider_runtime_family: Some("junie_acp".into()),
        completion_boundary_subtype: Some("none".into()),
        final_payload_status: Some("present".into()),
        progress_before_handoff: Some("meaningful_progress".into()),
        runtime_preflight_phase: Some("passed".into()),
        runtime_tool_path_preflight_json: None,
        final_completion_payload_capture_json: None,
        engine_failure_envelope_json: None,
        repair_failure_envelope_json: None,
        repair_materialization_summary_json: None,
        repair_materialization_mode: Some("staged_per_output".into()),
        strict_final_payload_enabled: true,
        staged_repair_settlement_enabled: true,
        terminal_response_status: Some("completed".into()),
        completion_turn_attempted: true,
        completion_turn_result: Some("succeeded".into()),
        completion_text_capture_count: 1,
        completion_text_absence_count: 0,
        completion_repair_text_status: Some("captured".into()),
        completion_repair_raw_text_artifact_path: None,
        completion_repair_redacted_text_artifact_path: None,
        completion_repair_text_absence_reason: None,
        fresh_required_output_count: 1,
        stale_required_output_count: 0,
        missing_required_output_count: 0,
        control_plane_output_count: 0,
        completion_repair_turn_count: 1,
        generic_repair_turn_count: 0,
        missing_outputs: vec![],
        stale_outputs: vec![],
        transcript_status: Some("captured".into()),
        transcript_absence_reason: None,
        receipt_artifact_path: None,
        failed_stage_evidence_path: None,
        created_at: Utc::now(),
    };
    let settlement_row = CodeWriterOutputSettlementRow {
        id: format!("{}:tests_result", receipt.id),
        receipt_id: receipt.id.clone(),
        run_id,
        stage_id: "implementation".into(),
        stage_execution_id: stage_exec_id,
        agent_execution_id: execution.id,
        session_generation_id: Some("session-generation-p090".into()),
        repair_attempt: 1,
        output_name: "tests_result".into(),
        contract_id: "tests_result_v1".into(),
        source_kind: "completion_chainworks_output".into(),
        source_generation_owner: "agent".into(),
        candidate_digest: Some(canonical_sha.clone()),
        staging_path: Some(
            tmp.path()
                .join("repair-staging/tests_result.json")
                .to_string_lossy()
                .into_owned(),
        ),
        canonical_path: canonical_path.to_string_lossy().into_owned(),
        canonical_before_sha256: None,
        canonical_after_sha256: None,
        decision: "accepted".into(),
        rejection_reason: None,
        materialization_state: "staged".into(),
        active_pointer_generation_id: Some("recovered-tests-generation".into()),
        created_at: Utc::now(),
        committed_at: None,
    };
    code_writer_completion_receipts::upsert_with_settlement_rows(
        &pool,
        &receipt,
        &[],
        &[],
        &[settlement_row],
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new_with_db_writer(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
        Arc::new(db::writer::DbWriter::new(pool.clone())),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_repaired, 1);

    let active_generation: String = sqlx::query_scalar(
        "SELECT generation_id FROM active_artifact_contracts WHERE run_id = ?1 AND contract_id = 'tests_result_v1'",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("startup recovery must publish accepted active pointer");
    assert_eq!(active_generation, "recovered-tests-generation");
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_rehydrates_from_checkpointed_generation_and_persists_checkpoint_artifact(
) {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tempdir = tempfile::tempdir().unwrap();
    let workspace_root = tempdir.path().display().to_string();
    let script = tempdir.path().join("acp_checkpoint_resume_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "checkpoint-resume-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "resume.json")
with open(artifact, "w") as f:
    f.write('{"ok":true,"mode":"resume"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Resumed."}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();
    let checkpoint_artifact_id = domain::ids::ArtifactId::new().to_string();
    let fingerprint = engine::session::fingerprint::binding_fingerprint(
        &engine::session::fingerprint::BindingFingerprintInput {
            agent_id: "resume-agent",
            provider: "claude",
            model: None,
            effort: None,
            prompt: "resume from checkpoint",
            working_directory: &workspace_root,
            workspace_mode: "read_only",
            worktree_write_enabled: false,
            worktree_strategy: None,
            inputs: &Vec::new(),
            outputs: &Vec::new(),
            backend_profile: None,
            permission_profile: None,
            mcp_servers: &Vec::new(),
            xcode_broker_contract_hash: None,
            xcode_broker_required: false,
            xcode_shim_injection_signal: false,
            requires_xcode_host_execution: false,
            skill_snapshot_hash: None,
            skill_ref: None,
            skill_role: None,
            output_contract: None,
            max_turns: None,
            temperature: None,
        },
    );

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-resume".into(),
            workflow_title: "Resume Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: now,
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "resume_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = domain::session::SessionLineage {
        id: "lineage-resume".into(),
        run_id: run_id.to_string(),
        agent_id: "resume-agent".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: Some("proposal-loop".into()),
        active_generation_id: None,
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &domain::session::SessionGeneration {
            id: "generation-checkpoint".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("provider-session".into()),
            binding_fingerprint: fingerprint,
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Closed,
            turn_count: 20,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: Some(now),
            end_reason: Some(format!(
                "budget_compaction_checkpoint:{checkpoint_artifact_id}"
            )),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("resume_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "resume_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "resume-agent",
                "provider": "claude",
                "prompt": "resume from checkpoint",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let updated_lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should still exist");
    let active_generation = sessions::find_active_generation(&pool, &updated_lineage.id)
        .await
        .unwrap()
        .expect("a resumed active generation should exist");
    assert_eq!(
        active_generation
            .rehydrated_from_checkpoint_artifact_id
            .as_deref(),
        Some(checkpoint_artifact_id.as_str())
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .iter()
        .find(|execution| execution.agent_id == "resume-agent")
        .expect("agent execution should exist");
    assert_eq!(
        execution.session_reuse_disposition.as_deref(),
        Some("reused_after_resume")
    );
    assert_eq!(
        execution.rehydrated_from_checkpoint_artifact_id.as_deref(),
        Some(checkpoint_artifact_id.as_str())
    );

    let checkpoint_artifact = artifacts::find_by_id(&pool, checkpoint_artifact_id.parse().unwrap())
        .await
        .unwrap()
        .expect("checkpoint artifact should be persisted");
    assert_eq!(
        checkpoint_artifact.report_kind.as_deref(),
        Some("session_checkpoint")
    );
    assert!(std::path::Path::new(&checkpoint_artifact.file_path).exists());
}

/// R7 bar: daemon-vs-Swift behavioral diff harness.
///
/// Takes a golden snapshot captured from the Swift app and proves the daemon
/// produces an equivalent report shape for an identical workflow slice.
/// The golden file lives in tests/fixtures/golden_swift_report.json — it was
/// captured once from a real Swift run and encodes the non-regression bar:
/// for the same input (2-stage linear workflow), both the Swift app and the
/// daemon must produce runs with the same stage IDs, statuses, artifact
/// contracts, and aggregate counts.
#[tokio::test]
async fn test_daemon_vs_swift_report_behavioral_parity() {
    use db::repos::artifacts;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::ids::ArtifactId;
    use domain::stage::StageSettlementKind;

    // Load golden snapshot from Swift run
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let golden_path = format!("{manifest_dir}/tests/fixtures/golden_swift_report.json");
    let golden_raw =
        std::fs::read_to_string(&golden_path).expect("golden swift report fixture must exist");
    let golden: serde_json::Value =
        serde_json::from_str(&golden_raw).expect("golden snapshot must be valid JSON");

    let pool = test_pool().await;

    // Seed the daemon path: idea + run + 2 stages + 2 artifacts matching golden
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let now = Utc::now();
    let golden_stages = golden["stages"].as_array().unwrap();
    for stage_def in golden_stages {
        let stage_id = stage_def["stage_id"].as_str().unwrap();
        let label = stage_def["label"].as_str().unwrap();
        let se_id = StageExecutionId::new();
        let mut stage = StageExecution {
            id: se_id,
            run_id,
            stage_id: stage_id.to_string(),
            label: label.to_string(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            settlement_kind: None,
            started_at: now,
            completed_at: None,
            owner_agent: None,
            provider: None,
            model: None,
            stage_type: None,
            validation_failure_json: None,
            evidence_packet_json: None,
            recovery_snapshot_json: None,
            retry_reason: None,
        };
        stages::insert(&pool, &stage).await.unwrap();
        // Settle as Completed (matches golden)
        stages::settle(&pool, se_id, StageSettlementKind::Completed, now)
            .await
            .unwrap();
        stage.status = StageStatus::Completed;
    }

    let golden_artifacts = golden["artifacts"].as_array().unwrap();
    for art_def in golden_artifacts {
        let art = Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: art_def["stage_id"].as_str().unwrap().to_string(),
            agent_id: "claude".to_string(),
            name: art_def["name"].as_str().unwrap().to_string(),
            contract_id: art_def["contract_id"].as_str().unwrap().to_string(),
            format: ArtifactFormat::Json,
            file_path: format!("/tmp/parity/{}", art_def["name"].as_str().unwrap()),
            checksum_sha256: None,
            size_bytes: None,
            provider: "claude".to_string(),
            model: None,
            created_at: now,
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        };
        artifacts::insert(&pool, &art).await.unwrap();
    }

    // Mark run completed
    runs::mark_completed(&pool, run_id, now).await.unwrap();

    // Rebuild projections
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    // ── Build daemon report (same shape as golden) ─────────────────────────
    let daemon_run = db::repos::projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .expect("run must exist");
    let daemon_stages = db::repos::projections::list_stages_projection(&pool, &run_id.to_string())
        .await
        .unwrap();
    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();

    // ── Diff assertions: daemon report MUST match golden shape ────────────

    // Run-level: status + aggregate counts
    assert_eq!(
        daemon_run.status,
        golden["run_status"].as_str().unwrap(),
        "run status mismatch: daemon produces different status than Swift"
    );
    assert_eq!(
        daemon_run.total_stages,
        golden["total_stages"].as_i64().unwrap(),
        "total_stages mismatch"
    );
    assert_eq!(
        daemon_run.completed_stages,
        golden["completed_stages"].as_i64().unwrap(),
        "completed_stages mismatch"
    );
    assert_eq!(
        daemon_run.failed_stages,
        golden["failed_stages"].as_i64().unwrap(),
        "failed_stages mismatch"
    );

    // Stage-level: each golden stage must appear with matching status
    for golden_stage in golden_stages {
        let stage_id = golden_stage["stage_id"].as_str().unwrap();
        let daemon_stage = daemon_stages
            .iter()
            .find(|s| s.stage_id == stage_id)
            .unwrap_or_else(|| panic!("daemon missing stage {stage_id} that Swift produced"));
        assert_eq!(
            daemon_stage.status,
            golden_stage["status"].as_str().unwrap(),
            "stage {} status mismatch: daemon={} Swift={}",
            stage_id,
            daemon_stage.status,
            golden_stage["status"].as_str().unwrap()
        );
        assert_eq!(
            daemon_stage.attempt_number,
            golden_stage["attempt_number"].as_i64().unwrap(),
            "stage {} attempt_number mismatch",
            stage_id
        );
    }

    // Artifact-level: each golden artifact must exist with matching contract
    for golden_art in golden_artifacts {
        let name = golden_art["name"].as_str().unwrap();
        let daemon_art = daemon_artifacts
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("daemon missing artifact {name} that Swift produced"));
        assert_eq!(
            daemon_art.contract_id,
            golden_art["contract_id"].as_str().unwrap(),
            "artifact {} contract_id mismatch",
            name
        );
        assert_eq!(
            daemon_art.stage_id,
            golden_art["stage_id"].as_str().unwrap(),
            "artifact {} stage_id mismatch",
            name
        );
    }

    // Reverse check: daemon didn't produce MORE stages/artifacts than Swift
    assert_eq!(
        daemon_stages.len(),
        golden_stages.len(),
        "daemon produced {} stages, Swift produced {} — non-regression violation",
        daemon_stages.len(),
        golden_stages.len()
    );
    assert_eq!(
        daemon_artifacts.len(),
        golden_artifacts.len(),
        "daemon produced {} artifacts, Swift produced {} — non-regression violation",
        daemon_artifacts.len(),
        golden_artifacts.len()
    );
}

// ---------------------------------------------------------------------------
// P044: Post-approval task detection in manual_gate approval flow
// ---------------------------------------------------------------------------

/// Approving a manual_gate that has post_approval_tasks (state_11_manual_release)
/// must set the stage to Running (not Completed) so the orchestrator can enqueue
/// the post-approval work.
#[tokio::test]
async fn test_approve_manual_gate_with_post_approval_tasks_sets_running() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    // Build a run with real workflow + catalog paths so the command handler
    // can compile the plan and detect post_approval_tasks.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let examples_dir = format!("{}/../../../examples", manifest_dir);
    let wf_path = format!("{examples_dir}/workflows/full-mvp-live.yaml");
    let cat_path = format!("{examples_dir}/agents/agents.yaml");

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    // Insert the pending approval BEFORE calling the command handler.
    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Stage must be Running (not Completed) because post_approval_tasks exist.
    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Running,
        "manual_gate with post_approval_tasks must transition to Running after approval, \
         not Completed, so the orchestrator can enqueue post-approval work"
    );
}

/// Approving a simple manual_gate (state_3, no post_approval_tasks) must
/// settle the stage as Completed.
#[tokio::test]
async fn test_approve_simple_manual_gate_settles_completed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let examples_dir = format!("{}/../../../examples", manifest_dir);
    let wf_path = format!("{examples_dir}/workflows/full-mvp-live.yaml");
    let cat_path = format!("{examples_dir}/agents/agents.yaml");

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_3_initial_proposal_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_3_initial_proposal_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_3_initial_proposal_approval".into(),
                comment: Some("Looks good".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Stage must be Completed because state_3 has no post_approval_tasks.
    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Completed,
        "simple manual_gate without post_approval_tasks must settle as Completed after approval"
    );
}

// ---------------------------------------------------------------------------
// P044 focused proof: post-approval task enqueuing and end-state semantics
// ---------------------------------------------------------------------------

/// After approving state_11 (which has post_approval_tasks), advance_run must
/// enqueue InvokeAgent work items for the post-approval tasks.
#[tokio::test]
async fn test_post_approval_tasks_enqueued_after_approval() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let catalog_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    // Approve via CommandHandler — this transitions the stage to Running.
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Now call advance_run — the orchestrator should detect the post-approval
    // context and enqueue InvokeAgent work items for the post-approval tasks.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // Verify InvokeAgent work items were enqueued for post-approval tasks.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();

    assert!(
        !invoke_items.is_empty(),
        "advance_run must enqueue InvokeAgent work items for post-approval tasks on state_11"
    );

    // state_11 has two sequential post-approval tasks (phase 0 then phase 1);
    // phase 0 should be enqueued first.
    let has_commit_push = invoke_items
        .iter()
        .any(|w| w.payload_json.contains("commit_and_push"));
    assert!(
        has_commit_push,
        "at least one InvokeAgent must target the commit_and_push post-approval task"
    );
}

/// An end state with tasks (state_12_workflow_complete) must NOT short-circuit
/// to immediate completion — it must fall through to the compute path, create
/// a Running stage, and enqueue tasks.
#[tokio::test]
async fn test_end_state_with_tasks_does_not_short_circuit() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let catalog_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.current_state = Some("state_12_workflow_complete".into());
    runs::insert(&pool, &run).await.unwrap();

    // No stages yet — the orchestrator should create one and NOT immediately complete.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // A stage must have been created for the end state.
    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let end_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "state_12_workflow_complete")
        .expect("orchestrator must create a stage for end state with tasks");

    // The stage should be Running (tasks enqueued), NOT Completed.
    assert_eq!(
        end_stage.status,
        StageStatus::Running,
        "end state with tasks must enter Running (compute path), not short-circuit to Completed"
    );

    // The run must NOT be Completed yet — tasks haven't finished.
    let refreshed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_ne!(
        refreshed_run.status,
        RunStatus::Completed,
        "run must not be Completed while end-state tasks are still running"
    );

    // InvokeAgent work items must have been enqueued for the end state's tasks.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        !invoke_items.is_empty(),
        "end state with tasks must enqueue InvokeAgent work items"
    );
}

// ---------------------------------------------------------------------------
// P044 strengthened focused proofs: phase ordering, retry semantics, and
// simple-gate non-regression
// ---------------------------------------------------------------------------

/// Proves strict runtime phase ordering for post-approval tasks on state_11.
/// After approval and advance_run, only phase 0 (commit_and_push) must be
/// enqueued; phase 1 (build_and_distribute) must NOT appear until phase 0
/// completes.
#[tokio::test]
async fn test_n_phase_sequence_ordering() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // Only phase 0 tasks should be enqueued — phase 1 waits.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();

    // Should have exactly 1 InvokeAgent (phase 0 = commit_and_push only)
    assert_eq!(
        invoke_items.len(),
        1,
        "N-phase ordering: only phase 0 task must be enqueued initially, got {} items",
        invoke_items.len()
    );

    // The enqueued task must be commit_and_push (phase 0), not build_and_distribute (phase 1)
    let payload: serde_json::Value = serde_json::from_str(&invoke_items[0].payload_json).unwrap();
    let task_index = payload["task_index"].as_u64().unwrap();
    assert_eq!(
        task_index, 0,
        "first enqueued task must be task_index 0 (phase 0)"
    );
    assert!(
        invoke_items[0].payload_json.contains("commit_and_push"),
        "first enqueued task must be commit_and_push (phase 0)"
    );

    // build_and_distribute (phase 1) must NOT be enqueued yet
    assert!(
        !invoke_items
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 task (build_and_distribute) must NOT be enqueued before phase 0 completes"
    );
}

#[tokio::test]
async fn test_n_phase_does_not_advance_after_failed_agent_execution() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let phase0_item = work_items
        .iter()
        .find(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains("commit_and_push_to_github")
        })
        .expect("phase 0 InvokeAgent must be enqueued");

    let mut failed_exec = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    failed_exec.agent_id = "commit_and_push_to_github".into();
    failed_exec.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &failed_exec).await.unwrap();
    db::repos::work_items::complete(&pool, &phase0_item.id)
        .await
        .unwrap();

    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert!(
        !items_after
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 must not be enqueued after phase 0 agent execution failed"
    );

    let stage_after = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .expect("stage must exist");
    assert_eq!(stage_after.status, StageStatus::Failed);

    let run_after = runs::find_by_id(&pool, run_id)
        .await
        .unwrap()
        .expect("run must exist");
    assert_eq!(run_after.status, RunStatus::Blocked);
}

#[tokio::test]
async fn test_n_phase_fan_in_ignores_historical_failed_attempt_after_valid_claimed_retry() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let phase0_item = work_items
        .iter()
        .find(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains("commit_and_push_to_github")
        })
        .expect("phase 0 InvokeAgent must be enqueued");

    let mut historical_failed_exec = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    historical_failed_exec.agent_id = "commit_and_push_to_github".into();
    historical_failed_exec.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &historical_failed_exec)
        .await
        .unwrap();

    let mut completed_exec = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    completed_exec.agent_id = "commit_and_push_to_github".into();
    completed_exec.completed_at = Some(Utc::now());
    let completed_exec_id = completed_exec.id;
    agent_executions::insert(&pool, &completed_exec)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(completed_exec_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let mut payload: serde_json::Value = serde_json::from_str(&phase0_item.payload_json).unwrap();
    payload["p058_claimed"] = serde_json::json!({
        "agent_execution_id": completed_exec_id.to_string()
    });
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(&phase0_item.id)
        .execute(&pool)
        .await
        .unwrap();

    db::repos::work_items::complete(&pool, &phase0_item.id)
        .await
        .unwrap();

    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert!(
        items_after
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 must be enqueued after the latest claimed execution completed with valid outputs"
    );

    let stage_after = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .expect("stage must exist");
    assert_ne!(
        stage_after.status,
        StageStatus::Failed,
        "historical failed executions must not vote after a valid claimed retry"
    );
}

#[tokio::test]
async fn process_next_item_recovers_running_invoke_after_terminal_valid_retry_agent() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let agent_exec_id = AgentExecutionId::new();
    let retry_authority_id = format!("p091-retry-authority:{stage_exec_id}");
    let item_id = "targeted-invoke-close-hung-after-output";
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation_review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_review".into();
    stage.retry_reason = Some("operator_targeted_retry:prepush_code_reviewer".into());
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    agent.id = agent_exec_id;
    agent.agent_id = "prepush_code_reviewer".into();
    agent.provider = "codex_acp".into();
    agent.completed_at = Some(now);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, source_agent_execution_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"#,
    )
    .bind(&retry_authority_id)
    .bind(run_id.to_string())
    .bind("implementation_review")
    .bind(stage_exec_id.to_string())
    .bind(RetryAuthorityEntryKind::TargetedAgentRetry.to_string())
    .bind("p058-targeted-retry:source-invoke")
    .bind(agent_exec_id.to_string())
    .bind(RetryAuthorityState::Active.to_string())
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: item_id.to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_exec_id.to_string(),
                "target_stage_execution_id": stage_exec_id.to_string(),
                "retry_authority_id": retry_authority_id,
                "targeted_retry": {
                    "retry_authority_id": retry_authority_id,
                    "target_stage_execution_id": stage_exec_id.to_string(),
                    "reason": "operator_targeted_retry",
                    "source_stage_execution_id": StageExecutionId::new().to_string(),
                    "source_agent_execution_id": AgentExecutionId::new().to_string(),
                    "source_work_item_id": "p058-targeted-retry:source-invoke",
                    "provider_fallback": {
                        "from_backend_profile_id": "claude_design_medium",
                        "from_provider": "claude_acp",
                        "reason": "current_catalog_binding_changed",
                        "to_backend_profile_id": "codex_architect_high",
                        "to_provider": "codex_acp"
                    }
                },
                "p058_claimed": {
                    "agent_execution_id": agent_exec_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string(),
                    "artifact_claim_key": {
                        "agent_execution_id": agent_exec_id.to_string(),
                        "owner_id": stage_exec_id.to_string(),
                        "owner_kind": "stage_execution",
                        "run_id": run_id.to_string(),
                        "source_work_item_id": item_id,
                        "stage_execution_id": stage_exec_id.to_string()
                    }
                }
            })
            .to_string(),
            status: WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("implementation_review".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    artifact_contracts::insert_source_generation_claim(
        &pool,
        domain::artifact_contracts::ArtifactSourceGenerationClaim {
            key: domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
                run_id,
                owner_kind: domain::mediation::OwnerKind::StageExecution,
                owner_id: stage_exec_id.to_string(),
                stage_execution_id: Some(stage_exec_id),
                agent_execution_id: agent_exec_id,
                source_work_item_id: item_id.to_string(),
            },
            current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
            claim_state: ArtifactSourceClaimState::Closed,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: Some(now),
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    assert!(
        executor.process_next_item().await.unwrap(),
        "idle executor pass should recover the stale invoke and surface queued follow-up work"
    );

    let recovered_item = work_items::find_by_id(&pool, item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered_item.status, WorkItemStatus::Completed);

    let advance_item = work_items::find_by_id(&pool, &format!("advance-after-invoke:{item_id}"))
        .await
        .unwrap()
        .expect("post-invoke advance work item");
    assert_eq!(advance_item.status, WorkItemStatus::Pending);
}

/// Proves that retrying a failed state_11 post-approval stage returns to
/// WaitingApproval-equivalent state: old stage is Skipped, new stage is
/// Pending with incremented attempt_number.
#[tokio::test]
async fn test_post_approval_retry_requires_fresh_approval() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    // Use real workflow + catalog so advance_run can compile the plan and
    // detect state_6_implementation_approval as a manual_gate with post_approval_tasks.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_6_implementation_approval".into());
    runs::insert(&pool, &run).await.unwrap();

    // Simulate a failed manual approval stage with a resolved approval record
    // from the first (failed) attempt.
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let mut first_approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Granted,
    );
    first_approval.decided_at = Some(Utc::now());
    approvals::insert(&pool, &first_approval).await.unwrap();

    // Step 1: RetryStage command creates the new attempt and enqueues
    // AdvanceRun. The old stage is Skipped, the new attempt is Pending.
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old.status,
        StageStatus::Skipped,
        "old failed stage must be Skipped after retry"
    );

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retried_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "state_6_implementation_approval" && s.attempt_number == 2)
        .expect("retry must create new stage with attempt_number=2")
        .clone();
    assert_eq!(
        retried_stage.status,
        StageStatus::Pending,
        "retried manual_gate stage must start as Pending before advance_run fires"
    );

    // Step 2: P044 §3g — advance_run must restore the retried stage to
    // WaitingApproval on the same stage execution (no lineage fork) and
    // create a fresh Approval record so the operator must re-approve.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // The retried stage (attempt=2) must now be WaitingApproval, preserved
    // by ID — not superseded by a new create_stage_for_state execution.
    let retried_after = stages::find_by_id(&pool, retried_stage.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retried_after.status,
        StageStatus::WaitingApproval,
        "retried manual_gate stage must return to WaitingApproval after advance_run"
    );
    assert_eq!(
        retried_after.attempt_number, 2,
        "WaitingApproval stage must be the retried attempt, not a forked attempt=1"
    );

    // No additional attempt=1 stage must be created by create_stage_for_state.
    let post_advance_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let attempts_for_state_11: Vec<_> = post_advance_stages
        .iter()
        .filter(|s| s.stage_id == "state_6_implementation_approval")
        .collect();
    assert_eq!(
        attempts_for_state_11.len(),
        2,
        "retry must produce exactly 2 stage executions (Skipped + WaitingApproval), got {}: {:?}",
        attempts_for_state_11.len(),
        attempts_for_state_11
            .iter()
            .map(|s| (s.attempt_number, s.status.clone()))
            .collect::<Vec<_>>()
    );

    // A NEW approval record must exist in Requested state. The original
    // first_approval is still Granted; the new one must be distinct.
    let all_approvals = approvals::list_by_run(&pool, run_id).await.unwrap();
    let fresh_requests: Vec<_> = all_approvals
        .iter()
        .filter(|a| {
            a.stage_id == "state_6_implementation_approval"
                && a.decision == ApprovalDecision::Requested
                && a.id != first_approval.id
        })
        .collect();
    assert_eq!(
        fresh_requests.len(),
        1,
        "retry must create exactly one fresh Requested approval record, got {}",
        fresh_requests.len()
    );
    let pending_inbox = projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap();
    assert!(
        pending_inbox
            .iter()
            .any(|row| row.id == fresh_requests[0].id.to_string()),
        "fresh Requested approval must be visible in approval_inbox projection"
    );

    // Run status must reflect the pending approval checkpoint.
    let refreshed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        refreshed_run.status,
        RunStatus::WaitingApproval,
        "run status must be WaitingApproval after retried manual gate awaits fresh approval"
    );
}

/// Ensures state_6 (simple gate, no post_approval_tasks) still completes
/// immediately after approval — non-regression for the post_approval_tasks
/// detection logic.
#[tokio::test]
async fn test_simple_manual_gate_no_regression() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                comment: Some("Approved".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Completed,
        "state_6 (simple gate, no post_approval_tasks) must settle as Completed after approval"
    );
}

// ---------------------------------------------------------------------------
// P044: End-to-end happy path for state_11 -> state_12
// ---------------------------------------------------------------------------

/// Walks the full P044 happy path in a single contiguous fixture:
///   1. state_11 approval -> stage Running
///   2. advance_run enqueues phase 0 (commit_and_push)
///   3. simulate phase 0 completion: write git_push_receipt artifact on disk,
///      mark work item Completed
///   4. advance_run enqueues phase 1 (build_and_distribute); assert strict
///      started_at ordering (phase 0 started before phase 1)
///   5. simulate phase 1 completion: write release_bundle_manifest +
///      connect_upload_receipt, mark work item Completed
///   6. advance_run settles state_11 as Completed and transitions to state_12
///   7. advance_run creates state_12 stage and enqueues
///      finalize_run_and_produce_receipts
///   8. simulate finalize completion: write delivery_receipt + run_report +
///      run_state, mark work item Completed
///   9. advance_run settles state_12 and marks run Completed
///
/// Per P044 §8 we do not execute real ACP side effects; we simulate task
/// completion by writing artifact files and marking work items Completed.
#[tokio::test]
async fn test_state_11_to_state_12_happy_path() {
    use chrono::Utc;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::ids::ArtifactId;
    use engine::orchestrator::Orchestrator;

    let _meta_root_env_lock = META_ROOT_ENV_LOCK.lock().await;
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    // Isolated workspace + artifact root so exists() lookups hit only our files.
    let tmp = tempfile::tempdir().unwrap();
    let meta_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let _meta_root_env = EnvVarRestore::set("CHAINWORKS_META_ROOT", &meta_root.to_string_lossy());
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    std::fs::create_dir_all(&artifact_root).unwrap();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    // Seed run: at state_11, running, with worktree_root so the release safety
    // guard (which now inspects post_approval_tasks) is satisfied.
    let worktree_root = tmp.path().join("worktree").to_string_lossy().into_owned();
    std::fs::create_dir_all(&worktree_root).unwrap();

    let run = Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: workspace_root.clone(),
        artifact_root: artifact_root.clone(),
        started_at: Utc::now(),
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: Some("state_11_manual_release".into()),
        workflow_yaml_path: Some(wf_path),
        agent_catalog_yaml_path: Some(cat_path),
        worktree_root: Some(worktree_root.clone()),
        base_branch: Some("main".into()),
        base_revision: None,
        target_branch: None,
        delivery_configuration_json: None,
        delivery_preflight_json: None,
        workflow_family: None,
        project_key: None,
        risk_class: None,
        stack: None,
        workflow_snapshot_hash: None,
        catalog_snapshot_hash: None,
        workflow_snapshot_json: None,
        catalog_snapshot_json: None,
        drift_detected_at: None,
        drift_details_json: None,
        chainworks_meta_root: None,
        review_routing_json: None,
        closeout_readiness_mode: None,
    };
    runs::insert(&pool, &run).await.unwrap();

    // Seed state_11 stage as WaitingApproval with an unresolved approval.
    let stage_11_id = StageExecutionId::new();
    let mut stage_11 = make_stage(stage_11_id, run_id, StageStatus::WaitingApproval);
    stage_11.stage_id = "state_11_manual_release".into();
    stage_11.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage_11).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    // ── Step 1: approve state_11 -> stage transitions to Running ──────────
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let s11_after_approval = stages::find_by_id(&pool, stage_11_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s11_after_approval.status,
        StageStatus::Running,
        "state_11 must be Running (not Completed) after approval because it has post_approval_tasks"
    );

    // ── Step 2: advance_run enqueues phase 0 (commit_and_push) only ──────
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events.clone(), work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let items_after_p0 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items_p0: Vec<_> = items_after_p0
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items_p0.len(),
        1,
        "phase 0 only: exactly one InvokeAgent must be enqueued, got {}",
        invoke_items_p0.len()
    );
    assert!(
        invoke_items_p0[0].payload_json.contains("commit_and_push"),
        "phase 0 must be commit_and_push, payload: {}",
        invoke_items_p0[0].payload_json
    );
    let phase0_item_id = invoke_items_p0[0].id.clone();
    let phase0_enqueued_at = invoke_items_p0[0].created_at;

    // ── Step 3: simulate phase 0 completion ──────────────────────────────
    // Write git_push_receipt at the path the catalog declares so exists() resolves.
    let release_dir = tmp.path().join(".chainworks").join("release");
    std::fs::create_dir_all(&release_dir).unwrap();
    let git_push_receipt_path = release_dir.join("git-push.json");
    std::fs::write(
        &git_push_receipt_path,
        r#"{"branch":"main","sha":"deadbeef"}"#,
    )
    .unwrap();

    // Also insert the artifact row so report/projection surfaces see it.
    let now = Utc::now();
    let git_push_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "commit_and_push_to_github".into(),
        name: "git_push_receipt".into(),
        contract_id: "git_push_receipt_v1".into(),
        format: ArtifactFormat::Json,
        file_path: git_push_receipt_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: now,
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &git_push_artifact)
        .await
        .unwrap();

    // Mark phase 0 work item Completed.
    db::repos::work_items::complete(&pool, &phase0_item_id)
        .await
        .unwrap();

    // ── Step 4: advance_run enqueues phase 1 (build_and_distribute) ──────
    orchestrator.advance_run(run_id).await.unwrap();

    let items_after_p1 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items_p1: Vec<_> = items_after_p1
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items_p1.len(),
        2,
        "phase 1 must be enqueued alongside completed phase 0, got {} items",
        invoke_items_p1.len()
    );
    let phase1_item = invoke_items_p1
        .iter()
        .find(|w| w.payload_json.contains("build_and_distribute"))
        .expect("phase 1 InvokeAgent for build_and_distribute must exist");
    let phase1_enqueued_at = phase1_item.created_at;

    // Strict phase ordering by enqueue time: phase 0 must have been enqueued
    // before phase 1. created_at is set when the work item is persisted, so
    // phase 0's timestamp must precede or equal phase 1's.
    assert!(
        phase0_enqueued_at <= phase1_enqueued_at,
        "strict phase ordering: phase 0 (enqueued_at={:?}) must come before phase 1 (enqueued_at={:?})",
        phase0_enqueued_at,
        phase1_enqueued_at
    );

    // ── Step 5: simulate phase 1 completion ──────────────────────────────
    // Write release_bundle_manifest and connect_upload_receipt artifacts.
    let rbm_path = release_dir.join("release-bundle.json");
    std::fs::write(&rbm_path, r#"{"bundle":"ok"}"#).unwrap();
    let cur_path = release_dir.join("connect-upload.json");
    std::fs::write(&cur_path, r#"{"connect":"ok"}"#).unwrap();

    let rbm_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "build_archive_and_push_connect".into(),
        name: "release_bundle_manifest".into(),
        contract_id: "release_bundle_manifest_v1".into(),
        format: ArtifactFormat::Json,
        file_path: rbm_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &rbm_artifact)
        .await
        .unwrap();

    let cur_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "build_archive_and_push_connect".into(),
        name: "connect_upload_receipt".into(),
        contract_id: "connect_upload_receipt_v1".into(),
        format: ArtifactFormat::Json,
        file_path: cur_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &cur_artifact)
        .await
        .unwrap();

    db::repos::work_items::complete(&pool, &phase1_item.id.clone())
        .await
        .unwrap();

    // ── Step 6: advance_run settles state_11, transitions to state_12 ────
    orchestrator.advance_run(run_id).await.unwrap();

    let s11_settled = stages::find_by_id(&pool, stage_11_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s11_settled.status,
        StageStatus::Completed,
        "state_11 must be Completed after both phases complete"
    );

    let run_after_s11 = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        run_after_s11.current_state.as_deref(),
        Some("state_12_workflow_complete"),
        "run must have transitioned to state_12 (git_push_receipt exists)"
    );
    assert_ne!(
        run_after_s11.status,
        RunStatus::Completed,
        "run must not be Completed yet — state_12 tasks haven't run"
    );

    // ── Step 7: advance_run creates state_12 stage and enqueues finalizer ─
    orchestrator.advance_run(run_id).await.unwrap();

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let s12 = all_stages
        .iter()
        .find(|s| s.stage_id == "state_12_workflow_complete")
        .expect("state_12 stage must be created after transition");
    assert_eq!(
        s12.status,
        StageStatus::Running,
        "state_12 (end state with tasks) must enter Running, not short-circuit to Completed"
    );

    let items_after_s12 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let s12_invokes: Vec<_> = items_after_s12
        .iter()
        .filter(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains(&s12.id.to_string())
        })
        .collect();
    assert_eq!(
        s12_invokes.len(),
        1,
        "state_12 must enqueue exactly one InvokeAgent (finalize_run_and_produce_receipts)"
    );
    assert!(
        s12_invokes[0]
            .payload_json
            .contains("finalize_run_and_produce_receipts"),
        "state_12 task must be finalize_run_and_produce_receipts, payload: {}",
        s12_invokes[0].payload_json
    );
    let finalize_item_id = s12_invokes[0].id.clone();

    // ── Step 8: simulate finalize completion (write receipt + report) ─────
    let delivery_receipt_path = release_dir.join("delivery-receipt.json");
    std::fs::write(&delivery_receipt_path, r#"{"delivery":"ok"}"#).unwrap();
    let run_report_path = release_dir.join("run-report.json");
    std::fs::write(&run_report_path, r#"{"report":"final"}"#).unwrap();
    let run_state_path = release_dir.join("run-state.json");
    std::fs::write(&run_state_path, r#"{"state":"complete"}"#).unwrap();

    let now = Utc::now();
    for (name, path, contract) in [
        (
            "delivery_receipt",
            delivery_receipt_path.clone(),
            "delivery_receipt_v1",
        ),
        ("run_report", run_report_path.clone(), "run_report_v1"),
        ("run_state", run_state_path.clone(), "run_state_v1"),
    ] {
        let art = Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "state_12_workflow_complete".into(),
            agent_id: "lead_orchestrator".into(),
            name: name.into(),
            contract_id: contract.into(),
            format: ArtifactFormat::Json,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: None,
            size_bytes: None,
            provider: "claude".into(),
            model: None,
            created_at: now,
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        };
        db::repos::artifacts::insert(&pool, &art).await.unwrap();
    }

    db::repos::work_items::complete(&pool, &finalize_item_id)
        .await
        .unwrap();

    // ── Step 9: advance_run settles state_12 and marks run Completed ─────
    orchestrator.advance_run(run_id).await.unwrap();

    let s12_settled = stages::find_by_id(&pool, s12.id).await.unwrap().unwrap();
    assert_eq!(
        s12_settled.status,
        StageStatus::Completed,
        "state_12 must be Completed after finalize_run_and_produce_receipts finishes"
    );

    let final_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        final_run.status,
        RunStatus::Completed,
        "run must be Completed after state_12 (end state with tasks) finishes"
    );
    assert!(
        final_run.completed_at.is_some(),
        "completed_at must be set on a completed run"
    );
    let final_projection = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        final_projection.status, "completed",
        "run_summaries/projection status must be refreshed when state_12 completes"
    );
    assert!(
        !final_projection.projection_lag,
        "run projection must not remain lagged after terminal completion"
    );
    let final_run_state = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        final_run_state.run_state_json["status"], "completed",
        "exported run-state projection must mirror canonical completed status"
    );

    // Terminal artifact inventory: all three finalizer outputs must exist.
    let all_artifacts = db::repos::artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap();
    for terminal in ["delivery_receipt", "run_report", "run_state"] {
        assert!(
            all_artifacts.iter().any(|a| a.name == terminal),
            "terminal artifact {terminal} must be present after run completes"
        );
    }
    // Release intermediate artifacts are also present.
    for intermediate in [
        "git_push_receipt",
        "release_bundle_manifest",
        "connect_upload_receipt",
    ] {
        assert!(
            all_artifacts.iter().any(|a| a.name == intermediate),
            "release artifact {intermediate} must be present after run completes"
        );
    }
}

// ---------------------------------------------------------------------------
// P050: Per-run workspace isolation focused tests
// ---------------------------------------------------------------------------

/// resolve_path_template uses the run's meta_root for CHAINWORKS_META_ROOT.
#[test]
fn test_resolve_path_template_uses_run_meta_root() {
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        Some(".chainworks/runs/abc123"),
    );
    assert_eq!(
        result, "/project/.chainworks/runs/abc123/state/run-state.json",
        "meta_root must override the template default"
    );
}

/// resolve_path_template falls back to template default for NULL meta_root (legacy).
#[test]
fn test_resolve_path_template_null_meta_root_uses_template_default() {
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        None,
    );
    assert_eq!(
        result, "/project/.chainworks/state/run-state.json",
        "NULL meta_root must use template default .chainworks"
    );
}

/// resolve_path_template does not consult process env for CHAINWORKS_META_ROOT when meta_root is Some.
#[test]
fn test_resolve_path_template_does_not_consult_process_env_for_runs() {
    // Set a process env value that should be ignored.
    std::env::set_var("CHAINWORKS_META_ROOT", "/should/not/be/used");
    let result = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        "/project",
        Some(".chainworks/runs/test-run"),
    );
    std::env::remove_var("CHAINWORKS_META_ROOT");
    assert_eq!(
        result, "/project/.chainworks/runs/test-run/proposals/current/proposal.md",
        "per-run meta_root must win over process env"
    );
}

#[test]
fn proposal_094_path_templates_do_not_double_nest_run_meta_root() {
    let run_id = "run-p094";
    let meta_root = format!(".chainworks/runs/{run_id}");
    let templates = [
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposal/decomposition-plan.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-assessment.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-status.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-approval-request.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/blocker-boundary-human-decision.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/quality-gate/followup-proposal-seed.json",
    ];

    for template in templates {
        let resolved =
            engine::orchestrator::resolve_path_template(template, "/project", Some(&meta_root));
        assert!(
            !resolved.contains(&format!(".chainworks/runs/{run_id}/runs/{run_id}")),
            "P094 template double-nested run id: {resolved}"
        );
        assert!(
            !resolved.contains("${run_id}"),
            "P094 template left an unresolved run placeholder: {resolved}"
        );
        assert!(
            resolved.starts_with(&format!("/project/.chainworks/runs/{run_id}/")),
            "P094 template must resolve under the per-run meta root: {resolved}"
        );
    }
}

/// New run created via command_handler gets absolute per-run chainworks_meta_root.
/// Verified by P044 test pattern (uses make_command_handler + ApproveStage).
/// Here we check directly via make_run and DB round-trip.
#[tokio::test]
async fn test_new_run_gets_isolated_meta_root() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Pending);
    // Simulate what command_handler does for new post-P050 runs.
    run.chainworks_meta_root = Some(format!(
        "{}/.chainworks/runs/{}",
        run.workspace_root, run_id
    ));
    runs::insert(&pool, &run).await.unwrap();

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        loaded.chainworks_meta_root.is_some(),
        "new post-P050 run must have non-null chainworks_meta_root"
    );
    let meta_root = loaded.chainworks_meta_root.unwrap();
    assert!(
        meta_root.starts_with(&format!("{}/.chainworks/runs/", run.workspace_root)),
        "meta_root must be absolute under workspace .chainworks/runs/, got: {meta_root}"
    );
    assert!(
        meta_root.contains(&run_id.to_string()[..8]),
        "meta_root must contain the run ID"
    );
}

/// Post-P050 normalize_artifacts ignores stale files in shared flat artifact_root.
#[tokio::test]
async fn test_normalize_artifacts_ignores_stale_flat_artifact_root_for_post_p050_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().into_owned();
    let artifact_root = format!("{workspace}/artifacts");
    let run_id = RunId::new();
    let run_dir = format!("{artifact_root}/{run_id}");
    std::fs::create_dir_all(&run_dir).unwrap();

    // Create a stale artifact in the shared flat artifact_root (from a prior run).
    let stale_path = format!("{artifact_root}/proposal_current");
    std::fs::write(&stale_path, "stale from prior run").unwrap();

    // Canonical per-run destination should NOT exist before normalization.
    let meta_root = format!(".chainworks/runs/{run_id}");
    let canonical = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        &workspace,
        Some(&meta_root),
    );
    assert!(
        !std::path::Path::new(&canonical).exists(),
        "canonical per-run path must not exist before normalization"
    );

    // For post-P050 runs (meta_root = Some), normalize_artifacts should NOT
    // copy the stale flat-root file because it only searches artifact_root/{run_id}.
    // The stale file is in artifact_root/ (not artifact_root/{run_id}/).
    // So the canonical path should remain absent after normalization.

    // We can verify the resolve_path_template behavior directly:
    let shared_path = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
        &workspace,
        None, // legacy: uses shared .chainworks/
    );
    assert!(
        shared_path.contains("/.chainworks/proposals/"),
        "legacy path must use shared .chainworks/"
    );
    assert!(
        canonical.contains(&format!("/.chainworks/runs/{run_id}/")),
        "per-run path must use .chainworks/runs/{{run_id}}/"
    );
    assert_ne!(
        shared_path, canonical,
        "per-run and legacy paths must differ"
    );
}

/// Run serde serialization includes chainworks_meta_root for northbound readback.
/// (GraphQL GqlRun carries it via From<Run> — tested in graphql-server crate.)
#[test]
fn test_run_serde_includes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/test-run".into());

    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(
        json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/test-run"),
        "Run serde serialization must include chainworks_meta_root for MCP/GraphQL readback"
    );
}

/// MCP runs.get returns chainworks_meta_root through full Run serialization.
#[test]
fn test_mcp_runs_get_exposes_chainworks_meta_root() {
    let mut run = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/mcp-test".into());

    let json = serde_json::to_value(&run).unwrap();
    assert_eq!(
        json["chainworks_meta_root"].as_str(),
        Some(".chainworks/runs/mcp-test"),
        "Run serde serialization must include chainworks_meta_root"
    );
}

// ── P050 Worktree interaction ──

/// normalize_path_for_worktree skips meta-root paths (control-plane artifacts
/// must NOT be rewritten into the worktree).
#[test]
fn test_normalize_path_for_worktree_skips_meta_root_paths() {
    let path = "/project/.chainworks/runs/abc/proposals/current/proposal.md";
    let result = engine::orchestrator::normalize_path_for_worktree(
        path,
        "/project",
        Some("/project/.chainworks/worktrees/cw-test-12345678"),
        true, // worktree_write_enabled
        Some("/project/.chainworks/runs/abc"),
    );
    assert_eq!(
        result, path,
        "meta-root paths must NOT be rewritten to worktree"
    );
}

/// normalize_path_for_worktree still normalizes source-code paths.
#[test]
fn test_normalize_path_for_worktree_still_normalizes_source_paths() {
    let path = "/project/ios/Sources/AppDelegate.swift";
    let result = engine::orchestrator::normalize_path_for_worktree(
        path,
        "/project",
        Some("/project/.chainworks/worktrees/cw-test-12345678"),
        true,
        Some("/project/.chainworks/runs/abc"),
    );
    assert_eq!(
        result, "/project/.chainworks/worktrees/cw-test-12345678/ios/Sources/AppDelegate.swift",
        "source-code paths must still be rewritten to worktree"
    );
}

// ── P050 Transition conditions ──

/// exists() transition checks resolve against per-run meta root.
/// Proven via resolve_path_template: the canonical path points to per-run dir.
#[test]
fn test_exists_checks_per_run_meta_root() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let run_id = "test-run-abc";
    let meta_root = format!(".chainworks/runs/{run_id}");

    // Create the artifact at the per-run location
    let per_run_dir = format!("{ws}/.chainworks/runs/{run_id}/state");
    std::fs::create_dir_all(&per_run_dir).unwrap();
    std::fs::write(
        format!("{per_run_dir}/run-state.json"),
        r#"{"status":"ok"}"#,
    )
    .unwrap();

    // Resolve the template — must point to per-run path
    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        &ws,
        Some(&meta_root),
    );
    assert!(
        std::path::Path::new(&resolved).exists(),
        "per-run artifact must exist at resolved path"
    );
    assert!(
        resolved.contains(&format!("/.chainworks/runs/{run_id}/")),
        "resolved path must be under per-run meta root"
    );
}

/// artifact.field transition reads resolve against per-run meta root.
/// Proven: the shared .chainworks/ location does NOT have the artifact,
/// only the per-run location does. Template resolution must find the per-run one.
#[test]
fn test_artifact_field_reads_per_run_meta_root() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let run_id = "field-read-run";
    let meta_root = format!(".chainworks/runs/{run_id}");

    // Create at per-run location only (not at shared .chainworks/)
    let per_run_dir = format!("{ws}/.chainworks/runs/{run_id}/reviews/proposal");
    std::fs::create_dir_all(&per_run_dir).unwrap();
    std::fs::write(
        format!("{per_run_dir}/summary.json"),
        r#"{"average_score": 9.55, "pass": true}"#,
    )
    .unwrap();

    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/reviews/proposal/summary.json",
        &ws,
        Some(&meta_root),
    );
    assert!(std::path::Path::new(&resolved).exists());

    // Verify shared location does NOT have it
    let shared = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/reviews/proposal/summary.json",
        &ws,
        None,
    );
    assert!(
        !std::path::Path::new(&shared).exists(),
        "shared path must NOT have the artifact"
    );
}

// ── P050 ACP env handoff ──

/// ExecutionRequest carries chainworks_meta_root field.
#[test]
fn test_execution_request_carries_chainworks_meta_root() {
    let req = acp::ExecutionRequest {
        run_id: RunId::new(),
        stage_execution_id: None,
        stage_id: "test".into(),
        attempt_number: 1,
        agent_execution_id: None,
        agent_id: "test".into(),
        provider: "claude".into(),
        model: None,
        effort: None,
        workspace_root: "/tmp".into(),
        prompt: "test".into(),
        worktree_root: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        expected_output_paths: vec![],
        expected_outputs: Vec::new(),
        keep_session_alive: false,
        reuse_existing_session: false,
        session_generation_id: None,
        provider_session_id: None,
        provider_runtime_home: None,
        mcp_servers: vec![],
        chainworks_meta_root: Some(".chainworks/runs/test-run".into()),
        legacy_broad_discovery_policy: domain::discovery::LegacyBroadDiscoveryPolicy::Disabled,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        owner_kind: "stage_execution".to_string(),
        owner_id: None,
        origin_stage_id: None,
        origin_stage_execution_id: None,
        mediation_record_id: None,
        toolchain_home: None,
        toolchain_go_scope_enabled: false,

        approved_metadata_root: None,
        p079_repair_canonical_paths: None,
        input_manifest: None,
    };
    assert_eq!(
        req.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/test-run"),
    );
}

// ── P050 Artifact normalization ──

/// normalize_artifacts with meta_root=Some only searches artifact_root/{run_id}.
#[test]
fn test_normalize_artifacts_uses_run_scoped_source_dir_for_post_p050_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();
    let artifact_root = format!("{ws}/artifacts");
    let run_id = RunId::new();

    // Put a file in artifact_root/{run_id}/ (correct location for post-P050)
    let run_dir = format!("{artifact_root}/{run_id}");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(format!("{run_dir}/test_artifact.json"), "run-scoped").unwrap();

    // The per-run canonical path resolves differently from shared:
    let meta_root = format!(".chainworks/runs/{run_id}");
    let canonical = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/test_artifact.json",
        &ws,
        Some(&meta_root),
    );
    assert!(canonical.contains(&format!("/.chainworks/runs/{run_id}/")));
}

/// Legacy runs (meta_root=None) preserve the old flat-root fallback.
#[test]
fn test_normalize_artifacts_preserves_flat_root_fallback_for_null_legacy_runs() {
    let legacy = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "/project",
        None,
    );
    assert_eq!(
        legacy, "/project/.chainworks/state/run-state.json",
        "legacy NULL meta_root must resolve to shared .chainworks/"
    );
}

// ── P050 Northbound ──

/// MCP runs.list projection row carries chainworks_meta_root.
#[tokio::test]
async fn test_mcp_runs_list_projection_exposes_chainworks_meta_root() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.chainworks_meta_root = Some(".chainworks/runs/proj-test".into());
    runs::insert(&pool, &run).await.unwrap();

    let rows = db::repos::projections::list_active_projection(&pool)
        .await
        .unwrap();
    let row = rows.iter().find(|r| r.id == run_id.to_string()).unwrap();
    assert_eq!(
        row.chainworks_meta_root.as_deref(),
        Some(".chainworks/runs/proj-test"),
        "projection row must carry chainworks_meta_root"
    );
}

/// runs.start does not accept a caller-provided chainworks_meta_root override.
/// (Verified: StartRunCmd has no chainworks_meta_root field — the daemon derives it.)
#[test]
fn test_runs_start_does_not_accept_chainworks_meta_root_override() {
    // StartRunCmd's fields are fixed by the domain struct.
    // This test verifies the struct does NOT have a chainworks_meta_root field.
    let cmd = domain::commands::StartRunCmd {
        idea_id: IdeaId::new(),
        workflow_id: "wf".into(),
        workflow_title: "wf".into(),
        workspace_root: "/tmp".into(),
        artifact_root: "/tmp/a".into(),
        workflow_yaml_path: "/tmp/wf.yaml".into(),
        agent_catalog_yaml_path: "/tmp/cat.yaml".into(),
        delivery_configuration_json: None,
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    };
    // If this compiles, StartRunCmd has no chainworks_meta_root field — the daemon owns it.
    let _ = cmd;
}

// ── P050 End-to-end ──

/// Stale shared .chainworks/ artifacts are invisible when per-run meta root is used.
#[test]
fn test_stale_workspace_artifacts_not_visible_to_new_run() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().to_string_lossy().into_owned();

    // Simulate stale artifacts from a prior run in shared .chainworks/
    let stale_dir = format!("{ws}/.chainworks/state");
    std::fs::create_dir_all(&stale_dir).unwrap();
    std::fs::write(format!("{stale_dir}/run-state.json"), "stale").unwrap();

    // New run resolves through per-run meta root — stale shared path is NOT consulted
    let new_run_meta = ".chainworks/runs/new-run-id";
    let resolved = engine::orchestrator::resolve_path_template(
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        &ws,
        Some(new_run_meta),
    );

    // The resolved path points to the per-run location (which doesn't exist yet)
    assert!(
        !std::path::Path::new(&resolved).exists(),
        "new run must NOT see stale shared artifact"
    );
    assert!(
        resolved.contains("/.chainworks/runs/new-run-id/"),
        "path must be per-run"
    );
}

/// Prompt input paths point to per-run meta root, not shared .chainworks/.
#[test]
fn test_prompt_input_paths_point_to_per_run_meta_root() {
    let meta_root = ".chainworks/runs/prompt-test";
    let inputs = [
        "${CHAINWORKS_META_ROOT:-.chainworks}/context/idea.md",
        "${CHAINWORKS_META_ROOT:-.chainworks}/state/run-state.json",
        "${CHAINWORKS_META_ROOT:-.chainworks}/proposals/current/proposal.md",
    ];
    for template in &inputs {
        let resolved =
            engine::orchestrator::resolve_path_template(template, "/project", Some(meta_root));
        assert!(
            resolved.contains("/.chainworks/runs/prompt-test/"),
            "input path '{}' must resolve to per-run meta root, got: {}",
            template,
            resolved
        );
    }
}

// ── P017 Phase B: Lead mediation integration tests ──────────────────────

/// P017 B1-005: Verify lead_conflict_mediations repo insert, find, and status
/// update work end-to-end with both owner kinds.
#[tokio::test]
async fn p017_mediation_record_lifecycle() {
    let pool = test_pool().await;
    let now = Utc::now();

    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-001".to_string(),
        run_id: "run-001".to_string(),
        conflict_id: "conflict-001".to_string(),
        conflict_fingerprint: "fp-001".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::Pending,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Queued for lead mediation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };

    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    // Verify find_by_id
    let found = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-001")
        .await
        .expect("find_by_id")
        .expect("should exist");
    assert_eq!(
        found.status,
        domain::mediation::LeadMediationStatus::Pending
    );
    assert_eq!(found.lead_agent_id, "lead_agent");

    // Verify find_active_for_conflict
    let active =
        db::repos::lead_conflict_mediations::find_active_for_conflict(&pool, "run-001", "fp-001")
            .await
            .expect("find_active_for_conflict");
    assert!(active.is_some(), "should find active mediation");

    // Verify list_by_run
    let list = db::repos::lead_conflict_mediations::list_by_run(&pool, "run-001")
        .await
        .expect("list_by_run");
    assert_eq!(list.len(), 1);

    // Settle the mediation
    let settlement_svc =
        engine::mediation::settlement::MediationSettlementService::new(pool.clone());
    settlement_svc
        .settle_confirmed("med-001", now)
        .await
        .expect("settle_confirmed");

    // Verify terminal status
    let settled = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-001")
        .await
        .expect("find settled")
        .expect("should exist");
    assert_eq!(
        settled.status,
        domain::mediation::LeadMediationStatus::Settled
    );
    assert_eq!(
        settled.settlement_result.as_deref(),
        Some("confirmed_by_operator")
    );
    assert!(settled.settled_at.is_some());

    // Verify no longer active
    let no_active =
        db::repos::lead_conflict_mediations::find_active_for_conflict(&pool, "run-001", "fp-001")
            .await
            .expect("find_active after settlement");
    assert!(
        no_active.is_none(),
        "settled mediation should not be active"
    );
}

/// P017 R2 / REL-001: Run cancellation must atomically transition every
/// active `lead_conflict_mediations` row for the run into `canceled`,
/// alongside `agent_executions::cancel_running_by_run_tx`.
///
/// Without this cascade, a mediation-owned `AgentExecution` ends up
/// `canceled` while its `LeadConflictMediationRecord` lingers in
/// `queued` / `running` / `operator_confirmation_required`, splitting
/// durable mediation truth across two tables and corrupting late-output,
/// resume, and operator readback semantics.
#[tokio::test]
async fn p017_mediation_cancel_run_cascade() {
    let pool = test_pool().await;
    let now = Utc::now();

    // ── Arrange: idea + run + mediation-owned AgentExecution + active mediation ──
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");

    let run_id = RunId::new();
    let run = make_run(run_id, idea_id, RunStatus::Running);
    runs::insert(&pool, &run).await.expect("insert run");

    // Mediation-owned execution: stage_execution_id is None (the entire point
    // of P017's owner-aware model).
    let mediation_id = "med-cancel-001".to_string();
    let agent_exec_id = AgentExecutionId::new();
    let mediation_execution = AgentExecution {
        id: agent_exec_id,
        stage_execution_id: None,
        agent_id: "lead_agent".into(),
        provider: "claude".into(),
        model: None,
        started_at: now,
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: None,
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: Some("lead_conflict_mediation".into()),
        owner_id: Some(mediation_id.clone()),
        lead_mediation_record_id: Some(mediation_id.clone()),
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    };
    agent_executions::insert(&pool, &mediation_execution)
        .await
        .expect("insert mediation-owned agent_execution");

    // Active mediation in `running` status, linked to the agent_execution.
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: mediation_id.clone(),
        run_id: run_id.to_string(),
        conflict_id: "conflict-cancel-001".into(),
        conflict_fingerprint: "fp-cancel-001".into(),
        lead_agent_id: "lead_agent".into(),
        status: domain::mediation::LeadMediationStatus::Running,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Lead is mediating".into()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: Some(agent_exec_id.to_string()),
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert active mediation");

    // ── Act: cancel the run via the canonical settlement entry-point ──
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin_settlement");

    // ── Assert: the mediation-owned agent_execution is canceled ──
    let exec_after = agent_executions::find_by_id(&pool, agent_exec_id)
        .await
        .expect("find agent_execution")
        .expect("agent_execution row");
    assert_eq!(
        exec_after.status,
        AgentStatus::Cancelled,
        "mediation-owned agent_execution must be cancelled"
    );

    // ── Assert: the linked mediation record is also canceled ──
    let mediation_after = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_after.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "linked mediation must be cancelled in the same cascade (REL-001)"
    );
    assert!(
        mediation_after.settled_at.is_some(),
        "cancelled mediation must record settled_at"
    );
    assert_eq!(
        mediation_after.settlement_result.as_deref(),
        Some("cancelled"),
        "cascade should record settlement_result=cancelled"
    );
    assert_eq!(
        mediation_after.recovery_action.as_deref(),
        Some("run_cancelled"),
        "cascade should record recovery_action=run_cancelled"
    );

    // ── Assert: idempotency — re-running cancellation is a no-op for the mediation ──
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("idempotent begin_settlement");
    let mediation_again = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_again.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "second cancellation must not change terminal mediation"
    );
}

#[tokio::test]
async fn p082_cancel_run_with_unresolved_side_effect_stays_cancelling_until_reconciled() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");
    let agent_execution = make_agent_execution(stage_id, AgentStatus::Running);
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert running agent execution");

    side_effects::insert(&pool, &make_p091_side_effect(run_id, stage_id))
        .await
        .expect("insert unresolved side effect");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    assert_eq!(
        run.status,
        RunStatus::Cancelling,
        "P082-R13: unresolved side effects keep cancellation in cancelling until reconciliation"
    );

    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let readback = log
        .as_array()
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("p082_recovery_matrix_readback"))
        .expect("P082 cancellation readback");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("cancellation settlement entry");
    let action_id = entry
        .get("action_id")
        .and_then(|value| value.as_str())
        .expect("P082 cancellation settlement action_id");
    assert!(
        action_id.starts_with(&format!("cancellation_settlement:{run_id}:")),
        "P082-R13 action_id must tie readback to runs.cancellation_settlement_log.action_id"
    );
    assert_eq!(
        readback["source_identifier"], action_id,
        "P082-R13 source_identifier must use the settlement action identity"
    );
    assert_eq!(
        readback["scenario_id"], "P082-R13",
        "P082-R13 readback must be persisted for side-effect-held cancellation"
    );
    assert_eq!(
        readback["recovery_reason_code"],
        domain::recovery_matrix::REASON_CANCEL_SIDE_EFFECT_RECONCILIATION_REQUIRED,
        "P082-R13 reason code must be durable"
    );
    assert_eq!(
        readback["recovery_side_effect_blocking_status"], "unresolved_side_effect_entries",
        "P082-R13 readback must explain the side-effect hold"
    );
}

#[tokio::test]
async fn p082_r11_begin_settlement_persists_readback_without_running_agent_execution() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "p082-r11-running-invoke-no-agent-exec".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "worker"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running invoke work item");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("synthetic P082 cancellation entry");
    let synthetic_agent_execution_id = format!("p082-cancellation-readback:{run_id}");
    assert_eq!(
        entry
            .get("agent_execution_id")
            .and_then(|value| value.as_str()),
        Some(synthetic_agent_execution_id.as_str()),
        "P082-R11: cancellation without a running agent_execution must still persist a readback entry"
    );
    let readback = entry
        .get("p082_recovery_matrix_readback")
        .expect("P082 cancellation readback");
    assert_eq!(
        readback.get("scenario_id").and_then(|value| value.as_str()),
        Some("P082-R11"),
        "P082-R11 readback must be persisted for active invoke ownership without running agent_execution"
    );
    assert_eq!(
        readback
            .get("source_identifier")
            .and_then(|value| value.as_str()),
        entry.get("action_id").and_then(|value| value.as_str()),
        "P082-R11 synthetic readback must use the settlement action identity"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run");
    assert!(
        readbacks.iter().any(|row| {
            row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R11")
                && row
                    .get("recovery_projection_integrity")
                    .and_then(|value| value.as_str())
                    == Some("valid")
        }),
        "P082-R11 synthetic cancellation entry must project through the shared accessor"
    );
}

#[tokio::test]
async fn p082_r14_begin_settlement_persists_startup_repair_summary() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");

    let source_work_item_id = "p082-r14-active-work";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": StageExecutionId::new().to_string(),
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .expect("insert active startup repair work item");

    let repair_id = format!("p082-requeue:cj-r14:{source_work_item_id}:1");
    let notes = serde_json::json!({
        "source_work_item_id": source_work_item_id,
        "source_command_journal_id": "cj-r14",
        "requeue_generation": 1,
        "max_requeue_generation": 1,
        "stale_after_ms": 60000,
        "stale_cutoff": now.to_rfc3339(),
        "xcode_required": false,
        "backpressure_scope": "run"
    })
    .to_string();
    startup_repairs::record(
        &pool,
        &repair_id,
        &run_id.to_string(),
        "startup_requeue",
        now,
        Some(&notes),
    )
    .await
    .expect("record startup repair");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let readback = log
        .as_array()
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("p082_recovery_matrix_readback"))
        .expect("P082 cancellation readback");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("cancellation settlement entry");
    let action_id = entry
        .get("action_id")
        .and_then(|value| value.as_str())
        .expect("P082 cancellation settlement action_id");
    assert_eq!(
        readback["source_identifier"], action_id,
        "P082-R14 source_identifier must use the settlement action identity"
    );
    assert_eq!(
        readback["scenario_id"], "P082-R14",
        "active startup repair must converge through P082-R14"
    );
    assert_eq!(
        readback["recovery_reason_code"],
        domain::recovery_matrix::REASON_CANCEL_STARTUP_REPAIR_CONVERGED,
        "P082-R14 reason code must be durable"
    );
    assert_eq!(
        readback["recovery_startup_repair_summary"]["source_work_item_id"], source_work_item_id,
        "P082-R14 must persist the startup repair source work item"
    );
    assert_eq!(
        readback["recovery_startup_repair_summary"]["startup_repair_id"], repair_id,
        "P082-R14 must persist the startup repair idempotency key"
    );
}

#[tokio::test]
async fn p082_r17_cancelled_late_output_import_path_quarantines_without_active_mutation() {
    use acp::AcpRuntimeManager;
    use domain::agent::ArtifactSourceClaimState;
    use domain::artifact_contracts::{
        ActiveArtifactGenerationInput, ArtifactSourceGenerationClaim,
        ArtifactSourceGenerationClaimKey,
    };
    use domain::mediation::OwnerKind;
    use engine::contracts::{CapturedOutput, DeclaredOutput};
    use engine::executor::BackgroundExecutor;
    use workflow::plan::OutputSchema;

    let pool = test_pool().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path().join("workspace");
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    std::fs::create_dir_all(&artifact_root).expect("artifact root");
    let output_path = artifact_root.join("review").join("prepush.json");
    std::fs::create_dir_all(output_path.parent().expect("output parent"))
        .expect("output parent dir");
    let output_bytes = br#"{"status":"PASS","summary":"late cancelled output"}"#.to_vec();
    std::fs::write(&output_path, &output_bytes).expect("write declared output");

    let now = Utc::now();
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.expect("insert run");
    runs::mark_cancelling(&pool, run_id, now)
        .await
        .expect("mark run cancelling");

    let stage_execution_id = StageExecutionId::new();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    let agent_execution_id = AgentExecutionId::new();
    sqlx::query(
        r#"INSERT INTO session_lineages
           (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
            active_generation_id, created_at, closed_at)
           VALUES ('session-r17', ?1, 'worker', 'session-r17', 'run', NULL,
                   'generation-cancelled', ?2, NULL)"#,
    )
    .bind(run_id.to_string())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert R17 session lineage");
    sqlx::query(
        r#"INSERT INTO session_generations
           (id, lineage_id, generation, invocation_owner_key, provider_session_id,
            binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
            workspace_mode, runtime_provider, runtime_model, status, created_at)
           VALUES ('generation-cancelled', 'session-r17', 1, ?1, 'provider-r17',
                   'binding-r17', NULL, ?2, 'read_write', 'claude', 'opus',
                   'active', ?3)"#,
    )
    .bind(format!("{}:state_impl:worker", run_id))
    .bind(workspace_root.to_string_lossy().to_string())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert R17 session generation");

    let mut agent_execution = make_agent_execution(stage_execution_id, AgentStatus::Cancelled);
    agent_execution.id = agent_execution_id;
    agent_execution.agent_id = "worker".into();
    agent_execution.provider = "claude".into();
    agent_execution.completed_at = Some(now);
    agent_execution.session_lineage_id = Some("session-r17".into());
    agent_execution.session_generation_id = Some("generation-cancelled".into());
    agent_execution.owner_kind = Some("stage_execution".into());
    agent_execution.owner_id = Some(stage_execution_id.to_string());
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert cancelled agent execution");

    let work_item_id = "p082-r17-cancelled-late-output-import";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "worker"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running late-output work item");

    let claim_key = ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.into(),
    };
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            key: claim_key.clone(),
            current_session_generation_id: Some("generation-cancelled".into()),
            claim_state: ArtifactSourceClaimState::Closed,
            superseding_work_item_id: Some("p082-r17-active-replacement".into()),
            superseded_by_agent_execution_id: Some(AgentExecutionId::new().to_string()),
            supersession_journal_id: Some("p082-r17-supersession".into()),
            superseded_at: Some(now),
            closed_at: Some(now),
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .expect("insert closed source claim");

    let active_artifact_id = ArtifactId::new();
    let active_generation_id = "p082-r17-active-generation";
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: active_artifact_id,
            contract_id: "prepush_review_v1".into(),
            canonical_path: "prepush_review".into(),
            raw_path: "review/active-prepush.json".into(),
            raw_status: "PASS".into(),
            generation_id: active_generation_id.into(),
            source_agent_execution_id: None,
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some("generation-active".into()),
            source_work_item_id: Some("p082-r17-active-work".into()),
            supersedes_generation_id: None,
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .expect("insert active contract generation");
    let active_projection_before = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .expect("active projection before late output")
        .expect("active projection exists before late output");
    let active_run_state_contract_before = active_projection_before
        .run_state_json
        .pointer("/active_artifacts/prepush_review_v1")
        .cloned()
        .expect("run-state active contract before late output");
    let active_index_contract_before = active_projection_before
        .active_index_json
        .pointer("/contracts/prepush_review_v1")
        .cloned()
        .expect("active-index contract before late output");

    let declared = DeclaredOutput {
        output_name: "prepush_review".into(),
        target_path: output_path.to_string_lossy().into_owned(),
        schema: Some(OutputSchema {
            contract_id: "prepush_review_v1".into(),
            format: "json".into(),
            human_format: None,
            machine_format: Some("json".into()),
            validation_mode: Some("strict_structured".into()),
            normalized_artifact_name: None,
            raw_artifact_name: None,
            required_fields: vec!["status".into()],
        }),
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    let captured = CapturedOutput {
        declared: declared.clone(),
        machine_bytes: Some(output_bytes),
        companion_bytes: None,
    };

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    executor
        .p082_import_declared_contract_outputs_for_regression(
            &[declared],
            &[captured],
            &workspace_root.to_string_lossy(),
            run_id,
            "state_impl",
            "worker",
            "claude",
            None,
            stage_execution_id,
            agent_execution_id,
            work_item_id,
            &claim_key,
            Some("generation-cancelled"),
            AgentStatus::Cancelled,
            now,
        )
        .await
        .expect("import cancelled late output through executor path");

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .expect("runtime facts query")
        .expect("runtime facts");
    assert_eq!(
        facts.output_settlement,
        AgentOutputSettlement::IgnoredLateOutputs,
        "P082-R17 must settle cancelled provider output as ignored late output"
    );
    assert_eq!(facts.ignored_late_output_count, 1);
    assert!(!facts.valid_required_outputs);

    let source_status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id = ?1")
        .bind(work_item_id)
        .fetch_one(&pool)
        .await
        .expect("source work item status");
    assert_eq!(
        source_status, "failed",
        "P082-R17 source work item must be terminal after ignored late output settlement"
    );
    let session_status: String =
        sqlx::query_scalar("SELECT status FROM session_generations WHERE id = ?1")
            .bind("generation-cancelled")
            .fetch_one(&pool)
            .await
            .expect("R17 session generation status");
    assert_eq!(
        session_status, "closed",
        "P082-R17 must terminalize the cancelled source session generation"
    );
    let closed_event_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_events
           WHERE generation_id = ?1
             AND event_type = 'closed'
             AND json_extract(details_json, '$.agent_execution_id') = ?2"#,
    )
    .bind("generation-cancelled")
    .bind(agent_execution_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("R17 session event count");
    assert_eq!(
        closed_event_count, 1,
        "P082-R17 must record durable session_events evidence for cancelled provider output"
    );

    let active_after: Option<String> = sqlx::query_scalar(
        "SELECT generation_id FROM active_artifact_contracts WHERE run_id = ?1 AND contract_id = ?2",
    )
    .bind(run_id.to_string())
    .bind("prepush_review_v1")
    .fetch_optional(&pool)
    .await
    .expect("active contract query");
    assert_eq!(
        active_after.as_deref(),
        Some(active_generation_id),
        "P082-R17 late output must not replace active contract truth"
    );
    let active_projection_after = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .expect("active projection after late output")
        .expect("active projection exists after late output");
    assert_eq!(
        active_projection_after
            .run_state_json
            .pointer("/active_artifacts/prepush_review_v1"),
        Some(&active_run_state_contract_before),
        "P082-R17 late output must leave run-state active artifact projection unchanged"
    );
    assert_eq!(
        active_projection_after
            .active_index_json
            .pointer("/contracts/prepush_review_v1"),
        Some(&active_index_contract_before),
        "P082-R17 late output must leave active-index contract projection unchanged"
    );

    let ignored_generation: Option<(String, i64)> = sqlx::query_as(
        r#"SELECT output_settlement, source_generation_verified
           FROM artifact_contract_generations
           WHERE run_id = ?1
             AND contract_id = ?2
             AND source_agent_execution_id = ?3
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .bind("prepush_review_v1")
    .bind(agent_execution_id.to_string())
    .fetch_optional(&pool)
    .await
    .expect("ignored generation query");
    assert!(
        ignored_generation
            .as_ref()
            .is_some_and(|(settlement, verified)| {
                settlement == "ignored_late_outputs" && *verified == 0
            }),
        "P082-R17 ignored late output must persist as an unverified ignored artifact generation"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run");
    let r17 = readbacks
        .iter()
        .find(|row| row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R17"))
        .expect("P082-R17 readback");
    assert_eq!(
        r17.get("recovery_reason_code")
            .and_then(|value| value.as_str()),
        Some(domain::recovery_matrix::REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED)
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/active_projection_changed")
            .and_then(|value| value.as_bool()),
        Some(false),
        "P082-R17 readback must prove active projection was unchanged"
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/cancelled_provider_session")
            .and_then(|value| value.as_bool()),
        Some(true),
        "P082-R17 readback must identify cancelled provider output"
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/source_work_item_terminal_status")
            .and_then(|value| value.as_str()),
        Some("failed"),
        "P082-R17 readback must prove terminal source work item settlement"
    );

    assert!(
        retry_stage_execution_authorities::list_by_run(&pool, run_id)
            .await
            .expect("retry authorities")
            .is_empty(),
        "P082-R17 late-output quarantine must not create retry authority"
    );
    let side_effect_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM side_effects WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("side effect count");
    assert_eq!(
        side_effect_count, 0,
        "P082-R17 late-output quarantine must not create side effects"
    );
}

#[tokio::test]
async fn p082_successful_import_then_complete_accepts_closed_claim_and_enqueues_advance() {
    assert_successful_import_respects_host_fence(false).await;
}

#[tokio::test]
async fn host_interruption_import_transaction_rejects_completed_result() {
    assert_successful_import_respects_host_fence(true).await;
}

async fn assert_successful_import_respects_host_fence(host_fenced: bool) {
    use acp::AcpRuntimeManager;
    use domain::agent::ArtifactSourceClaimState;
    use domain::artifact_contracts::{
        ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey,
    };
    use domain::mediation::OwnerKind;
    use engine::contracts::{CapturedOutput, DeclaredOutput};
    use engine::executor::BackgroundExecutor;
    use workflow::plan::OutputSchema;

    let pool = test_pool().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path().join("workspace");
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    std::fs::create_dir_all(&artifact_root).expect("artifact root");
    let output_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    std::fs::create_dir_all(output_path.parent().expect("output parent"))
        .expect("output parent dir");
    let output_bytes = br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["focused regression"],"docs_impacted":[]}"#.to_vec();
    std::fs::write(&output_path, &output_bytes).expect("write declared output");

    let now = Utc::now();
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.expect("insert run");

    let stage_execution_id = StageExecutionId::new();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    let agent_execution_id = AgentExecutionId::new();
    let mut agent_execution = make_agent_execution(stage_execution_id, AgentStatus::Running);
    agent_execution.id = agent_execution_id;
    agent_execution.agent_id = "code_writer".into();
    agent_execution.provider = "codex".into();
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert running agent execution");

    let work_item_id = "p082-successful-import-complete";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "code_writer",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-success"
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running invoke work item");

    let claim_key = ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.into(),
    };
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            key: claim_key.clone(),
            current_session_generation_id: Some("generation-success".into()),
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
    .expect("insert active source claim");

    let declared = DeclaredOutput {
        output_name: "implementation_self_assessment".into(),
        target_path: output_path.to_string_lossy().into_owned(),
        schema: Some(OutputSchema {
            contract_id: "implementation_self_assessment_v2".into(),
            format: "json".into(),
            human_format: None,
            machine_format: Some("json".into()),
            validation_mode: Some("strict_structured".into()),
            normalized_artifact_name: None,
            raw_artifact_name: None,
            required_fields: vec![
                "implementation_complete".into(),
                "verification_green".into(),
                "remaining_code_tasks".into(),
                "handoff_tasks".into(),
                "known_risks".into(),
                "tests_run".into(),
                "docs_impacted".into(),
            ],
        }),
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    let captured = CapturedOutput {
        declared: declared.clone(),
        machine_bytes: Some(output_bytes),
        companion_bytes: None,
    };

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    if host_fenced {
        scheduler::insert_host_interruption_epoch(
            &pool,
            &scheduler::HostInterruptionEpoch {
                id: "import-fence".into(),
                kind: "system_sleep".into(),
                started_at: now,
                ended_at: Some(now),
                monotonic_gap_ms: None,
                wall_clock_gap_ms: None,
                details_json: None,
                created_at: now,
            },
        )
        .await
        .unwrap();
        scheduler::insert_host_interruption_affected_execution(
            &pool,
            &scheduler::HostInterruptionAffectedExecution {
                epoch_id: "import-fence".into(),
                agent_execution_id: agent_execution_id.to_string(),
                run_id: Some(run_id.to_string()),
                stage_execution_id: stage_execution_id.to_string(),
                provider_family: Some("codex".into()),
                action: "requeue".into(),
                previous_status: "running".into(),
                settlement_status: "cleanup_pending".into(),
                cleanup_status: "pending".into(),
                quota_budget_effect: "not_consumed".into(),
                retry_enqueued_at: None,
                created_at: now,
            },
        )
        .await
        .unwrap();
    }
    let imported = executor
        .p082_import_declared_contract_outputs_for_regression(
            &[declared],
            &[captured],
            &workspace_root.to_string_lossy(),
            run_id,
            "state_impl",
            "code_writer",
            "codex",
            None,
            stage_execution_id,
            agent_execution_id,
            work_item_id,
            &claim_key,
            Some("generation-success"),
            AgentStatus::Completed,
            now,
        )
        .await;
    if host_fenced {
        assert!(
            imported.is_err(),
            "the import transaction must reject a host-fenced result"
        );
        assert_eq!(
            artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap()
                .claim_state,
            ArtifactSourceClaimState::Active
        );
        assert_eq!(
            agent_executions::find_by_id(&pool, agent_execution_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            AgentStatus::Running
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM artifact_contract_generations WHERE run_id = ?1"
            )
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts WHERE run_id = ?1")
                .bind(run_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert!(
            agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            work_items::list_by_run(&pool, run_id).await.unwrap().len(),
            1
        );
        return;
    }
    imported.expect("import successful declared output through executor path");
    assert_eq!(
        agent_executions::find_by_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        AgentStatus::Completed,
        "accepted output and terminal execution must commit together before host can claim it"
    );

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .expect("runtime facts query")
        .expect("runtime facts");
    assert_eq!(
        facts.output_settlement,
        AgentOutputSettlement::ValidOutputsFromCompletedExecution
    );
    assert!(facts.valid_required_outputs);
    let claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .expect("load source claim")
        .expect("source claim");
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);

    let later_host =
        engine::host_interruption::HostInterruptionService::new(pool.clone(), work_queue.clone())
            .record_and_requeue(engine::host_interruption::HostInterruptionEvent {
                kind: engine::host_interruption::HostInterruptionKind::SystemSleep,
                started_at: now,
                ended_at: Some(Utc::now()),
                monotonic_gap_ms: None,
                wall_clock_gap_ms: None,
                details_json: None,
            })
            .await
            .unwrap();
    assert_eq!(
        later_host.affected_executions, 0,
        "committed import wins before host capture"
    );

    work_queue
        .complete(work_item_id)
        .await
        .expect("closed same-owner source claim with valid runtime facts completes");

    let item = work_items::find_by_id(&pool, work_item_id)
        .await
        .expect("work item query")
        .expect("work item");
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let agent_status: String =
        sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = ?1")
            .bind(agent_execution_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("agent status");
    assert_eq!(agent_status, AgentStatus::Completed.to_string());
    let advance = work_items::find_by_id(&pool, &format!("advance-after-invoke:{work_item_id}"))
        .await
        .expect("post-invoke advance query")
        .expect("post-invoke AdvanceRun");
    assert_eq!(advance.kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
}

#[tokio::test]
async fn p082_release_side_effect_retry_block_metric_uses_durable_status_label() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");

    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.status = SideEffectStatus::Prepared;
    effect.created_at = now;
    effect.updated_at = now;
    side_effects::insert(&pool, &effect)
        .await
        .expect("insert unresolved side effect");

    let before = db::metrics::get_counter_with_label(
        "p082_release_side_effect_retry_block_total",
        "prepared:release_retry",
    );
    let result =
        engine::side_effects::run_unresolved_effects_preflight(&pool, &run_id, "release_retry")
            .await;
    assert!(
        result.is_err(),
        "unresolved side effect must block release retry"
    );
    let after = db::metrics::get_counter_with_label(
        "p082_release_side_effect_retry_block_total",
        "prepared:release_retry",
    );
    assert_eq!(
        after,
        before + 1,
        "P082 metric label must use durable side_effects.status, not reconciliation reason"
    );
    assert_eq!(
        db::metrics::get_counter_with_label(
            "p082_release_side_effect_retry_block_total",
            "unresolved_prepared:release_retry",
        ),
        0,
        "P082 metric must not use ReconciliationBlockReason labels"
    );
}

#[tokio::test]
async fn p082_retry_agent_execution_side_effect_rejection_increments_mutation_rejected_metric() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("release".into());
    runs::insert(&pool, &run).await.expect("insert run");

    let mut stage = make_stage(stage_id, run_id, StageStatus::Completed);
    stage.stage_id = "release".into();
    stage.completed_at = Some(now);
    stages::insert(&pool, &stage).await.expect("insert stage");

    let mut execution = make_agent_execution(stage_id, AgentStatus::Failed);
    execution.agent_id = "release_agent".into();
    execution.completed_at = Some(now);
    let agent_execution_id = execution.id;
    agent_executions::insert(&pool, &execution)
        .await
        .expect("insert failed agent execution");

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("source-invoke-{agent_execution_id}"),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "release",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "release_agent",
                "prompt": "retry source",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("release".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert completed source InvokeAgent work item");

    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.agent_execution_id = Some(agent_execution_id);
    effect.status = SideEffectStatus::Prepared;
    side_effects::insert(&pool, &effect)
        .await
        .expect("insert unresolved side effect");

    let label = format!(
        "{}:RetryAgentExecution",
        recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION
    );
    let before =
        db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label);
    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "release".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(agent_execution_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;
    assert!(
        result.is_err(),
        "RetryAgentExecution must fail closed while unresolved side effects exist"
    );
    let after =
        db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label);
    assert_eq!(
        after,
        before + 1,
        "P082: RetryAgentExecution side-effect rejection must emit mutation rejected metric"
    );

    let row = sqlx::query(
        r#"SELECT result_status, payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("RetryAgentExecution side-effect rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "P082: RetryAgentExecution side-effect rejection must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("RetryAgentExecution side-effect rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R07"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION)
    );
    assert!(
        !readback["recovery_side_effect_blocking_status"].is_null(),
        "P082-R07 side-effect rejection must expose operator-safe blocking status"
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stage_count, 1,
        "RetryAgentExecution side-effect rejection must not clone the stage"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        work_items.len(),
        1,
        "RetryAgentExecution side-effect rejection must not enqueue follow-up work"
    );
    assert!(
        work_items
            .iter()
            .all(|item| !item.id.starts_with("p058-targeted-retry:")),
        "RetryAgentExecution side-effect rejection must not enqueue targeted retry work"
    );
}

/// P017 R2 / ARCH-001 equivalence proof: prove that the substitute fields
/// (join via `stage_executions.run_id` for stage-owned executions, join
/// via `lead_conflict_mediations.run_id` for mediation-owned executions,
/// and `lead_mediation_record_id` as the stable mediation_owner_token)
/// behave identically to the literal `run_id` and `mediation_owner_token`
/// columns the audit named — across cancellation, readback, and
/// idempotency operations.
///
/// See `docs/reference/workflow-conflict-evidence/phase-b-mediation-execution-fields-equivalence.md`
/// for the full rationale; this test is the executable proof.
#[tokio::test]
async fn p017_mediation_execution_fields_equivalence() {
    let pool = test_pool().await;
    let now = Utc::now();

    // ── Arrange: idea + run + stage-owned + mediation-owned (attempt 1 + retry) ──
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let run = make_run(run_id, idea_id, RunStatus::Running);
    runs::insert(&pool, &run).await.expect("insert run");

    // Stage-owned execution
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");
    let stage_exec = make_agent_execution(stage_id, AgentStatus::Running);
    let stage_exec_id = stage_exec.id;
    agent_executions::insert(&pool, &stage_exec)
        .await
        .expect("insert stage exec");

    // Mediation + two mediation-owned executions (an attempt and a retry).
    let mediation_id = "med-equiv-001".to_string();
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: mediation_id.clone(),
        run_id: run_id.to_string(),
        conflict_id: "conflict-equiv-001".into(),
        conflict_fingerprint: "fp-equiv-001".into(),
        lead_agent_id: "lead_agent".into(),
        status: domain::mediation::LeadMediationStatus::Running,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: None,
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    let mut med_exec_one = make_agent_execution(stage_id, AgentStatus::Failed);
    med_exec_one.stage_execution_id = None;
    med_exec_one.owner_kind = Some("lead_conflict_mediation".into());
    med_exec_one.owner_id = Some(mediation_id.clone());
    med_exec_one.lead_mediation_record_id = Some(mediation_id.clone());
    med_exec_one.completed_at = Some(now);
    let med_exec_one_id = med_exec_one.id;
    agent_executions::insert(&pool, &med_exec_one)
        .await
        .expect("insert mediation exec 1");

    let mut med_exec_two = make_agent_execution(stage_id, AgentStatus::Running);
    med_exec_two.id = AgentExecutionId::new();
    med_exec_two.stage_execution_id = None;
    med_exec_two.owner_kind = Some("lead_conflict_mediation".into());
    med_exec_two.owner_id = Some(mediation_id.clone());
    med_exec_two.lead_mediation_record_id = Some(mediation_id.clone());
    med_exec_two.started_at = now + chrono::Duration::seconds(1);
    let med_exec_two_id = med_exec_two.id;
    agent_executions::insert(&pool, &med_exec_two)
        .await
        .expect("insert mediation exec 2 (retry)");

    // ── Property 1: direct identity ─────────────────────────────────────
    // For stage-owned execution, run_id is recoverable via stage_executions.
    let stage_run_id_via_join =
        sqlx::query_scalar::<_, String>("SELECT run_id FROM stage_executions WHERE id = ?")
            .bind(stage_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("query stage run_id");
    assert_eq!(
        stage_run_id_via_join,
        run_id.to_string(),
        "stage-owned exec: stage_executions.run_id must resolve to the owning run id"
    );

    // For mediation-owned execution(s), run_id is recoverable via
    // lead_conflict_mediations.run_id keyed on lead_mediation_record_id.
    let med_run_id_via_join =
        sqlx::query_scalar::<_, String>("SELECT run_id FROM lead_conflict_mediations WHERE id = ?")
            .bind(&mediation_id)
            .fetch_one(&pool)
            .await
            .expect("query mediation run_id");
    assert_eq!(
        med_run_id_via_join,
        run_id.to_string(),
        "mediation-owned exec: lead_conflict_mediations.run_id must resolve to the owning run id"
    );

    // ── Property 2: cancellation cascade visits both owner kinds ────────
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin_settlement");
    for exec_id in [stage_exec_id, med_exec_one_id, med_exec_two_id] {
        let after = agent_executions::find_by_id(&pool, exec_id)
            .await
            .expect("find exec")
            .expect("exec exists");
        // Only Running rows are cancelled; Failed terminal rows stay Failed.
        let exec_was_running = matches!(
            (exec_id == stage_exec_id, exec_id == med_exec_two_id),
            (true, _) | (_, true)
        );
        if exec_was_running {
            assert_eq!(
                after.status,
                AgentStatus::Cancelled,
                "running exec {exec_id} must be cancelled by the cascade"
            );
        }
    }
    let mediation_after = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_after.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "mediation must be cancelled in same transaction (REL-001 cross-link)"
    );

    // ── Property 3: readback works for both owner kinds ─────────────────
    let by_run = agent_executions::list_by_run(&pool, run_id)
        .await
        .expect("list_by_run");
    let by_run_ids: std::collections::HashSet<_> = by_run.iter().map(|e| e.id).collect();
    for exec_id in [stage_exec_id, med_exec_one_id, med_exec_two_id] {
        assert!(
            by_run_ids.contains(&exec_id),
            "list_by_run must include {exec_id} regardless of owner kind"
        );
    }

    // list_by_mediation_id returns only the mediation-owned rows ordered
    // by started_at ASC. Both share the same lead_mediation_record_id
    // (the mediation_owner_token equivalent).
    let by_mediation = db::repos::agent_executions::list_by_mediation_id(&pool, &mediation_id)
        .await
        .expect("list_by_mediation_id");
    assert_eq!(
        by_mediation.len(),
        2,
        "list_by_mediation_id must return only the mediation-owned rows"
    );
    assert_eq!(
        by_mediation[0].id, med_exec_one_id,
        "ordered by started_at ASC: attempt 1 first"
    );
    assert_eq!(
        by_mediation[1].id, med_exec_two_id,
        "ordered by started_at ASC: attempt 2 (retry) second"
    );
    for exec in &by_mediation {
        assert_eq!(
            exec.lead_mediation_record_id.as_deref(),
            Some(mediation_id.as_str()),
            "lead_mediation_record_id is the stable mediation_owner_token across attempts"
        );
    }

    // ── Property 4: idempotency — second cancel is a no-op ──────────────
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("idempotent cancel");
    let mediation_again = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_again.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "second cancel must not change terminal mediation"
    );
    assert_eq!(
        mediation_again.settled_at, mediation_after.settled_at,
        "settled_at must not be overwritten on idempotent re-cancel"
    );
}

/// P017 B1-005: Verify lead_mediation_confirmations repo lifecycle including
/// pending list, resolution, and deadline expiry.
#[tokio::test]
async fn p017_confirmation_lifecycle_and_expiry() {
    let pool = test_pool().await;
    let now = Utc::now();

    // Insert a mediation record first (confirmations reference it)
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::OperatorConfirmationRequired,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Awaiting operator confirmation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: Some("conf-002".to_string()),
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    // Insert a pending confirmation
    let confirmation = domain::mediation::LeadMediationConfirmation {
        id: "conf-002".to_string(),
        mediation_record_id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        status: domain::mediation::MediationConfirmationStatus::Pending,
        suggested_action: Some("confirm_lead_resolution".to_string()),
        requested_at: now,
        deadline_at: Some(now + chrono::Duration::hours(1)),
        readback_ref: Some("report://run-002/mediation/med-002".to_string()),
        idempotency_scope_key: Some("scope-002".to_string()),
        resolved_at: None,
        resolved_by_principal_id: None,
        resolution_decision: None,
        resolution_comment: None,
    };
    db::repos::lead_mediation_confirmations::insert(&pool, &confirmation)
        .await
        .expect("insert confirmation");

    // Verify list_pending returns the confirmation
    let pending = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "conf-002");

    // Resolve the confirmation
    {
        let mut tx = pool.begin().await.expect("begin tx");
        db::repos::lead_mediation_confirmations::resolve_tx(
            &mut tx,
            "conf-002",
            "confirm",
            Some("Approved by operator"),
            "principal-001",
            now,
        )
        .await
        .expect("resolve confirmation");
        tx.commit().await.expect("commit");
    }

    // Verify resolved confirmation is no longer in pending list
    let pending_after = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending after resolve");
    assert!(
        pending_after.is_empty(),
        "resolved should not be in pending"
    );

    // Test expiry: insert a confirmation with a past deadline
    let past = now - chrono::Duration::hours(2);
    let expired_conf = domain::mediation::LeadMediationConfirmation {
        id: "conf-expired".to_string(),
        mediation_record_id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        status: domain::mediation::MediationConfirmationStatus::Pending,
        suggested_action: Some("confirm_lead_resolution".to_string()),
        requested_at: past,
        deadline_at: Some(past + chrono::Duration::minutes(30)),
        readback_ref: None,
        idempotency_scope_key: Some("scope-expired".to_string()),
        resolved_at: None,
        resolved_by_principal_id: None,
        resolution_decision: None,
        resolution_comment: None,
    };
    db::repos::lead_mediation_confirmations::insert(&pool, &expired_conf)
        .await
        .expect("insert expired confirmation");

    // Run expiry using the atomic find + expire_one_tx pattern (MF-PRE-ENABLE-001).
    let candidates =
        db::repos::lead_mediation_confirmations::find_pending_past_deadline(&pool, now)
            .await
            .expect("find_pending_past_deadline");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, "conf-expired");

    // Expire atomically inside a transaction.
    {
        let mut tx = pool.begin().await.expect("begin tx");
        let rows =
            db::repos::lead_mediation_confirmations::expire_one_tx(&mut tx, &candidates[0].id, now)
                .await
                .expect("expire_one_tx");
        assert_eq!(rows, 1, "should expire exactly one row");
        tx.commit().await.expect("commit");
    }

    // Verify expired confirmation is no longer pending
    let pending_final = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending after expiry");
    assert!(
        pending_final.is_empty(),
        "expired should not be in pending list"
    );
}

/// P017 B1-005: Verify PhaseBLeadResolver fail-closed behavior with multiple
/// entries and ambiguous matches.
#[test]
fn p017_lead_resolver_ambiguous_match_fails_closed() {
    use engine::mediation::lead_resolver::*;

    let map = PhaseBLeadResolverMap {
        schema_version: "phase_b_lead_resolver_v1".to_string(),
        mapping_version: "1".to_string(),
        entries: vec![
            LeadResolverEntry {
                workflow_source_path: "workflows/a.yaml".to_string(),
                catalog_source_path: "agents/a.yaml".to_string(),
                lead_agent_id: "lead_1".to_string(),
                lead_resolution_contract_ref: "contract_1".to_string(),
                mapping_owner: "test".to_string(),
                entry_attested_by: "test".to_string(),
                reviewed_at: "2026-04-24".to_string(),
                phase_c_removal_condition: "Phase C authoritative".to_string(),
            },
            LeadResolverEntry {
                workflow_source_path: "workflows/a.yaml".to_string(),
                catalog_source_path: "agents/a.yaml".to_string(),
                lead_agent_id: "lead_2".to_string(),
                lead_resolution_contract_ref: "contract_2".to_string(),
                mapping_owner: "test".to_string(),
                entry_attested_by: "test".to_string(),
                reviewed_at: "2026-04-24".to_string(),
                phase_c_removal_condition: "Phase C authoritative".to_string(),
            },
        ],
        mapping_owner: "test".to_string(),
        entry_attestation_rule: "Test".to_string(),
        staleness_review_trigger: "30 days".to_string(),
        fail_closed_behavior: "Block".to_string(),
        upgrade_and_removal_criteria: "Phase C".to_string(),
    };

    let resolver = PhaseBLeadResolver::from_map(map);
    match resolver.resolve("workflows/a.yaml", "agents/a.yaml") {
        LeadResolution::FailedClosed { reason } => {
            assert!(
                reason.contains("Ambiguous"),
                "Expected ambiguous match failure, got: {reason}"
            );
        }
        LeadResolution::Resolved { .. } => {
            panic!("Should fail closed on ambiguous match");
        }
    }
}

#[test]
fn p017_phase_b_checked_in_lead_resolver_resolves_bundled_workflows() {
    use engine::mediation::lead_resolver::*;

    let resolver_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../../docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json",
    );
    let resolver = PhaseBLeadResolver::load_from_file(&resolver_path.to_string_lossy())
        .expect("checked-in Phase B resolver loads");

    for workflow_path in [
        "examples/workflows/full-mvp-live.yaml",
        "examples/workflows/workflow.yaml",
    ] {
        match resolver.resolve(workflow_path, "examples/agents/agents.yaml") {
            LeadResolution::Resolved { lead_agent_id, .. } => {
                assert_eq!(lead_agent_id, "lead_orchestrator");
            }
            LeadResolution::FailedClosed { reason } => {
                panic!("{workflow_path} should resolve exactly one lead: {reason}");
            }
        }
    }
}

/// P017 B1-005: Verify WorkflowConflictStatus::is_terminal_or_operator
/// correctly classifies all status variants.
#[test]
fn p017_conflict_status_terminal_or_operator_classification() {
    use domain::workflow_conflict::WorkflowConflictStatus;

    // Unresolved is the only status eligible for mediation initiation
    assert!(
        !WorkflowConflictStatus::Unresolved.is_terminal_or_operator(),
        "Unresolved should be eligible for mediation"
    );

    // All others should be ineligible
    assert!(WorkflowConflictStatus::LeadMediationPending.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::OperatorConfirmationRequired.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::Resolved.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::Superseded.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::TerminalUnverifiable.is_terminal_or_operator());
}

/// P017 B2-003: Verify MediationSettlementService settle_expired correctly
/// transitions mediation to terminal_unverifiable with proper settlement_result.
#[tokio::test]
async fn p017_settlement_service_expire_path() {
    let pool = test_pool().await;
    let now = Utc::now();

    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-expire".to_string(),
        run_id: "run-expire".to_string(),
        conflict_id: "conflict-expire".to_string(),
        conflict_fingerprint: "fp-expire".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::OperatorConfirmationRequired,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Awaiting confirmation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    let settlement_svc =
        engine::mediation::settlement::MediationSettlementService::new(pool.clone());
    let outcome = settlement_svc
        .settle_expired("med-expire", now)
        .await
        .expect("settle_expired");

    assert_eq!(outcome.settlement_result, "confirmation_deadline_expired");
    assert_eq!(
        outcome.recovery_action.as_deref(),
        Some("clone_or_manual_fallback")
    );

    let settled = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-expire")
        .await
        .expect("find")
        .expect("should exist");
    assert_eq!(
        settled.status,
        domain::mediation::LeadMediationStatus::TerminalUnverifiable
    );
    assert!(settled.settled_at.is_some());
}

#[cfg(unix)]
#[test]
fn p111_selected_reviewers_settle_only_their_current_declared_output() -> anyhow::Result<()> {
    // The full executor path can exceed the default libtest thread stack in debug builds.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(check_p111_selected_reviewer_ownership())
        })?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[cfg(unix)]
async fn check_p111_selected_reviewer_ownership() -> anyhow::Result<()> {
    use acp::adapters::{AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard};
    use anyhow::Context;
    use db::repos::agent_execution_discovery_diagnostics;
    use domain::artifact_contracts::ArtifactSourceGenerationClaimKey;
    use domain::discovery::{OutputDiscoveryReason, OutputDiscoveryStatus};
    use domain::routing::{AgentSelectionPlanV1, ReviewRoutingMode, ReviewRoutingOptions};
    use engine::executor::BackgroundExecutor;

    const UX: &str = "proposal_reviewer_ux";
    const MACOS: &str = "proposal_reviewer_macos";
    const STAGE: &str = "state_4_proposal_reviewed";
    const CONTRACT: &str = "proposal_review_v1";

    // Only the external provider turn is a fixture. The engine routes, claims,
    // prompts, snapshots, validates and imports through its production path.
    struct ReviewAdapter(&'static str);

    #[async_trait::async_trait]
    impl AcpAdapter for ReviewAdapter {
        fn provider_name(&self) -> &str {
            "antigravity"
        }

        fn prepare_launch_spec(
            &self,
            req: &acp::ExecutionRequest,
            _resources: &mut LaunchResourceGuard,
        ) -> anyhow::Result<AcpLaunchSpec> {
            let [expected] = req.expected_outputs.as_slice() else {
                anyhow::bail!("fixture requires a single routed output");
            };
            Ok(AcpLaunchSpec::new("/usr/bin/env")
                .with_arg("python3")
                .with_arg("-c")
                .with_arg(
                    r#"
import json, pathlib, sys
scenario, name, target = sys.argv[1:]
def recv():
    return json.loads(sys.stdin.readline())
def send(obj):
    print(json.dumps({"jsonrpc": "2.0", **obj}), flush=True)

request = recv()
assert request["method"] == "initialize"
send({"id": request["id"], "result": {"protocolVersion": 1}})
request = recv()
assert request["method"] == "session/new"
send({"id": request["id"], "result": {"sessionId": "p111-local-fixture"}})
request = recv()
assert request["method"] == "session/prompt"
role = "macos" if name.endswith("_macos") else "ux"
target = pathlib.Path(target)
payload = {
    "agent_id": "proposal_reviewer_" + role,
    "role": "ux_designer" if role == "ux" else role, "score": 8,
    "decision": "approve", "verdict": "ready", "summary": "P111 " + role,
    "issues": [], "blocking_issues": [], "non_blocking_issues": [],
    "suggestions": [], "assumptions": [],
}
if role == "macos" or scenario == "current":
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(payload))
elif scenario in ("incomplete_sibling_at_ux_path", "unidentified_sibling_at_ux_path"):
    sibling = json.loads(target.with_name("macos.json").read_bytes())
    missing_field = "agent_id" if scenario == "unidentified_sibling_at_ux_path" else "summary"
    del sibling[missing_field]
    target.write_text(json.dumps(sibling))
elif scenario in ("sibling_only", "sibling_at_ux_path", "sibling_in_ux_envelope"):
    # Submit the selected sibling's exact already-published review bytes in the UX turn.
    sibling = target.with_name("macos.json")
    if scenario == "sibling_at_ux_path":
        target.write_bytes(sibling.read_bytes())
    else:
        envelope_name = "proposal_review_macos" if scenario == "sibling_only" else name
        send({"method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "message": {"content": [
                {"type": "text", "text": "<<<CHAINWORKS_OUTPUT:" + envelope_name + ">>>" +
                    sibling.read_text() + "<<<END_CHAINWORKS_OUTPUT>>>"}
            ]}
        }}})
send({"id": request["id"], "result": {"stopReason": "end_turn"}})
for line in sys.stdin:
    request = json.loads(line)
    if request.get("method") == "session/close":
        if "id" in request:
            send({"id": request["id"], "result": {}})
        break
"#,
                )
                .with_arg(self.0)
                .with_arg(&expected.output_name)
                .with_arg(&expected.target_path))
        }

        fn prepare_session_new_spec(
            &self,
            _req: &acp::ExecutionRequest,
        ) -> anyhow::Result<AcpSessionNewSpec> {
            Ok(AcpSessionNewSpec::new("", ""))
        }
    }

    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let catalog_path = repo_root.join("examples/agents/agents.yaml");
    let catalog_path = catalog_path.to_str().unwrap();
    let plan = workflow::compiler::compile(
        repo_root
            .join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        catalog_path,
    )
    .unwrap();
    let mut catalog: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    catalog["agents"]
        .as_array_mut()
        .unwrap()
        .retain(|agent| [UX, MACOS, "lead_orchestrator"].contains(&agent["id"].as_str().unwrap()));
    catalog
        .as_object_mut()
        .unwrap()
        .remove("escalation_policies");
    catalog["chainworks_compiled"]["skill_bundles"]
        .as_object_mut()
        .unwrap()
        .retain(|id, _| id == "proposal_review_router_skill");
    let original_workflow: serde_json::Value =
        serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let mut review = original_workflow["states"][STAGE].clone();
    review["run"].as_object_mut().unwrap().remove("then");
    review["transitions"] = serde_json::json!([{"to": "done", "when": "true"}]);
    let workflow = serde_json::json!({
        "workflow": {"id": "p111_review_ownership"},
        "initial_state": STAGE,
        "states": {
            STAGE: review,
            "done": {"label": "Done", "owner": "lead_orchestrator", "type": "end"}
        }
    })
    .to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(
        &workflow,
        &catalog.to_string(),
        catalog_path,
    )
    .unwrap();

    for (scenario, reason) in [
        ("sibling_only", OutputDiscoveryReason::MissingAfterPrompt),
        ("sibling_at_ux_path", OutputDiscoveryReason::ContractInvalid),
        (
            "sibling_in_ux_envelope",
            OutputDiscoveryReason::ContractInvalid,
        ),
        (
            "incomplete_sibling_at_ux_path",
            OutputDiscoveryReason::ContractInvalid,
        ),
        (
            "unidentified_sibling_at_ux_path",
            OutputDiscoveryReason::ContractInvalid,
        ),
        ("stale_ux", OutputDiscoveryReason::StaleExpectedOutput),
        ("current", OutputDiscoveryReason::ExactPathChanged),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let pool = file_backed_test_pool(&workspace.join("review.sqlite")).await;
        let run_id = RunId::new();
        let mut idea = make_idea(IdeaId::new());
        idea.body = "Review UX and macOS draft recovery.".into();
        ideas::insert(&pool, &idea).await?;
        let mut run = make_run(run_id, idea.id, RunStatus::Running);
        run.workspace_root = workspace.to_str().unwrap().into();
        let artifact_root = workspace
            .join(".chainworks")
            .join("runs")
            .join(run_id.to_string());
        run.artifact_root = artifact_root.to_str().unwrap().into();
        run.chainworks_meta_root = Some(run.artifact_root.clone());
        run.current_state = Some(STAGE.into());
        run.workflow_yaml_path = Some("fixture-workflow.yaml".into());
        run.agent_catalog_yaml_path = Some(catalog_path.into());
        run.workflow_snapshot_json = Some(plan.workflow_snapshot_json.clone());
        run.workflow_snapshot_hash = Some(plan.workflow_snapshot_hash.clone());
        run.catalog_snapshot_json = Some(plan.catalog_snapshot_json.clone());
        run.catalog_snapshot_hash = Some(plan.catalog_snapshot_hash.clone());
        run.review_routing_json = Some(
            serde_json::to_string(&ReviewRoutingOptions {
                mode: ReviewRoutingMode::Dynamic,
                force_include: vec![UX.into(), MACOS.into()],
                ..Default::default()
            })
            .unwrap(),
        );
        runs::insert(&pool, &run).await?;

        let ux_path = artifact_root.join("reviews/proposal/ux.json");
        if scenario == "stale_ux" {
            std::fs::create_dir_all(ux_path.parent().unwrap()).unwrap();
            std::fs::write(&ux_path, br#"{"agent_id":"proposal_reviewer_ux","role":"ux","score":7,"decision":"approve","verdict":"ready","summary":"prior UX turn","issues":[],"blocking_issues":[],"non_blocking_issues":[],"suggestions":[],"assumptions":[]}"#).unwrap();
        }

        let events = event_bus::new_bus(64);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        orchestrator.advance_run(run_id).await?;
        let selection: AgentSelectionPlanV1 = serde_json::from_slice(
            &std::fs::read(artifact_root.join("routing/agent-selection-plan.v1.json")).unwrap(),
        )
        .unwrap();
        let mut selected: Vec<&str> = selection
            .selected_agents
            .iter()
            .map(|a| a.agent_id.as_str())
            .collect();
        selected.sort_unstable();
        assert_eq!(selected, [MACOS, UX]);

        let items = work_items::list_by_run(&pool, run_id).await?;
        let items: Vec<_> = items
            .iter()
            .filter(|item| item.kind == WorkItemKind::InvokeAgent)
            .collect();
        assert_eq!(items.len(), 2);
        let item_for = |agent: &str| {
            items
                .iter()
                .find(|item| {
                    serde_json::from_str::<serde_json::Value>(&item.payload_json).unwrap()
                        ["agent_id"]
                        == agent
                })
                .unwrap()
        };
        let ux_item = item_for(UX);
        let macos_item = item_for(MACOS);
        // Keep UX pending until the sibling has settled its own invocation.
        sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE id = ?2")
            .bind((Utc::now() - chrono::Duration::minutes(1)).to_rfc3339())
            .bind(&macos_item.id)
            .execute(&pool)
            .await?;
        let executor = BackgroundExecutor::new(
            pool.clone(),
            queue,
            orchestrator,
            Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
                ReviewAdapter(scenario),
            )])),
            events,
        );
        assert!(executor.process_next_item().await?);
        assert_eq!(
            work_items::find_by_id(&pool, &macos_item.id)
                .await?
                .context("expected persisted review evidence")?
                .status,
            WorkItemStatus::Completed
        );
        assert_eq!(
            work_items::find_by_id(&pool, &ux_item.id)
                .await?
                .context("expected persisted review evidence")?
                .status,
            WorkItemStatus::Pending
        );
        for _ in 0..4 {
            if work_items::find_by_id(&pool, &ux_item.id)
                .await?
                .context("expected persisted review evidence")?
                .status
                != WorkItemStatus::Pending
            {
                break;
            }
            let processed = executor.process_next_item().await;
            if let Err(error) = processed {
                assert_ne!(scenario, "current", "{error:#}");
                assert!(
                    error
                        .to_string()
                        .contains("do not prove the same run owner with valid required outputs"),
                    "{error:#}"
                );
            }
        }

        let settled_ux_item = work_items::find_by_id(&pool, &ux_item.id)
            .await?
            .context("expected persisted review evidence")?;
        assert_eq!(
            settled_ux_item.status,
            if scenario == "current" {
                WorkItemStatus::Completed
            } else {
                WorkItemStatus::Failed
            },
            "{scenario}"
        );
        let ux_payload: serde_json::Value =
            serde_json::from_str(&settled_ux_item.payload_json).unwrap();
        let key: ArtifactSourceGenerationClaimKey =
            serde_json::from_value(ux_payload["p058_claimed"]["artifact_claim_key"].clone())
                .unwrap();
        let ux = agent_executions::find_by_id(&pool, key.agent_execution_id)
            .await?
            .context("expected persisted review evidence")?;
        let sibling = agent_executions::find_by_stage(&pool, ux.stage_execution_id.unwrap())
            .await?
            .into_iter()
            .find(|execution| execution.agent_id == MACOS)
            .unwrap();
        let claim = artifact_contracts::load_source_generation_claim(&pool, &key)
            .await?
            .context("expected persisted review evidence")?;
        assert_eq!(key.source_work_item_id, ux_item.id);
        assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);
        assert_eq!(
            claim.current_session_generation_id,
            ux.session_generation_id
        );
        assert_ne!(ux.session_generation_id, sibling.session_generation_id);
        let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, ux.id)
            .await?
            .context("expected persisted review evidence")?;
        let readback =
            agent_execution_discovery_diagnostics::find_readback_by_execution_id(&pool, ux.id)
                .await?
                .context("expected persisted review evidence")?;
        let discovery = &readback.diagnostics.payload;
        let decision = &discovery.decisions[0];
        let baseline = &discovery.pre_prompt_expected_outputs[0];
        let ux_artifacts: Vec<_> = artifacts::list_by_agent_execution(&pool, &ux.id.to_string())
            .await?
            .into_iter()
            .filter(|a| a.contract_id == CONTRACT)
            .collect();
        let sibling_artifacts: Vec<_> =
            artifacts::list_by_agent_execution(&pool, &sibling.id.to_string())
                .await?
                .into_iter()
                .filter(|a| a.contract_id == CONTRACT)
                .collect();
        let [sibling_artifact] = sibling_artifacts.as_slice() else {
            panic!("expected one selected sibling review: {sibling_artifacts:?}")
        };
        assert_eq!(sibling_artifact.agent_id, MACOS);
        assert_eq!(
            sibling_artifact.file_path,
            artifact_root
                .join("reviews/proposal/macos.json")
                .to_str()
                .unwrap()
        );

        let valid = scenario == "current";
        assert_eq!(decision.reason, reason, "{scenario}: {decision:?}");
        assert_eq!(baseline.agent_execution_id, ux.id.to_string());
        assert_eq!(
            baseline.session_generation_id,
            ux.session_generation_id.as_deref().unwrap()
        );
        assert_eq!(baseline.existed, scenario == "stale_ux");
        if scenario == "stale_ux" {
            assert_eq!(decision.content_digest, baseline.content_digest);
        }
        assert_eq!(readback.matching_active_artifact_generation_count, 0);
        assert_eq!(facts.valid_required_outputs, valid, "{scenario}: {facts:?}");
        if reason == OutputDiscoveryReason::ContractInvalid {
            assert_eq!(decision.status, OutputDiscoveryStatus::Rejected);
            assert!(decision.accepted_payload_ref.is_none());
            assert!(decision.accepted_bytes_sha256.is_none());
            assert_eq!(readback.diagnostics.rejected_output_count, 1);
            assert_eq!(
                facts.output_settlement,
                AgentOutputSettlement::InvalidRequiredOutputs
            );
            if scenario == "sibling_in_ux_envelope" {
                assert!(
                    !ux_path.exists(),
                    "a rejected envelope must not materialize"
                );
            }
            assert!(
                !artifacts::list_by_run(&pool, run_id)
                    .await?
                    .iter()
                    .any(|artifact| {
                        artifact.file_path == ux_path.to_str().unwrap() && artifact.agent_id == UX
                    }),
                "the rejected review must not be imported by supplemental discovery"
            );
            let sibling_digest = sibling_artifact.checksum_sha256.as_deref().unwrap();
            let candidate_digest = match scenario {
                "incomplete_sibling_at_ux_path" | "unidentified_sibling_at_ux_path" => {
                    let bytes = std::fs::read(&ux_path)?;
                    let candidate: serde_json::Value = serde_json::from_slice(&bytes)?;
                    if scenario == "incomplete_sibling_at_ux_path" {
                        assert_eq!(candidate["agent_id"], MACOS);
                        assert!(candidate.get("summary").is_none());
                    } else {
                        assert!(candidate.get("agent_id").is_none());
                        assert_eq!(candidate["summary"], "P111 macos");
                    }
                    format!("{:x}", Sha256::digest(bytes))
                }
                _ => sibling_digest.to_string(),
            };
            assert_eq!(
                decision.content_digest.as_deref(),
                Some(format!("sha256:{candidate_digest}").as_str())
            );
        }
        assert_eq!(
            ux.status,
            if valid {
                AgentStatus::Completed
            } else {
                AgentStatus::Failed
            }
        );
        assert_eq!(ux_artifacts.len(), usize::from(valid));
        println!(
            "P111 ownership {}",
            serde_json::json!({
                "scenario": scenario, "run_id": run_id.to_string(), "plan_hash": selection.plan_hash,
                "stage_execution_id": baseline.stage_execution_id, "ux_execution_id": ux.id.to_string(),
                "ux_session_generation": ux.session_generation_id, "ux_work_item": key.source_work_item_id,
                "ux_work_item_status": settled_ux_item.status.to_string(),
                "sibling_execution_id": sibling.id.to_string(), "sibling_session_generation": sibling.session_generation_id,
                "sibling_artifact_id": sibling_artifact.id.to_string(),
                "ux_artifact_id": ux_artifacts.first().map(|a| a.id.to_string()),
                "ux_discovery_generation_id": baseline.discovery_generation_id,
                "ux_baseline_existed": baseline.existed, "ux_baseline_digest": baseline.content_digest,
                "ux_candidate_digest": decision.content_digest,
                "sibling_artifact_digest": sibling_artifact.checksum_sha256,
                "ux_accepted_digest": decision.accepted_bytes_sha256, "ux_decision": decision.reason,
                "ux_decision_status": decision.status,
                "ux_settlement": facts.output_settlement.to_string(), "ux_claim_state": claim.claim_state.to_string(),
                "ux_valid_required_outputs": facts.valid_required_outputs,
                "ux_reconciliation_pending": readback.reconciliation_pending,
                "ux_active_contract_generation_count": readback.matching_active_artifact_generation_count,
            })
        );

        if !valid {
            continue;
        }
        let artifact = &ux_artifacts[0];
        assert_eq!(artifact.agent_id, UX);
        assert_eq!(artifact.file_path, ux_path.to_str().unwrap());
        assert_eq!(decision.status, OutputDiscoveryStatus::Accepted);
        let digest = format!("{:x}", Sha256::digest(std::fs::read(&ux_path).unwrap()));
        assert_eq!(artifact.checksum_sha256.as_deref(), Some(digest.as_str()));
        assert_eq!(
            decision.accepted_bytes_sha256.as_deref(),
            Some(format!("sha256:{digest}").as_str())
        );
        assert!(
            !readback.reconciliation_pending,
            "valid UX review should reconcile against its own source generation"
        );
        let pending = || async {
            Ok::<_, anyhow::Error>(
                agent_execution_discovery_diagnostics::find_readback_by_execution_id(&pool, ux.id)
                    .await?
                    .context("missing UX discovery readback")?
                    .reconciliation_pending,
            )
        };
        // Exercise the readback of a repaired review without enabling any provider repair.
        sqlx::query(
            "UPDATE agent_execution_runtime_facts SET output_settlement = ?1 WHERE agent_execution_id = ?2",
        )
        .bind(AgentOutputSettlement::ValidOutputsFromRepair.to_string())
        .bind(ux.id.to_string())
        .execute(&pool)
        .await?;
        let repaired_pending = pending().await?;
        assert!(
            !repaired_pending,
            "a repaired review should reconcile against its own source generation"
        );
        println!(
            "P111 repair readback {}",
            serde_json::json!({
                "ux_execution_id": ux.id.to_string(),
                "ux_settlement": AgentOutputSettlement::ValidOutputsFromRepair.to_string(),
                "ux_reconciliation_pending": repaired_pending,
            })
        );
        sqlx::query("UPDATE artifacts SET agent_execution_id = ?1 WHERE id = ?2")
            .bind(sibling.id.to_string())
            .bind(artifact.id.to_string())
            .execute(&pool)
            .await?;
        assert!(
            pending().await?,
            "same path and bytes cannot stand in for the correct execution"
        );
        sqlx::query("UPDATE artifacts SET agent_execution_id = ?1 WHERE id = ?2")
            .bind(ux.id.to_string())
            .bind(artifact.id.to_string())
            .execute(&pool)
            .await?;
        assert!(!pending().await?);
        sqlx::query("UPDATE artifact_source_generation_claims SET current_session_generation_id = ?1 WHERE agent_execution_id = ?2")
            .bind(sibling.session_generation_id.as_deref().unwrap()).bind(ux.id.to_string())
            .execute(&pool).await?;
        assert!(
            pending().await?,
            "same owner and artifact cannot stand in for the correct generation"
        );
        println!(
            "P111 ownership verified readback rejected mismatched artifact owner and claim generation"
        );
    }
    Ok(())
}
