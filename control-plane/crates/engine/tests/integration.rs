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
