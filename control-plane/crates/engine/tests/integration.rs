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
use domain::idea::Idea;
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

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("")
        .await
        .expect("isolated PostgreSQL owner");
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn file_backed_test_pool(db_path: &std::path::Path) -> sqlx::PgPool {
    crate::pg_fixture::registered(&db_path.to_string_lossy())
        .await
        .expect("PostgreSQL owner and shared writer")
}

fn fixture_task_is(item: &db::work_item::WorkItem, task_name: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(&item.payload_json).unwrap()["task_name"] == task_name
}

// These fixtures exercise dispatch immediately after enqueue, not scheduler timing.
async fn make_fixture_work_due(pool: &sqlx::PgPool, run_id: Option<RunId>, kind: WorkItemKind) {
    let changed = sqlx::query(
        "UPDATE work_items SET scheduled_at = $1 WHERE run_id IS NOT DISTINCT FROM $2 AND kind = $3 AND status = 'pending'",
    )
    .bind((Utc::now() - chrono::Duration::seconds(3)).to_rfc3339())
    .bind(run_id.map(|id| id.to_string()))
    .bind(kind.to_string())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        changed.rows_affected(),
        1,
        "fixture must have one pending {kind}"
    );
}

async fn insert_fixture_closed_source_claim(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    work_item_id: &str,
) {
    let now = Utc::now();
    artifact_contracts::insert_source_generation_claim(
        pool,
        domain::artifact_contracts::ArtifactSourceGenerationClaim {
            key: domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
                run_id,
                owner_kind: domain::mediation::OwnerKind::StageExecution,
                owner_id: stage_id.to_string(),
                stage_execution_id: Some(stage_id),
                agent_execution_id,
                source_work_item_id: work_item_id.to_string(),
            },
            current_session_generation_id: None,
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
}

// Positive frozen-run fixtures must authenticate the exact JSON they modify.
fn complete_fixture_snapshot_quartet(run: &mut Run) {
    if run.workflow_snapshot_json.is_none() || run.catalog_snapshot_json.is_none() {
        let plan = workflow::compiler::compile(
            run.workflow_yaml_path.as_deref().unwrap(),
            run.agent_catalog_yaml_path.as_deref().unwrap(),
        )
        .unwrap();
        run.workflow_snapshot_json
            .get_or_insert(plan.workflow_snapshot_json);
        run.catalog_snapshot_json
            .get_or_insert(plan.catalog_snapshot_json);
    }
    run.workflow_snapshot_hash = run.workflow_snapshot_json.as_deref().map(sha256_hex);
    run.catalog_snapshot_hash = run.catalog_snapshot_json.as_deref().map(sha256_hex);
}

// These tests replay historical raw payloads and isolate profile fallback. Give
// their old profile-only catalog a valid legacy pair, without enrolling it into
// the current mission protocol or borrowing unrelated current agent bindings.
fn freeze_legacy_profile_fixture(run: &mut Run) {
    let mut catalog: serde_json::Value =
        serde_json::from_str(run.catalog_snapshot_json.as_deref().unwrap()).unwrap();
    catalog["backend_profiles"]["fixture_lead_profile"] =
        serde_json::json!({"provider": "claude"});
    catalog["permission_profiles"] = serde_json::json!({"ORCH": {}});
    catalog["contracts"] = serde_json::json!({
        "LeadResolutionContract": {"format": "json", "required_fields": [
            "resolution_mode", "requires_operator_confirmation", "recommended_action", "rationale_summary"
        ]}
    });
    let mut agents = catalog
        .get("agents")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    for agent in &mut agents {
        agent["permission_profile"] = serde_json::json!("ORCH");
    }
    agents.push(serde_json::json!({
        "id": "fixture_lead", "system_role": "lead", "backend_profile": "fixture_lead_profile",
        "permission_profile": "ORCH", "lead_resolution_contract": "LeadResolutionContract"
    }));
    catalog["agents"] = agents.into();
    let state_id = run.current_state.as_deref().unwrap();
    let workflow = serde_json::json!({
        "workflow": {"id": "legacy-retry-profile-fixture"},
        "initial_state": state_id,
        "states": {state_id: {"label": "Legacy retry profile", "type": "compute", "owner": "fixture_lead"}}
    });
    let workflow_json = workflow.to_string();
    let catalog_json = catalog.to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(
        &workflow_json,
        &catalog_json,
        "legacy-retry-profile-agents.yaml",
    )
    .unwrap();
    assert!(
        plan.mission_context_version.is_none(),
        "historical raw payload fixture must stay legacy"
    );
    run.workflow_snapshot_json = Some(workflow_json);
    run.catalog_snapshot_json = Some(catalog_json);
    complete_fixture_snapshot_quartet(run);
}

// Legacy ACP/session fixtures explicitly own output-empty tasks. This does not
// admit unscoped payloads or overwrite any already-frozen run contract.
async fn freeze_empty_output_fixture_tasks(
    pool: &sqlx::PgPool,
    run_id: RunId,
    tasks: &[(&str, &str)],
) {
    let mut agents = vec![serde_json::json!({
        "id": "fixture_lead", "system_role": "lead", "backend_profile": "fixture_profile",
        "permission_profile": "ORCH", "lead_resolution_contract": "LeadResolutionContract"
    })];
    let mut states = serde_json::Map::new();
    let mut seen = std::collections::BTreeSet::new();
    for (stage_id, agent_id) in tasks {
        if seen.insert(*agent_id) {
            agents.push(serde_json::json!({
                "id": agent_id, "backend_profile": "fixture_profile",
                "permission_profile": "ORCH", "inputs": [], "outputs": []
            }));
        }
        states.insert((*stage_id).into(), serde_json::json!({
            "label": stage_id, "type": "compute", "owner": "fixture_lead",
            "run": {"sequence": [{"agent": agent_id, "task": stage_id, "inputs": [], "outputs": []}]}
        }));
    }
    let workflow = serde_json::json!({"workflow": {"id": "legacy-empty-output-fixture"},
        "initial_state": tasks[0].0, "states": states})
    .to_string();
    let catalog = serde_json::json!({
        "backend_profiles": {"fixture_profile": {"provider": "claude"}},
        "permission_profiles": {"ORCH": {}},
        "contracts": {"LeadResolutionContract": {"format": "json", "required_fields": [
            "resolution_mode", "requires_operator_confirmation", "recommended_action", "rationale_summary"
        ]}},
        "agents": agents
    }).to_string();
    let plan = workflow::compiler::compile_from_snapshot_json(
        &workflow,
        &catalog,
        "empty-output-fixture.yaml",
    )
    .unwrap();
    assert!(plan.mission_context_version.is_none());
    for (stage_id, agent_id) in tasks {
        let task = &plan.states[*stage_id].tasks[0];
        assert_eq!(task.task_name, *stage_id);
        assert_eq!(task.agent.agent_id, *agent_id);
        assert!(task.outputs.is_empty());
    }
    let frozen = sqlx::query(
        "UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2,
        catalog_snapshot_json=$3, catalog_snapshot_hash=$4 WHERE id=$5
        AND workflow_snapshot_json IS NULL AND workflow_snapshot_hash IS NULL
        AND catalog_snapshot_json IS NULL AND catalog_snapshot_hash IS NULL",
    )
    .bind(&workflow)
    .bind(sha256_hex(&workflow))
    .bind(&catalog)
    .bind(sha256_hex(&catalog))
    .bind(run_id.to_string())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        frozen.rows_affected(),
        1,
        "fixture may freeze only an unfrozen run"
    );
}

fn make_idea(id: IdeaId) -> Idea {
    Idea {
        id,
        title: "Test idea".into(),
        ..crate::test_records::test_idea()
    }
}

fn make_run(id: RunId, idea_id: IdeaId, status: RunStatus) -> Run {
    Run {
        id,
        status,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        artifact_root: "/tmp/art".into(),
        ..crate::test_records::test_run(idea_id)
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
    pool: &sqlx::PgPool,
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
        stage_id: "stage_test".into(),
        label: "Test Stage".into(),
        status,
        ..crate::test_records::test_stage(run_id)
    }
}

fn make_approval(run_id: RunId, stage_id: &str, decision: ApprovalDecision) -> Approval {
    Approval {
        stage_id: stage_id.to_string(),
        decision,
        ..crate::test_records::test_approval(run_id)
    }
}

async fn seed_workspace_stage(
    pool: &sqlx::PgPool,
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
            workflow_id: workflow_id.into(),
            workflow_title: workflow_title.into(),
            workspace_root: workspace.to_owned(),
            artifact_root: workspace.to_owned(),
            ..crate::test_records::test_run(idea_id)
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
    pool: &sqlx::PgPool,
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
    pool: &sqlx::PgPool,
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
    pool: &sqlx::PgPool,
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
    pool: &sqlx::PgPool,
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
    pool: &sqlx::PgPool,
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

fn test_orchestrator(pool: &sqlx::PgPool) -> Orchestrator {
    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    Orchestrator::new(pool.clone(), events, queue)
}

async fn seed_idea_and_run(
    pool: &sqlx::PgPool,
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

async fn stored_stage(pool: &sqlx::PgPool, id: StageExecutionId) -> StageExecution {
    stages::find_by_id(pool, id).await.unwrap().unwrap()
}

async fn stored_approval(pool: &sqlx::PgPool, id: ApprovalId) -> Approval {
    approvals::find_by_id(pool, id).await.unwrap().unwrap()
}

async fn stored_agent_execution(pool: &sqlx::PgPool, id: AgentExecutionId) -> AgentExecution {
    agent_executions::find_by_id(pool, id)
        .await
        .unwrap()
        .unwrap()
}

async fn stored_work_item(pool: &sqlx::PgPool, id: &str) -> db::work_item::WorkItem {
    work_items::find_by_id(pool, id).await.unwrap().unwrap()
}

fn test_recovery_service(pool: &sqlx::PgPool, event_capacity: usize) -> RecoveryService {
    RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(event_capacity),
    )
}

fn make_command_handler(pool: sqlx::PgPool) -> Arc<CommandHandler> {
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
        agent_id: "worker".into(),
        status,
        model: crate::test_records::agent_execution().model,
        ..crate::test_records::test_execution(Some(stage_execution_id))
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
        sqlx::query("UPDATE work_items SET scheduled_at = $1 WHERE id = $2")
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
            "UPDATE agent_execution_runtime_facts SET output_settlement = $1 WHERE agent_execution_id = $2",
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
        sqlx::query("UPDATE artifacts SET agent_execution_id = $1 WHERE id = $2")
            .bind(sibling.id.to_string())
            .bind(artifact.id.to_string())
            .execute(&pool)
            .await?;
        assert!(
            pending().await?,
            "same path and bytes cannot stand in for the correct execution"
        );
        sqlx::query("UPDATE artifacts SET agent_execution_id = $1 WHERE id = $2")
            .bind(ux.id.to_string())
            .bind(artifact.id.to_string())
            .execute(&pool)
            .await?;
        assert!(!pending().await?);
        sqlx::query("UPDATE artifact_source_generation_claims SET current_session_generation_id = $1 WHERE agent_execution_id = $2")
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

#[tokio::test]
async fn review_context_start_run_checks_closed_admission_before_creating_run_or_workspace() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let handler = make_command_handler(pool.clone());
    let workspace = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir().unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let frozen = tempfile::tempdir().unwrap();
    let workflow_path = frozen.path().join("workflow.yaml");
    std::fs::write(&workflow_path,std::fs::read_to_string(source.join("examples/workflows/full-mvp-live.yaml")).unwrap()
        .replacen("workflow:\n","workflow:\n  review_context_contract_version: v1\n",1)).unwrap();
    let command = Command::StartRun(StartRunCmd {
        idea_id,workflow_id:"review-context".into(),workflow_title:"Review context".into(),
        workspace_root:workspace.path().to_string_lossy().into_owned(),artifact_root:workspace.path().join("artifacts").to_string_lossy().into_owned(),
        workflow_yaml_path:workflow_path.to_string_lossy().into_owned(),
        agent_catalog_yaml_path:source.join("examples/agents/agents.yaml").to_string_lossy().into_owned(),
        delivery_configuration_json:Some(serde_json::json!({"repo_identifier":"review-context-test","repo_root":repo.path(),"base_branch":"main",
            "worktree_base_path":worktrees.path(),"target_branch":"cw/review-context","release_target_id":"app-store"}).to_string()),
        review_routing_json:None,rollout_contract_preflight_policy_json:None,closeout_readiness_mode:None,
    });
    let error = handler.handle(command,CallerContext::test_fixture()).await.err().expect("closed admission must reject actual StartRun");
    assert!(format!("{error:#}").contains("review_context_admission_closed"),"{error:#}");
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM runs").fetch_one(&pool).await.unwrap();
    assert_eq!(count,0);
    let queued:i64=sqlx::query_scalar("SELECT count(*) FROM work_items").fetch_one(&pool).await.unwrap();
    assert_eq!(queued,0);
    assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(),0,"closed new enrollment must leave no partial run directory");
}

#[path = "../../db/tests/support/review_context_gate.rs"]
mod review_context_gate_fixture;

#[tokio::test]
async fn review_context_start_run_fences_an_already_admitted_foreign_provider() -> anyhow::Result<()> {
    use db::repos::{review_context_admission as admission, review_source_access};
    let storage = tempfile::tempdir()?;
    let pool = file_backed_test_pool(&storage.path().join("control-plane.db")).await;
    let legacy_idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(legacy_idea)).await?;
    let legacy_run = RunId::new();
    runs::insert(&pool, &make_run(legacy_run, legacy_idea, RunStatus::Running)).await?;
    let legacy_stage = StageExecutionId::new();
    stages::insert(&pool, &make_stage(legacy_stage, legacy_run, StageStatus::Running)).await?;
    let legacy_agent = make_agent_execution(legacy_stage, AgentStatus::Running);
    agent_executions::insert(&pool, &legacy_agent).await?;
    // Reserve the real pre-send authority while the foreign execution is still
    // running. Starting protection must also fence this admit-before-launch gap.
    review_source_access::admit_provider_release(&pool, &review_source_access::Recipient::Agent {
        run_id: legacy_run,
        stage_execution_id: legacy_stage.to_string(),
        agent_execution_id: legacy_agent.id.to_string(),
        role_id: legacy_agent.agent_id.clone(),
    }, &[]).await?;

    let now = Utc::now().to_rfc3339();
    let receipt = admission::GateAttestation {
        gate_daemon_build: Some(admission::NativeBuild::capture(cfg!(debug_assertions))?),
        schema_version: "review_context_gate_attestation_v1".into(),
        contract_version: admission::CONTRACT_VERSION,
        cutover_policy_revision: admission::CUTOVER_POLICY_REVISION.into(),
        gate: "review-context".into(), exit_code: 0, expected_revision: 0,
        source_revision: "a".repeat(40),
        source_tree_sha256: admission::compiled_source_fingerprint().into(),
        build_identity: admission::executing_build_identity()?.into(),
        gate_script_sha256: "b".repeat(64), stdout_sha256: "c".repeat(64), stderr_sha256: "d".repeat(64),
        started_at: now.clone(), completed_at: now,
        runtime_proof: vec![review_context_gate_fixture::lane("files"), review_context_gate_fixture::lane("versioned_api")],
    };
    admission::attest_gate_and_enable(&pool, 0, &receipt).await?;
    admission::check_admission(&pool, Some(1)).await?;
    let idea_id = IdeaId::new();
    let mut new_idea = make_idea(idea_id);
    new_idea.body = format!("new protected seed {}", uuid::Uuid::new_v4());
    ideas::insert(&pool, &new_idea).await?;
    let workspace = tempfile::tempdir()?;
    let repo = tempfile::tempdir()?;
    initialize_git_repo_with_main(repo.path());
    let worktrees = tempfile::tempdir()?;
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let frozen = tempfile::tempdir()?;
    let workflow_path = frozen.path().join("workflow.yaml");
    std::fs::write(&workflow_path, std::fs::read_to_string(source.join("examples/workflows/full-mvp-live.yaml"))?
        .replacen("workflow:\n", "workflow:\n  review_context_contract_version: v1\n", 1))?;
    let command = Command::StartRun(StartRunCmd {
        idea_id, workflow_id: "review-context".into(), workflow_title: "Review context".into(),
        workspace_root: workspace.path().to_string_lossy().into_owned(),
        artifact_root: workspace.path().join("artifacts").to_string_lossy().into_owned(),
        workflow_yaml_path: workflow_path.to_string_lossy().into_owned(),
        agent_catalog_yaml_path: source.join("examples/agents/agents.yaml").to_string_lossy().into_owned(),
        delivery_configuration_json: Some(serde_json::json!({"repo_identifier":"review-context-test","repo_root":repo.path(),"base_branch":"main",
            "worktree_base_path":worktrees.path(),"target_branch":"cw/review-context","release_target_id":"app-store"}).to_string()),
        review_routing_json: None, rollout_contract_preflight_policy_json: None, closeout_readiness_mode: None,
    });
    let error = make_command_handler(pool.clone()).handle(command, CallerContext::test_fixture())
        .await.err().expect("an open native rollout gate must not bypass a foreign provider reservation");
    assert!(format!("{error:#}").contains("unconfined_provider_source_conflict"), "{error:#}");
    let run_count: i64 = sqlx::query_scalar("SELECT count(*) FROM runs WHERE idea_id=?")
        .bind(idea_id.to_string()).fetch_one(&pool).await?;
    assert_eq!(run_count, 0, "no protected source may be linked to a new run");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items").fetch_one(&pool).await?;
    assert_eq!(queued, 0);
    assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0, "hold must precede workspace/projection creation");
    assert_eq!(agent_executions::find_by_id(&pool, legacy_agent.id).await?.unwrap().status, AgentStatus::Running);
    Ok(())
}

// Additional retained-output and admission integration scenarios.

#[tokio::test]
async fn test_resolve_approval_readback_and_replay_without_full_rebuild() {
    let workspace = tempfile::tempdir().unwrap();
    let db_path = workspace.path().join("approval.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    let mut stage = make_stage(
        StageExecutionId::new(),
        run_id,
        StageStatus::WaitingApproval,
    );
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();
    let approval = make_approval(run_id, &stage.stage_id, ApprovalDecision::Requested);
    let sibling = make_approval(run_id, "another_gate", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();
    approvals::insert(&pool, &sibling).await.unwrap();
    // A real running workflow already published this run's initial
    // progress. Otherwise the restart scanner correctly discovers an
    // unreported run and schedules a first projection after approval.
    projections::publish_run_progress(&pool, run_id).await.unwrap();
    db::session_store::flush_execution(&pool).await.unwrap();
    projections::rebuild_run_summary(&pool, run_id).await.unwrap();
    projections::rebuild_stage_summaries(&pool, run_id)
        .await
        .unwrap();
    projections::rebuild_approval_inbox(&pool, run_id)
        .await
        .unwrap();

    // An unrelated read model can be unavailable while operator writes are healthy.
    let _unavailable_health_summary=crate::pg_fixture::WriteProbe::install(&pool,
             "publication_guards","UPDATE","NEW.relation='control_runtime_health_summary'",
             "RAISE EXCEPTION 'unrelated health projection unavailable'").await.unwrap();
    let cmd = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: approval.id,
        decision: ApprovalResolutionDecision::Approved,
        rationale: None,
        run_id,
        stage_id: stage.stage_id.clone(),
        idempotency_key: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    });
    let committed = make_command_handler(pool.clone())
        .handle(cmd.clone(), operator_mcp_caller("approvals.resolve"))
        .await
        .unwrap();
    pool.close().await;

    // A disconnected operator reopens the DB and redelivers the same request before a worker runs.
    let pool = file_backed_test_pool(&db_path).await;
    let inbox = projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].id, sibling.id.to_string());
    let summary = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert!(!summary.projection_lag);
    assert_eq!(
        (
            summary.total_stages,
            summary.completed_stages,
            summary.pending_approvals
        ),
        (1, 1, 1)
    );
    let stages = projections::list_stages_projection(&pool, &run_id.to_string())
        .await
        .unwrap();
    assert_eq!(stages[0].status, "completed");
    assert!(!stages[0].has_pending_approval);

    let replay = make_command_handler(pool.clone())
        .handle(cmd, operator_mcp_caller("approvals.resolve"))
        .await
        .unwrap();
    assert!(
        matches!(replay.result, CommandResult::StageApproved { approval_id } if approval_id == approval.id)
    );
    assert_eq!(replay.journal_id, committed.journal_id);
    let advances = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == WorkItemKind::AdvanceRun)
        .count();
    assert_eq!(advances, 1);
    let journal_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE run_id = $1 AND command_type = 'ResolveApproval'",
    ).bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(journal_rows, 1);
}

#[tokio::test]
async fn test_resolve_approval_rolls_back_with_its_operator_readback() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    let stage = make_stage(
        StageExecutionId::new(),
        run_id,
        StageStatus::WaitingApproval,
    );
    stages::insert(&pool, &stage).await.unwrap();
    let approval = make_approval(run_id, &stage.stage_id, ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await.unwrap();
    projections::rebuild_approval_inbox(&pool, run_id)
        .await
        .unwrap();
    let unavailable_inbox=crate::pg_fixture::WriteProbe::install(&pool,
             "publication_guards","DELETE","OLD.relation='control_approval_inbox'",
             "RAISE EXCEPTION 'inbox unavailable'").await.unwrap();
    let cmd = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: approval.id,
        decision: ApprovalResolutionDecision::Approved,
        rationale: None,
        run_id,
        stage_id: stage.stage_id.clone(),
        idempotency_key: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    });
    let handler = make_command_handler(pool.clone());
    assert!(handler
        .handle(cmd.clone(), operator_mcp_caller("approvals.resolve"))
        .await
        .is_err());
    assert_eq!(
        approvals::find_by_id(&pool, approval.id)
            .await
            .unwrap()
            .unwrap()
            .decision,
        ApprovalDecision::Requested
    );
    assert_eq!(
        stages::find_by_id(&pool, stage.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::WaitingApproval
    );
    assert!(work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .is_empty());
    unavailable_inbox.remove()
        .await
        .unwrap();
    handler
        .handle(cmd, operator_mcp_caller("approvals.resolve"))
        .await
        .unwrap();
    assert!(projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn preclaimed_startup_requeue_keeps_terminal_valid_targeted_outputs() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let now = Utc::now();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();

    for (status, valid, targeted, expected) in [
        (AgentStatus::Completed, true, true, WorkItemStatus::Running),
        (AgentStatus::Failed, true, true, WorkItemStatus::Running),
        (AgentStatus::Running, true, true, WorkItemStatus::Pending),
        (AgentStatus::Completed, false, true, WorkItemStatus::Pending),
        (AgentStatus::Completed, true, false, WorkItemStatus::Pending),
    ] {
        let execution = make_agent_execution(stage_id, status.clone());
        agent_executions::insert(&pool, &execution).await.unwrap();
        let item_id = format!("preclaimed-{status}-{valid}-{targeted}");
        let mut payload = serde_json::json!({
            "run_id": run_id,
            "stage_id": "stage_test",
            "stage_execution_id": stage_id,
            "p058_claimed": {"agent_execution_id": execution.id},
        });
        if targeted {
            payload["targeted_retry"] = serde_json::json!({"reason": "operator_targeted_retry"});
        }
        let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution.id, now);
        facts.output_settlement = match (valid, &status) {
            (true, AgentStatus::Failed) => AgentOutputSettlement::ValidOutputsFromFailedExecution,
            (true, _) => AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            (false, _) => AgentOutputSettlement::MissingRequiredOutputs,
        };
        facts.valid_required_outputs = valid;
        agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .unwrap();
        work_items::enqueue(
            &pool,
            &db::work_item::WorkItem {
                id: item_id.clone(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: payload.to_string(),
                status: WorkItemStatus::Running,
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

        let before = work_items::find_by_id(&pool, &item_id)
            .await
            .unwrap()
            .unwrap();
        work_items::requeue_running_preclaimed_invoke_for_stage(
            &pool,
            run_id,
            stage_id,
            "stage_test",
        )
        .await
        .unwrap();
        let after = work_items::find_by_id(&pool, &item_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, expected, "{status}/{valid}/{targeted}");
        let after_payload: serde_json::Value = serde_json::from_str(&after.payload_json).unwrap();
        if expected == WorkItemStatus::Running {
            assert_eq!(after.payload_json, before.payload_json);
        } else {
            assert!(after_payload.get("p058_claimed").is_none());
            assert!(after_payload.get("p061_startup_recovery").is_some());
        }
    }
}

#[tokio::test]
async fn test_retry_stage_on_blocked_implementation_review_targets_explicit_failed_agent() {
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
                agent_execution_id: Some(failed_auditor_id),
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
        .expect("explicit targeted retry should create the next implementation review attempt");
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
        "targeted retry should enqueue only the failed review agent"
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
    .expect("explicit targeted retry should create a targeted retry authority");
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
async fn p117_dynamic_review_routes_and_aggregates_without_artifact_files() {
    check_versioned_review_aggregation(false).await;
}

#[tokio::test]
async fn p117_dynamic_review_rejects_an_earlier_attempts_output() {
    check_versioned_review_aggregation(true).await;
}

async fn check_versioned_review_aggregation(missing_current_review: bool) {
    use db::repos::workflow_outputs::{self, CommitOutputs};
    use std::collections::BTreeMap;

    let pool = test_pool().await;
    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let mut workflow: serde_yaml::Value =
        serde_yaml::from_slice(&std::fs::read(test_workflow_yaml_path()).unwrap()).unwrap();
    workflow["workflow"]["execution"]["artifact_transport"] = "versioned_api".into();
    std::fs::write(&workflow_path, serde_yaml::to_string(&workflow).unwrap()).unwrap();
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = temp.path().to_str().unwrap().into();
    run.current_state = Some("state_4_proposal_reviewed".into());
    run.workflow_yaml_path = Some(workflow_path.to_str().unwrap().into());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.artifact_root = temp.path().join("no-directory").to_str().unwrap().into();
    std::fs::write(&run.artifact_root, "cannot hold intermediate files").unwrap();
    complete_fixture_snapshot_quartet(&mut run);
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Pending);
    stage.stage_id = run.current_state.unwrap();
    let mut previous = stage.clone();
    previous.id = StageExecutionId::new();
    previous.started_at -= chrono::Duration::minutes(10);
    stage.attempt_number = 2;
    stages::insert(&pool, &previous).await.unwrap();
    stages::insert(&pool, &stage).await.unwrap();
    let stage_key = stage.id.to_string();
    let proposal = "Review the Rust scheduler.";
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id,
            stage_execution_id: &previous.id.to_string(),
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "fixture:proposal",
            inputs: &[],
            outputs: &BTreeMap::from([
                ("proposal_current".into(), proposal.into()),
                ("idea_brief".into(), "Review routing".into()),
                (
                    "proposal_review_product_owner".into(),
                    "review from the previous attempt".into(),
                ),
            ]),
        },
    )
    .await
    .unwrap();
    stages::settle(
        &pool,
        previous.id,
        StageSettlementKind::Completed,
        Utc::now(),
    )
    .await
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );
    orchestrator.advance_run(run_id).await.unwrap();
    let generation = workflow_outputs::current_generation(&pool, run_id)
        .await
        .unwrap();
    let plan_record =
        workflow_outputs::read_at(&pool, run_id, "agent_selection_plan_v1", generation)
            .await
            .unwrap()
            .unwrap();
    let plan: domain::routing::AgentSelectionPlanV1 =
        serde_json::from_str(&plan_record.content).unwrap();
    assert_eq!(
        plan.proposal_md5,
        format!("{:x}", md5::Md5::digest(proposal.as_bytes()))
    );
    assert_eq!(plan.selected_agents.len(), 4);
    let reviewers = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(reviewers.len(), 4);
    let mut names = Vec::new();
    for item in reviewers {
        let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
        let name = payload["task_outputs"][0].as_str().unwrap().to_owned();
        let mut agent = make_agent_execution(stage.id, AgentStatus::Running);
        agent.agent_id = payload["agent_id"].as_str().unwrap().into();
        agent_executions::insert(&pool, &agent).await.unwrap();
        let execution_key = agent.id.to_string();
        sqlx::query("UPDATE work_items SET status='running', payload_json=json_set(payload_json,
            '$.p058_claimed.agent_execution_id', $1, '$.workflow_output_execution', $1,
            '$.workflow_output_generation', $2, '$.workflow_data_plane', 'forge_api_v1') WHERE id=$3")
            .bind(&execution_key).bind(generation).bind(&item.id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO artifact_source_generation_claims
            (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
            VALUES ($1,$2,$2,$3,$4,$5,$5)")
            .bind(run_id.to_string()).bind(&stage_key).bind(&execution_key).bind(&item.id)
            .bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
        if !(missing_current_review && name == "proposal_review_product_owner") {
            workflow_outputs::commit(
                &pool,
                &CommitOutputs {
                    run_id,
                    stage_execution_id: &stage_key,
                    agent_execution_id: Some(&execution_key),
                    expected_generation: generation,
                    idempotency_key: &execution_key,
                    inputs: &["proposal_current".into()],
                    outputs: &BTreeMap::from([(
                        name.clone(),
                        format!("result of {}", agent.agent_id),
                    )]),
                },
            )
            .await
            .unwrap();
        }
        sqlx::query("UPDATE agent_executions SET status='completed' WHERE id=?")
            .bind(&execution_key)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE work_items SET status='completed' WHERE id=?")
            .bind(&item.id)
            .execute(&pool)
            .await
            .unwrap();
        let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
        facts.valid_required_outputs = true;
        facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .unwrap();
        names.push(name);
    }
    orchestrator.advance_run(run_id).await.unwrap();
    let all = work_items::list_by_run(&pool, run_id).await.unwrap();
    let aggregate = all
        .iter()
        .filter_map(|item| serde_json::from_str::<serde_json::Value>(&item.payload_json).ok())
        .find(|payload| payload["task_name"] == "aggregate_proposal_reviews");
    if missing_current_review {
        assert!(aggregate.is_none());
        let blocked = stages::find_by_id(&pool, stage.id).await.unwrap().unwrap();
        assert_eq!(blocked.status, StageStatus::Blocked);
        assert!(blocked
            .validation_failure_json
            .unwrap()
            .contains("another stage attempt"));
        return;
    }
    let aggregate = aggregate.expect("aggregator work item");
    let inputs = aggregate["task_inputs"].as_array().unwrap();
    assert!(names
        .iter()
        .all(|name| inputs.contains(&serde_json::json!(name))));
    assert!(names
        .iter()
        .all(|name| aggregate["prompt"].as_str().unwrap().contains(name)));
    let frontier = aggregate["p060_input_generation"].as_i64().unwrap();
    let bundle = workflow_outputs::read_at(&pool, run_id, "review_corpus_bundle_v2", frontier)
        .await
        .unwrap()
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&bundle.content).unwrap();
    for version in manifest["selected_review_versions"].as_array().unwrap() {
        let record = workflow_outputs::read_at(
            &pool,
            run_id,
            version["name"].as_str().unwrap(),
            version["generation"].as_i64().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(record.sha256, version["sha256"]);
        assert_eq!(record.stage_execution_id, stage_key);
    }
    let bundle: domain::routing::ReviewCorpusBundleV2 = serde_json::from_value(manifest).unwrap();
    assert_eq!(bundle.selection_plan_hash, plan.plan_hash);
    assert_eq!(bundle.reviewer_count, 4);
}

#[cfg(unix)]
#[tokio::test]
async fn steward_executor_tests_unowned_provider_holds_for_foreign_projections() {
    steward_acp_dispatch(true).await
}

#[cfg(unix)]
async fn steward_acp_dispatch(protected: bool) {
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
    if protected {
        let root = temp_root.join("retained-run");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("delivery-receipt.json"), "fixture").unwrap();
        sqlx::query("UPDATE runs SET artifact_root=?,workspace_root=?,workflow_snapshot_json=? WHERE id=(SELECT id FROM runs LIMIT 1)")
            .bind(root.to_str()).bind(root.to_str()).bind(r#"{"workflow":{"review_context_contract_version":"v1"}}"#)
            .execute(&pool).await.unwrap();
    }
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

    make_fixture_work_due(&pool, None, WorkItemKind::StewardAnalysis).await;
    assert!(executor.process_next_item().await.unwrap());
    let analyses = db::repos::steward::list_analyses(&pool, 10, None)
        .await
        .unwrap();
    assert_eq!(analyses.len(), 1);
    if protected {
        assert!(analyses[0].health_report_artifact_id.is_none(), "unconfined provider launched with retained foreign data");
        assert!(analyses[0].audit_report_artifact_id.is_none());
        assert!(analysis_root(&artifact_base, &analyses[0].id).join("active-catalog-io/steward/metrics-window.json").is_file());
        return;
    }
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
async fn run_advancement_recovers_checkpoint_files_after_the_summary_committed() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("checkpoint.sqlite");
    let meta = temp.path().join("meta");
    std::fs::write(&meta, b"temporarily unavailable export directory").unwrap();
    let pool = file_backed_test_pool(&db).await;
    let idea = make_idea(IdeaId::new());
    let mut run = make_run(RunId::new(), idea.id, RunStatus::Completed);
    run.chainworks_meta_root = Some(meta.display().to_string());
    ideas::insert(&pool, &idea).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    assert!(orchestrator.advance_run(run.id).await.is_err());
    let snapshot = artifact_contracts::find_run_state_projection(&pool, run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.run_state_json["status"], "completed");
    drop(orchestrator);
    // Inspect the committed obligation before admission. Reopen drains
    // outstanding checkpoints before any command or reader can proceed.
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM projection_invalidation_log
        WHERE projection_name = 'run_state_projections' AND primary_key = $1 AND is_consumed = 0",
    )
    .bind(run.id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        pending, 1,
        "the export must remain replayable after the checkpoint commit"
    );
    pool.close().await;
    let failed = crate::pg_fixture::registered(&db.to_string_lossy()).await;
    assert!(failed.is_err(), "admitted a checkpoint with an unavailable export path");
    std::fs::remove_file(meta).unwrap();
    let pool = file_backed_test_pool(&db).await;
    while projections::drain_oldest_pending_invalidation(&pool)
        .await
        .unwrap()
        .is_some()
    {}
    let snapshot = artifact_contracts::find_run_state_projection(&pool, run.id)
        .await
        .unwrap()
        .unwrap();
    for (path, expected) in [
        (
            snapshot.exported_active_index_path,
            snapshot.active_index_json,
        ),
        (snapshot.exported_run_state_path, snapshot.run_state_json),
    ] {
        let bytes = std::fs::read(path.unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn run_advancement_dispatches_work_while_projection_consumer_is_down() {
    for kind in [
        WorkItemKind::AdvanceRun,
        WorkItemKind::TriggerNextStage,
        WorkItemKind::SettleStage,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let pool = file_backed_test_pool(&temp.path().join("active.sqlite")).await;
        let idea = make_idea(IdeaId::new());
        let mut run = make_run(RunId::new(), idea.id, RunStatus::Running);
        run.current_state = Some("build".into());
        run.workflow_yaml_path = Some("workflow.yaml".into());
        run.agent_catalog_yaml_path = Some("agents.yaml".into());
        run.workspace_root = temp.path().display().to_string();
        run.artifact_root = run.workspace_root.clone();
        ideas::insert(&pool, &idea).await.unwrap();
        runs::insert(&pool, &run).await.unwrap();
        freeze_empty_output_fixture_tasks(&pool, run.id, &[("build", "fixture-agent")]).await;
        let unavailable_run_state=crate::pg_fixture::WriteProbe::install(&pool,
             "publication_guards","INSERT","NEW.relation='control_run_state_projections'",
             "RAISE EXCEPTION 'run-state consumer disabled'").await.unwrap();
        let events = event_bus::new_bus(8);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        let executor = engine::executor::BackgroundExecutor::new(
            pool.clone(),
            queue.clone(),
            orchestrator,
            Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
            events,
        );
        queue
            .enqueue(
                kind.clone(),
                Some(run.id),
                None,
                serde_json::json!({"run_id":run.id.to_string()}),
            )
            .await
            .unwrap();
        make_fixture_work_due(&pool, Some(run.id), kind.clone()).await;
        assert!(executor.process_next_item().await.unwrap());
        let items = work_items::list_by_run(&pool, run.id).await.unwrap();
        assert!(items
            .iter()
            .any(|i| i.kind == kind && i.status == WorkItemStatus::Completed));
        assert!(items
            .iter()
            .any(|i| i.kind == WorkItemKind::InvokeAgent && i.status == WorkItemStatus::Pending));
        let stages = projections::list_stages_projection(&pool, &run.id.to_string())
            .await
            .unwrap();
        assert_eq!(stages.len(), 1);
        assert_eq!(stages[0].status, "running");
        assert!(stages[0].projection_lag);
        db::session_store::flush_execution(&pool).await.unwrap();
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projection_invalidation_log
            WHERE projection_name = 'run_state_projections' AND primary_key = $1 AND is_consumed = 0")
            .bind(run.id.to_string()).fetch_one(&pool).await.unwrap();
        assert_eq!(pending, 1);
        unavailable_run_state.remove()
            .await
            .unwrap();
        while projections::drain_oldest_pending_invalidation(&pool)
            .await
            .unwrap()
            .is_some()
        {}
        let refreshed = projections::list_stages_projection(&pool, &run.id.to_string())
            .await
            .unwrap();
        assert!(!refreshed[0].projection_lag);
        let contracts = artifact_contracts::find_run_state_projection(&pool, run.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(contracts.run_state_json["current_state"], "build");
    }
}

#[tokio::test]
async fn run_advancement_keeps_operator_state_and_recovers_deferred_projections_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("advance.sqlite");
    let pool = file_backed_test_pool(&path).await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Completed))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(StageExecutionId::new(), run_id, StageStatus::Completed),
    )
    .await
    .unwrap();
    let unavailable_health=crate::pg_fixture::WriteProbe::install(&pool,
             "publication_guards","UPDATE","NEW.relation='control_runtime_health_summary'",
             "RAISE EXCEPTION 'health projection unavailable'").await.unwrap();

    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .advance_run(run_id)
        .await
        .expect("run progress must not wait for the health rollup");
    orchestrator.advance_run(run_id).await.unwrap();
    let summary = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (summary.status.as_str(), summary.completed_stages),
        ("completed", 1)
    );
    assert!(!summary.projection_lag);
    let contracts = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(contracts.run_state_json["status"], "completed");
    drop(orchestrator);
    pool.close().await;

    let pool = file_backed_test_pool(&path).await;
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM projection_invalidation_log
        WHERE projection_name = 'runtime_health_summary' AND is_consumed = 0",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        pending, 1,
        "both advances must leave one durable health refresh"
    );
    unavailable_health.remove()
        .await
        .unwrap();
    while projections::drain_oldest_pending_invalidation(&pool)
        .await
        .unwrap()
        .is_some()
    {}
    let updated: i64 =
        sqlx::query_scalar("SELECT updated_at_ms FROM runtime_health_summary WHERE id = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(updated > 0);
}


#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn approval_waits_for_durable_progress_before_replacing_a_waiting_run() -> anyhow::Result<()>
{
    approval_checkpoint_order(false).await
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn approval_preserves_a_checkpoint_after_its_publisher_failed() -> anyhow::Result<()> {
    approval_checkpoint_order(true).await
}

async fn approval_checkpoint_order(fail_export: bool) -> anyhow::Result<()> {
    use std::time::Duration;
    let workspace = tempfile::tempdir()?;
    let pool = file_backed_test_pool(&workspace.path().join("waiting.sqlite")).await;
    let pg = crate::pg_fixture::server().await?;
    db::review_storage::verify_backend(&pg).await?;
    let idea = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea)).await?;
    let mut run = make_run(run_id, idea, RunStatus::WaitingApproval);
    run.workspace_root = workspace.path().to_string_lossy().into_owned();
    run.artifact_root = workspace
        .path()
        .join("artifacts")
        .to_string_lossy()
        .into_owned();
    let mut stage = make_stage(
        StageExecutionId::new(),
        run_id,
        StageStatus::WaitingApproval,
    );
    stage.stage_type = Some("manual_gate".into());
    run.current_state = Some(stage.stage_id.clone());
    runs::insert(&pool, &run).await?;
    stages::insert(&pool, &stage).await?;
    let approval = make_approval(run_id, &stage.stage_id, ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await?;
    projections::rebuild_stage_summaries(&pool, run_id).await?;
    projections::rebuild_approval_inbox(&pool, run_id).await?;
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    let store: String = sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    let handler = make_command_handler(pool.clone());
    let command = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: approval.id,
        decision: ApprovalResolutionDecision::Approved,
        rationale: None,
        run_id,
        stage_id: stage.stage_id.clone(),
        idempotency_key: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    });

    if fail_export {
        let reject_progress_batch=crate::pg_fixture::WriteProbe::install(&pool,
             "publication_guards","INSERT","NEW.relation='record_projection_invalidation_log' AND NEW.facts->>'projection_name'='artifact_noise_summary'",
             "RAISE EXCEPTION 'checkpoint write unavailable'").await?;
        let failed = projections::publish_run_progress(&pool, run_id)
            .await
            .unwrap_err();
        assert!(
            format!("{failed:#}").contains("checkpoint write unavailable"),
            "{failed:#}"
        );
        let result = handler
            .handle(command.clone(), operator_mcp_caller("approvals.resolve"))
            .await;
        let error = result.err().expect("approval bypassed the failed export");
        assert!(
            error.is::<db::session_store::ProgressPublicationPending>(),
            "{error:#}"
        );
        let unchanged: bool = sqlx::query_scalar(
            "SELECT p.revision>p.applied_revision AND r.facts->>'status'='waiting_approval'
             AND NOT EXISTS(SELECT 1 FROM public.work_items w WHERE w.store_id=p.store_id
               AND w.run_id=p.run_id AND w.kind='advance_run')
             FROM public.run_progress p JOIN public.publication_guards r
              ON r.store_id=p.store_id AND r.relation='control_runs' AND r.identity=p.run_id
             WHERE p.store_id=$1 AND p.run_id=$2",
        )
        .bind(&store)
        .bind(run_id.to_string())
        .fetch_one(&pg)
        .await?;
        assert!(unchanged);
        reject_progress_batch.remove()
            .await?;
        projections::publish_run_progress(&pool, run_id).await?;
    } else {
        // The owner was admitted before this run existed. Establish its first
        // durable waiting revision through the same path as live gate entry.
        projections::publish_run_progress(&pool, run_id).await?;
    }

    // Pause publication after it has selected the waiting run, before the
    // checkpoint upsert. Approving at this point used to strand the revision.
    let mut lock = pg.begin().await?;
    let (pid, revision): (i32, i64) = sqlx::query_as(
        "SELECT pg_backend_pid(), revision FROM public.run_progress
         WHERE store_id=$1 AND run_id=$2 AND run_status='waiting_approval'
           AND revision=applied_revision FOR UPDATE",
    )
    .bind(&store)
    .bind(run_id.to_string())
    .fetch_one(&mut *lock)
    .await?;
    let publish_pool = pool.clone();
    let progress =
        tokio::spawn(async move { projections::publish_run_progress(&publish_pool, run_id).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))
                   AND query LIKE '%INSERT INTO public.run_progress%')",
        )
        .bind(pid)
        .fetch_one(&pg)
        .await?
        {
            anyhow::ensure!(
                !progress.is_finished(),
                "progress writer left before row lock"
            );
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    let issuer = handler.clone();
    let replay = command.clone();
    let mut decision = tokio::spawn(async move {
        issuer
            .handle(command, operator_mcp_caller("approvals.resolve"))
            .await
    });
    let early = tokio::time::timeout(Duration::from_millis(150), &mut decision).await;
    lock.commit().await?;
    let published = progress.await?;
    if let Ok(result) = early {
        result??;
        anyhow::bail!(
            "approval passed an in-flight checkpoint, progress error {:?}",
            published.err()
        );
    }
    published?;
    let receipt = decision.await??;
    let repeated = handler
        .handle(replay, operator_mcp_caller("approvals.resolve"))
        .await?;
    assert_eq!(receipt.journal_id, repeated.journal_id);
    let row: (i64, i64, String, String, i64) = sqlx::query_as(
        "SELECT p.revision,p.applied_revision,p.run_status,r.facts->>'status',
          (SELECT COUNT(*) FROM public.work_items w WHERE w.store_id=p.store_id
            AND w.run_id=p.run_id AND w.kind='advance_run' AND w.status='pending')
         FROM public.run_progress p JOIN public.publication_guards r
           ON r.store_id=p.store_id AND r.relation='control_runs' AND r.identity=p.run_id
         WHERE p.store_id=$1 AND p.run_id=$2",
    )
    .bind(&store)
    .bind(run_id.to_string())
    .fetch_one(&pg)
    .await?;
    assert_eq!(
        row,
        (
            revision + 1,
            revision + 1,
            "waiting_approval".into(),
            "running".into(),
            1
        )
    );
    projections::publish_run_progress(&pool, run_id).await?;
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}


async fn imported_manual_fixture(
    failed: bool,
) -> anyhow::Result<(
    tempfile::TempDir,
    sqlx::PgPool,
    sqlx::PgPool,
    String,
    RunId,
    StageExecutionId,
)> {
    let root = tempfile::tempdir()?;
    let pool = file_backed_test_pool(&root.path().join("import.sqlite")).await;
    let pg = crate::pg_fixture::server().await?;
    db::review_storage::verify_backend(&pg).await?;
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    let store: String = sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&pool)
        .await?;
    let workflow = root.path().join("manual.yaml");
    let catalog = root.path().join("agents.yaml");
    std::fs::write(
        &workflow,
        r#"{"schema_version":1,
        "workflow":{"id":"wf-test","name":"Test Workflow","execution":{"artifact_transport":"versioned_api"}},
        "initial_state":"approve","states":{"approve":{"type":"manual_gate","label":"Grant","owner":"alpha",
        "approval":"required","transitions":[{"to":"done","when":"approval.granted == true"}]},
        "done":{"type":"end","label":"Done","owner":"alpha"}}}"#,
    )?;
    let matrix = include_str!("../../../../examples/agents/codex-model-variant-matrix.v1.json");
    std::fs::write(
        root.path().join("codex-model-variant-matrix.v1.json"),
        matrix,
    )?;
    let matrix: serde_json::Value = serde_json::from_str(matrix)?;
    let mut profiles = serde_json::json!({"fixture":{"provider":"antigravity","mcp":[]}});
    for p in matrix["production_profiles"].as_array().unwrap() {
        profiles[p["backend_profile_id"].as_str().unwrap()] = serde_json::json!({
            "provider":matrix["provider"],"model":p["model_id"],"effort":p["effort"]
        });
    }
    std::fs::write(
        &catalog,
        serde_json::json!({"schema_version":1,"backend_profiles":profiles,
        "agents":[{"id":"alpha","backend_profile":"fixture","prompt":"Check.","system_role":"lead",
         "permission_profile":"LOCAL","lead_resolution_contract":"LeadResolutionContract"}],
        "permission_profiles":{"LOCAL":{"filesystem":{"read":[],"write":[]}}},
        "contracts":{"LeadResolutionContract":{"format":"json"}},"artifacts":{}})
        .to_string(),
    )?;
    let (run_id, stage_id) = add_manual_gate(&root, &pool, failed).await?;
    Ok((root, pool, pg, store, run_id, stage_id))
}

async fn add_manual_gate(
    root: &tempfile::TempDir,
    pool: &sqlx::PgPool,
    failed: bool,
) -> anyhow::Result<(RunId, StageExecutionId)> {
    let workflow = root.path().join("manual.yaml");
    let catalog = root.path().join("agents.yaml");
    let idea = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(pool, &make_idea(idea)).await?;
    let mut run = make_run(
        run_id,
        idea,
        if failed {
            RunStatus::Blocked
        } else {
            RunStatus::WaitingApproval
        },
    );
    run.current_state = Some("approve".into());
    run.workspace_root = root.path().display().to_string();
    run.chainworks_meta_root = Some(root.path().join("meta").display().to_string());
    run.artifact_root = root.path().join("artifacts").display().to_string();
    run.workflow_yaml_path = Some(workflow.display().to_string());
    run.agent_catalog_yaml_path = Some(catalog.display().to_string());
    complete_fixture_snapshot_quartet(&mut run);
    runs::insert(pool, &run).await?;
    let mut stage = make_stage(
        StageExecutionId::new(),
        run_id,
        if failed {
            StageStatus::Failed
        } else {
            StageStatus::WaitingApproval
        },
    );
    stage.stage_id = "approve".into();
    stage.stage_type = Some("manual_gate".into());
    if failed {
        stage.completed_at = Some(Utc::now());
        stage.settlement_kind = Some(domain::stage::StageSettlementKind::Failed);
    }
    stages::insert(pool, &stage).await?;
    Ok((run_id, stage.id))
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn blocked_approval_allows_an_independent_retry_to_commit() -> anyhow::Result<()> {
    concurrent_manual_commands(false).await
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn blocked_approval_excludes_a_retry_reusing_its_request() -> anyhow::Result<()> {
    concurrent_manual_commands(true).await
}

async fn concurrent_manual_commands(reuse_request: bool) -> anyhow::Result<()> {
    use std::time::Duration;
    let (root, pool, pg, store, first, _) = imported_manual_fixture(false).await?;
    let approval = make_approval(first, "approve", ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await?;
    let (second, _) = add_manual_gate(&root, &pool, true).await?;
    db::session_store::flush_execution(&pool).await?;
    for run in [first, second] {
        projections::rebuild_after_recovery(&pool, run).await?;
        projections::publish_run_progress(&pool, run).await?;
    }
    let handler = make_command_handler(pool.clone());
    let mut lock = pg.begin().await?;
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM public.run_progress WHERE store_id=$1
           AND run_id=$2 AND revision=applied_revision AND run_status='waiting_approval' FOR UPDATE",
    )
    .bind(&store)
    .bind(first.to_string())
    .fetch_one(&mut *lock)
    .await?;
    let mut approver = operator_mcp_caller("approvals.resolve");
    approver.request_id = Some(uuid::Uuid::new_v4().to_string());
    let approve = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: approval.id,
        decision: ApprovalResolutionDecision::Approved,
        rationale: None,
        run_id: first,
        stage_id: "approve".into(),
        idempotency_key: None,
        request_id: approver.request_id.clone(),
    });
    let request = approver.request_id.clone();
    let issuer = handler.clone();
    let pending = tokio::spawn(async move { issuer.handle(approve, approver).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))
                   AND query LIKE '%FROM public.run_progress%FOR UPDATE%')",
        )
        .bind(pid)
        .fetch_one(&pg)
        .await?
        {
            anyhow::ensure!(!pending.is_finished(), "approval did not wait for progress");
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;

    let mut caller = operator_mcp_caller("stages.retry");
    caller.request_id = if reuse_request { request } else { Some(uuid::Uuid::new_v4().to_string()) };
    let retry = Command::RetryStage(RetryStageCmd {
        run_id: second,
        stage_id: "approve".into(),
        consume_quota_budget_now: false,
        agent_execution_id: None,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction: None,
        request_id: caller.request_id.clone(),
    });
    let attempt = handler.handle(retry.clone(), caller.clone());
    tokio::pin!(attempt);
    // Observe the actual lock chain. A reused request must wait until the
    // grant is durable and then recheck the committed request row.
    let conflict = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity a
               JOIN pg_stat_activity r ON a.pid=ANY(pg_blocking_pids(r.pid))
               WHERE $1=ANY(pg_blocking_pids(a.pid)) AND r.wait_event='advisory'
                 AND r.query LIKE '%pg_advisory_xact_lock%')",
        )
        .bind(pid)
        .fetch_one(&pg)
        .await?
        {
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    };
    let early = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::select! {
            result = &mut attempt => anyhow::Ok(Some(result)),
            wait = conflict => { wait?; Ok(None) }
        }
    })
    .await??;
    let still_blocked = !pending.is_finished();
    lock.rollback().await?;
    let grant = pending.await??;
    assert!(still_blocked);
    if reuse_request {
        assert!(early.is_none(), "request reservation did not serialize");
        let err = attempt.await.err().expect("two commands shared a request");
        assert!(format!("{err:#}").contains("IDEMPOTENCY_IN_FLIGHT"), "{err:#}");
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.work_items WHERE store_id=$1 AND run_id=$2",
        )
        .bind(&store)
        .bind(second.to_string())
        .fetch_one(&pg)
        .await?;
        assert_eq!(count, 0);
        handler.db_writer().shutdown().await;
        pool.close().await;
        pg.close().await;
        return Ok(());
    }
    let response = early.expect("independent retry blocked on the approval advisory lock")?;
    let replay = handler.handle(retry, caller).await?;
    assert_eq!(response.journal_id, replay.journal_id);

    // Check the two durable transactions directly, including commit order.
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT w.run_id, j.identity, w.queue_rowid, s.revision FROM public.work_items w
           JOIN public.scheduler_reports s ON s.store_id=w.store_id AND s.xmin=w.xmin
           JOIN public.publication_guards j ON j.store_id=w.store_id AND j.xmin=w.xmin
              AND j.relation='control_command_journal' AND j.facts->>'run_id'=w.run_id
          WHERE w.store_id=$1 AND w.run_id IN ($2,$3) AND w.kind='advance_run'
          ORDER BY w.queue_rowid",
    )
    .bind(&store)
    .bind(first.to_string())
    .bind(second.to_string())
    .fetch_all(&pg)
    .await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, second.to_string());
    assert_eq!(rows[0].1, response.journal_id);
    assert_eq!(rows[1].0, first.to_string());
    assert_eq!(rows[1].1, grant.journal_id);
    assert!(rows[0].2 < rows[1].2 && rows[0].3 < rows[1].3);
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn approval_imported_manual_gate_publishes_once_and_replays_with_every_local_reader_busy(
) -> anyhow::Result<()> {
    use domain::commands::{ApprovalResolutionDecision, ResolveApprovalCmd};
    let (_root, pool, pg, store, run_id, _) = imported_manual_fixture(false).await?;
    let a = make_approval(run_id, "approve", ApprovalDecision::Requested);
    approvals::insert(&pool, &a).await?;
    db::session_store::flush_execution(&pool).await?;
    projections::rebuild_after_recovery(&pool, run_id).await?;
    let handler = make_command_handler(pool.clone());
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let req = uuid::Uuid::new_v4().to_string();
    let cmd = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: a.id,
        decision: ApprovalResolutionDecision::Approved,
        rationale: Some("operator decision".into()),
        run_id,
        stage_id: "approve".into(),
        idempotency_key: None,
        request_id: Some(req.clone()),
    });
    let mut caller = operator_mcp_caller("approvals.resolve");
    caller.request_id = Some(req.clone());
    let apply = || {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            handler.handle(cmd.clone(), caller.clone()),
        )
    };
    let initial = apply().await??;
    assert_eq!(apply().await??.journal_id, initial.journal_id);
    let status:(bool,bool,bool,i64,i64)=sqlx::query_as(
        "SELECT p.run_status='waiting_approval' AND p.revision=p.applied_revision,
            p.xmin<>r.xmin,r.facts->>'status'='running',
            (SELECT count(*) FROM public.work_items w WHERE w.store_id=$1 AND w.run_id=$2 AND kind='advance_run'),
            (SELECT count(*) FROM public.publication_guards WHERE store_id=$1 AND relation='control_command_journal'
               AND facts->>'request_id'=$3 AND identity=$4 AND facts->>'payload_json' NOT LIKE '%operator decision%')
         FROM public.run_progress p JOIN public.publication_guards r ON r.store_id=p.store_id
           AND r.identity=p.run_id AND r.relation='control_runs' WHERE p.store_id=$1 AND p.run_id=$2")
        .bind(store).bind(run_id.to_string()).bind(req).bind(initial.journal_id).fetch_one(&pg).await?;
    assert_eq!(status, (true, true, true, 1, 1));
    drop(held);
    db::session_store::flush_execution(&pool).await?;
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn retry_failed_manual_gate_preserves_authority_and_replays_with_every_local_reader_busy(
) -> anyhow::Result<()> {
    let (_root, pool, pg, store, run_id, source) = imported_manual_fixture(true).await?;
    db::session_store::flush_execution(&pool).await?;
    projections::rebuild_after_recovery(&pool, run_id).await?;
    let handler = make_command_handler(pool.clone());
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let req = uuid::Uuid::new_v4().to_string();
    let cmd = Command::RetryStage(RetryStageCmd {
        run_id,
        stage_id: "approve".into(),
        consume_quota_budget_now: false,
        agent_execution_id: None,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction: None,
        request_id: Some(req.clone()),
    });
    let mut caller = operator_mcp_caller("stages.retry");
    caller.request_id = Some(req.clone());
    let apply = || {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            handler.handle(cmd.clone(), caller.clone()),
        )
    };
    let initial = apply().await??;
    assert_eq!(apply().await??.journal_id, initial.journal_id);
    let (facts,attempt,target):(i64,i64,String)=sqlx::query_as(
        "WITH owner AS (SELECT relation,identity,facts,xmin::text stamp FROM public.publication_guards WHERE store_id=$1)
         SELECT count(*),(s.facts->>'attempt_number')::bigint,s.identity FROM owner s
            JOIN owner a ON a.relation='control_retry_stage_execution_authorities' AND a.facts->>'target_stage_execution_id'=s.identity
              AND a.facts->>'source_command_journal_id'=$3 AND a.facts->>'authority_state'='active'
              AND a.facts->>'source_retry_work_item_id'=s.identity
            JOIN public.work_items w ON w.store_id=$1 AND w.run_id=$2 AND w.id=s.identity
              AND w.kind='advance_run' AND w.payload_json::jsonb->>'target_stage_execution_id'=s.identity
              AND w.payload_json::jsonb->>'source_stage_execution_id'=$4 AND w.payload_json::jsonb->>'retry_authority_id'=a.identity
            JOIN owner g ON g.stamp=w.xmin::text AND (
              (g.relation IN ('control_runs','runs') AND g.identity=$2 AND g.facts->>'status'='running')
              OR (g.relation IN ('control_stage_executions','stage_executions') AND g.identity=$4 AND g.facts->>'status'='skipped')
              OR (g.relation IN ('control_stage_executions','stage_executions') AND g.identity=s.identity AND g.facts->>'status'='pending')
              OR (g.relation IN ('control_retry_stage_execution_authorities','retry_stage_execution_authorities') AND g.identity=a.identity)
              OR (g.relation='control_command_journal' AND g.identity=$3)
              OR (g.relation='control_command_idempotency' AND g.facts->>'request_id'=$5 AND g.facts->>'lease_state'='committed'))
            WHERE s.relation='control_stage_executions' AND s.facts->>'run_id'=$2 AND s.facts->>'stage_id'='approve'
            GROUP BY s.identity,s.facts")
        .bind(&store).bind(run_id.to_string()).bind(&initial.journal_id).bind(source.to_string()).bind(&req).fetch_one(&pg).await?;
    assert_eq!((facts, attempt), (10, 2));
    assert_ne!(target, source.to_string());
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.work_items WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&store)
    .bind(run_id.to_string())
    .fetch_one(&pg)
    .await?;
    assert_eq!(count, 1);
    let authority_id = format!("p091-retry-authority:{target}");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        use db::repos::retry_stage_execution_authorities as authorities;
        let a = authorities::find_by_id(&pool, &authority_id).await?.unwrap();
        assert_eq!(a.source_command_journal_id.as_deref(), Some(initial.journal_id.as_str()));
        assert_eq!(a.target_stage_execution_id.to_string(), target);
        assert_eq!(authorities::find_active_by_run_stage(&pool, run_id, "approve").await?, Some(a.clone()));
        assert_eq!(authorities::find_active_by_target(&pool, target.parse()?).await?, Some(a.clone()));
        assert_eq!(authorities::list_by_run(&pool, run_id).await?, vec![a]);
        assert!(authorities::find_active_by_target(&pool, source).await?.is_none());
        Ok::<_, anyhow::Error>(())
    }).await??;
    drop(held);
    db::session_store::flush_execution(&pool).await?;
    let current:(String,String,i64)=sqlx::query_as("SELECT a.authority_state,s.status,s.attempt_number
        FROM retry_stage_execution_authorities a JOIN stage_executions s ON s.id=a.target_stage_execution_id
        WHERE a.target_stage_execution_id=$1 AND a.source_command_journal_id=$2")
        .bind(target).bind(initial.journal_id).fetch_one(&pool).await?;
    assert_eq!(current, ("active".into(), "pending".into(), 2));
    // A readable historical copy cannot authorize a conflicting target.
    let conflict = sqlx::query(
        "UPDATE public.publication_guards SET facts=jsonb_set(facts,'{target_stage_execution_id}',to_jsonb($3::text))
         WHERE store_id=$1 AND relation='retry_stage_execution_authorities' AND identity=$2",
    )
    .bind(&store)
    .bind(&authority_id)
    .bind(source.to_string())
    .execute(&pg).await?;
    assert_eq!(conflict.rows_affected(), 1);
    use db::repos::retry_stage_execution_authorities as authorities;
    assert!(authorities::find_by_id(&pool, &authority_id).await.is_err());
    assert!(authorities::find_active_by_target(&pool, source).await.is_err());
    assert!(authorities::list_by_run(&pool, run_id).await.is_err());
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}


#[tokio::test]
async fn p117_rollback_stops_new_admission_and_preserves_both_snapshots() -> anyhow::Result<()> {
    let pool = test_pool().await;
    let handler = CommandHandler::new(
        pool.clone(), event_bus::new_bus(8), WorkQueue::new(pool.clone()),
    ).with_versioned_admission_paused(true);
    let workspace = tempfile::tempdir()?;
    let idea = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea)).await?;
    let api = test_workflow_yaml_path().replace("/workflow.yaml", "/full-mvp-live.yaml");
    let mut existing = Vec::new();
    for (path, versioned) in [(test_workflow_yaml_path(), false), (api.clone(), true)] {
        let prior = IdeaId::new();
        ideas::insert(&pool, &make_idea(prior)).await?;
        let mut run = make_run(RunId::new(), prior, RunStatus::Running);
        run.workflow_yaml_path = Some(path);
        run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
        complete_fixture_snapshot_quartet(&mut run);
        runs::insert(&pool, &run).await?;
        existing.push((run, versioned));
    }
    let command = Command::StartRun(StartRunCmd {
        idea_id: idea, workflow_id: "full_mvp_live".into(), workflow_title: "API".into(),
        workspace_root: workspace.path().to_string_lossy().into_owned(),
        artifact_root: workspace.path().join("artifacts").to_string_lossy().into_owned(),
        workflow_yaml_path: api, agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
        delivery_configuration_json: None, review_routing_json: None,
        rollout_contract_preflight_policy_json: None, closeout_readiness_mode: None,
    });
    let Err(error) = handler.handle(command, CallerContext::test_fixture()).await else {
        panic!("paused StartRun must not reach delivery or create a run");
    };
    assert!(error.to_string().contains("versioned_workflow_admission_paused"), "{error:#}");
    assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM runs").fetch_one(&pool).await?, 2);
    for (before, mode) in existing {
        let saved = runs::find_by_id(&pool, before.id).await?.unwrap();
        assert_eq!(saved.workflow_snapshot_hash, before.workflow_snapshot_hash);
        assert_eq!(saved.uses_versioned_outputs(), mode);
        let plan = engine::command_handler::compile_run_plan_for_run(&saved)?.unwrap();
        assert_eq!(plan.versioned_outputs, mode);
    }
    Ok(())
}

#[test]
fn p117_snapshotless_run_keeps_file_transport_before_current_api_admission() {
    // This historical graph has a file-only input, which strict API admission rejects.
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("workflow.yaml");
    let mut wf: serde_yaml::Value =
        serde_yaml::from_slice(&std::fs::read(test_workflow_yaml_path()).unwrap()).unwrap();
    wf["workflow"]["execution"]["artifact_transport"] = "versioned_api".into();
    std::fs::write(&path, serde_yaml::to_string(&wf).unwrap()).unwrap();
    let catalog = test_agent_catalog_yaml_path();
    let strict = workflow::compiler::compile(path.to_str().unwrap(), &catalog)
        .err()
        .unwrap();
    assert!(strict.to_string().contains("name=input.file"));
    let mut legacy = make_run(RunId::new(), IdeaId::new(), RunStatus::Running);
    legacy.workflow_yaml_path = Some(path.to_str().unwrap().into());
    legacy.agent_catalog_yaml_path = Some(catalog);
    let plan = engine::command_handler::compile_run_plan_for_run(&legacy)
        .unwrap()
        .unwrap();
    assert!(!plan.versioned_outputs);
    assert!(plan.states["state_1_idea_received"].tasks[0]
        .inputs
        .contains(&"input.file".to_owned()));
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn create_idea_and_read_shared_origins_with_every_local_reader_busy() -> anyhow::Result<()> {
    use db::repos::{mcp_command_idempotency as keys, review_source_access as access};
    let (_root, pool, pg, store, run, _) = imported_manual_fixture(true).await?;
    db::session_store::flush_execution(&pool).await?;
    let mut previous = db::repos::runs::find_by_id(&pool, run).await?.unwrap();
    let idea = previous.idea_id;
    let other = RunId::new();
    previous.id = other;
    previous.status = RunStatus::Completed;
    previous.completed_at = Some(Utc::now());
    complete_fixture_snapshot_quartet(&mut previous);
    runs::insert(&pool, &previous).await?;
    db::session_store::flush_execution(&pool).await?;
    let handler = make_command_handler(pool.clone());
    let key = uuid::Uuid::new_v4().to_string();
    let mut caller = operator_mcp_caller("ideas.create");
    caller.mcp_idempotency_key = Some(key.clone());
    caller.mcp_idempotency_request_hash = Some(sha256_hex("create"));
    let cmd = Command::CreateIdea(domain::commands::CreateIdeaCmd {
        title: "Another seed".into(),
        body: "One durable idea".into(),
        workspace_root_path: None,
        project_key: None,
    });
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let (created,journal)=tokio::time::timeout(std::time::Duration::from_secs(8),async {
        let response=handler.handle(cmd.clone(),caller.clone()).await?;
        let CommandResult::IdeaCreated {idea:new}=response.result else{
            anyhow::bail!("missing created idea");
        };
        let journal=response.journal_id;
        let same:bool=sqlx::query_scalar(
            "SELECT i.xmin=j.xmin AND j.xmin=m.xmin AND j.facts->>'result_status'='completed'
              FROM public.publication_guards i
                JOIN public.publication_guards j ON j.store_id=i.store_id AND j.relation='control_command_journal' AND j.identity=$3
                JOIN public.publication_guards m ON m.store_id=j.store_id AND m.relation='control_mcp_command_idempotency' AND m.identity=$4
              WHERE i.store_id=$1 AND i.relation='ideas' AND i.identity=$2")
            .bind(&store).bind(new.id.to_string()).bind(&journal).bind(&key).fetch_one(&pg).await?;
        assert!(same);
        assert!(handler.handle(cmd.clone(),caller.clone()).await.is_err());
        assert_eq!(keys::find_by_key(&pool,&key).await?.unwrap().result_json,keys::PENDING_SENTINEL);
        assert!(keys::update_result(&pool,&key,"{}",Some(&sha256_hex("{}")),Some(&journal)).await?);
        assert!(!keys::update_result(&pool,&key,"null",None,Some(&journal)).await?);
        assert_eq!(keys::find_by_key(&pool,&key).await?.unwrap().result_json,"{}");
        assert_eq!(db::repos::ideas::find_by_id(&pool,new.id).await?.unwrap().body,new.body);
        let visible=access::ideas::read(&pool,None,false,"viewer",|_|true).await?;
        assert_eq!(visible.iter().filter(|x|x.id==new.id).count(),1);
        use access::ideas::diagnostics::{DiagnosticAdmission,DiagnosticBatch};
        let targets=[(run,idea),(other,idea)];
        let page=DiagnosticBatch::capture(&pool,&targets,"diagnostics",&|_|true).await?;
        let results=page.admit_unprotected(&pool).await;
        assert!(matches!(results.as_slice(),[DiagnosticAdmission::Released,DiagnosticAdmission::Released]));
        let empty:(i64,i64)=sqlx::query_as(
            "SELECT count(*),count(DISTINCT xmin::text) FROM public.principal_release_admissions
             WHERE store_id=$1 AND principal_id='diagnostics' AND policy_version=0 AND sources_json='[]'")
            .bind(&store).fetch_one(&pg).await?;
        assert_eq!(empty,(2,1));
        let changed=DiagnosticBatch::capture(&pool,&[(other,idea)],"diagnostics",&|_|true).await?;
        let rewrite="UPDATE public.publication_guards SET facts=jsonb_set(facts,'{workflow_snapshot_json}',to_jsonb($3::text))
            WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2";
        let frozen:String=sqlx::query_scalar("SELECT facts->>'workflow_snapshot_json' FROM public.publication_guards
            WHERE store_id=$1 AND relation='control_run_snapshots' AND identity=$2")
            .bind(&store).bind(other.to_string()).fetch_one(&pg).await?;
        sqlx::query(rewrite).bind(&store).bind(other.to_string()).bind("{}").execute(&pg).await?;
        match changed.admit_unprotected(&pool).await.pop().unwrap() {
            DiagnosticAdmission::Released=>anyhow::bail!("substituted workflow released"),
            DiagnosticAdmission::Check(r)=>assert!(r.admit(&pool,&[],|_|true).await.is_err()),
            DiagnosticAdmission::Denied=>{}
        }
        sqlx::query(rewrite).bind(&store).bind(other.to_string()).bind(&frozen).execute(&pg).await?;
        let stale=DiagnosticBatch::capture(&pool,&targets,"viewer",&|_|true).await?;
        let rule=access::PolicyRule{recipient:access::Recipient::Principal{run_id:run,principal_id:"viewer".into()},
             source_name:"idea".into(),allowed:false};
        let version:i64=sqlx::query_scalar("SELECT (facts->>'version')::bigint FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_access_policies' AND identity=$2")
            .bind(&store).bind(run.to_string()).fetch_one(&pg).await?;
        let v=access::configure(&pool,run,version,&[rule.clone()]).await?;
        let revoked=stale.admit_unprotected(&pool).await;
        assert_eq!(revoked.len(),2);
        for admission in revoked {
            match admission {
                DiagnosticAdmission::Released=>anyhow::bail!("stale or shared grant used"),
                DiagnosticAdmission::Check(r)=>assert!(r.admit(&pool,&[],|_|true).await.is_err()),
                DiagnosticAdmission::Denied=>{}
            }
        }
        let unaffected=DiagnosticBatch::capture(&pool,&[(other,idea)],"diagnostics",&|_|true).await?;
        let Some(DiagnosticAdmission::Check(read))=unaffected.admit_unprotected(&pool).await.pop()
            else {anyhow::bail!("missing shared origin check")};
        read.admit(&pool,&[],|_|true).await?;
        let recorded:i64=sqlx::query_scalar(
            "SELECT count(*) FROM public.principal_release_admissions r JOIN public.principal_release_admissions o
               ON o.store_id=r.store_id AND r.principal_id=o.principal_id AND r.xmin=o.xmin
             WHERE r.store_id=$1 AND r.principal_id='diagnostics' AND r.run_id=$2 AND o.run_id=$3
               AND r.sources_json='[]' AND o.policy_version=$4 AND jsonb_array_length(o.sources_json::jsonb)=1")
            .bind(&store).bind(other.to_string()).bind(run.to_string()).bind(v).fetch_one(&pg).await?;
        assert_eq!(recorded,1,"local diagnostics and the shared origin must be admitted together");
        assert!(access::ideas::read(&pool,Some(idea),true,"viewer",|_|true).await?.is_empty());
        assert!(access::ideas::admit_run_seed(&pool,run,"viewer",|_|true).await.is_err());
        access::configure(&pool,run,v,&[access::PolicyRule{allowed:true,..rule}]).await?;
        assert!(access::ideas::read(&pool,Some(idea),true,"viewer",|_|false).await?.is_empty());
        let shown=access::ideas::read(&pool,Some(idea),true,"viewer",|_|true).await?;
        assert_eq!(shown.len(),1);
        access::ideas::admit_run_seed(&pool,run,"viewer",|_|true).await?;
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM public.principal_release_admissions WHERE store_id=$1 AND run_id=$2 AND principal_id='viewer' AND policy_version=$3")
            .bind(&store).bind(run.to_string()).bind(v+1).fetch_one(&pg).await?;
        assert_eq!(count,2);
        let inherited=access::PolicyRule{recipient:access::Recipient::Principal{run_id:other,principal_id:"viewer".into()},
             source_name:"input.idea".into(),allowed:false};
        access::configure(&pool,other,0,&[inherited.clone()]).await?;
        assert!(access::ideas::admit_run_seeds(&pool,&[run,other,run],"viewer",|_|true).await?.is_empty());
        assert!(access::ideas::read(&pool,Some(idea),true,"viewer",|_|true).await?.is_empty());
        access::configure(&pool,other,1,&[access::PolicyRule{allowed:true,..inherited}]).await?;
        let released=access::ideas::admit_run_seeds(&pool,&[run,other,run],"viewer",|_|true).await?;
        assert_eq!(released,std::collections::HashSet::from([run,other]));
        let receipts:Vec<String>=sqlx::query_scalar("SELECT sources_json FROM public.principal_release_admissions WHERE store_id=$1 AND principal_id='viewer'")
            .bind(&store).fetch_all(&pg).await?;
        assert_eq!(receipts.len(),4,"no admission on denial and one per distinct origin");
        for raw in receipts{
            let sources:Vec<access::SourceProvenance>=serde_json::from_str(&raw)?;
            assert!(matches!(sources.as_slice(),[access::SourceProvenance::IdeaSeed{idea_id,run_id}] if *idea_id==idea && [run,other].contains(run_id)));
        }
        Ok::<_,anyhow::Error>((new.id,journal))
    }).await??;
    drop(held);
    db::session_store::flush_execution(&pool).await?;
    let check:(String,String,String)=sqlx::query_as(
        "SELECT i.title,j.id,m.result_json FROM ideas i,command_journal j JOIN mcp_command_idempotency m ON m.command_journal_id=j.id
          WHERE i.id=$1 AND j.id=$2")
        .bind(created.to_string()).bind(&journal).fetch_one(&pool).await?;
    assert_eq!(check, ("Another seed".into(), journal, "{}".into()));
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn search_disable_advances_the_release_frontier_without_a_local_connection() -> anyhow::Result<()> {
    use engine::review_storage_activation::{disable_target, readback, ActivationError, AdmissionTarget};
    let (_root, pool, pg, store, _, _) = imported_manual_fixture(true).await?;
    db::session_store::flush_execution(&pool).await?;
    let handler = make_command_handler(pool.clone());
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let deadline = db::review_storage::REMOTE_DEADLINE;
    tokio::time::timeout(deadline, async {
        let lock = db::review_storage::search::admission::attestation_lock_base(&pool).await?;
        assert_eq!(lock, _root.path().canonicalize()?.join("import.sqlite.postgresql/attestation"));
        let start = readback(&pool).await?;
        let revision = start["revision"].as_i64().unwrap();
        let decision = disable_target(&pool, revision, AdmissionTarget::Search).await?;
        assert_eq!(decision["revision"], revision + 1);
        assert_eq!(decision["history_search_admission_enabled"], false);
        assert_eq!(decision["search_reason"], "operator_disabled");
        let stale = disable_target(&pool, revision, AdmissionTarget::Placement)
            .await.expect_err("reused a stale admission version");
        assert!(matches!(stale.downcast_ref::<ActivationError>(), Some(ActivationError::Conflict)));
        let committed: bool = sqlx::query_scalar(
            "SELECT g.xmin=f.xmin AND (g.facts->>'revision')::bigint=$2
             AND g.facts->>'search_enabled'='0' AND g.facts->>'search_reason'='operator_disabled'
             FROM public.publication_guards g JOIN public.execution_frontiers f USING(store_id)
             WHERE g.store_id=$1 AND g.relation='control_review_storage_admission' AND g.identity='1'")
            .bind(&store).bind(revision+1).fetch_one(&pg).await?;
        assert!(committed);
        Ok::<_, anyhow::Error>(())
    }).await??;
    drop(held);
    db::session_store::flush_execution(&pool).await?;
    assert_eq!(sqlx::query_scalar::<_, String>(
        "SELECT search_reason FROM review_storage_admission WHERE singleton=1")
        .fetch_one(&pool).await?, "operator_disabled");
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn start_run_freezes_the_plan_and_first_advance_with_every_local_reader_busy(
) -> anyhow::Result<()> {
    let (root, pool, pg, store, _, _) = imported_manual_fixture(false).await?;
    let idea = make_idea(IdeaId::new());
    ideas::insert(&pool, &idea).await?;
    db::session_store::flush_execution(&pool).await?;
    let handler = make_command_handler(pool.clone());
    let command = Command::StartRun(StartRunCmd {
        idea_id: idea.id,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: root.path().display().to_string(),
        artifact_root: root.path().join("artifacts").display().to_string(),
        workflow_yaml_path: root.path().join("manual.yaml").display().to_string(),
        agent_catalog_yaml_path: root.path().join("agents.yaml").display().to_string(),
        delivery_configuration_json: None,
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let key = uuid::Uuid::new_v4().to_string();
    let mut caller = operator_mcp_caller("runs.start");
    caller.mcp_idempotency_key = Some(key.clone());
    caller.mcp_idempotency_request_hash = Some(sha256_hex("start"));
    let run_id = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let response = handler.handle(command.clone(),caller.clone()).await?;
        let CommandResult::RunStarted{run_id} = response.result else {
            anyhow::bail!("missing run");
        };
        let row = runs::find_by_id(&pool, run_id).await?.unwrap();
        assert_eq!(row.idea_id,idea.id);
        assert!(row.uses_versioned_outputs());
        assert_eq!(row.status,RunStatus::Pending);
        assert_eq!(row.current_state.as_deref(),Some("approve"));
        let mcp = engine::p117_readback::early(&pool, run_id, "mcp").await?.unwrap();
        assert_eq!(mcp["artifact_transport"], "versioned_api");
        assert_eq!(mcp["input_generation"], 0);
        assert_eq!(mcp["accepted_generation"], 0);
        assert_eq!(mcp["p117_full_cutover_status"], "hold");
        let gql = engine::p117_readback::early(&pool, run_id, "graphql").await?.unwrap();
        assert_eq!(gql["artifactTransport"], "versioned_api");
        assert_eq!(gql["inputGeneration"], 0);
        assert_eq!(gql["acceptedGeneration"], 0);
        assert_eq!(gql["p117FullCutoverStatus"], "hold");
        let frozen = engine::command_handler::compile_run_plan_for_run(&row)?.unwrap();
        assert_eq!(frozen.workflow_snapshot_hash,row.workflow_snapshot_hash.unwrap());
        assert_eq!(frozen.catalog_snapshot_hash,row.catalog_snapshot_hash.unwrap());
        assert_eq!(ideas::find_by_id(&pool, idea.id).await?.unwrap().status,domain::idea::IdeaStatus::Active);
        let same:i64=sqlx::query_scalar(
            "SELECT count(*) FROM public.work_items w JOIN public.publication_guards g ON g.store_id=w.store_id AND g.xmin=w.xmin
             WHERE w.store_id=$1 AND w.run_id=$2 AND w.kind='advance_run' AND w.status='pending' AND w.attempt_count=0
               AND ((g.identity=$2 AND g.relation IN ('control_runs','runs','control_run_snapshots','review_storage_routes','review_source_access_policies'))
                 OR (g.identity=$3 AND g.relation='ideas')
                 OR (g.identity=$4 AND g.relation='control_command_journal' AND g.facts->>'result_status'='completed')
                 OR (g.identity=$5 AND g.relation='control_mcp_command_idempotency'))")
            .bind(&store).bind(run_id.to_string()).bind(idea.id.to_string()).bind(&response.journal_id)
            .bind(&key).fetch_one(&pg).await?;
        assert_eq!(same,8);
        assert!(handler.handle(command.clone(),caller.clone()).await.is_err());
        assert!(handler.handle(command.clone(),operator_mcp_caller("runs.start")).await.is_err());
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM public.publication_guards
             WHERE store_id=$1 AND relation='runs' AND facts->>'idea_id'=$2")
            .bind(&store).bind(idea.id.to_string()).fetch_one(&pg).await?;
        assert_eq!(count,1);
        Ok::<_,anyhow::Error>(run_id)
    }).await??;
    drop(held);
    db::session_store::flush_execution(&pool).await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM runs WHERE id=$1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await?,
        "pending"
    );
    handler.db_writer().shutdown().await;
    pool.close().await;
    let restarted = file_backed_test_pool(&root.path().join("import.sqlite")).await;
    crate::pg_fixture::require_owner(&restarted, pg.clone()).await?;
    let record = runs::find_by_id(&restarted, run_id).await?.unwrap();
    assert_eq!(record.idea_id, idea.id);
    assert_eq!(record.status, RunStatus::Pending);
    let metric_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_conflict_metric_events WHERE run_id=$1")
            .bind(run_id.to_string())
            .fetch_one(&restarted)
            .await?;
    assert_eq!(metric_count, 2);
    // The restarted executor must enter the initial gate from the frozen
    // workflow without staging an intermediate, locally visible pending row.
    use db::repos::work_items::{claim_noninvoke_prefix, NoninvokeClaimPrefix, AdvanceAttemptFinish};
    let claims = db::writer::owner::AdvanceClaims::default();
    let NoninvokeClaimPrefix::Advance(mut batch) = claim_noninvoke_prefix(&restarted, &claims, || false).await? else {
        anyhow::bail!("missing first advance")
    };
    let prepared = batch.pop().unwrap();
    let item = prepared.item();
    assert_eq!(item.run_id, Some(run_id));
    let orchestrator = Orchestrator::new(
        restarted.clone(), event_bus::new_bus(8), WorkQueue::new(restarted.clone()),
    );
    let stage_probe=crate::pg_fixture::WriteProbe::install(&restarted,
        "publication_guards","INSERT OR UPDATE",
        "NEW.relation='control_stage_executions' AND (TG_OP='INSERT' OR OLD.facts->>'status' IS DISTINCT FROM NEW.facts->>'status')",
        "INSERT INTO @log@(entry) VALUES(NEW.facts->>'status')").await?;
    let mut held = Vec::new();
    for _ in 0..restarted.options().get_max_connections() {
        held.push(restarted.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), prepared.claim().owner.scope(async {
        db::session_store::transition::with_parent(item, orchestrator.advance_run(run_id)).await?;
        assert!(db::repos::work_items::finish_advance_attempt(
            &restarted, &item.id, item.attempt_count, AdvanceAttemptFinish::Completed,
        ).await?);
        Ok::<_, anyhow::Error>(())
    })).await??;
    claims.remove(prepared.claim().owner.key());
    let waiting = runs::find_by_id(&restarted, run_id).await?.unwrap();
    assert_eq!(waiting.status, RunStatus::WaitingApproval);
    let atomic: bool = sqlx::query_scalar(
        "SELECT a.xmin=s.xmin AND a.xmin=p.xmin AND p.revision=p.applied_revision
         FROM public.publication_guards a JOIN public.publication_guards s USING(store_id)
         JOIN public.run_progress p USING(store_id)
         WHERE a.store_id=$1 AND a.relation='control_approvals' AND a.facts->>'run_id'=$2
           AND s.relation='control_stage_executions' AND s.facts->>'run_id'=$2
           AND s.facts->>'status'='waiting_approval' AND p.run_id=$2")
        .bind(&store).bind(run_id.to_string()).fetch_one(&pg).await?;
    assert!(atomic);
    let transitions=stage_probe.entries().await?;
    stage_probe.remove().await?;
    assert_eq!(transitions, ["waiting_approval"]);
    drop(held);
    db::session_store::flush_execution(&restarted).await?;
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM approvals WHERE run_id=$1 AND decision='requested'")
        .bind(run_id.to_string()).fetch_one(&restarted).await?;
    assert_eq!(count,1);
    db::writer::shared_writer_for(&restarted)
        .await
        .unwrap()
        .shutdown()
        .await;
    restarted.close().await;
    pg.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL execution store"]
async fn compute_start_dispatches_once_with_every_local_reader_busy() -> anyhow::Result<()> {
    let (root, pool, pg, store, _, _) = imported_manual_fixture(false).await?;
    std::fs::write(root.path().join("manual.yaml"),serde_json::json!({
        "schema_version":1,
        "workflow":{"id":"wf-test","name":"Test Workflow","execution":{"artifact_transport":"versioned_api"}},
        "initial_state":"review",
        "states":{"review":{"owner":"alpha","label":"Review",
            "run":{"sequence":[{"agent":"alpha","task":"review","inputs":[],"outputs":["ordinary_report"]}]},
            "transitions":[]}}
    }).to_string())?;
    let catalog=root.path().join("agents.yaml");
    let mut agents:serde_json::Value=serde_json::from_slice(&std::fs::read(&catalog)?)?;
    agents["artifacts"]["ordinary_report"]=serde_json::json!("result.json");
    std::fs::write(catalog,agents.to_string())?;
    let idea = make_idea(IdeaId::new());
    ideas::insert(&pool, &idea).await?;
    db::session_store::flush_execution(&pool).await?;
    let handler = make_command_handler(pool.clone());
    let command = Command::StartRun(StartRunCmd {
        idea_id: idea.id,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: root.path().display().to_string(),
        artifact_root: root.path().join("artifacts").display().to_string(),
        workflow_yaml_path: root.path().join("manual.yaml").display().to_string(),
        agent_catalog_yaml_path: root.path().join("agents.yaml").display().to_string(),
        delivery_configuration_json: None,
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let mut caller = operator_mcp_caller("runs.start");
    caller.mcp_idempotency_key = Some(uuid::Uuid::new_v4().to_string());
    caller.mcp_idempotency_request_hash = Some(sha256_hex("start-compute"));
    let CommandResult::RunStarted{run_id} = handler.handle(command,caller).await?.result else {
        anyhow::bail!("missing run");
    };
    use db::repos::work_items::{claim_noninvoke_prefix, NoninvokeClaimPrefix, AdvanceAttemptFinish};
    let claims = db::writer::owner::AdvanceClaims::default();
    let NoninvokeClaimPrefix::Advance(mut batch) = claim_noninvoke_prefix(&pool, &claims, || false).await? else {
        anyhow::bail!("missing first advance")
    };
    let prepared = batch.pop().unwrap();
    let item = prepared.item();
    assert_eq!(item.run_id, Some(run_id));
    let record=runs::find_by_id(&pool,run_id).await?.unwrap();
    let plan=engine::command_handler::compile_run_plan_for_run(&record)?.unwrap();
    let state=&plan.states["review"];
    assert!(db::repos::stages::independent_tasks(&plan,state));
    assert_eq!(plan.mission_context_version.as_deref(),Some("agent_mission_context_v1"));
    assert!(item.id.starts_with("advance-after-start:"), "{}",item.id);
    assert_eq!(record.status,RunStatus::Pending);
    let mut pending = make_stage(StageExecutionId::new(), run_id, StageStatus::Pending);
    pending.stage_id = state.id.clone();
    pending.label = state.label.clone();
    pending.owner_agent = Some(state.owner.agent_id.clone());
    pending.provider = Some(state.owner.provider.clone());
    pending.model = state.owner.model.clone();
    pending.stage_type = state.state_type.clone();
    let mut stale = ideas::find_by_id(&pool, idea.id).await?.unwrap();
    stale.body.push_str(" substituted after preflight");
    let prompt = engine::orchestrator::build_task_prompt(
        &state.tasks[0], &plan, &record, Some(&stale), None, None,
    )?;
    let prompts = [prompt];
    let validation = engine::agent_mission_context::validate_persisted_v1_payload_prompt_with_truth;
    let stale_attempt = db::repos::stages::dispatch_claimed(
        &pool, &record, &pending, &stale, &prompts, validation,
    );
    let error = prepared.claim().owner.scope(db::session_store::transition::with_parent(
        item, stale_attempt,
    )).await.err().expect("a stale idea must not publish the stage");
    assert!(error.to_string().contains("dispatch_idea_changed"),"{error:#}");
    assert!(db::repos::stages::list_by_run(&pool,run_id).await?.is_empty());
    assert_eq!(runs::find_by_id(&pool,run_id).await?.unwrap().status,RunStatus::Pending);
    let unchanged: i64=sqlx::query_scalar("SELECT count(*) FROM public.work_items WHERE store_id=$1 AND run_id=$2")
        .bind(&store).bind(run_id.to_string()).fetch_one(&pg).await?;
    assert_eq!(unchanged,1);
    let orchestrator = Orchestrator::new(
        pool.clone(), event_bus::new_bus(8), WorkQueue::new(pool.clone()),
    );
    let stage_probe=crate::pg_fixture::WriteProbe::install(&pool,
        "publication_guards","INSERT OR UPDATE",
        "NEW.relation='control_stage_executions' AND (TG_OP='INSERT' OR OLD.facts->>'status' IS DISTINCT FROM NEW.facts->>'status')",
        "INSERT INTO @log@(entry) VALUES(NEW.facts->>'status')").await?;
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    let outcome=tokio::time::timeout(std::time::Duration::from_secs(5), prepared.claim().owner.scope(async {
        db::session_store::transition::with_parent(item, orchestrator.advance_run(run_id)).await?;
        assert!(db::repos::work_items::finish_advance_attempt(
            &pool, &item.id, item.attempt_count, AdvanceAttemptFinish::Completed,
        ).await?);
        Ok::<_, anyhow::Error>(())
    })).await;
    let states=stage_probe.entries().await?;
    stage_probe.remove().await?;
    let status: String=sqlx::query_scalar("SELECT facts->>'status' FROM public.publication_guards
        WHERE store_id=$1 AND relation='control_runs' AND identity=$2")
        .bind(&store).bind(run_id.to_string()).fetch_one(&pg).await?;
    let count: i64=sqlx::query_scalar("SELECT count(*) FROM public.work_items
        WHERE store_id=$1 AND run_id=$2 AND kind='invoke_agent' AND status='pending'")
        .bind(&store).bind(run_id.to_string()).fetch_one(&pg).await?;
    assert!(matches!(outcome,Ok(Ok(()))),"outcome {outcome:?}, {states:?}, run {status}, tasks {count}");
    outcome??;
    assert_eq!(states,["running"]);
    assert_eq!(status,"running");
    assert_eq!(count,1);
    let same:bool=sqlx::query_scalar("SELECT s.xmin=g.xmin AND s.xmin=w.xmin AND w.xmin=p.xmin
        AND p.revision=p.applied_revision AND p.run_status='running'
        FROM public.publication_guards g JOIN public.publication_guards s USING(store_id)
        JOIN public.work_items w USING(store_id) JOIN public.run_progress p USING(store_id,run_id)
        WHERE g.store_id=$1 AND g.relation='control_runs' AND g.identity=$2
          AND w.kind='invoke_agent' AND w.run_id=$2 AND s.relation='control_stage_executions'
          AND s.identity=w.payload_json::jsonb->>'stage_execution_id'")
        .bind(&store).bind(run_id.to_string()).fetch_one(&pg).await?;
    assert!(same);
    drop(held);
    drop(prepared);
    db::session_store::flush_execution(&pool).await?;
    let mirror:(String,i64)=sqlx::query_as("SELECT status,(SELECT count(*) FROM work_items
        WHERE run_id=$1 AND kind='invoke_agent') FROM runs WHERE id=$1")
        .bind(run_id.to_string()).fetch_one(&pool).await?;
    assert_eq!(mirror,("running".to_string(),1));
    handler.db_writer().shutdown().await;
    pool.close().await;
    pg.close().await;
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
