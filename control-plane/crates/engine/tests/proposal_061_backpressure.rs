use std::collections::{BTreeMap, HashMap};
use std::process::Command as ProcessCommand;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, Utc};
use db::pool::create_pool;
use db::repos::{
    agent_executions, approvals, artifact_contracts, ideas, runs, scheduler, sessions, stages,
    startup_repairs, work_items,
};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::agent::{AgentExecution, AgentOutputSettlement, AgentStatus, ArtifactSourceClaimState};
use domain::approval::{Approval, ApprovalDecision};
use domain::artifact_contracts::{
    ActiveArtifactGenerationInput, ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey,
    SourceGenerationImportDecision,
};
use domain::commands::{
    ApproveStageCmd, CallerContext, CancelRunCmd, Command, RejectStageCmd, ResetSessionCmd,
    StartRunCmd,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ApprovalId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::OwnerKind;
use domain::provider::{
    InvokeAgentCapacityConfig as DomainInvokeAgentCapacityConfig, ProviderFamily,
};
use domain::run::RunStatus;
use domain::session::{SessionGeneration, SessionGenerationStatus, SessionLineage};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};
use engine::command_handler::CommandHandler;
use engine::executor::{
    claim_next_invoke_agent_with_start_with_capacity,
    has_capacity_eligible_pending_invoke_agent_for_start,
    InvokeAgentCapacityConfig as StartCapacityConfig,
};
use engine::host_interruption::{
    HostInterruptionEvent, HostInterruptionKind, HostInterruptionRuntimeCleanup,
    HostInterruptionService,
};
use engine::{event_bus, work_queue::WorkQueue};

#[path = "fixtures/invoke_claim.rs"]
mod invoke_claim;
use invoke_claim::{
    command_handler, make_run, recovery_service, retry_command, test_agent_catalog_yaml_path,
};

async fn test_pool() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

async fn journal_status(pool: &sqlx::SqlitePool, journal_id: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT result_status, completed_at FROM command_journal WHERE id = ?1")
        .bind(journal_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn seed_idea(
    pool: &sqlx::SqlitePool,
    title: &str,
    body: &str,
    created_at: chrono::DateTime<Utc>,
) -> IdeaId {
    let id = IdeaId::new();
    ideas::insert(
        pool,
        &Idea {
            id,
            title: title.into(),
            body: body.into(),
            created_at,
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    id
}

async fn seed_run_with_stage(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    stage_id: &str,
) -> (RunId, StageExecutionId) {
    insert_run_stage(pool, idea_id, stage_id, StageStatus::Running).await
}

async fn insert_run_stage(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    stage_id: &str,
    status: StageStatus,
) -> (RunId, StageExecutionId) {
    let (run_id, stage_execution_id) = (RunId::new(), StageExecutionId::new());
    runs::insert(pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    let mut stage = make_stage(run_id, stage_execution_id, stage_id);
    stage.status = status.clone();
    if status == StageStatus::Failed {
        stage.completed_at = Some(Utc::now());
    }
    stages::insert(pool, &stage).await.unwrap();
    (run_id, stage_execution_id)
}

async fn seed_run(
    pool: &sqlx::SqlitePool,
    title: &str,
    body: &str,
    created_at: chrono::DateTime<Utc>,
) -> RunId {
    let idea_id = seed_idea(pool, title, body, created_at).await;
    let id = RunId::new();
    runs::insert(pool, &make_run(id, idea_id)).await.unwrap();
    id
}

async fn seed_running_stage(
    pool: &sqlx::SqlitePool,
    title: &str,
    body: &str,
    created_at: chrono::DateTime<Utc>,
    stage_name: &str,
) -> (RunId, StageExecutionId) {
    let idea_id = seed_idea(pool, title, body, created_at).await;
    insert_run_stage(pool, idea_id, stage_name, StageStatus::Running).await
}

async fn seed_impl(pool: &sqlx::SqlitePool, title: &str) -> (RunId, StageExecutionId) {
    seed_running_stage(
        pool,
        title,
        "write coordination",
        Utc::now(),
        "implementation",
    )
    .await
}

async fn insert_active_claim(
    pool: &sqlx::SqlitePool,
    key: ArtifactSourceGenerationClaimKey,
    generation: &str,
    now: chrono::DateTime<Utc>,
) {
    artifact_contracts::insert_source_generation_claim(
        pool,
        ArtifactSourceGenerationClaim {
            key,
            current_session_generation_id: Some(generation.into()),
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
}

fn claim_key(
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_id: AgentExecutionId,
    work_item_id: &str,
) -> ArtifactSourceGenerationClaimKey {
    ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_id.to_string(),
        stage_execution_id: Some(stage_id),
        agent_execution_id: agent_id,
        source_work_item_id: work_item_id.into(),
    }
}

async fn import_test_generation(
    pool: &sqlx::SqlitePool,
    key: &ArtifactSourceGenerationClaimKey,
    expected_session_gen: &str,
    generation_id: &str,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    work_item_id: &str,
) -> SourceGenerationImportDecision {
    artifact_contracts::import_generation_with_claim_cas(
        pool,
        key,
        expected_session_gen,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "review/prepush.json".into(),
            raw_status: "PASS".into(),
            generation_id: generation_id.into(),
            source_agent_execution_id: Some(agent_execution_id.to_string()),
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some(expected_session_gen.into()),
            source_work_item_id: Some(work_item_id.into()),
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            ..crate::test_records::artifact_generation()
        },
    )
    .await
    .unwrap()
}

fn make_stage(
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    stage_id: &str,
) -> StageExecution {
    StageExecution {
        id: stage_execution_id,
        stage_id: stage_id.into(),
        label: stage_id.into(),
        ..crate::test_records::test_stage(run_id)
    }
}

fn make_running_execution(stage_execution_id: StageExecutionId, provider: &str) -> AgentExecution {
    AgentExecution {
        agent_id: format!("{provider}_agent"),
        provider: provider.into(),
        model: Some("default".into()),
        owner_execution_lineage_id: Some(stage_execution_id.to_string()),
        ..crate::test_records::test_execution(Some(stage_execution_id))
    }
}

fn make_invoke_work_item(
    id: &str,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    stage_id: &str,
    provider: &str,
    offset: i64,
) -> WorkItem {
    let ts = Utc::now() + Duration::seconds(offset);
    WorkItem {
        id: id.into(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: format!(
            r#"{{"stage_id":"{stage_id}","stage_execution_id":"{stage_execution_id}","agent_id":"{provider}_agent","provider":"{provider}","model":"default","prompt":"execute","task_name":"{stage_id}","task_inputs":[],"task_outputs":[],"declared_outputs":[],"requested_mcp_server_ids":[],"session_reuse_scope":"same_agent_family_within_run","session_family_id":"{provider}_agent","worktree_write_enabled":false}}"#
        ),
        status: WorkItemStatus::Pending,
        run_id: Some(run_id),
        stage_id: Some(stage_id.into()),
        created_at: ts,
        scheduled_at: ts,
        attempt_count: 0,
        last_error: None,
    }
}

fn make_xcode_invoke_work_item(
    id: &str,
    run_id: RunId,
    stage_exec_id: StageExecutionId,
    stage_id: &str,
    status: WorkItemStatus,
    offset: i64,
) -> WorkItem {
    let mut item = make_invoke_work_item(id, run_id, stage_exec_id, stage_id, "claude", offset);
    let mut p: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    p["requested_mcp_server_ids"] = serde_json::json!(["xcode"]);
    p["xcode_broker_required"] = serde_json::json!(true);
    p["requires_xcode_host_execution"] = serde_json::json!(true);
    item.payload_json = p.to_string();
    item.status = status;
    if item.status == WorkItemStatus::Running {
        item.attempt_count = 1;
    }
    item
}

fn test_workflow_yaml_path() -> String {
    format!(
        "{}/../../../examples/workflows/workflow.yaml",
        env!("CARGO_MANIFEST_DIR")
    )
}

#[derive(Default)]
struct RecordingRuntimeCleanup {
    closed_generations: Mutex<Vec<String>>,
    fail_generation: Option<String>,
}

#[async_trait::async_trait]
impl HostInterruptionRuntimeCleanup for RecordingRuntimeCleanup {
    async fn close_session_generation(&self, generation_id: &str) -> anyhow::Result<()> {
        self.closed_generations
            .lock()
            .unwrap()
            .push(generation_id.into());
        if self.fail_generation.as_deref() == Some(generation_id) {
            anyhow::bail!("cleanup failed for {generation_id}");
        }
        Ok(())
    }
}

async fn insert_session_pair(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    agent_id: &str,
    lineage_pk: &str,
    lineage_field: &str,
    generation_id: &str,
    owner_key: &str,
    provider_session_id: Option<&str>,
    provider: &str,
    started_at: chrono::DateTime<Utc>,
) {
    sessions::insert_lineage(
        pool,
        &SessionLineage {
            id: lineage_pk.into(),
            agent_id: agent_id.into(),
            lineage_id: lineage_field.into(),
            session_family_id: Some(agent_id.into()),
            active_generation_id: Some(generation_id.into()),
            created_at: started_at,
            closed_at: None,
            ..crate::test_records::test_lineage(run_id.to_string())
        },
    )
    .await
    .unwrap();
    sessions::insert_generation(
        pool,
        &SessionGeneration {
            id: generation_id.into(),
            lineage_id: lineage_pk.into(),
            generation: 1,
            invocation_owner_key: owner_key.into(),
            provider_session_id: provider_session_id.map(str::to_owned),
            binding_fingerprint: "binding".into(),
            working_directory: "/tmp/workspace".into(),
            workspace_mode: "read_only".into(),
            runtime_provider: provider.into(),
            runtime_model: "default".into(),
            turn_count: i64::from(provider_session_id.is_some()),
            created_at: started_at,
            ..crate::test_records::test_generation()
        },
    )
    .await
    .unwrap();
}

async fn seed_stalled_startup(
    pool: &sqlx::SqlitePool,
    now: chrono::DateTime<Utc>,
    title: &str,
    work_id: &str,
    owner_key: Option<&str>,
    xcode: bool,
) -> (AgentExecutionId, Option<String>) {
    let started_at = now - Duration::minutes(10);
    let ids = owner_key.map(|k| {
        (
            k,
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        )
    });
    let (run_id, stage_id) =
        seed_running_stage(pool, title, "restart recovery", now, "implementation").await;
    if let Some((k, lin, gen_id)) = &ids {
        insert_session_pair(
            pool,
            run_id,
            "claude_agent",
            lin,
            k,
            gen_id,
            k,
            None,
            "claude",
            started_at,
        )
        .await;
    }
    let mut ex = make_running_execution(stage_id, "claude");
    ex.started_at = started_at;
    if let Some((k, lin, gen_id)) = &ids {
        (
            ex.session_lineage_id,
            ex.session_generation_id,
            ex.invocation_owner_key,
        ) = (Some(lin.clone()), Some(gen_id.clone()), Some((*k).into()));
    }
    agent_executions::insert(pool, &ex).await.unwrap();
    let mut invoke =
        make_invoke_work_item(work_id, run_id, stage_id, "implementation", "claude", -600);
    let mut p: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    if xcode {
        p["xcode_broker_required"] = serde_json::json!(true);
        p["requested_mcp_server_ids"] = serde_json::json!(["xcode"]);
    }
    p["p058_claimed"] = serde_json::json!({"agent_execution_id": ex.id.to_string()});
    invoke.payload_json = p.to_string();
    invoke.status = WorkItemStatus::Running;
    enqueue_work(pool, &invoke).await;
    sqlite_fixture::execute!(
        pool,
        "UPDATE work_items SET started_at = ?1 WHERE id = ?2",
        started_at.to_rfc3339(),
        work_id
    );
    (ex.id, ex.session_generation_id)
}

async fn seed_interrupted_invoke(
    pool: &sqlx::SqlitePool,
    now: chrono::DateTime<Utc>,
    run_id: RunId,
    stage_id: StageExecutionId,
    item_id: &str,
    provider: &str,
    generation: Option<&str>,
) -> AgentExecutionId {
    let mut ex = make_running_execution(stage_id, provider);
    ex.started_at = now - Duration::seconds(45);
    ex.session_generation_id = generation.map(str::to_owned);
    agent_executions::insert(pool, &ex).await.unwrap();
    let mut item =
        make_invoke_work_item(item_id, run_id, stage_id, "implementation", provider, -40);
    item.status = WorkItemStatus::Running;
    enqueue_work(pool, &item).await;
    ex.id
}

async fn seed_interrupted_run(
    pool: &sqlx::SqlitePool,
    now: chrono::DateTime<Utc>,
    title: &str,
    body: &str,
    item_id: &str,
    provider: &str,
    generation: Option<&str>,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    let (run_id, stage_id) = seed_running_stage(pool, title, body, now, "implementation").await;
    let exec_id =
        seed_interrupted_invoke(pool, now, run_id, stage_id, item_id, provider, generation).await;
    (run_id, stage_id, exec_id)
}

fn system_sleep(now: chrono::DateTime<Utc>) -> HostInterruptionEvent {
    HostInterruptionEvent {
        kind: HostInterruptionKind::SystemSleep,
        started_at: now - Duration::seconds(60),
        ended_at: Some(now),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: Some(60_000),
        details_json: Some(r#"{"source":"test"}"#.into()),
    }
}

fn interruption_service(
    pool: &sqlx::SqlitePool,
    cleanup: &Arc<RecordingRuntimeCleanup>,
) -> HostInterruptionService {
    HostInterruptionService::with_capacity_config_and_runtime_cleanup(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        DomainInvokeAgentCapacityConfig::default(),
        cleanup.clone(),
    )
}

async fn exec_cmd(handler: &CommandHandler, cmd: Command) -> engine::command_handler::Commanded {
    handler
        .handle(cmd, CallerContext::test_fixture())
        .await
        .unwrap()
}
async fn cmd_ok(pool: &sqlx::SqlitePool, cmd: Command) -> engine::command_handler::Commanded {
    exec_cmd(&command_handler(pool), cmd).await
}
async fn repair(pool: &sqlx::SqlitePool) -> engine::recovery::RecoverySummary {
    recovery_service(pool).run_startup_repair().await.unwrap()
}
async fn find_run_work(pool: &sqlx::SqlitePool, run_id: RunId, id: &str) -> WorkItem {
    work_items::list_by_run(pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.id == id)
        .unwrap()
}
async fn run_work_items(pool: &sqlx::SqlitePool, run_id: RunId) -> Vec<WorkItem> {
    work_items::list_by_run(pool, run_id).await.unwrap()
}
async fn work_by_status(pool: &sqlx::SqlitePool, status: WorkItemStatus) -> Vec<WorkItem> {
    work_items::list_by_status(pool, status).await.unwrap()
}
async fn enqueue_work(pool: &sqlx::SqlitePool, item: &WorkItem) {
    work_items::enqueue(pool, item).await.unwrap()
}

async fn enqueue_running_invoke(
    pool: &sqlx::SqlitePool,
    id: &str,
    run_id: RunId,
    stage_exec_id: StageExecutionId,
    stage_id: &str,
    provider: &str,
    offset: i64,
    attempt_count: i64,
) {
    let mut item = make_invoke_work_item(id, run_id, stage_exec_id, stage_id, provider, offset);
    item.status = WorkItemStatus::Running;
    item.attempt_count = attempt_count;
    enqueue_work(pool, &item).await;
}

async fn assert_exec_status(pool: &sqlx::SqlitePool, id: AgentExecutionId, expected: AgentStatus) {
    assert_eq!(
        agent_executions::find_by_id(pool, id)
            .await
            .unwrap()
            .unwrap()
            .status,
        expected
    );
}
async fn assert_stage_status(pool: &sqlx::SqlitePool, id: StageExecutionId, expected: StageStatus) {
    assert_eq!(
        stages::find_by_id(pool, id).await.unwrap().unwrap().status,
        expected
    );
}
async fn enqueue_pending_invoke(
    pool: &sqlx::SqlitePool,
    item_id: &str,
    run_id: RunId,
    stage_id: StageExecutionId,
    stage: &str,
    provider: &str,
    offset: i64,
) {
    enqueue_work(
        pool,
        &make_invoke_work_item(item_id, run_id, stage_id, stage, provider, offset),
    )
    .await;
}

const COMMAND_LATENCY_SAMPLE_COUNT: usize = 20;
const COMMAND_LATENCY_P95_LIMIT: StdDuration = StdDuration::from_secs(2);
const COMMAND_LATENCY_HARD_LIMIT: StdDuration = StdDuration::from_secs(5);

async fn seed_active_fake_agents(pool: &sqlx::SqlitePool, count: usize) -> IdeaId {
    let idea_id = seed_idea(
        pool,
        "P061 active fake agents",
        "latency pressure fixture",
        Utc::now(),
    )
    .await;
    let providers = ["claude", "codex", "antigravity"];
    for index in 0..count {
        let (_, stage_id) = seed_run_with_stage(pool, idea_id, "active_fake_agent").await;
        agent_executions::insert(
            pool,
            &make_running_execution(stage_id, providers[index % providers.len()]),
        )
        .await
        .unwrap();
    }
    idea_id
}

async fn insert_pending_approval(
    pool: &sqlx::SqlitePool,
    idea_id: IdeaId,
    stage_id: &str,
) -> (RunId, ApprovalId, StageExecutionId) {
    let (run_id, stage_execution_id) =
        insert_run_stage(pool, idea_id, stage_id, StageStatus::WaitingApproval).await;
    let approval_id = ApprovalId::new();
    approvals::insert(
        pool,
        &Approval {
            id: approval_id,
            stage_id: stage_id.into(),
            requested_at: Utc::now(),
            decided_at: None,
            expires_at: None,
            ..crate::test_records::test_approval(run_id)
        },
    )
    .await
    .unwrap();
    (run_id, approval_id, stage_execution_id)
}

fn p95_latency(mut samples: Vec<StdDuration>) -> StdDuration {
    assert!(!samples.is_empty());
    samples.sort();
    let index = ((samples.len() * 95).div_ceil(100)).saturating_sub(1);
    samples[index]
}

fn assert_command_latency_bounds(command: &str, samples: Vec<StdDuration>) {
    let worst = samples
        .iter()
        .copied()
        .max()
        .expect("latency samples should not be empty");
    let p95 = p95_latency(samples);

    assert!(
        p95 < COMMAND_LATENCY_P95_LIMIT,
        "{command} p95 latency under 20 active fake agents was {p95:?}, expected below {:?}",
        COMMAND_LATENCY_P95_LIMIT
    );
    assert!(
        worst <= COMMAND_LATENCY_HARD_LIMIT,
        "{command} single-command latency under 20 active fake agents was {worst:?}, expected at or below {:?}",
        COMMAND_LATENCY_HARD_LIMIT
    );
}

#[tokio::test]
async fn approve_retry_cancel_p95_latency_stays_below_two_seconds_under_twenty_active_fake_agents()
{
    let pool = test_pool().await;
    let idea_id = seed_active_fake_agents(&pool, 20).await;
    let handler = CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(128),
        WorkQueue::new(pool.clone()),
    );
    let (mut approve_samples, mut retry_samples, mut cancel_samples) = (
        Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT),
        Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT),
        Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT),
    );
    for index in 0..COMMAND_LATENCY_SAMPLE_COUNT {
        let approval_stage = format!("approval_latency_{index}");
        let (approve_run_id, _, _) = insert_pending_approval(&pool, idea_id, &approval_stage).await;
        let t = Instant::now();
        exec_cmd(
            &handler,
            Command::ApproveStage(ApproveStageCmd {
                run_id: approve_run_id,
                stage_id: approval_stage,
                comment: Some("latency proof".into()),
            }),
        )
        .await;
        approve_samples.push(t.elapsed());

        let retry_stage = format!("retry_latency_{index}");
        let (retry_run_id, _) =
            insert_run_stage(&pool, idea_id, &retry_stage, StageStatus::Failed).await;
        let t = Instant::now();
        exec_cmd(
            &handler,
            retry_command(retry_run_id, &retry_stage, false, None),
        )
        .await;
        retry_samples.push(t.elapsed());

        let (cancel_run_id, _) = insert_run_stage(
            &pool,
            idea_id,
            &format!("cancel_latency_{index}"),
            StageStatus::Running,
        )
        .await;
        let t = Instant::now();
        exec_cmd(
            &handler,
            Command::CancelRun(CancelRunCmd {
                run_id: cancel_run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
        )
        .await;
        cancel_samples.push(t.elapsed());
    }
    assert_command_latency_bounds("ApproveStage", approve_samples);
    assert_command_latency_bounds("RetryStage", retry_samples);
    assert_command_latency_bounds("CancelRun", cancel_samples);
}

async fn assert_journal_closed_and_scheduler_refreshed(pool: &sqlx::SqlitePool, journal_id: &str) {
    let row = journal_status(pool, journal_id).await;
    assert_eq!(row.0, "completed");
    assert!(row.1.is_some(), "journal must close in command write tx");
    assert!(scheduler::latest_health_snapshot(pool)
        .await
        .unwrap()
        .is_some());
}

async fn seed_running_abandoned_invoke(
    pool: &sqlx::SqlitePool,
    title: &str,
    body: &str,
    work_id: &str,
    provider: &str,
    age_secs: i64,
    with_exec: bool,
) -> (RunId, StageExecutionId) {
    let (run_id, stage_execution_id) =
        seed_running_stage(pool, title, body, Utc::now(), "implementation").await;
    let exec_id = if with_exec {
        let exec = make_running_execution(stage_execution_id, provider);
        agent_executions::insert(pool, &exec).await.unwrap();
        exec.id
    } else {
        AgentExecutionId::new()
    };
    let mut invoke = make_invoke_work_item(
        work_id,
        run_id,
        stage_execution_id,
        "implementation",
        provider,
        age_secs,
    );
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["p058_claimed"] = serde_json::json!({ "agent_execution_id": exec_id.to_string() });
    invoke.payload_json = payload.to_string();
    invoke.status = WorkItemStatus::Running;
    enqueue_work(pool, &invoke).await;
    (run_id, stage_execution_id)
}

async fn seed_failed_retry_run(
    pool: &sqlx::SqlitePool,
    title: &str,
    body: &str,
    work_id: &str,
    running_work: bool,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    let (old_stage_id, old_exec_id) = (StageExecutionId::new(), AgentExecutionId::new());
    let run_id = seed_run(pool, title, body, Utc::now()).await;
    let mut old_stage = make_stage(run_id, old_stage_id, "implementation");
    old_stage.status = StageStatus::Failed;
    old_stage.completed_at = Some(Utc::now());
    stages::insert(pool, &old_stage).await.unwrap();
    let mut exec = make_running_execution(old_stage_id, "claude");
    exec.id = old_exec_id;
    agent_executions::insert(pool, &exec).await.unwrap();
    let mut work = make_invoke_work_item(
        work_id,
        run_id,
        old_stage_id,
        "implementation",
        "claude",
        -300,
    );
    if running_work {
        work.status = WorkItemStatus::Running;
    }
    enqueue_work(pool, &work).await;
    (run_id, old_stage_id, old_exec_id)
}

#[tokio::test]
async fn command_handler_refreshes_scheduler_projection_with_configured_capacity() {
    let pool = test_pool().await;
    let idea_id = seed_active_fake_agents(&pool, 0).await;
    let (approval_run_id, _, _) =
        insert_pending_approval(&pool, idea_id, "approval_with_custom_capacity").await;
    let (_, rs_id) = seed_run_with_stage(&pool, idea_id, "running_codex").await;
    agent_executions::insert(&pool, &make_running_execution(rs_id, "codex"))
        .await
        .unwrap();
    let (qr_id, qs_id) = seed_run_with_stage(&pool, idea_id, "queued_codex").await;
    enqueue_pending_invoke(
        &pool,
        "queued-codex-custom-capacity",
        qr_id,
        qs_id,
        "queued_codex",
        "codex",
        -300,
    )
    .await;
    let cap = DomainInvokeAgentCapacityConfig {
        global_active_agent_executions: 20,
        per_run_active_agent_executions: 10,
        xcode_mcp_active_invocations: 4,
        provider_caps: BTreeMap::from([(ProviderFamily::Codex, 1)]),
    };
    let h = CommandHandler::new_with_capacity(
        pool.clone(),
        event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
        cap,
    );
    exec_cmd(
        &h,
        Command::ApproveStage(ApproveStageCmd {
            run_id: approval_run_id,
            stage_id: "approval_with_custom_capacity".into(),
            comment: Some("custom capacity projection proof".into()),
        }),
    )
    .await;
    let summaries = scheduler::list_queue_summaries(&pool).await.unwrap();
    assert!(
        summaries
            .iter()
            .any(|s| s.provider_family.as_deref() == Some("codex")
                && s.top_reason == "provider_capacity"
                && s.queued_count == 1),
        "{summaries:?}"
    );
}

#[tokio::test]
async fn cancel_run_closes_journal_with_cancellation_settlement_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (run_id, stage_id) = seed_impl(&pool, "P061 cancel").await;
    let exec = make_running_execution(stage_id, "claude");
    agent_executions::insert(&pool, &exec).await.unwrap();
    enqueue_running_invoke(
        &pool,
        "running-cancelled-invoke",
        run_id,
        stage_id,
        "implementation",
        "claude",
        -30,
        0,
    )
    .await;
    let cmd = cmd_ok(
        &pool,
        Command::CancelRun(CancelRunCmd {
            run_id,
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await;
    assert_journal_closed_and_scheduler_refreshed(&pool, &cmd.journal_id).await;
    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelling);
    assert!(run.cancellation_requested_at.is_some());
    assert!(run
        .cancellation_settlement_log
        .as_deref()
        .unwrap_or_default()
        .contains(&exec.id.to_string()));
    assert_exec_status(&pool, exec.id, AgentStatus::Cancelled).await;
    let stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(stage.status, StageStatus::Failed);
    assert_eq!(stage.settlement_kind, Some(StageSettlementKind::Failed));
    assert_eq!(
        find_run_work(&pool, run_id, "running-cancelled-invoke")
            .await
            .status,
        WorkItemStatus::Cancelled
    );
}

#[tokio::test]
async fn reset_session_closes_journal_with_repair_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (run_id, stage_id) = seed_impl(&pool, "P061 reset").await;
    let cmd = cmd_ok(
        &pool,
        Command::ResetSession(ResetSessionCmd {
            run_id,
            stage_id: "implementation".into(),
        }),
    )
    .await;
    assert_journal_closed_and_scheduler_refreshed(&pool, &cmd.journal_id).await;
    assert_stage_status(&pool, stage_id, StageStatus::Pending).await;
    assert!(run_work_items(&pool, run_id)
        .await
        .iter()
        .any(|i| i.kind == WorkItemKind::StartupRepair
            && i.stage_id.as_deref() == Some("implementation")
            && i.status == WorkItemStatus::Pending));
}

#[tokio::test]
async fn startup_repair_blocks_stale_running_stage_enqueues_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (run_id, stage_id) = seed_impl(&pool, "P061 startup repair").await;
    agent_executions::insert(&pool, &make_running_execution(stage_id, "claude"))
        .await
        .unwrap();
    let sum = repair(&pool).await;
    assert_eq!(
        (
            sum.runs_inspected,
            sum.runs_repaired,
            sum.work_items_requeued
        ),
        (1, 1, 1)
    );
    assert_stage_status(&pool, stage_id, StageStatus::Blocked).await;
    assert!(runs::find_by_id(&pool, run_id)
        .await
        .unwrap()
        .unwrap()
        .drift_details_json
        .as_deref()
        .unwrap_or_default()
        .contains("stage_stuck_running"));
    let items = run_work_items(&pool, run_id).await;
    assert_eq!(
        items
            .iter()
            .filter(|i| i.kind == WorkItemKind::AdvanceRun)
            .count(),
        1
    );
    assert!(items.iter().any(|i| i.kind == WorkItemKind::AdvanceRun
        && i.status == WorkItemStatus::Pending
        && i.payload_json.contains("startup_repair")));
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM startup_repairs"),
        1
    );
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM recovery_recommendations"),
        1
    );
    assert!(scheduler::latest_health_snapshot(&pool)
        .await
        .unwrap()
        .is_some());
    let second = repair(&pool).await;
    assert_eq!((second.runs_inspected, second.work_items_requeued), (1, 0));
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM startup_repairs"),
        1
    );
}

#[tokio::test]
async fn startup_repair_readback_counts_requeued_invoke_backpressure() {
    let pool = test_pool().await;
    let (run_id, _) = seed_running_abandoned_invoke(
        &pool,
        "P061 startup recovery readback",
        "readback",
        "startup-requeued-invoke",
        "codex_cli",
        -600,
        false,
    )
    .await;
    let sum = repair(&pool).await;
    assert_eq!(
        (
            sum.runs_inspected,
            sum.runs_repaired,
            sum.recovered_item_count,
            sum.affected_run_count,
            sum.queued_under_startup_recovery_backpressure_count
        ),
        (1, 1, 1, 1, 1)
    );
    assert!(
        sum.oldest_recovered_queued_age_ms.unwrap_or_default() >= 590_000
            && sum.next_retry_or_backoff_time.is_some()
    );
    assert!(
        scheduler::list_queue_summaries_by_run(&pool, &run_id.to_string())
            .await
            .unwrap()
            .iter()
            .any(|s| s.top_reason == "startup_recovery_backpressure" && s.queued_count == 1)
    );
    let rb = startup_repairs::latest_startup_recovery_readback(&pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            rb.recovered_item_count,
            rb.affected_run_count,
            rb.queued_under_startup_recovery_backpressure_count
        ),
        (1, 1, 1)
    );
    assert!(rb.next_retry_or_backoff_time.is_some());
}

#[tokio::test]
async fn startup_repair_requeues_abandoned_running_invoke_agent() {
    let pool = test_pool().await;
    let (run_id, _) = seed_running_abandoned_invoke(
        &pool,
        "P061 abandoned invoke",
        "restart recovery",
        "abandoned-running-invoke",
        "claude",
        -60,
        true,
    )
    .await;
    assert_eq!(repair(&pool).await.work_items_requeued, 1);
    let rec = find_run_work(&pool, run_id, "abandoned-running-invoke").await;
    assert_eq!(rec.status, WorkItemStatus::Pending);
    assert!(rec
        .payload_json
        .contains("startup_repair_abandoned_invoke_agent"));
}

async fn assert_startup_grace_case(
    title: &str,
    work_id: &str,
    owner: Option<&str>,
    xcode: bool,
    requeued: bool,
    needle: Option<&str>,
) {
    let (pool, now) = (test_pool().await, Utc::now());
    let (exec_id, gen_id) = seed_stalled_startup(&pool, now, title, work_id, owner, xcode).await;
    assert_eq!(
        recovery_service(&pool)
            .repair_stale_invoke_agent_startups(now, Duration::minutes(3))
            .await
            .unwrap(),
        u64::from(requeued)
    );
    let item = work_items::find_by_id(&pool, work_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        item.status,
        if requeued {
            WorkItemStatus::Pending
        } else {
            WorkItemStatus::Running
        }
    );
    if let Some(n) = needle {
        assert!(
            item.payload_json.contains(n),
            "expected {n} in {}",
            item.payload_json
        );
    }
    if owner.is_some() || !requeued {
        assert_exec_status(
            &pool,
            exec_id,
            if requeued {
                AgentStatus::Cancelled
            } else {
                AgentStatus::Running
            },
        )
        .await;
    }
    if let Some(gen_id) = gen_id {
        let g = sessions::find_generation_by_id(&pool, &gen_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            g.status,
            if requeued {
                SessionGenerationStatus::Invalidated
            } else {
                SessionGenerationStatus::Active
            }
        );
        if requeued {
            assert_eq!(
                g.end_reason.as_deref(),
                Some("stale_acp_startup_without_provider_session")
            );
            assert_eq!(
                sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM session_events WHERE generation_id = ?1 AND event_type = 'invalidated'", &gen_id),
                1
            );
        }
    }
}

#[tokio::test]
async fn startup_repair_requeues_stale_acp_startup_without_provider_session() {
    assert_startup_grace_case(
        "P061 stale ACP startup",
        "stale-acp-startup",
        Some("stale-acp-startup-owner"),
        false,
        true,
        Some("startup_repair_stale_acp_startup"),
    )
    .await;
}

#[tokio::test]
async fn startup_repair_preserves_xcode_acp_startup_until_modal_grace_expires() {
    assert_startup_grace_case(
        "P061 xcode ACP startup grace",
        "xcode-acp-startup",
        Some("xcode-acp-startup-owner"),
        true,
        false,
        None,
    )
    .await;
}

#[tokio::test]
async fn startup_repair_preserves_xcode_pre_session_startup_until_modal_grace_expires() {
    assert_startup_grace_case(
        "P061 xcode pre-session grace",
        "xcode-pre-session",
        None,
        true,
        false,
        None,
    )
    .await;
}

#[tokio::test]
async fn startup_repair_requeues_non_xcode_pre_session_startup_after_short_grace() {
    assert_startup_grace_case(
        "P061 non-xcode pre-session",
        "non-xcode-pre-session",
        None,
        false,
        true,
        Some("startup_repair_stale_acp_pre_session_startup"),
    )
    .await;
}

#[tokio::test]
async fn retry_stage_capacity_refresh_clears_superseded_invoke_backpressure() {
    let pool = test_pool().await;
    let (run_id, old_stage_id, old_exec_id) = seed_failed_retry_run(
        &pool,
        "P061 retry",
        "write coordination",
        "old-pending-invoke",
        false,
    )
    .await;
    scheduler::refresh_queue_summaries(&pool, &DomainInvokeAgentCapacityConfig::default())
        .await
        .unwrap();
    assert!(!scheduler::list_queue_summaries(&pool)
        .await
        .unwrap()
        .is_empty());
    let cmd = cmd_ok(&pool, retry_command(run_id, "implementation", false, None)).await;
    assert_journal_closed_and_scheduler_refreshed(&pool, &cmd.journal_id).await;
    let old_after = stages::find_by_id(&pool, old_stage_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_after.status, StageStatus::Skipped);
    assert_eq!(
        old_after.settlement_kind,
        Some(StageSettlementKind::Skipped)
    );
    assert_exec_status(&pool, old_exec_id, AgentStatus::Cancelled).await;
    let old_work = find_run_work(&pool, run_id, "old-pending-invoke").await;
    assert_eq!(old_work.status, WorkItemStatus::Cancelled);
    assert_eq!(old_work.last_error.as_deref(), Some("superseded_by_retry"));
    assert!(scheduler::list_queue_summaries(&pool)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn retry_stage_injected_crashes_roll_back_and_startup_repair_clears_stale_running_executions()
{
    for fp in [
        "record_journal",
        "apply_quota_budget",
        "cancel_agent_executions",
        "cancel_work_items",
        "settle_old_stage",
        "insert_new_stage",
        "supersede_artifact_claims",
        "enqueue_retry_wake",
        "refresh_scheduler",
        "complete_journal",
    ] {
        let pool = test_pool().await;
        let (run_id, _, _) = seed_failed_retry_run(
            &pool,
            &format!("P061 retry failpoint {fp}"),
            "write coordination failure injection",
            "old-running-invoke",
            true,
        )
        .await;
        let target = fp.to_string();
        let err = command_handler(&pool)
            .with_retry_stage_failure_injection(Arc::new(move |step| {
                if step == target {
                    anyhow::bail!("injected RetryStage failure after {step}");
                }
                Ok(())
            }))
            .handle(
                retry_command(run_id, "implementation", false, None),
                CallerContext::test_fixture(),
            )
            .await
            .err()
            .expect("injected failpoint should abort")
            .to_string();
        assert!(err.contains("injected RetryStage failure"), "{fp}: {err}");
        assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), 1);
        repair(&pool).await;
        assert_eq!(
            sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM agent_executions ae INNER JOIN stage_executions se ON se.id = ae.stage_execution_id WHERE se.run_id = ?1 AND ae.status = ?2", run_id.to_string(), AgentStatus::Running.to_string()),
            0,
            "{fp}"
        );
        let old = find_run_work(&pool, run_id, "old-running-invoke").await;
        assert_eq!(old.status, WorkItemStatus::Cancelled);
        assert_eq!(
            old.last_error.as_deref(),
            Some("stale_stage_execution_startup_repair")
        );
    }
}

#[tokio::test]
async fn approve_and_reject_stage_close_journal_with_stage_mutation_and_scheduler_refresh() {
    let pool = test_pool().await;
    let idea_id = seed_idea(&pool, "P061 approvals", "write coordination", Utc::now()).await;
    let (ar_id, a_id, as_id) = insert_pending_approval(&pool, idea_id, "approval").await;
    let (rr_id, r_id, rs_id) = insert_pending_approval(&pool, idea_id, "rejection").await;
    let app = cmd_ok(
        &pool,
        Command::ApproveStage(ApproveStageCmd {
            run_id: ar_id,
            stage_id: "approval".into(),
            comment: Some("ship it".into()),
        }),
    )
    .await;
    let rej = cmd_ok(
        &pool,
        Command::RejectStage(RejectStageCmd {
            run_id: rr_id,
            stage_id: "rejection".into(),
            comment: Some("needs changes".into()),
        }),
    )
    .await;
    for j in [&app.journal_id, &rej.journal_id] {
        assert_journal_closed_and_scheduler_refreshed(&pool, j).await;
    }
    assert_eq!(
        approvals::find_by_id(&pool, a_id)
            .await
            .unwrap()
            .unwrap()
            .decision,
        ApprovalDecision::Granted
    );
    assert_stage_status(&pool, as_id, StageStatus::Running).await;
    assert_eq!(
        approvals::find_by_id(&pool, r_id)
            .await
            .unwrap()
            .unwrap()
            .decision,
        ApprovalDecision::Rejected
    );
    assert_stage_status(&pool, rs_id, StageStatus::Blocked).await;
    assert!(run_work_items(&pool, ar_id)
        .await
        .iter()
        .any(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending));
}

#[tokio::test]
async fn start_run_closes_journal_with_run_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "P061 start".into(),
            body: "write coordination".into(),
            project_key: Some("p061".into()),
            status: IdeaStatus::Draft,
            created_at: Utc::now(),
            ..crate::test_records::idea()
        },
    )
    .await
    .unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("README.md"), "initial\n").unwrap();
    for args in [
        &["init", "--initial-branch", "main"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test User"],
        &["add", "README.md"],
        &["commit", "-m", "initial"],
    ] {
        ProcessCommand::new("git")
            .args(args)
            .current_dir(repo.path())
            .output()
            .unwrap();
    }
    let worktrees = tempfile::tempdir().unwrap();
    let deliv = format!(
        r#"{{"repo_identifier":"repo-p061","repo_root":"{}","base_branch":"main","worktree_base_path":"{}","target_branch":"cw/p061","release_target_id":"sandbox-target","release_mode":"sandbox"}}"#,
        repo.path().display(),
        worktrees.path().display()
    );
    let cmd = cmd_ok(
        &pool,
        Command::StartRun(StartRunCmd {
            idea_id,
            workflow_id: "wf-p061".into(),
            workflow_title: "P061 Workflow".into(),
            workspace_root: "/tmp/p061-workspace".into(),
            artifact_root: "/tmp/p061-artifacts".into(),
            delivery_configuration_json: Some(deliv),
            workflow_yaml_path: test_workflow_yaml_path(),
            agent_catalog_yaml_path: test_agent_catalog_yaml_path(),
            review_routing_json: None,
            rollout_contract_preflight_policy_json: None,
            closeout_readiness_mode: None,
        }),
    )
    .await;
    let engine::command_handler::CommandResult::RunStarted { run_id } = cmd.result else {
        panic!("expected StartRun")
    };
    assert_journal_closed_and_scheduler_refreshed(&pool, &cmd.journal_id).await;
    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        (run.status, run.project_key.as_deref()),
        (RunStatus::Pending, Some("p061"))
    );
    assert_eq!(
        ideas::find_by_id(&pool, idea_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        IdeaStatus::Active
    );
    assert!(run_work_items(&pool, run_id)
        .await
        .iter()
        .any(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending));
}

async fn seed_provider_at_capacity(
    pool: &sqlx::SqlitePool,
    desc: &str,
    family: &str,
    run_p: &str,
    pend_p: &str,
    cap: usize,
) -> (RunId, StageExecutionId, StartCapacityConfig) {
    let (capped_stage, codex_stage) = (StageExecutionId::new(), StageExecutionId::new());
    let run_id = seed_run(pool, "P061", desc, Utc::now()).await;
    for (se, sid) in [
        (capped_stage, "pending_capped"),
        (codex_stage, "pending_codex"),
    ] {
        stages::insert(pool, &make_stage(run_id, se, sid))
            .await
            .unwrap();
    }
    for i in 0..cap {
        let rs = StageExecutionId::new();
        stages::insert(
            pool,
            &make_stage(run_id, rs, &format!("running_provider_{i}")),
        )
        .await
        .unwrap();
        agent_executions::insert(pool, &make_running_execution(rs, run_p))
            .await
            .unwrap();
    }
    enqueue_pending_invoke(
        pool,
        "provider-capped-pending",
        run_id,
        capped_stage,
        "pending_capped",
        pend_p,
        -2,
    )
    .await;
    (
        run_id,
        codex_stage,
        StartCapacityConfig {
            max_active_total: 6,
            max_active_per_run: 10,
            max_active_xcode_mcp: 4,
            provider_caps: HashMap::from([(family.into(), cap), ("codex".into(), 3)]),
        },
    )
}

#[tokio::test]
async fn invoke_agent_claim_skips_provider_at_capacity_and_claims_next_eligible_provider() {
    check_provider_cap("claude", "claude_acp", "claude_agent_acp", 1).await;
}

#[tokio::test]
async fn p111_antigravity_provider_cap_blocks_its_fifth_assignment() {
    let fam = ProviderFamily::resolve("antigravity_acp").unwrap();
    let cap = DomainInvokeAgentCapacityConfig::default().provider_cap(fam);
    assert_eq!(cap, 4);
    check_provider_cap("antigravity", "antigravity_acp", "antigravity_cli_acp", cap).await;
}

#[tokio::test]
async fn p111_zero_antigravity_provider_cap_leaves_assignment_pending() {
    check_provider_cap("antigravity", "antigravity", "antigravity_acp", 0).await;
}

async fn check_provider_cap(family: &str, run_p: &str, pend_p: &str, cap: usize) {
    let pool = test_pool().await;
    let (run_id, codex_stage, capacity) =
        seed_provider_at_capacity(&pool, "backpressure", family, run_p, pend_p, cap).await;
    enqueue_pending_invoke(
        &pool,
        "codex-pending",
        run_id,
        codex_stage,
        "pending_codex",
        "codex",
        -1,
    )
    .await;
    let claimed = claim_next_invoke_agent_with_start_with_capacity(&pool, &capacity)
        .await
        .unwrap()
        .expect("codex claimable");
    assert_eq!(claimed.work_item_id, "codex-pending");
    let pending = work_by_status(&pool, WorkItemStatus::Pending).await;
    assert!(
        pending.iter().any(|i| i.id == "provider-capped-pending")
            && !pending.iter().any(|i| i.id == "codex-pending")
    );
    let execs = agent_executions::find_by_stage(&pool, codex_stage)
        .await
        .unwrap();
    assert_eq!(execs.len(), 1);
    assert_eq!(
        (&*execs[0].provider, &execs[0].status),
        ("codex", &AgentStatus::Running)
    );
    let summaries = scheduler::list_queue_summaries(&pool).await.unwrap();
    assert!(
        summaries
            .iter()
            .any(|s| s.provider_family.as_deref() == Some(family)
                && s.top_reason == "provider_capacity"
                && s.global_queue_depth == 1),
        "{summaries:?}"
    );
}

#[tokio::test]
async fn xcode_mcp_capacity_backpressure_is_reported_as_its_own_reason() {
    let pool = test_pool().await;
    let (r_se, p_se) = (StageExecutionId::new(), StageExecutionId::new());
    let run_id = seed_run(&pool, "P061", "xcode capacity reason", Utc::now()).await;
    for (se, sid, wid, st, off) in [
        (
            r_se,
            "running_xcode",
            "running-xcode",
            WorkItemStatus::Running,
            -2,
        ),
        (
            p_se,
            "pending_xcode",
            "pending-xcode",
            WorkItemStatus::Pending,
            -1,
        ),
    ] {
        stages::insert(&pool, &make_stage(run_id, se, sid))
            .await
            .unwrap();
        enqueue_work(
            &pool,
            &make_xcode_invoke_work_item(wid, run_id, se, sid, st, off),
        )
        .await;
    }
    scheduler::refresh_queue_summaries(
        &pool,
        &DomainInvokeAgentCapacityConfig {
            global_active_agent_executions: 10,
            per_run_active_agent_executions: 10,
            xcode_mcp_active_invocations: 1,
            provider_caps: BTreeMap::from([(ProviderFamily::Claude, 10)]),
        },
    )
    .await
    .unwrap();
    let summaries = scheduler::list_queue_summaries(&pool).await.unwrap();
    assert!(
        summaries
            .iter()
            .any(|s| s.run_id.as_deref() == Some(&run_id.to_string())
                && s.provider_family.as_deref() == Some("claude")
                && s.top_reason == "xcode_mcp_capacity"),
        "{summaries:?}"
    );
}

#[tokio::test]
async fn invoke_agent_capacity_precheck_reports_when_all_pending_work_is_blocked() {
    let pool = test_pool().await;
    let (run_id, codex_stage, capacity) =
        seed_provider_at_capacity(&pool, "capacity precheck", "claude", "claude", "claude", 1)
            .await;
    assert!(
        !has_capacity_eligible_pending_invoke_agent_for_start(&pool, &capacity)
            .await
            .unwrap()
    );
    enqueue_pending_invoke(
        &pool,
        "codex-pending",
        run_id,
        codex_stage,
        "pending_codex",
        "codex",
        -1,
    )
    .await;
    assert!(
        has_capacity_eligible_pending_invoke_agent_for_start(&pool, &capacity)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn invoke_agent_claim_prefers_least_recently_served_run_within_candidate_window() {
    let (pool, now) = (test_pool().await, Utc::now());
    let idea_id = seed_idea(
        &pool,
        "P061 fairness",
        "least recently served run wins",
        now,
    )
    .await;
    let (recent_run, recent_stage) = seed_run_with_stage(&pool, idea_id, "recent_run_stage").await;
    let (unserved_run, unserved_stage) =
        seed_run_with_stage(&pool, idea_id, "unserved_run_stage").await;
    scheduler::upsert_service_state(
        &pool,
        &scheduler::SchedulerServiceState {
            scope: "run".into(),
            scope_id: recent_run.to_string(),
            last_served_at: Some(now),
            last_claimed_work_item_id: Some("recent-previous".into()),
            updated_at: now,
        },
    )
    .await
    .unwrap();
    enqueue_pending_invoke(
        &pool,
        "recent-run-older-work",
        recent_run,
        recent_stage,
        "recent_run_stage",
        "codex",
        -5,
    )
    .await;
    enqueue_pending_invoke(
        &pool,
        "unserved-run-newer-work",
        unserved_run,
        unserved_stage,
        "unserved_run_stage",
        "codex",
        -1,
    )
    .await;
    let claimed = claim_next_invoke_agent_with_start_with_capacity(
        &pool,
        &StartCapacityConfig {
            max_active_total: usize::MAX,
            max_active_per_run: usize::MAX,
            max_active_xcode_mcp: usize::MAX,
            provider_caps: HashMap::new(),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(claimed.work_item_id, "unserved-run-newer-work");
    assert_eq!(
        scheduler::get_service_state(&pool, "run", &unserved_run.to_string())
            .await
            .unwrap()
            .unwrap()
            .last_claimed_work_item_id
            .as_deref(),
        Some("unserved-run-newer-work")
    );
}

#[tokio::test]
async fn work_queue_refresh_publishes_scheduler_backpressure_domain_event_on_transition() {
    let (pool, events) = (test_pool().await, event_bus::new_bus(16));
    let mut rx = events.subscribe();
    let wq = WorkQueue::with_events(pool.clone(), events);
    let run_id = RunId::new();
    enqueue_pending_invoke(
        &pool,
        "old-codex-pending",
        run_id,
        StageExecutionId::new(),
        "implementation",
        "codex",
        -360,
    )
    .await;
    let cap = DomainInvokeAgentCapacityConfig::default();
    wq.refresh_scheduler_projection_with_capacity(&cap)
        .await
        .unwrap();
    assert!(rx.try_recv().is_err());
    wq.refresh_scheduler_projection_with_capacity(&cap)
        .await
        .unwrap();
    let domain::events::DomainEvent::SchedulerBackpressureChanged {
        run_id: er,
        provider_family,
        top_reason,
        queued_count,
        global_queue_depth,
        state,
        ..
    } = rx.recv().await.unwrap()
    else {
        panic!("expected scheduler backpressure event");
    };
    assert_eq!(er, Some(run_id.to_string()));
    assert_eq!(provider_family.as_deref(), Some("codex"));
    assert_eq!(
        (&*top_reason, queued_count, global_queue_depth, &*state),
        ("queued", 1, 1, "active")
    );
}

#[tokio::test]
async fn host_interruption_records_epoch_cancels_execution_and_requeues_invoke_work() {
    let (pool, now) = (test_pool().await, Utc::now());
    let (run_id, stage_id, exec_id) = seed_interrupted_run(
        &pool,
        now,
        "P061 host interruption",
        "host interruption retry",
        "codex-running",
        "codex_cli",
        Some("generation-cleanup-1"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup::default());
    let sum = interruption_service(&pool, &cleanup)
        .record_and_requeue(system_sleep(now))
        .await
        .unwrap();
    assert_eq!(
        (
            sum.affected_executions,
            sum.cancelled_executions,
            sum.retries_enqueued,
            sum.retries_missing_work_item,
            sum.runtime_cleanup_attempted,
            sum.runtime_cleanup_succeeded,
            sum.runtime_cleanup_failed
        ),
        (1, 1, 1, 0, 1, 1, 0)
    );
    assert_eq!(
        cleanup.closed_generations.lock().unwrap().as_slice(),
        ["generation-cleanup-1"]
    );
    assert_exec_status(&pool, exec_id, AgentStatus::Cancelled).await;
    let pending = work_by_status(&pool, WorkItemStatus::Pending).await;
    let rp: serde_json::Value = serde_json::from_str(
        &pending
            .iter()
            .find(|i| i.id == "codex-running")
            .unwrap()
            .payload_json,
    )
    .unwrap();
    assert_eq!(
        rp["host_interruption_retry"]["stage_execution_id"],
        stage_id.to_string()
    );
    assert!(rp.get("p058_claimed").is_none());
    let rb = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
        .await
        .unwrap();
    assert_eq!(
        (rb.len(), rb[0].affected_executions.len(), &*rb[0].epoch.id),
        (1, 1, &*sum.epoch_id)
    );
    let row = &rb[0].affected_executions[0];
    assert_eq!(
        (
            &*row.action,
            &*row.previous_status,
            &*row.settlement_status,
            &*row.cleanup_status,
            &*row.quota_budget_effect
        ),
        (
            "recovering_from_system_sleep",
            "running",
            "retry_enqueued",
            "succeeded",
            "not_consumed"
        )
    );
    assert!(row.retry_enqueued_at.is_some());
    assert_eq!(row.provider_family.as_deref(), Some("codex"));
    assert_eq!(
        scheduler::latest_health_snapshot(&pool)
            .await
            .unwrap()
            .unwrap()
            .last_host_interruption_epoch_id
            .as_deref(),
        Some(sum.epoch_id.as_str())
    );
}

#[tokio::test]
async fn network_migration_records_epoch_without_cancelling_active_prompt() {
    let (pool, now) = (test_pool().await, Utc::now());
    let (_, _, exec_id) = seed_interrupted_run(
        &pool,
        now,
        "P061 network migration",
        "network migration should be non-disruptive",
        "claude-running-network-migration",
        "claude",
        Some("generation-network-migration"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup::default());
    let sum = interruption_service(&pool, &cleanup)
        .record_and_requeue(HostInterruptionEvent {
            kind: HostInterruptionKind::NetworkMigration,
            started_at: now,
            ended_at: Some(now),
            monotonic_gap_ms: None,
            wall_clock_gap_ms: None,
            details_json: Some(r#"{"source":"network_path_change"}"#.into()),
        })
        .await
        .unwrap();
    assert_eq!(
        (
            sum.affected_executions,
            sum.cancelled_executions,
            sum.retries_enqueued,
            sum.runtime_cleanup_attempted
        ),
        (0, 0, 0, 0)
    );
    assert!(cleanup.closed_generations.lock().unwrap().is_empty());
    assert_exec_status(&pool, exec_id, AgentStatus::Running).await;
    assert!(work_by_status(&pool, WorkItemStatus::Running)
        .await
        .iter()
        .any(|i| i.id == "claude-running-network-migration"));
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM host_interruption_affected_executions WHERE epoch_id = ?1", &sum.epoch_id),
        0
    );
    assert_eq!(
        sqlite_fixture::scalar!(String; &pool, "SELECT kind FROM host_interruption_epochs WHERE id = ?1", &sum.epoch_id),
        "network_migration"
    );
}

#[tokio::test]
async fn host_interruption_fanout_requeues_each_execution_with_its_own_evidence() {
    assert_host_interruption_fanout(false).await;
}
#[tokio::test]
async fn host_interruption_fanout_does_not_requeue_sibling_whose_cleanup_failed() {
    assert_host_interruption_fanout(true).await;
}

async fn assert_host_interruption_fanout(fail_second_cleanup: bool) {
    let (pool, now, stage_id) = (test_pool().await, Utc::now(), StageExecutionId::new());
    let run_id = seed_run(
        &pool,
        "same-stage host recovery",
        "independent active prompts",
        now,
    )
    .await;
    stages::insert(&pool, &make_stage(run_id, stage_id, "parallel"))
        .await
        .unwrap();
    let mut keys = Vec::new();
    for i in 0..2 {
        let (gen_id, lin_id, agent_id) = (
            format!("host-fanout-generation-{i}"),
            format!("host-fanout-lineage-{i}"),
            format!("agent-{i}"),
        );
        insert_session_pair(
            &pool,
            run_id,
            &agent_id,
            &lin_id,
            &lin_id,
            &gen_id,
            &format!("owner-{i}"),
            Some(&format!("provider-{i}")),
            "claude",
            now,
        )
        .await;
        let mut ex = make_running_execution(stage_id, "claude");
        ex.agent_id = agent_id;
        ex.started_at = now - Duration::seconds(30);
        (ex.session_lineage_id, ex.session_generation_id) = (Some(lin_id), Some(gen_id.clone()));
        agent_executions::insert(&pool, &ex).await.unwrap();
        let mut item = make_invoke_work_item(
            &format!("host-fanout-{i}"),
            run_id,
            stage_id,
            "parallel",
            "claude",
            -30,
        );
        item.status = WorkItemStatus::Running;
        item.attempt_count = 1;
        let key = claim_key(run_id, stage_id, ex.id, &item.id);
        let mut p: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
        p["agent_id"] = serde_json::json!(ex.agent_id);
        p["p058_claimed"] =
            serde_json::json!({ "agent_execution_id": ex.id, "artifact_claim_key": key });
        item.payload_json = p.to_string();
        enqueue_work(&pool, &item).await;
        insert_active_claim(&pool, key.clone(), &gen_id, now).await;
        keys.push(key);
    }
    let cleanup = Arc::new(RecordingRuntimeCleanup {
        fail_generation: fail_second_cleanup.then(|| "host-fanout-generation-1".into()),
        ..Default::default()
    });
    let sum = interruption_service(&pool, &cleanup)
        .record_and_requeue(HostInterruptionEvent {
            kind: HostInterruptionKind::SystemSleep,
            started_at: now - Duration::seconds(40),
            ended_at: Some(now),
            monotonic_gap_ms: None,
            wall_clock_gap_ms: Some(40_000),
            details_json: None,
        })
        .await
        .unwrap();
    assert_eq!(
        (
            sum.affected_executions,
            sum.retries_enqueued,
            sum.retries_missing_work_item
        ),
        (2, if fail_second_cleanup { 1 } else { 2 }, 0)
    );
    let rb = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
        .await
        .unwrap();
    for (i, key) in keys.iter().enumerate() {
        let failed = fail_second_cleanup && i == 1;
        let item = work_items::find_by_id(&pool, &key.source_work_item_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            item.status,
            if failed {
                WorkItemStatus::Running
            } else {
                WorkItemStatus::Pending
            }
        );
        let claim = artifact_contracts::load_source_generation_claim(&pool, key)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            claim.claim_state,
            if failed {
                ArtifactSourceClaimState::Active
            } else {
                ArtifactSourceClaimState::SupersededPendingRetry
            }
        );
        assert_eq!(
            claim.superseding_work_item_id.as_deref(),
            (!failed).then_some(key.source_work_item_id.as_str())
        );
        assert_eq!(
            sessions::find_generation_by_id(&pool, &format!("host-fanout-generation-{i}"))
                .await
                .unwrap()
                .unwrap()
                .status,
            if failed {
                SessionGenerationStatus::Active
            } else {
                SessionGenerationStatus::Invalidated
            }
        );
        let aff = rb[0]
            .affected_executions
            .iter()
            .find(|r| r.agent_execution_id == key.agent_execution_id.to_string())
            .unwrap();
        assert_eq!(aff.quota_budget_effect, "not_consumed");
        assert_eq!(
            aff.retry_enqueued_at,
            (!failed).then_some(item.scheduled_at)
        );
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            work_items::host_interruption_retry_supersedes_claim_tx(&mut tx, &item.id, key)
                .await
                .unwrap(),
            !failed
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn host_interruption_late_output_from_superseded_attempt_cannot_promote_over_retry_generation(
) {
    let (pool, now) = (test_pool().await, Utc::now());
    let (run_id, stage_id, old_exec_id) = seed_interrupted_run(
        &pool,
        now,
        "P061 host late output",
        "host retry late output settlement",
        "codex-running-late-output",
        "codex_cli",
        Some("generation-old"),
    )
    .await;
    let work_id = "codex-running-late-output";
    let old_key = claim_key(run_id, stage_id, old_exec_id, work_id);
    insert_active_claim(&pool, old_key.clone(), "generation-old", now).await;
    assert_eq!(
        HostInterruptionService::new(pool.clone(), WorkQueue::new(pool.clone()))
            .record_and_requeue(system_sleep(now))
            .await
            .unwrap()
            .retries_enqueued,
        1
    );
    let old_claim = artifact_contracts::load_source_generation_claim(&pool, &old_key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old_claim.claim_state,
        ArtifactSourceClaimState::SupersededPendingRetry
    );
    assert_eq!(old_claim.superseding_work_item_id.as_deref(), Some(work_id));
    let new_exec_id = AgentExecutionId::new();
    let mut new_ex = make_running_execution(stage_id, "codex_cli");
    new_ex.id = new_exec_id;
    new_ex.session_generation_id = Some("generation-new".into());
    agent_executions::insert(&pool, &new_ex).await.unwrap();
    let new_key = claim_key(run_id, stage_id, new_exec_id, work_id);
    insert_active_claim(&pool, new_key.clone(), "generation-new", now).await;
    assert_eq!(
        import_test_generation(
            &pool,
            &new_key,
            "generation-new",
            "new-retry-generation",
            run_id,
            stage_id,
            new_exec_id,
            work_id
        )
        .await,
        SourceGenerationImportDecision::Activated
    );
    assert_eq!(
        import_test_generation(
            &pool,
            &old_key,
            "generation-old",
            "late-old-generation",
            run_id,
            stage_id,
            old_exec_id,
            work_id
        )
        .await,
        SourceGenerationImportDecision::IgnoredLateOutputs
    );
    assert_eq!(
        sqlite_fixture::scalar!(String; &pool, "SELECT generation_id FROM active_artifact_contracts WHERE run_id = ?1 AND contract_id = ?2", run_id.to_string(), "prepush_review_v1"),
        "new-retry-generation"
    );
    let late: (i64, i64, String) = sqlx::query_as("SELECT valid, source_generation_verified, output_settlement FROM artifact_contract_generations WHERE generation_id = ?1").bind("late-old-generation").fetch_one(&pool).await.unwrap();
    assert_eq!(
        late,
        (0, 0, AgentOutputSettlement::IgnoredLateOutputs.to_string())
    );
}

#[tokio::test]
async fn host_interruption_requires_runtime_cleanup_before_retry_enqueue() {
    let (pool, now) = (test_pool().await, Utc::now());
    let (run_id, _, exec_id) = seed_interrupted_run(
        &pool,
        now,
        "P061 host cleanup",
        "cleanup before retry",
        "codex-running-cleanup-fails",
        "codex_cli",
        Some("generation-cleanup-fails"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup {
        closed_generations: Mutex::new(Vec::new()),
        fail_generation: Some("generation-cleanup-fails".into()),
    });
    let sum = interruption_service(&pool, &cleanup)
        .record_and_requeue(system_sleep(now))
        .await
        .unwrap();
    assert_eq!(
        (
            sum.runtime_cleanup_attempted,
            sum.runtime_cleanup_succeeded,
            sum.runtime_cleanup_failed,
            sum.cancelled_executions,
            sum.retries_enqueued,
            sum.retries_deferred_cleanup_failed
        ),
        (1, 0, 1, 1, 0, 1)
    );
    assert_eq!(
        cleanup.closed_generations.lock().unwrap().as_slice(),
        ["generation-cleanup-fails"]
    );
    assert_exec_status(&pool, exec_id, AgentStatus::Cancelled).await;
    assert!(!work_by_status(&pool, WorkItemStatus::Pending)
        .await
        .iter()
        .any(|i| i.id == "codex-running-cleanup-fails"));
    let aff = &scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string())
        .await
        .unwrap()[0]
        .affected_executions[0];
    assert_eq!(
        (
            &*aff.previous_status,
            &*aff.cleanup_status,
            &*aff.settlement_status,
            &*aff.quota_budget_effect,
            aff.retry_enqueued_at
        ),
        (
            "running",
            "failed",
            "retry_deferred_cleanup_failed",
            "not_consumed",
            None
        )
    );
}

#[tokio::test]
async fn host_interruption_retry_does_not_consume_provider_quota_budget() {
    let (pool, now) = (test_pool().await, Utc::now());
    let (run_id, stage_id, exec_id) = seed_interrupted_run(
        &pool,
        now,
        "P061 host quota exemption",
        "host retry should not spend provider quota budget",
        "codex-running-quota-exempt",
        "codex_cli",
        None,
    )
    .await;
    let sum = HostInterruptionService::new(pool.clone(), WorkQueue::new(pool.clone()))
        .record_and_requeue(system_sleep(now))
        .await
        .unwrap();
    assert_eq!((sum.affected_executions, sum.retries_enqueued), (1, 1));
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM agent_retry_budget_ledger WHERE run_id = ?1 AND stage_execution_id = ?2", run_id.to_string(), stage_id.to_string()),
        0
    );
    assert_exec_status(&pool, exec_id, AgentStatus::Cancelled).await;
}

#[tokio::test]
async fn transient_persistence_contention_requeues_running_work_without_failure_settlement() {
    let (pool, now) = (test_pool().await, Utc::now());
    let (run_id, stage_id) = seed_running_stage(
        &pool,
        "P061 transient DB contention",
        "SQLITE_BUSY should reschedule work, not fail the run",
        now,
        "implementation_reviewed",
    )
    .await;
    enqueue_running_invoke(
        &pool,
        "p061-transient-persistence-contention",
        run_id,
        stage_id,
        "implementation_reviewed",
        "codex",
        -1,
        2,
    )
    .await;
    assert!(
        work_items::requeue_running_after_transient_persistence_contention(
            &pool,
            "p061-transient-persistence-contention",
            now,
            "error returned from database: (code: 5) database is locked"
        )
        .await
        .unwrap()
    );
    let stored = work_items::find_by_id(&pool, "p061-transient-persistence-contention")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (&stored.status, stored.attempt_count),
        (&WorkItemStatus::Pending, 2)
    );
    assert_eq!(stored.last_error.as_deref(), Some("transient_persistence_contention: error returned from database: (code: 5) database is locked"));
    assert!(stored.scheduled_at > now);
    assert_eq!(
        sqlite_fixture::scalar!(i64; &pool, "SELECT COUNT(*) FROM work_items WHERE status = 'failed'"),
        0
    );
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
