#[cfg(unix)]
#[path = "fixtures/acp_session.rs"]
mod acp_session;

#[path = "fixtures/workflow_yaml.rs"]
mod workflow_fixtures;

#[path = "fixtures/executor_queue.rs"]
mod executor_queue;
use executor_queue::process_due_item;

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
use engine::executor::BackgroundExecutor;
use engine::orchestrator::Orchestrator;
use engine::recovery::RecoveryService;
use engine::work_queue::WorkQueue;
use sha2::{Digest, Sha256};
use sqlx::Row;

static CODEX_CONFIG_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static META_ROOT_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static P091_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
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
        status: IdeaStatus::Active,
        created_at: Utc::now(),
        ..crate::test_records::idea()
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
        ..crate::test_records::run()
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
        started_at: Utc::now(),
        ..crate::test_records::stage_execution()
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

async fn seed_workspace_stage(
    pool: &sqlx::SqlitePool,
    workspace: &str,
    (workflow_id, workflow_title): (&str, &str),
    (stage_id, stage_label): (&str, &str),
) -> (RunId, StageExecutionId) {
    let (idea_id, run_id, stage_execution_id) = new_stage_ids();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: workflow_id.into(),
            workflow_title: workflow_title.into(),
            workspace_root: workspace.to_owned(),
            artifact_root: workspace.to_owned(),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();
    let mut execution = make_stage(stage_execution_id, run_id, StageStatus::Running);
    execution.stage_id = stage_id.into();
    execution.label = stage_label.into();
    stages::insert(pool, &execution).await.unwrap();
    (run_id, stage_execution_id)
}

fn executor_and_queue(
    pool: &sqlx::SqlitePool,
    acp: Arc<acp::AcpRuntimeManager>,
) -> (WorkQueue, engine::executor::BackgroundExecutor) {
    let (events, queue, orchestrator) = runtime_parts(pool);
    let executor = engine::executor::BackgroundExecutor::new(
        pool.clone(),
        queue.clone(),
        orchestrator,
        acp,
        events,
    );
    (queue, executor)
}

fn new_stage_ids() -> (IdeaId, RunId, StageExecutionId) {
    (IdeaId::new(), RunId::new(), StageExecutionId::new())
}

async fn seed_run_at(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    run_id: RunId,
    status: RunStatus,
    state: &str,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, status);
    run.current_state = Some(state.into());
    runs::insert(pool, &run).await.unwrap();
}

async fn seed_pending_approval(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    stage_id: &str,
    stage_type: Option<&str>,
) -> Approval {
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = stage_id.into();
    stage.stage_type = stage_type.map(str::to_owned);
    stages::insert(pool, &stage).await.unwrap();
    let approval = make_approval(run_id, stage_id, ApprovalDecision::Pending);
    approvals::insert(pool, &approval).await.unwrap();
    approval
}

async fn work_of_kind(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    kind: WorkItemKind,
) -> impl Iterator<Item = db::work_item::WorkItem> {
    work_items::list_by_run(pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(move |item| item.kind == kind)
}

fn runtime_parts(
    pool: &sqlx::SqlitePool,
) -> (event_bus::EventSender, WorkQueue, Arc<Orchestrator>) {
    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    (events, queue, orchestrator)
}

fn test_orchestrator(pool: &sqlx::SqlitePool) -> Orchestrator {
    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    Orchestrator::new(pool.clone(), events, queue)
}

async fn seed_idea_and_run(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    run_id: RunId,
    status: RunStatus,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(pool, &make_run(run_id, idea_id, status))
        .await
        .unwrap();
}

fn retry_stage_command(run_id: RunId, stage_id: String) -> RetryStageCmd {
    RetryStageCmd {
        run_id,
        stage_id,
        consume_quota_budget_now: false,
        agent_execution_id: None,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    }
}

// boundary-no-op: scenarios still submit commands through the same handler with the fixture caller.
async fn fixture_command(
    handler: &CommandHandler,
    command: Command,
) -> anyhow::Result<engine::command_handler::Commanded> {
    handler.handle(command, CallerContext::test_fixture()).await
}

async fn stored_stage(pool: &sqlx::SqlitePool, id: StageExecutionId) -> StageExecution {
    stages::find_by_id(pool, id).await.unwrap().unwrap()
}

async fn stored_approval(pool: &sqlx::SqlitePool, id: ApprovalId) -> Approval {
    approvals::find_by_id(pool, id).await.unwrap().unwrap()
}

async fn stored_agent_execution(pool: &sqlx::SqlitePool, id: AgentExecutionId) -> AgentExecution {
    agent_executions::find_by_id(pool, id)
        .await
        .unwrap()
        .unwrap()
}

async fn stored_work_item(pool: &sqlx::SqlitePool, id: &str) -> db::work_item::WorkItem {
    work_items::find_by_id(pool, id).await.unwrap().unwrap()
}

fn test_recovery_service(pool: &sqlx::SqlitePool, event_capacity: usize) -> RecoveryService {
    RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(event_capacity),
    )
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

// These legacy-routing scenarios supply their own predicates for the two review exits.
fn freeze_review_transitions(run: &mut Run, release: &str, refine: &str) {
    let workflow_path = test_workflow_yaml_path();
    let catalog_path = test_agent_catalog_yaml_path();
    let plan = workflow::compiler::compile(&workflow_path, &catalog_path).unwrap();
    let mut workflow: serde_json::Value =
        serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let exits = workflow["states"]["state_9_implementation_reviewed"]["transitions"]
        .as_array_mut()
        .expect("implementation review has transitions");
    for (destination, predicate) in [
        ("state_11_manual_release", release),
        ("state_10_implementation_refined", refine),
    ] {
        let exit = exits
            .iter_mut()
            .find(|exit| exit["to"] == destination)
            .expect("implementation review exit exists");
        exit["when"] = predicate.into();
    }
    set_frozen_inputs(run, workflow.to_string(), plan.catalog_snapshot_json);
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
}

// boundary-no-op: these fixtures persist the JSON and its digests as a complete snapshot.
fn set_frozen_inputs(run: &mut Run, workflow: String, catalog: String) {
    run.workflow_snapshot_hash = Some(sha256_hex(&workflow));
    run.catalog_snapshot_hash = Some(sha256_hex(&catalog));
    run.workflow_snapshot_json = Some(workflow);
    run.catalog_snapshot_json = Some(catalog);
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
        started_at: Utc::now(),
        status,
        ..crate::test_records::agent_execution()
    }
}

// boundary-no-op: Shared ACP subprocess fixtures exercise the original caller and transport paths.
// Keep the root selectors for exact-name gate and boundary tests.
include!("integration/run_admission.rs");
include!("integration/workflow_conflicts.rs");
include!("integration/startup_recovery.rs");
include!("integration/run_cancellation.rs");
include!("integration/approval_and_release.rs");
include!("integration/retry_authority_recovery.rs");
include!("integration/quota_recovery.rs");
include!("integration/targeted_retry.rs");
include!("integration/input_context.rs");
include!("integration/workflow_transitions.rs");
include!("integration/steward.rs");
include!("integration/provider_sessions.rs");
include!("integration/artifact_outputs.rs");
include!("integration/prompt_recovery_and_output_repair.rs");
include!("integration/run_metadata_isolation.rs");

#[path = "../../domain/test-support/records.rs"]
mod test_records;
