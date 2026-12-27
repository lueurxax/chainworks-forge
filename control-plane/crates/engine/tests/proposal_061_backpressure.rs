use std::collections::{BTreeMap, HashMap};
use std::process::Command as ProcessCommand;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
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
    RetryStageCmd, StartRunCmd,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, ApprovalId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::OwnerKind;
use domain::provider::{
    InvokeAgentCapacityConfig as DomainInvokeAgentCapacityConfig, ProviderFamily,
};
use domain::run::{Run, RunStatus};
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
use engine::{event_bus, recovery::RecoveryService, work_queue::WorkQueue};
use serde_json::{json, Value};
use sqlx::PgPool;

const COMMAND_LATENCY_SAMPLE_COUNT: usize = 20;
const COMMAND_LATENCY_P95_LIMIT: StdDuration = StdDuration::from_secs(2);
const COMMAND_LATENCY_HARD_LIMIT: StdDuration = StdDuration::from_secs(5);

async fn test_pool() -> PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

fn make_idea(id: IdeaId, title: &str, body: &str, created_at: DateTime<Utc>) -> Idea {
    Idea {
        id,
        title: title.into(),
        body: body.into(),
        workspace_root_path: None,
        project_key: None,
        status: IdeaStatus::Active,
        created_at,
        archived_at: None,
    }
}

fn base_host_interruption(now: DateTime<Utc>) -> HostInterruptionEvent {
    HostInterruptionEvent {
        kind: HostInterruptionKind::SystemSleep,
        started_at: now - Duration::seconds(60),
        ended_at: Some(now),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: Some(60_000),
        details_json: Some(r#"{"source":"test"}"#.into()),
    }
}

fn base_approval(id: ApprovalId, run_id: RunId, stage_id: &str, requested_at: DateTime<Utc>) -> Approval {
    Approval {
        id,
        run_id,
        stage_id: stage_id.into(),
        decision: ApprovalDecision::Pending,
        requested_at,
        decided_at: None,
        comment: None,
        expires_at: None,
    }
}

fn base_retry_cmd(run_id: RunId, stage_id: &str) -> RetryStageCmd {
    RetryStageCmd {
        run_id,
        stage_id: stage_id.into(),
        agent_execution_id: None,
        consume_quota_budget_now: false,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    }
}

fn base_session_lineage(
    id: &str,
    run_id: RunId,
    active_generation_id: Option<&str>,
    created_at: DateTime<Utc>,
) -> SessionLineage {
    SessionLineage {
        id: id.into(),
        run_id: run_id.to_string(),
        agent_id: "claude_agent".into(),
        lineage_id: String::new(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: Some("claude_agent".into()),
        active_generation_id: active_generation_id.map(Into::into),
        created_at,
        closed_at: None,
    }
}

fn base_session_generation(
    id: &str,
    lineage_id: &str,
    invocation_owner_key: &str,
    created_at: DateTime<Utc>,
) -> SessionGeneration {
    SessionGeneration {
        id: id.into(),
        lineage_id: lineage_id.into(),
        generation: 1,
        invocation_owner_key: invocation_owner_key.into(),
        provider_session_id: None,
        binding_fingerprint: "binding".into(),
        rehydrated_from_checkpoint_artifact_id: None,
        working_directory: "/tmp/workspace".into(),
        workspace_mode: "read_only".into(),
        runtime_provider: "claude".into(),
        runtime_model: "default".into(),
        status: SessionGenerationStatus::Active,
        turn_count: 0,
        estimated_input_tokens: 0,
        latest_cached_input_tokens: None,
        latest_output_tokens: None,
        latest_model_context_window: None,
        cumulative_prompt_tokens: 0,
        cumulative_cost_cents: 0,
        created_at,
        last_activity_at: None,
        ended_at: None,
        end_reason: None,
    }
}

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/workspace".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: Some("implementation".into()),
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

fn make_stage(run_id: RunId, id: StageExecutionId, stage_id: &str, status: StageStatus) -> StageExecution {
    StageExecution {
        id,
        run_id,
        stage_id: stage_id.into(),
        label: stage_id.into(),
        status: status.clone(),
        iteration: 1,
        attempt_number: 1,
        settlement_kind: None,
        started_at: Utc::now(),
        completed_at: (status == StageStatus::Failed).then(Utc::now),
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

fn make_running_execution(stage_execution_id: StageExecutionId, provider: &str) -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id: Some(stage_execution_id),
        agent_id: format!("{provider}_agent"),
        provider: provider.into(),
        model: Some("default".into()),
        status: AgentStatus::Running,
        started_at: Utc::now(),
        completed_at: None,
        owner_execution_lineage_id: Some(stage_execution_id.to_string()),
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

fn make_invoke(
    id: &str,
    run_id: RunId,
    stage_exec: StageExecutionId,
    stage_id: &str,
    provider: &str,
    offset_secs: i64,
    status: WorkItemStatus,
    xcode: bool,
) -> WorkItem {
    let now = Utc::now();
    let mut payload = json!({
        "stage_id": stage_id,
        "stage_execution_id": stage_exec.to_string(),
        "agent_id": format!("{provider}_agent"),
        "provider": provider,
        "model": "default",
        "prompt": "execute",
        "task_name": stage_id,
        "task_inputs": [],
        "task_outputs": [],
        "declared_outputs": [],
        "requested_mcp_server_ids": if xcode { json!(["xcode"]) } else { json!([]) },
        "session_reuse_scope": "same_agent_family_within_run",
        "session_family_id": format!("{provider}_agent"),
        "worktree_write_enabled": false
    });
    if xcode {
        payload["xcode_broker_required"] = json!(true);
        payload["requires_xcode_host_execution"] = json!(true);
    }
    WorkItem {
        id: id.into(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: payload.to_string(),
        status: status.clone(),
        run_id: Some(run_id),
        stage_id: Some(stage_id.into()),
        created_at: now + Duration::seconds(offset_secs),
        scheduled_at: now + Duration::seconds(offset_secs),
        attempt_count: i64::from(xcode && status == WorkItemStatus::Running),
        last_error: None,
    }
}

async fn seed_idea(pool: &PgPool, title: &str, body: &str, now: DateTime<Utc>) -> IdeaId {
    let id = IdeaId::new();
    ideas::insert(pool, &make_idea(id, title, body, now)).await.unwrap();
    id
}

async fn seed_run(pool: &PgPool, idea_id: IdeaId) -> RunId {
    let id = RunId::new();
    runs::insert(pool, &make_run(id, idea_id)).await.unwrap();
    id
}

async fn seed_stage(pool: &PgPool, run_id: RunId, stage_id: &str, status: StageStatus) -> StageExecutionId {
    let id = StageExecutionId::new();
    stages::insert(pool, &make_stage(run_id, id, stage_id, status)).await.unwrap();
    id
}

async fn seed_run_with_stage(
    pool: &PgPool,
    title: &str,
    body: &str,
    now: DateTime<Utc>,
    stage_id: &str,
    status: StageStatus,
) -> (IdeaId, RunId, StageExecutionId) {
    let idea_id = seed_idea(pool, title, body, now).await;
    let run_id = seed_run(pool, idea_id).await;
    let stage_exec = seed_stage(pool, run_id, stage_id, status).await;
    (idea_id, run_id, stage_exec)
}

async fn enqueue_running_invoke(pool: &PgPool, item: &WorkItem) {
    // The queue admits only new work. A running item is one that was claimed.
    let new = WorkItem { status: WorkItemStatus::Pending, attempt_count: 0, ..item.clone() };
    work_items::enqueue(pool, &new).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    work_items::mark_claimed_running_tx(&mut tx, &item.id, Utc::now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn seed_exec_and_work(
    pool: &PgPool,
    run_id: RunId,
    stage_exec: StageExecutionId,
    stage_id: &str,
    provider: &str,
    work_id: &str,
    offset_secs: i64,
    status: WorkItemStatus,
    started_at: Option<DateTime<Utc>>,
    generation_id: Option<&str>,
) -> AgentExecutionId {
    let mut exec = make_running_execution(stage_exec, provider);
    if let Some(ts) = started_at {
        exec.started_at = ts;
    }
    exec.session_generation_id = generation_id.map(Into::into);
    let exec_id = exec.id;
    agent_executions::insert(pool, &exec).await.unwrap();
    let item = make_invoke(work_id, run_id, stage_exec, stage_id, provider, offset_secs, status, false);
    if item.status == WorkItemStatus::Running {
        enqueue_running_invoke(pool, &item).await;
    } else {
        work_items::enqueue(pool, &item).await.unwrap();
    }
    exec_id
}

async fn enqueue_claimed_running_invoke(
    pool: &PgPool,
    id: &str,
    run_id: RunId,
    stage_exec: StageExecutionId,
    stage_id: &str,
    provider: &str,
    offset_secs: i64,
    exec_id: AgentExecutionId,
    xcode: bool,
    started_at: Option<DateTime<Utc>>,
) {
    let mut invoke = make_invoke(id, run_id, stage_exec, stage_id, provider, offset_secs, WorkItemStatus::Running, xcode);
    let mut payload: Value = serde_json::from_str(&invoke.payload_json).unwrap();
    if xcode {
        payload["xcode_broker_required"] = json!(true);
        payload["requested_mcp_server_ids"] = json!(["xcode"]);
    }
    payload["p058_claimed"] = json!({ "agent_execution_id": exec_id.to_string() });
    invoke.payload_json = payload.to_string();
    enqueue_running_invoke(pool, &invoke).await;
    if let Some(ts) = started_at {
        sqlx::query("UPDATE work_items SET started_at = $1 WHERE id = $2")
            .bind(ts.to_rfc3339())
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn seed_session_pair(
    pool: &PgPool,
    run_id: RunId,
    lineage_id: &str,
    gen_id: &str,
    owner: &str,
    agent_id: &str,
    provider_session_id: Option<&str>,
    turn_count: i64,
    created_at: DateTime<Utc>,
) {
    sessions::insert_lineage(
        pool,
        &SessionLineage {
            agent_id: agent_id.into(),
            lineage_id: owner.into(),
            session_family_id: Some(agent_id.into()),
            ..base_session_lineage(lineage_id, run_id, Some(gen_id), created_at)
        },
    )
    .await
    .unwrap();
    sessions::insert_generation(
        pool,
        &SessionGeneration {
            provider_session_id: provider_session_id.map(Into::into),
            binding_fingerprint: if provider_session_id.is_some() { "fixture" } else { "binding" }.into(),
            working_directory: if provider_session_id.is_some() { "/tmp" } else { "/tmp/workspace" }.into(),
            turn_count,
            ..base_session_generation(gen_id, lineage_id, owner, created_at)
        },
    )
    .await
    .unwrap();
}

fn claim_key(run_id: RunId, stage_exec: StageExecutionId, exec_id: AgentExecutionId, work_id: &str) -> ArtifactSourceGenerationClaimKey {
    ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_exec.to_string(),
        stage_execution_id: Some(stage_exec),
        agent_execution_id: exec_id,
        source_work_item_id: work_id.into(),
    }
}

async fn insert_active_source_claim(pool: &PgPool, key: &ArtifactSourceGenerationClaimKey, gen_id: &str, now: DateTime<Utc>) {
    artifact_contracts::insert_source_generation_claim(
        pool,
        ArtifactSourceGenerationClaim {
            key: key.clone(),
            current_session_generation_id: Some(gen_id.into()),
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

async fn insert_pending_approval(pool: &PgPool, idea_id: IdeaId, stage_id: &str) -> (RunId, StageExecutionId, ApprovalId) {
    let run_id = seed_run(pool, idea_id).await;
    let stage_exec = seed_stage(pool, run_id, stage_id, StageStatus::WaitingApproval).await;
    let approval_id = ApprovalId::new();
    approvals::insert(pool, &base_approval(approval_id, run_id, stage_id, Utc::now())).await.unwrap();
    (run_id, stage_exec, approval_id)
}

fn cmd_handler(pool: &PgPool, capacity: usize) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(capacity), WorkQueue::new(pool.clone()))
}

fn make_recovery(pool: &PgPool) -> RecoveryService {
    RecoveryService::new(pool.clone(), WorkQueue::new(pool.clone()), event_bus::new_bus(16))
}

fn host_service(pool: &PgPool, cleanup: Arc<RecordingRuntimeCleanup>) -> HostInterruptionService {
    HostInterruptionService::with_capacity_config_and_runtime_cleanup(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        DomainInvokeAgentCapacityConfig::default(),
        cleanup,
    )
}

async fn assert_journal_completed(pool: &PgPool, journal_id: &str, msg: &str) {
    let row: (String, Option<String>) =
        sqlx::query_as("SELECT result_status, completed_at FROM command_journal WHERE id = $1")
            .bind(journal_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(row.0, "completed");
    assert!(row.1.is_some(), "{msg}");
}

async fn assert_scheduler_health_present(pool: &PgPool, msg: &str) {
    assert!(scheduler::latest_health_snapshot(pool).await.unwrap().is_some(), "{msg}");
}

fn repo_file(rel: &str) -> String {
    format!("{}/../../../examples/{rel}", env!("CARGO_MANIFEST_DIR"))
}

#[derive(Default)]
struct RecordingRuntimeCleanup {
    closed_generations: Mutex<Vec<String>>,
    fail_generation: Option<String>,
}

#[async_trait::async_trait]
impl HostInterruptionRuntimeCleanup for RecordingRuntimeCleanup {
    async fn close_session_generation(&self, generation_id: &str) -> anyhow::Result<()> {
        self.closed_generations.lock().unwrap().push(generation_id.to_string());
        if self.fail_generation.as_deref() == Some(generation_id) {
            anyhow::bail!("cleanup failed for {generation_id}");
        }
        Ok(())
    }
}

fn assert_command_latency_bounds(command: &str, mut samples: Vec<StdDuration>) {
    assert!(!samples.is_empty());
    let worst = samples.iter().copied().max().unwrap();
    samples.sort();
    let p95 = samples[((samples.len() * 95).div_ceil(100)).saturating_sub(1)];
    assert!(
        p95 < COMMAND_LATENCY_P95_LIMIT,
        "{command} p95 latency was {p95:?}, expected below {:?}",
        COMMAND_LATENCY_P95_LIMIT
    );
    assert!(
        worst <= COMMAND_LATENCY_HARD_LIMIT,
        "{command} max latency was {worst:?}, expected <= {:?}",
        COMMAND_LATENCY_HARD_LIMIT
    );
}

#[tokio::test]
async fn approve_retry_cancel_p95_latency_stays_below_two_seconds_under_twenty_active_fake_agents() {
    let pool = test_pool().await;
    let idea_id = seed_idea(&pool, "P061 active fake agents", "latency pressure fixture", Utc::now()).await;
    let providers = ["claude", "gemini", "codex", "auggie", "junie"];
    for index in 0..20 {
        let run_id = seed_run(&pool, idea_id).await;
        let stage_exec = seed_stage(&pool, run_id, "active_fake_agent", StageStatus::Running).await;
        agent_executions::insert(&pool, &make_running_execution(stage_exec, providers[index % providers.len()]))
            .await
            .unwrap();
    }

    let handler = cmd_handler(&pool, 128);
    let mut approve_samples = Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT);
    let mut retry_samples = Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT);
    let mut cancel_samples = Vec::with_capacity(COMMAND_LATENCY_SAMPLE_COUNT);
    for index in 0..COMMAND_LATENCY_SAMPLE_COUNT {
        let stage_id = format!("approval_latency_{index}");
        let (approve_run, _, _) = insert_pending_approval(&pool, idea_id, &stage_id).await;
        let started = Instant::now();
        handler
            .handle(
                Command::ApproveStage(ApproveStageCmd {
                    run_id: approve_run,
                    stage_id,
                    comment: Some("latency proof".into()),
                }),
                CallerContext::test_fixture(),
            )
            .await
            .unwrap();
        approve_samples.push(started.elapsed());

        let stage_id = format!("retry_latency_{index}");
        let retry_run = seed_run(&pool, idea_id).await;
        seed_stage(&pool, retry_run, &stage_id, StageStatus::Failed).await;
        let started = Instant::now();
        handler
            .handle(Command::RetryStage(base_retry_cmd(retry_run, &stage_id)), CallerContext::test_fixture())
            .await
            .unwrap();
        retry_samples.push(started.elapsed());

        let cancel_run = seed_run(&pool, idea_id).await;
        seed_stage(&pool, cancel_run, &format!("cancel_latency_{index}"), StageStatus::Running).await;
        let started = Instant::now();
        handler
            .handle(
                Command::CancelRun(CancelRunCmd {
                    run_id: cancel_run,
                    request_id: Some(uuid::Uuid::new_v4().to_string()),
                }),
                CallerContext::test_fixture(),
            )
            .await
            .unwrap();
        cancel_samples.push(started.elapsed());
    }
    assert_command_latency_bounds("ApproveStage", approve_samples);
    assert_command_latency_bounds("RetryStage", retry_samples);
    assert_command_latency_bounds("CancelRun", cancel_samples);
}

#[tokio::test]
async fn p117_empty_queue_refresh_keeps_active_max_and_validates_running_work() {
    let pool = test_pool().await;
    let idea = seed_idea(&pool, "P061 active fake agents", "latency pressure fixture", Utc::now()).await;
    for provider in ["claude", "gemini"] {
        let run = seed_run(&pool, idea).await;
        let stage = seed_stage(&pool, run, "active_fake_agent", StageStatus::Running).await;
        agent_executions::insert(&pool, &make_running_execution(stage, provider))
            .await
            .unwrap();
    }
    let capacity = DomainInvokeAgentCapacityConfig::default();
    for index in 0..=3 {
        if index > 0 {
            let run = seed_run(&pool, idea).await;
            let stage = seed_stage(&pool, run, "running", StageStatus::Running).await;
            let work = make_invoke(
                &format!("refresh-{index}"), run, stage, "running", "codex", -30, WorkItemStatus::Pending, false,
            );
            enqueue_running_invoke(&pool, &work).await;
        }
        scheduler::refresh_queue_summaries(&pool, &capacity)
            .await
            .unwrap();
        let snapshot = scheduler::latest_health_snapshot(&pool)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.active_agent_executions, index.max(2));
        assert_eq!(snapshot.global_queue_depth, 0);
        assert!(scheduler::list_queue_summaries(&pool)
            .await
            .unwrap()
            .is_empty());
    }

    sqlx::query("UPDATE work_items SET scheduled_at = 'invalid' WHERE id = 'refresh-1'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(scheduler::refresh_queue_summaries(&pool, &capacity)
        .await
        .is_err());
}

#[tokio::test]
async fn cancel_run_closes_journal_with_cancellation_settlement_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 cancel", "write coordination", Utc::now(), "implementation", StageStatus::Running).await;
    let running_execution = make_running_execution(stage_exec, "claude");
    let exec_id = running_execution.id;
    agent_executions::insert(&pool, &running_execution).await.unwrap();
    let running_work = make_invoke(
        "running-cancelled-invoke", run_id, stage_exec, "implementation", "claude", -30, WorkItemStatus::Pending, false,
    );
    enqueue_running_invoke(&pool, &running_work).await;

    let commanded = cmd_handler(&pool, 16)
        .handle(
            Command::CancelRun(CancelRunCmd { run_id, request_id: Some(uuid::Uuid::new_v4().to_string()) }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    assert_journal_completed(&pool, &commanded.journal_id, "CancelRun journal entry should close").await;
    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelling);
    assert!(run.cancellation_requested_at.is_some());
    assert!(run.cancellation_settlement_log.as_deref().unwrap_or_default().contains(&exec_id.to_string()));
    assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Cancelled);
    let stage = stages::find_by_id(&pool, stage_exec).await.unwrap().unwrap();
    assert_eq!(stage.status, StageStatus::Failed);
    assert_eq!(stage.settlement_kind, Some(StageSettlementKind::Failed));
    let work = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(work.iter().find(|i| i.id == "running-cancelled-invoke").unwrap().status, WorkItemStatus::Cancelled);
    assert_scheduler_health_present(&pool, "CancelRun must refresh scheduler health").await;
}

#[tokio::test]
async fn reset_session_closes_journal_with_repair_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 reset", "write coordination", Utc::now(), "implementation", StageStatus::Running).await;
    let commanded = cmd_handler(&pool, 16)
        .handle(
            Command::ResetSession(ResetSessionCmd { run_id, stage_id: "implementation".into() }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    assert_journal_completed(&pool, &commanded.journal_id, "ResetSession journal entry should close").await;
    assert_eq!(stages::find_by_id(&pool, stage_exec).await.unwrap().unwrap().status, StageStatus::Pending);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(items.iter().any(|i| {
        i.kind == WorkItemKind::StartupRepair
            && i.stage_id.as_deref() == Some("implementation")
            && i.status == WorkItemStatus::Pending
    }));
    assert_scheduler_health_present(&pool, "ResetSession must refresh scheduler health").await;
}

#[tokio::test]
async fn startup_repair_blocks_stale_running_stage_enqueues_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 startup repair", "write coordination", Utc::now(), "implementation", StageStatus::Running).await;
    agent_executions::insert(&pool, &make_running_execution(stage_exec, "claude")).await.unwrap();

    let recovery = make_recovery(&pool);
    let summary = recovery.run_startup_repair_and_drain().await.unwrap();
    assert_eq!((summary.runs_inspected, summary.runs_repaired, summary.work_items_requeued), (1, 1, 1));
    assert_eq!(stages::find_by_id(&pool, stage_exec).await.unwrap().unwrap().status, StageStatus::Blocked);
    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(run.drift_details_json.as_deref().unwrap_or_default().contains("stage_stuck_running"));
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.iter().filter(|i| i.kind == WorkItemKind::AdvanceRun).count(), 1);
    assert!(items.iter().any(|i| {
        i.kind == WorkItemKind::AdvanceRun
            && i.status == WorkItemStatus::Pending
            && i.payload_json.contains("startup_repair")
    }));
    let repairs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM startup_repairs").fetch_one(&pool).await.unwrap();
    let recs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recovery_recommendations").fetch_one(&pool).await.unwrap();
    assert_eq!((repairs, recs), (1, 1));
    assert_scheduler_health_present(&pool, "StartupRepair must refresh scheduler health").await;

    let second = recovery.run_startup_repair_and_drain().await.unwrap();
    assert_eq!((second.runs_inspected, second.work_items_requeued), (1, 0));
    let repeated: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM startup_repairs").fetch_one(&pool).await.unwrap();
    assert_eq!(repeated, 1);
}

#[tokio::test]
async fn retry_stage_capacity_refresh_clears_superseded_invoke_backpressure() {
    let pool = test_pool().await;
    let (_, run_id, old_stage) =
        seed_run_with_stage(&pool, "P061 retry", "write coordination", Utc::now(), "implementation", StageStatus::Failed).await;
    let old_exec = seed_exec_and_work(
        &pool, run_id, old_stage, "implementation", "claude",
        "old-pending-invoke", -300, WorkItemStatus::Pending, None, None,
    )
    .await;
    scheduler::refresh_queue_summaries(&pool, &DomainInvokeAgentCapacityConfig::default()).await.unwrap();
    assert!(!scheduler::list_queue_summaries(&pool).await.unwrap().is_empty());

    let commanded = cmd_handler(&pool, 16)
        .handle(Command::RetryStage(base_retry_cmd(run_id, "implementation")), CallerContext::test_fixture())
        .await
        .unwrap();
    assert_journal_completed(&pool, &commanded.journal_id, "RetryStage journal entry should close").await;
    let stage = stages::find_by_id(&pool, old_stage).await.unwrap().unwrap();
    assert_eq!((stage.status, stage.settlement_kind), (StageStatus::Skipped, Some(StageSettlementKind::Skipped)));
    assert_eq!(agent_executions::find_by_id(&pool, old_exec).await.unwrap().unwrap().status, AgentStatus::Cancelled);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let old_item = items.iter().find(|i| i.id == "old-pending-invoke").unwrap();
    assert_eq!((old_item.status.clone(), old_item.last_error.as_deref()), (WorkItemStatus::Cancelled, Some("superseded_by_retry")));
    assert!(scheduler::list_queue_summaries(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn retry_stage_injected_crashes_roll_back_and_startup_repair_clears_stale_running_executions() {
    for failpoint in [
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
        let (_, run_id, old_stage) = seed_run_with_stage(
            &pool, &format!("P061 retry failpoint {failpoint}"), "crash injection",
            Utc::now(), "implementation", StageStatus::Failed,
        )
        .await;
        seed_exec_and_work(
            &pool, run_id, old_stage, "implementation", "claude",
            "old-running-invoke", -300, WorkItemStatus::Running, None, None,
        )
        .await;
        let target = failpoint.to_string();
        let handler = cmd_handler(&pool, 16).with_retry_stage_failure_injection(Arc::new(move |step| {
            if step == target {
                anyhow::bail!("injected RetryStage failure after {step}");
            }
            Ok(())
        }));
        let err = handler
            .handle(Command::RetryStage(base_retry_cmd(run_id, "implementation")), CallerContext::test_fixture())
            .await
            .err()
            .expect("injected RetryStage failure must return Err");
        assert!(err.to_string().contains("injected RetryStage failure"), "{failpoint}: {err}");
        assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), 1, "{failpoint}");

        make_recovery(&pool).run_startup_repair_and_drain().await.unwrap();
        let running: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_executions ae \
             INNER JOIN stage_executions se ON se.id = ae.stage_execution_id \
             WHERE se.run_id = $1 AND ae.status = $2",
        )
        .bind(run_id.to_string())
        .bind(AgentStatus::Running.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(running, 0, "{failpoint}");
        let old_item = work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.id == "old-running-invoke")
            .unwrap();
        assert_eq!(old_item.status, WorkItemStatus::Cancelled, "{failpoint}");
        assert_eq!(old_item.last_error.as_deref(), Some("stale_stage_execution_startup_repair"));
    }
}

#[tokio::test]
async fn approve_and_reject_stage_close_journal_with_stage_mutation_and_scheduler_refresh() {
    let pool = test_pool().await;
    let idea_id = seed_idea(&pool, "P061 approvals", "write coordination", Utc::now()).await;
    let (approve_run, approve_stage, approve_id) = insert_pending_approval(&pool, idea_id, "approval").await;
    let (reject_run, reject_stage, reject_id) = insert_pending_approval(&pool, idea_id, "rejection").await;
    let handler = cmd_handler(&pool, 16);
    let approved = handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id: approve_run,
                stage_id: "approval".into(),
                comment: Some("ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let rejected = handler
        .handle(
            Command::RejectStage(RejectStageCmd {
                run_id: reject_run,
                stage_id: "rejection".into(),
                comment: Some("needs changes".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    for j in [&approved.journal_id, &rejected.journal_id] {
        assert_journal_completed(&pool, j, "approval command must close journal").await;
    }
    assert_eq!(approvals::find_by_id(&pool, approve_id).await.unwrap().unwrap().decision, ApprovalDecision::Granted);
    assert_eq!(stages::find_by_id(&pool, approve_stage).await.unwrap().unwrap().status, StageStatus::Running);
    assert_eq!(approvals::find_by_id(&pool, reject_id).await.unwrap().unwrap().decision, ApprovalDecision::Rejected);
    assert_eq!(stages::find_by_id(&pool, reject_stage).await.unwrap().unwrap().status, StageStatus::Blocked);
    let items = work_items::list_by_run(&pool, approve_run).await.unwrap();
    assert!(items.iter().any(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending));
    assert_scheduler_health_present(&pool, "approval commands must refresh scheduler health").await;
}

#[tokio::test]
async fn start_run_closes_journal_with_run_wake_and_scheduler_refresh() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    ideas::insert(
        &pool,
        &Idea {
            project_key: Some("p061".into()),
            status: IdeaStatus::Draft,
            ..make_idea(idea_id, "P061 start", "write coordination", Utc::now())
        },
    )
    .await
    .unwrap();
    let repo = tempfile::tempdir().unwrap();
    for args in [
        &["init", "--initial-branch", "main"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test User"][..],
    ] {
        ProcessCommand::new("git").args(args).current_dir(repo.path()).output().unwrap();
    }
    std::fs::write(repo.path().join("README.md"), "initial\n").unwrap();
    for args in [&["add", "README.md"][..], &["commit", "-m", "initial"][..]] {
        ProcessCommand::new("git").args(args).current_dir(repo.path()).output().unwrap();
    }
    let worktrees = tempfile::tempdir().unwrap();
    let delivery = json!({
        "repo_identifier": "repo-p061",
        "repo_root": repo.path().display().to_string(),
        "base_branch": "main",
        "worktree_base_path": worktrees.path().display().to_string(),
        "target_branch": "cw/p061",
        "release_target_id": "http://127.0.0.1:8123/upload",
        "release_mode": "sandbox"
    })
    .to_string();
    let commanded = cmd_handler(&pool, 16)
        .handle(
            Command::StartRun(StartRunCmd {
                idea_id,
                workflow_id: "wf-p061".into(),
                workflow_title: "P061 Workflow".into(),
                workspace_root: "/tmp/p061-workspace".into(),
                artifact_root: "/tmp/p061-artifacts".into(),
                delivery_configuration_json: Some(delivery),
                workflow_yaml_path: repo_file("workflows/workflow.yaml"),
                agent_catalog_yaml_path: repo_file("agents/agents.yaml"),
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
            panic!("unexpected delivery preflight refusal: {:?}", blocked.delivery_preflight.checks)
        }
        _ => panic!("expected RunStarted"),
    };
    assert_journal_completed(&pool, &commanded.journal_id, "StartRun journal entry should close").await;
    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!((run.status, run.project_key.as_deref()), (RunStatus::Pending, Some("p061")));
    assert_eq!(ideas::find_by_id(&pool, idea_id).await.unwrap().unwrap().status, IdeaStatus::Active);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(items.iter().any(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending));
    assert_scheduler_health_present(&pool, "StartRun must refresh scheduler health").await;
}

#[tokio::test]
async fn invoke_agent_claim_skips_provider_at_capacity_and_claims_next_eligible_provider() {
    let pool = test_pool().await;
    let (_, run_id, running_gemini) =
        seed_run_with_stage(&pool, "P061", "backpressure", Utc::now(), "running_gemini", StageStatus::Running).await;
    let pending_gemini = seed_stage(&pool, run_id, "pending_gemini", StageStatus::Running).await;
    let pending_codex = seed_stage(&pool, run_id, "pending_codex", StageStatus::Running).await;
    agent_executions::insert(&pool, &make_running_execution(running_gemini, "gemini_acp")).await.unwrap();
    work_items::enqueue(&pool, &make_invoke("gemini-pending", run_id, pending_gemini, "pending_gemini", "gemini_cli_acp", -2, WorkItemStatus::Pending, false)).await.unwrap();
    work_items::enqueue(&pool, &make_invoke("codex-pending", run_id, pending_codex, "pending_codex", "codex", -1, WorkItemStatus::Pending, false)).await.unwrap();

    let cap = StartCapacityConfig {
        max_active_total: 6,
        max_active_per_run: 10,
        max_active_xcode_mcp: 4,
        provider_caps: HashMap::from([("gemini".into(), 1), ("codex".into(), 3)]),
    };
    let claimed = claim_next_invoke_agent_with_start_with_capacity(&pool, &cap).await.unwrap().unwrap();
    assert_eq!(claimed.work_item_id, "codex-pending");
    let pending = work_items::list_by_status(&pool, WorkItemStatus::Pending).await.unwrap();
    assert!(pending.iter().any(|i| i.id == "gemini-pending"));
    assert!(!pending.iter().any(|i| i.id == "codex-pending"));
    let codex_execs = agent_executions::find_by_stage(&pool, pending_codex).await.unwrap();
    assert_eq!(codex_execs.len(), 1);
    assert_eq!((codex_execs[0].provider.as_str(), codex_execs[0].status.clone()), ("codex", AgentStatus::Running));
    let summaries = scheduler::list_queue_summaries(&pool).await.unwrap();
    assert!(summaries.iter().any(|s| {
        s.provider_family.as_deref() == Some("gemini")
            && s.top_reason == "provider_capacity"
            && s.global_queue_depth == 1
    }));
}

#[tokio::test]
async fn invoke_agent_capacity_precheck_reports_when_all_pending_work_is_blocked() {
    let pool = test_pool().await;
    let (_, run_id, running_gemini) =
        seed_run_with_stage(&pool, "P061", "capacity precheck", Utc::now(), "running_gemini", StageStatus::Running).await;
    let pending_gemini = seed_stage(&pool, run_id, "pending_gemini", StageStatus::Running).await;
    let pending_codex = seed_stage(&pool, run_id, "pending_codex", StageStatus::Running).await;
    agent_executions::insert(&pool, &make_running_execution(running_gemini, "gemini")).await.unwrap();
    let cap = StartCapacityConfig {
        max_active_total: 6,
        max_active_per_run: 10,
        max_active_xcode_mcp: 4,
        provider_caps: HashMap::from([("gemini".into(), 1), ("codex".into(), 3)]),
    };
    work_items::enqueue(&pool, &make_invoke("gemini-pending", run_id, pending_gemini, "pending_gemini", "gemini", -2, WorkItemStatus::Pending, false)).await.unwrap();
    assert!(!has_capacity_eligible_pending_invoke_agent_for_start(&pool, &cap).await.unwrap());
    work_items::enqueue(&pool, &make_invoke("codex-pending", run_id, pending_codex, "pending_codex", "codex", -1, WorkItemStatus::Pending, false)).await.unwrap();
    assert!(has_capacity_eligible_pending_invoke_agent_for_start(&pool, &cap).await.unwrap());
}

#[tokio::test]
async fn invoke_agent_claim_prefers_least_recently_served_run_within_candidate_window() {
    let pool = test_pool().await;
    let now = Utc::now();
    let idea_id = seed_idea(&pool, "P061 fairness", "least recently served run wins", now).await;
    let recent_run = seed_run(&pool, idea_id).await;
    let unserved_run = seed_run(&pool, idea_id).await;
    let recent_stage = seed_stage(&pool, recent_run, "recent_run_stage", StageStatus::Running).await;
    let unserved_stage = seed_stage(&pool, unserved_run, "unserved_run_stage", StageStatus::Running).await;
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
    work_items::enqueue(&pool, &make_invoke("recent-run-older-work", recent_run, recent_stage, "recent_run_stage", "codex", -5, WorkItemStatus::Pending, false)).await.unwrap();
    work_items::enqueue(&pool, &make_invoke("unserved-run-newer-work", unserved_run, unserved_stage, "unserved_run_stage", "codex", -1, WorkItemStatus::Pending, false)).await.unwrap();

    let cap = StartCapacityConfig {
        max_active_total: usize::MAX,
        max_active_per_run: usize::MAX,
        max_active_xcode_mcp: usize::MAX,
        provider_caps: HashMap::new(),
    };
    let claimed = claim_next_invoke_agent_with_start_with_capacity(&pool, &cap).await.unwrap().unwrap();
    assert_eq!(claimed.work_item_id, "unserved-run-newer-work");
    let state = scheduler::get_service_state(&pool, "run", &unserved_run.to_string()).await.unwrap().unwrap();
    assert_eq!(state.last_claimed_work_item_id.as_deref(), Some("unserved-run-newer-work"));
}

#[tokio::test]
async fn work_queue_refresh_publishes_scheduler_backpressure_domain_event_on_transition() {
    let pool = test_pool().await;
    let events = event_bus::new_bus(16);
    let mut rx = events.subscribe();
    let work_queue = WorkQueue::with_events(pool.clone(), events);
    let run_id = RunId::new();
    let item = make_invoke("old-codex-pending", run_id, StageExecutionId::new(), "implementation", "codex", -360, WorkItemStatus::Pending, false);
    work_items::enqueue(&pool, &item).await.unwrap();
    let cap = DomainInvokeAgentCapacityConfig::default();
    work_queue.refresh_scheduler_projection_with_capacity(&cap).await.unwrap();
    assert!(rx.try_recv().is_err(), "first snapshot only arms pending_active");
    work_queue.refresh_scheduler_projection_with_capacity(&cap).await.unwrap();
    let domain::events::DomainEvent::SchedulerBackpressureChanged {
        run_id: ev_run,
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
    assert_eq!(ev_run, Some(run_id.to_string()));
    assert_eq!(provider_family, Some("codex".into()));
    assert_eq!((top_reason.as_str(), queued_count, global_queue_depth, state.as_str()), ("queued", 1, 1, "active"));
}

#[tokio::test]
async fn host_interruption_records_epoch_cancels_execution_and_requeues_invoke_work() {
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 host interruption", "host retry", now, "implementation", StageStatus::Running).await;
    let exec_id = seed_exec_and_work(
        &pool, run_id, stage_exec, "implementation", "codex_cli", "codex-running",
        -40, WorkItemStatus::Running, Some(now - Duration::seconds(45)), Some("generation-cleanup-1"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup::default());
    let summary = host_service(&pool, cleanup.clone()).record_and_requeue(base_host_interruption(now)).await.unwrap();
    assert_eq!(
        (summary.affected_executions, summary.cancelled_executions, summary.retries_enqueued, summary.retries_missing_work_item),
        (1, 1, 1, 0)
    );
    assert_eq!((summary.runtime_cleanup_attempted, summary.runtime_cleanup_succeeded, summary.runtime_cleanup_failed), (1, 1, 0));
    assert_eq!(cleanup.closed_generations.lock().unwrap().as_slice(), ["generation-cleanup-1"]);
    assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Cancelled);

    let pending = work_items::list_by_status(&pool, WorkItemStatus::Pending).await.unwrap();
    let retry_payload: Value = serde_json::from_str(&pending.iter().find(|i| i.id == "codex-running").unwrap().payload_json).unwrap();
    assert_eq!(retry_payload["host_interruption_retry"]["stage_execution_id"], stage_exec.to_string());
    assert!(retry_payload.get("p058_claimed").is_none());

    let readback = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string()).await.unwrap();
    assert_eq!((readback.len(), readback[0].epoch.id.as_str(), readback[0].affected_executions.len()), (1, summary.epoch_id.as_str(), 1));
    let a = &readback[0].affected_executions[0];
    assert_eq!(a.action, "recovering_from_system_sleep");
    assert_eq!(a.previous_status, "running");
    assert_eq!(a.settlement_status, "retry_enqueued");
    assert_eq!(a.cleanup_status, "succeeded");
    assert_eq!(a.quota_budget_effect, "not_consumed");
    assert!(a.retry_enqueued_at.is_some());
    assert_eq!(a.provider_family.as_deref(), Some("codex"));
    let health = scheduler::latest_health_snapshot(&pool).await.unwrap().unwrap();
    assert_eq!(health.last_host_interruption_epoch_id.as_deref(), Some(summary.epoch_id.as_str()));
}

#[tokio::test]
async fn host_interruption_late_output_from_superseded_attempt_cannot_promote_over_retry_generation() {
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 host late output", "late output settlement", now, "implementation", StageStatus::Running).await;
    let work_id = "codex-running-late-output";
    let old_exec = seed_exec_and_work(
        &pool, run_id, stage_exec, "implementation", "codex_cli", work_id,
        -40, WorkItemStatus::Running, Some(now - Duration::seconds(45)), Some("generation-old"),
    )
    .await;
    let old_key = claim_key(run_id, stage_exec, old_exec, work_id);
    insert_active_source_claim(&pool, &old_key, "generation-old", now).await;

    let service = HostInterruptionService::new(pool.clone(), WorkQueue::new(pool.clone()));
    assert_eq!(service.record_and_requeue(base_host_interruption(now)).await.unwrap().retries_enqueued, 1);
    let old_claim = artifact_contracts::load_source_generation_claim(&pool, &old_key).await.unwrap().unwrap();
    assert_eq!(old_claim.claim_state, ArtifactSourceClaimState::SupersededPendingRetry);
    assert_eq!(old_claim.superseding_work_item_id.as_deref(), Some(work_id));

    let mut new_execution = make_running_execution(stage_exec, "codex_cli");
    new_execution.session_generation_id = Some("generation-new".into());
    let new_exec = new_execution.id;
    agent_executions::insert(&pool, &new_execution).await.unwrap();
    let new_key = claim_key(run_id, stage_exec, new_exec, work_id);
    insert_active_source_claim(&pool, &new_key, "generation-new", now).await;

    let input = |exec: AgentExecutionId, gen_id: &str, session_gen: &str| ActiveArtifactGenerationInput {
        run_id,
        artifact_id: ArtifactId::new(),
        contract_id: "prepush_review_v1".into(),
        canonical_path: "review/prepush.json".into(),
        raw_path: "review/prepush.json".into(),
        raw_status: "PASS".into(),
        generation_id: gen_id.into(),
        source_agent_execution_id: Some(exec.to_string()),
        source_stage_execution_id: Some(stage_exec.to_string()),
        source_session_generation_id: Some(session_gen.into()),
        source_work_item_id: Some(work_id.into()),
        supersedes_generation_id: None,
        output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
        partial: false,
        warnings: vec![],
    };
    let d1 = artifact_contracts::import_generation_with_claim_cas(&pool, &new_key, "generation-new", input(new_exec, "new-retry-generation", "generation-new")).await.unwrap();
    assert_eq!(d1, SourceGenerationImportDecision::Activated);
    let d2 = artifact_contracts::import_generation_with_claim_cas(&pool, &old_key, "generation-old", input(old_exec, "late-old-generation", "generation-old")).await.unwrap();
    assert_eq!(d2, SourceGenerationImportDecision::IgnoredLateOutputs);

    let active_gen: String = sqlx::query_scalar(
        "SELECT generation_id FROM active_artifact_contracts WHERE run_id = $1 AND contract_id = $2",
    )
    .bind(run_id.to_string())
    .bind("prepush_review_v1")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active_gen, "new-retry-generation");
    let late_row: (i64, i64, String) = sqlx::query_as(
        "SELECT valid, source_generation_verified, output_settlement FROM artifact_contract_generations WHERE generation_id = $1",
    )
    .bind("late-old-generation")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(late_row, (0, 0, AgentOutputSettlement::IgnoredLateOutputs.to_string()));
}

#[tokio::test]
async fn host_interruption_requires_runtime_cleanup_before_retry_enqueue() {
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 host cleanup", "cleanup before retry", now, "implementation", StageStatus::Running).await;
    let exec_id = seed_exec_and_work(
        &pool, run_id, stage_exec, "implementation", "codex_cli", "codex-running-cleanup-fails",
        -40, WorkItemStatus::Running, Some(now - Duration::seconds(45)), Some("generation-cleanup-fails"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup {
        fail_generation: Some("generation-cleanup-fails".into()),
        ..Default::default()
    });
    let summary = host_service(&pool, cleanup.clone()).record_and_requeue(base_host_interruption(now)).await.unwrap();
    assert_eq!((summary.runtime_cleanup_attempted, summary.runtime_cleanup_succeeded, summary.runtime_cleanup_failed), (1, 0, 1));
    assert_eq!((summary.cancelled_executions, summary.retries_enqueued, summary.retries_deferred_cleanup_failed), (1, 0, 1));
    assert_eq!(cleanup.closed_generations.lock().unwrap().as_slice(), ["generation-cleanup-fails"]);
    assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Cancelled);
    let pending = work_items::list_by_status(&pool, WorkItemStatus::Pending).await.unwrap();
    assert!(!pending.iter().any(|i| i.id == "codex-running-cleanup-fails"));
    let epochs = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string()).await.unwrap();
    let a = &epochs[0].affected_executions[0];
    assert_eq!(a.previous_status, "running");
    assert_eq!(a.cleanup_status, "failed");
    assert_eq!(a.settlement_status, "retry_deferred_cleanup_failed");
    assert_eq!(a.quota_budget_effect, "not_consumed");
    assert_eq!(a.retry_enqueued_at, None);
}

#[tokio::test]
async fn host_interruption_retry_does_not_consume_provider_quota_budget() {
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 host quota exemption", "quota exempt", now, "implementation", StageStatus::Running).await;
    let exec_id = seed_exec_and_work(
        &pool, run_id, stage_exec, "implementation", "codex_cli", "codex-running-quota-exempt",
        -40, WorkItemStatus::Running, Some(now - Duration::seconds(45)), None,
    )
    .await;
    let service = HostInterruptionService::new(pool.clone(), WorkQueue::new(pool.clone()));
    let summary = service.record_and_requeue(base_host_interruption(now)).await.unwrap();
    assert_eq!((summary.affected_executions, summary.retries_enqueued), (1, 1));
    let quota_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_retry_budget_ledger WHERE run_id = $1 AND stage_execution_id = $2",
    )
    .bind(run_id.to_string())
    .bind(stage_exec.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(quota_rows, 0);
    assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Cancelled);
}

#[tokio::test]
async fn p061_unpinned_scheduler_and_contention_matrix() {
    // Custom capacity scheduler projection refresh on ApproveStage.
    let pool = test_pool().await;
    let idea_id = seed_idea(&pool, "P061 custom cap", "projection", Utc::now()).await;
    let (approval_run, _, _) = insert_pending_approval(&pool, idea_id, "approval_with_custom_capacity").await;
    let running_run = seed_run(&pool, idea_id).await;
    let running_stage = seed_stage(&pool, running_run, "running_codex", StageStatus::Running).await;
    agent_executions::insert(&pool, &make_running_execution(running_stage, "codex")).await.unwrap();
    let queued_run = seed_run(&pool, idea_id).await;
    let queued_stage = seed_stage(&pool, queued_run, "queued_codex", StageStatus::Running).await;
    work_items::enqueue(&pool, &make_invoke("queued-codex-custom-capacity", queued_run, queued_stage, "queued_codex", "codex", -300, WorkItemStatus::Pending, false)).await.unwrap();
    let capacity = DomainInvokeAgentCapacityConfig {
        global_active_agent_executions: 20,
        per_run_active_agent_executions: 10,
        xcode_mcp_active_invocations: 4,
        provider_caps: BTreeMap::from([(ProviderFamily::Codex, 1)]),
    };
    CommandHandler::new_with_capacity(pool.clone(), event_bus::new_bus(16), WorkQueue::new(pool.clone()), capacity)
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id: approval_run,
                stage_id: "approval_with_custom_capacity".into(),
                comment: Some("custom capacity projection proof".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let summaries = scheduler::list_queue_summaries(&pool).await.unwrap();
    assert!(summaries.iter().any(|s| s.provider_family.as_deref() == Some("codex") && s.top_reason == "provider_capacity" && s.queued_count == 1));

    // Xcode MCP capacity backpressure is reported as its own reason.
    let pool = test_pool().await;
    let (_, run_id, running_xcode) =
        seed_run_with_stage(&pool, "P061", "xcode capacity", Utc::now(), "running_xcode", StageStatus::Running).await;
    let pending_xcode = seed_stage(&pool, run_id, "pending_xcode", StageStatus::Running).await;
    enqueue_running_invoke(&pool, &make_invoke("running-xcode", run_id, running_xcode, "running_xcode", "claude", -2, WorkItemStatus::Pending, true)).await;
    work_items::enqueue(&pool, &make_invoke("pending-xcode", run_id, pending_xcode, "pending_xcode", "claude", -1, WorkItemStatus::Pending, true)).await.unwrap();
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
    assert!(summaries.iter().any(|s| {
        s.run_id.as_deref() == Some(&run_id.to_string())
            && s.provider_family.as_deref() == Some("claude")
            && s.top_reason == "xcode_mcp_capacity"
    }));

    // Transient persistence contention requeues without failure settlement.
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 transient DB contention", "SQLITE_BUSY", now, "implementation_reviewed", StageStatus::Running).await;
    let item = make_invoke("p061-transient-persistence-contention", run_id, stage_exec, "implementation_reviewed", "codex", -1, WorkItemStatus::Pending, false);
    enqueue_running_invoke(&pool, &item).await;
    let requeued = work_items::requeue_running_after_transient_persistence_contention(
        &pool, &item.id, now, "error returned from database: (code: 5) database is locked",
    )
    .await
    .unwrap();
    assert!(requeued);
    let stored = work_items::find_by_id(&pool, &item.id).await.unwrap().unwrap();
    assert_eq!((stored.status, stored.attempt_count), (WorkItemStatus::Pending, 1));
    assert!(stored.scheduled_at > now);
    assert_eq!(
        stored.last_error.as_deref(),
        Some("transient_persistence_contention: error returned from database: (code: 5) database is locked")
    );
    let failed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE status = 'failed'").fetch_one(&pool).await.unwrap();
    assert_eq!(failed, 0);
}

#[tokio::test]
async fn p061_unpinned_startup_repair_matrix() {
    // Startup recovery readback counts requeued invoke backpressure.
    let pool = test_pool().await;
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 startup readback", "readback", Utc::now(), "implementation", StageStatus::Running).await;
    enqueue_claimed_running_invoke(&pool, "startup-requeued-invoke", run_id, stage_exec, "implementation", "codex_cli", -600, AgentExecutionId::new(), false, None).await;
    let summary = make_recovery(&pool).run_startup_repair_and_drain().await.unwrap();
    assert_eq!((summary.runs_inspected, summary.runs_repaired, summary.recovered_item_count, summary.affected_run_count), (1, 1, 1, 1));
    assert_eq!(summary.queued_under_startup_recovery_backpressure_count, 1);
    assert!(summary.oldest_recovered_queued_age_ms.unwrap_or_default() >= 590_000);
    assert!(summary.next_retry_or_backoff_time.is_some());
    let summaries = scheduler::list_queue_summaries_by_run(&pool, &run_id.to_string()).await.unwrap();
    assert!(summaries.iter().any(|s| s.top_reason == "startup_recovery_backpressure" && s.queued_count == 1));
    let readback = startup_repairs::latest_startup_recovery_readback(&pool).await.unwrap().unwrap();
    assert_eq!((readback.recovered_item_count, readback.affected_run_count, readback.queued_under_startup_recovery_backpressure_count), (1, 1, 1));
    assert!(readback.next_retry_or_backoff_time.is_some());

    // Abandoned running invoke_agent is requeued.
    let pool = test_pool().await;
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 abandoned invoke", "restart", Utc::now(), "implementation", StageStatus::Running).await;
    let exec = make_running_execution(stage_exec, "gemini");
    let exec_id = exec.id;
    agent_executions::insert(&pool, &exec).await.unwrap();
    enqueue_claimed_running_invoke(&pool, "abandoned-running-invoke", run_id, stage_exec, "implementation", "gemini", -60, exec_id, false, None).await;
    assert_eq!(make_recovery(&pool).run_startup_repair_and_drain().await.unwrap().work_items_requeued, 1);
    let recovered = work_items::list_by_run(&pool, run_id).await.unwrap().into_iter().find(|i| i.id == "abandoned-running-invoke").unwrap();
    assert_eq!(recovered.status, WorkItemStatus::Pending);
    assert!(recovered.payload_json.contains("startup_repair_abandoned_invoke_agent"));

    // Startup grace matrix across ACP/pre-session and non-Xcode/Xcode cases.
    for (work_id, has_session, xcode, expected_requeued, expected_reason) in [
        ("stale-acp-startup", true, false, 1, Some("startup_repair_stale_acp_startup")),
        ("xcode-acp-startup", true, true, 0, None),
        ("xcode-pre-session", false, true, 0, None),
        ("non-xcode-pre-session", false, false, 1, Some("startup_repair_stale_acp_pre_session_startup")),
    ] {
        let pool = test_pool().await;
        let now = Utc::now();
        let started_at = now - Duration::minutes(10);
        let (_, run_id, stage_exec) =
            seed_run_with_stage(&pool, work_id, "restart recovery", now, "implementation", StageStatus::Running).await;
        let mut exec = make_running_execution(stage_exec, "claude");
        exec.started_at = started_at;
        let (lineage_id, gen_id) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        if has_session {
            let owner = format!("{work_id}-owner");
            seed_session_pair(&pool, run_id, &lineage_id, &gen_id, &owner, "claude_agent", None, 0, started_at).await;
            exec.session_lineage_id = Some(lineage_id.clone());
            exec.session_generation_id = Some(gen_id.clone());
            exec.invocation_owner_key = Some(owner);
        }
        let exec_id = exec.id;
        agent_executions::insert(&pool, &exec).await.unwrap();
        enqueue_claimed_running_invoke(&pool, work_id, run_id, stage_exec, "implementation", "claude", -600, exec_id, xcode, Some(started_at)).await;
        let requeued = make_recovery(&pool).repair_stale_invoke_agent_startups(now, Duration::minutes(3)).await.unwrap();
        assert_eq!(requeued, expected_requeued, "{work_id}");
        let item = work_items::find_by_id(&pool, work_id).await.unwrap().unwrap();
        assert_eq!(item.status, if expected_requeued == 1 { WorkItemStatus::Pending } else { WorkItemStatus::Running }, "{work_id}");
        if let Some(reason) = expected_reason {
            assert!(item.payload_json.contains(reason), "{work_id}: {}", item.payload_json);
        }
        if has_session {
            let exec_after = agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap();
            let gen_after = sessions::find_generation_by_id(&pool, &gen_id).await.unwrap().unwrap();
            if expected_requeued == 1 {
                assert_eq!(exec_after.status, AgentStatus::Cancelled);
                assert_eq!(gen_after.status, SessionGenerationStatus::Invalidated);
                assert_eq!(gen_after.end_reason.as_deref(), Some("stale_acp_startup_without_provider_session"));
                let events: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM session_events WHERE generation_id = $1 AND event_type = $2",
                )
                .bind(&gen_id)
                .bind("invalidated")
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(events, 1);
            } else {
                assert_eq!(exec_after.status, AgentStatus::Running);
                assert_eq!(gen_after.status, SessionGenerationStatus::Active);
            }
        } else if expected_requeued == 0 {
            assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Running);
        }
    }
}

#[tokio::test]
async fn p061_unpinned_host_interruption_cases() {
    // Network migration records epoch without cancelling active prompt.
    let pool = test_pool().await;
    let now = Utc::now();
    let (_, run_id, stage_exec) =
        seed_run_with_stage(&pool, "P061 network migration", "non-disruptive", now, "implementation", StageStatus::Running).await;
    let exec_id = seed_exec_and_work(
        &pool, run_id, stage_exec, "implementation", "claude", "claude-running-network-migration",
        -40, WorkItemStatus::Running, Some(now - Duration::seconds(45)), Some("generation-network-migration"),
    )
    .await;
    let cleanup = Arc::new(RecordingRuntimeCleanup::default());
    let summary = host_service(&pool, cleanup.clone())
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
    assert_eq!((summary.affected_executions, summary.cancelled_executions, summary.retries_enqueued, summary.runtime_cleanup_attempted), (0, 0, 0, 0));
    assert!(cleanup.closed_generations.lock().unwrap().is_empty());
    assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.unwrap().unwrap().status, AgentStatus::Running);
    assert!(work_items::list_by_status(&pool, WorkItemStatus::Running).await.unwrap().iter().any(|i| i.id == "claude-running-network-migration"));
    let affected: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM host_interruption_affected_executions WHERE epoch_id = $1")
        .bind(&summary.epoch_id).fetch_one(&pool).await.unwrap();
    let kind: String = sqlx::query_scalar("SELECT kind FROM host_interruption_epochs WHERE id = $1")
        .bind(&summary.epoch_id).fetch_one(&pool).await.unwrap();
    assert_eq!((affected, kind.as_str()), (0, "network_migration"));

    // Host interruption fanout with and without sibling cleanup failure.
    for fail_second_cleanup in [false, true] {
        let pool = test_pool().await;
        let now = Utc::now();
        let (_, run_id, stage_exec) =
            seed_run_with_stage(&pool, "same-stage host recovery", "fanout", now, "parallel", StageStatus::Running).await;
        let mut claim_keys = Vec::new();
        for i in 0..2 {
            let (gen_id, lineage_id) = (format!("host-fanout-generation-{i}"), format!("host-fanout-lineage-{i}"));
            let (agent_id, prov_id, owner) = (format!("agent-{i}"), format!("provider-{i}"), format!("owner-{i}"));
            seed_session_pair(&pool, run_id, &lineage_id, &gen_id, &owner, &agent_id, Some(&prov_id), 1, now).await;
            let mut exec = make_running_execution(stage_exec, "claude");
            exec.agent_id = agent_id;
            exec.started_at = now - Duration::seconds(30);
            exec.session_lineage_id = Some(lineage_id);
            exec.session_generation_id = Some(gen_id.clone());
            agent_executions::insert(&pool, &exec).await.unwrap();
            let mut item = make_invoke(&format!("host-fanout-{i}"), run_id, stage_exec, "parallel", "claude", -30, WorkItemStatus::Running, false);
            item.attempt_count = 1;
            let key = claim_key(run_id, stage_exec, exec.id, &item.id);
            let mut payload: Value = serde_json::from_str(&item.payload_json).unwrap();
            payload["agent_id"] = json!(exec.agent_id);
            payload["p058_claimed"] = json!({ "agent_execution_id": exec.id, "artifact_claim_key": key });
            item.payload_json = payload.to_string();
            enqueue_running_invoke(&pool, &item).await;
            insert_active_source_claim(&pool, &key, &gen_id, now).await;
            claim_keys.push(key);
        }
        let cleanup = Arc::new(RecordingRuntimeCleanup {
            fail_generation: fail_second_cleanup.then(|| "host-fanout-generation-1".to_string()),
            ..Default::default()
        });
        let summary = host_service(&pool, cleanup)
            .record_and_requeue(HostInterruptionEvent {
                started_at: now - Duration::seconds(40),
                wall_clock_gap_ms: Some(40_000),
                details_json: None,
                ..base_host_interruption(now)
            })
            .await
            .unwrap();
        assert_eq!((summary.affected_executions, summary.retries_enqueued, summary.retries_missing_work_item), (2, if fail_second_cleanup { 1 } else { 2 }, 0));
        let readback = scheduler::list_host_interruption_epochs_by_run(&pool, &run_id.to_string()).await.unwrap();
        for (i, key) in claim_keys.iter().enumerate() {
            let failed = fail_second_cleanup && i == 1;
            let item = work_items::find_by_id(&pool, &key.source_work_item_id).await.unwrap().unwrap();
            assert_eq!(item.status, if failed { WorkItemStatus::Running } else { WorkItemStatus::Pending });
            let claim = artifact_contracts::load_source_generation_claim(&pool, key).await.unwrap().unwrap();
            assert_eq!(claim.claim_state, if failed { ArtifactSourceClaimState::Active } else { ArtifactSourceClaimState::SupersededPendingRetry });
            assert_eq!(claim.superseding_work_item_id.as_deref(), (!failed).then_some(key.source_work_item_id.as_str()));
            let generation = sessions::find_generation_by_id(&pool, &format!("host-fanout-generation-{i}")).await.unwrap().unwrap();
            assert_eq!(generation.status, if failed { SessionGenerationStatus::Active } else { SessionGenerationStatus::Invalidated });
            let affected = readback[0].affected_executions.iter().find(|r| r.agent_execution_id == key.agent_execution_id.to_string()).unwrap();
            assert_eq!(affected.quota_budget_effect, "not_consumed");
            assert_eq!(affected.retry_enqueued_at, (!failed).then_some(item.scheduled_at));
            let mut tx = pool.begin().await.unwrap();
            assert_eq!(work_items::host_interruption_retry_supersedes_claim_tx(&mut tx, &item.id, key).await.unwrap(), !failed);
            tx.rollback().await.unwrap();
        }
    }
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
