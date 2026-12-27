// boundary-no-op: P058 and P061 submit the same retry commands through their shared claim fixture.
use chrono::{Duration, Utc};
use db::repos::{
    agent_execution_runtime_facts, agent_executions, agent_retry_budget_ledger, artifact_contracts,
    escalation as escalation_repo, ideas, runs, sessions, stages, work_items,
};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::agent::{AgentExecution, AgentOutputSettlement, AgentStatus, ArtifactSourceClaimState};
use domain::artifact_contracts::{
    ActiveArtifactGenerationInput, ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey,
    SourceGenerationImportDecision,
};
use domain::commands::CallerContext;
use domain::idea::Idea;
use domain::ids::{AgentExecutionId, ArtifactId, IdeaId, RunId, StageExecutionId};
use domain::mediation::OwnerKind;
use domain::run::RunStatus;
use domain::stage::{StageExecution, StageStatus};
use engine::event_bus;
use engine::executor::BackgroundExecutor;
use engine::orchestrator::Orchestrator;
use engine::work_queue::WorkQueue;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

#[path = "fixtures/invoke_claim.rs"]
mod invoke_claim;
use invoke_claim::{
    command_handler, make_run, recovery_service, retry_command, test_agent_catalog_yaml_path,
};

async fn setup_memory_pool() -> sqlx::PgPool {
    setup_pool("").await
}

async fn setup_pool(path: &str) -> sqlx::PgPool {
    let pool = crate::pg_fixture::open(path).await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

async fn setup_file_pool(name: &str) -> (tempfile::TempDir, sqlx::PgPool) {
    let tempdir = tempfile::tempdir().unwrap();
    let pool = setup_pool(&format!("{}", tempdir.path().join(name).to_string_lossy())).await;
    (tempdir, pool)
}

fn test_workflow_yaml_path() -> String {
    format!("{}/../../../examples/workflows/full-mvp-live.yaml", env!("CARGO_MANIFEST_DIR"))
}

fn claim_key(
    run_id: RunId,
    stage_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    source_work_item_id: &str,
) -> ArtifactSourceGenerationClaimKey {
    ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_id.to_string(),
        stage_execution_id: Some(stage_id),
        agent_execution_id,
        source_work_item_id: source_work_item_id.into(),
    }
}

async fn cmd_ok(pool: &sqlx::PgPool, cmd: domain::commands::Command) -> engine::command_handler::Commanded {
    command_handler(pool).handle(cmd, CallerContext::test_fixture()).await.unwrap()
}

async fn cmd_err(pool: &sqlx::PgPool, cmd: domain::commands::Command) -> String {
    command_handler(pool).handle(cmd, CallerContext::test_fixture()).await.err().unwrap().to_string()
}

async fn execs_by_stage(pool: &sqlx::PgPool, stage_id: StageExecutionId) -> Vec<AgentExecution> {
    agent_executions::find_by_stage(pool, stage_id).await.unwrap()
}

async fn exec_by_id(pool: &sqlx::PgPool, id: AgentExecutionId) -> AgentExecution {
    agent_executions::find_by_id(pool, id).await.unwrap().unwrap()
}

async fn load_claim(pool: &sqlx::PgPool, key: &ArtifactSourceGenerationClaimKey) -> ArtifactSourceGenerationClaim {
    artifact_contracts::load_source_generation_claim(pool, key).await.unwrap().unwrap()
}

async fn items_by_status(pool: &sqlx::PgPool, status: WorkItemStatus) -> Vec<WorkItem> {
    work_items::list_by_status(pool, status).await.unwrap()
}

async fn stage_status(pool: &sqlx::PgPool, stage_id: StageExecutionId) -> StageStatus {
    stages::find_by_id(pool, stage_id).await.unwrap().unwrap().status
}

async fn run_status(pool: &sqlx::PgPool, run_id: RunId) -> RunStatus {
    runs::find_by_id(pool, run_id).await.unwrap().unwrap().status
}

async fn claim(pool: &sqlx::PgPool) -> Option<engine::executor::ClaimedInvokeAgentStart> {
    engine::executor::claim_next_invoke_agent_with_start(pool).await.unwrap()
}

fn make_executor(pool: &sqlx::PgPool) -> BackgroundExecutor {
    let (queue, events) = (WorkQueue::new(pool.clone()), event_bus::new_bus(16));
    let orchestrator = Arc::new(Orchestrator::new(pool.clone(), events.clone(), queue.clone()));
    BackgroundExecutor::new(pool.clone(), queue, orchestrator, Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])), events)
}

async fn insert_active_idea(pool: &sqlx::PgPool, id: IdeaId, title: &str, body: &str) {
    ideas::insert(pool, &Idea { id, title: title.into(), body: body.into(), ..crate::test_records::test_idea() }).await.unwrap();
}

async fn insert_stage(pool: &sqlx::PgPool, run_id: RunId, id: StageExecutionId, stage_id: &str, label: &str) {
    stages::insert(pool, &StageExecution { id, stage_id: stage_id.into(), label: label.into(), ..crate::test_records::test_stage(run_id) }).await.unwrap();
}

async fn seed_claim_stage(pool: &sqlx::PgPool, title: &str, body: &str, stage_id: &str, label: &str) -> (RunId, StageExecutionId) {
    let (idea_id, run_id, stage_exec_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new());
    insert_active_idea(pool, idea_id, title, body).await;
    runs::insert(pool, &make_run(run_id, idea_id)).await.unwrap();
    insert_stage(pool, run_id, stage_exec_id, stage_id, label).await;
    (run_id, stage_exec_id)
}

async fn claim_stage(title: &str, body: &str, stage: &str, label: &str) -> (sqlx::PgPool, RunId, StageExecutionId) {
    let pool = setup_memory_pool().await;
    let (run, id) = seed_claim_stage(&pool, title, body, stage, label).await;
    (pool, run, id)
}

async fn impl_claim(title: &str, body: &str) -> (sqlx::PgPool, RunId, StageExecutionId) {
    claim_stage(title, body, "implementation", "Implementation").await
}

fn failed_stage(run_id: RunId, id: StageExecutionId, stage_id: &str, label: &str) -> StageExecution {
    StageExecution {
        id,
        stage_id: stage_id.into(),
        label: label.into(),
        status: StageStatus::Failed,
        started_at: Utc::now(),
        completed_at: Some(Utc::now()),
        ..crate::test_records::test_stage(run_id)
    }
}

async fn insert_active_claim(pool: &sqlx::PgPool, key: ArtifactSourceGenerationClaimKey, generation: &str) {
    let now = Utc::now();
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
    ).await.unwrap();
}

struct ClaimSession {
    agent: &'static str,
    lineage: &'static str,
    generation: &'static str,
    owner: &'static str,
}
const WRITER_SESSION: ClaimSession = ClaimSession { agent: "code_writer", lineage: "lineage-1", generation: "generation-1", owner: "owner-key" };
const RELEASE_SESSION: ClaimSession = ClaimSession { agent: "commit_and_push_to_github", lineage: "release-lineage-1", generation: "release-generation-1", owner: "release-owner-key" };

impl ClaimSession {
    async fn insert_failed_execution(&self, pool: &sqlx::PgPool, stage: StageExecutionId, id: AgentExecutionId) {
        agent_executions::insert(
            pool,
            &AgentExecution {
                id,
                agent_id: self.agent.into(),
                status: AgentStatus::Failed,
                started_at: Utc::now(),
                completed_at: Some(Utc::now()),
                owner_execution_lineage_id: Some(stage.to_string()),
                session_lineage_id: Some(self.lineage.into()),
                session_generation_id: Some(self.generation.into()),
                invocation_owner_key: Some(self.owner.into()),
                session_reuse_scope: Some("same_agent_family_within_run".into()),
                session_family_id: Some(self.agent.into()),
                session_reuse_disposition: Some("fresh".into()),
                ..crate::test_records::test_execution(Some(stage))
            },
        ).await.unwrap();
    }
}

async fn seed_failed_writer_retry(title: &str, body: &str) -> (sqlx::PgPool, RunId, StageExecutionId, AgentExecutionId) {
    let (pool, idea_id, run_id) = (setup_memory_pool().await, IdeaId::new(), RunId::new());
    let (old_stage_id, old_exec_id) = (StageExecutionId::new(), AgentExecutionId::new());
    insert_active_idea(&pool, idea_id, title, body).await;
    runs::insert(&pool, &make_run(run_id, idea_id)).await.unwrap();
    stages::insert(&pool, &failed_stage(run_id, old_stage_id, "implementation", "Implementation")).await.unwrap();
    WRITER_SESSION.insert_failed_execution(&pool, old_stage_id, old_exec_id).await;
    (pool, run_id, old_stage_id, old_exec_id)
}

const IMPL_RETRY_CATALOG: &str = r#"{"backend_profiles":{"impl_profile":{"provider":"claude"},"lead_profile":{"provider":"claude"}},"permission_profiles":{"lead_perm":{}},"contracts":{"lead_contract":{"format":"json"}},"agents":[{"id":"impl_agent","backend_profile":"impl_profile"},{"id":"lead_agent","system_role":"lead","backend_profile":"lead_profile","permission_profile":"lead_perm","lead_resolution_contract":"lead_contract"}],"escalation_policies":[{"policy_id":"impl_escalation","schema_version":"escalation_policy_v1","enabled_default":true,"applies_to":{"agent_id":"impl_agent"},"max_chain_attempts":3,"max_chain_wall_clock_seconds":1800,"triggers":["contract_output_failure"],"tiers":[{"tier_id":"retry_tier","kind":"same_backend_retry","max_attempts":2}]}]}"#;

async fn setup_snapshot_run(
    pool: &sqlx::PgPool,
    wf_id: &str,
    state_id: &str,
    owner: &str,
    label: &str,
    title: &str,
    body: &str,
    catalog_json: &str,
) -> (RunId, StageExecutionId) {
    let (idea_id, run_id, stage_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new());
    let workflow_json = format!(
        r#"{{"initial_state":"{state_id}","workflow":{{"id":"{wf_id}"}},"states":{{"{state_id}":{{"label":"{label}","owner":"{owner}","type":"end"}}}}}}"#
    );
    insert_active_idea(pool, idea_id, title, body).await;
    let mut run = make_run(run_id, idea_id);
    run.workflow_snapshot_hash = Some(format!("{:x}", Sha256::digest(workflow_json.as_bytes())));
    run.catalog_snapshot_hash = Some(format!("{:x}", Sha256::digest(catalog_json.as_bytes())));
    run.workflow_snapshot_json = Some(workflow_json);
    run.catalog_snapshot_json = Some(catalog_json.into());
    runs::insert(pool, &run).await.unwrap();
    (run_id, stage_id)
}

async fn enqueue_invoke(pool: &sqlx::PgPool, id: &str, run_id: RunId, stage_id: &str, now: chrono::DateTime<Utc>, payload: serde_json::Value) {
    work_items::enqueue(
        pool,
        &WorkItem {
            id: id.into(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: payload.to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some(stage_id.into()),
            created_at: now,
            scheduled_at: now - Duration::seconds(2),
            attempt_count: 0,
            last_error: None,
        },
    ).await.unwrap();
}

fn invoke_payload(
    stage_id: &str,
    stage_exec_id: StageExecutionId,
    agent_id: &str,
    provider: &str,
    model: &str,
    scope: Option<&str>,
    family: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "stage_id": stage_id, "stage_execution_id": stage_exec_id.to_string(), "agent_id": agent_id,
        "provider": provider, "model": model, "prompt": "do task", "task_name": "task",
        "task_inputs": ["input"], "task_outputs": ["output"], "declared_outputs": [],
        "requested_mcp_server_ids": [], "session_reuse_scope": scope, "session_family_id": family,
        "worktree_write_enabled": false
    })
}

fn writer_task(id: StageExecutionId) -> serde_json::Value {
    invoke_payload("implementation", id, "code_writer", "claude", "sonnet", Some("same_agent_family_within_run"), Some("code_writer"))
}

fn docs_task(id: StageExecutionId) -> serde_json::Value {
    invoke_payload("docs", id, "docs_guardian", "antigravity", "gemini-4-hydrogen", None, None)
}

fn implementation_task(id: StageExecutionId) -> serde_json::Value {
    invoke_payload("impl_state", id, "impl_agent", "claude", "sonnet", Some("same_agent_family_within_run"), Some("impl_agent"))
}

fn sessionless_writer(id: StageExecutionId) -> serde_json::Value {
    serde_json::json!({"stage_id":"implementation","stage_execution_id":id.to_string(),"agent_id":"code_writer","provider":"claude","model":"sonnet"})
}

async fn persisted_work_payload(pool: &sqlx::PgPool, run_id: RunId, work_item_id: &str) -> (WorkItem, serde_json::Value) {
    let item = work_items::list_by_run(pool, run_id).await.unwrap().into_iter().find(|i| i.id == work_item_id).expect("work item persisted");
    let payload = serde_json::from_str(&item.payload_json).unwrap();
    (item, payload)
}

async fn assert_sessionless_rejected(pool: &sqlx::PgPool, stage_exec_id: StageExecutionId, expected_id: &str) {
    let failed = items_by_status(pool, WorkItemStatus::Failed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].id, expected_id);
    assert!(failed[0].last_error.as_deref().unwrap_or_default().contains("session_reuse_scope"));
    assert!(execs_by_stage(pool, stage_exec_id).await.is_empty());
}

async fn seed_release_retry_case(
    pool: &sqlx::PgPool,
    title: &str,
    body: &str,
    run_blocked_state: Option<&str>,
    owner_agent: &str,
    stage_type: &str,
    stage_id: &str,
    label: &str,
    with_release_exec: bool,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    std::env::set_var("CHAINWORKS_P078_HEURISTIC_RETRY_GUARD_ENABLED", "1");
    let (idea_id, run_id, old_stage_id, old_exec_id) = (IdeaId::new(), RunId::new(), StageExecutionId::new(), AgentExecutionId::new());
    insert_active_idea(pool, idea_id, title, body).await;
    let mut run = make_run(run_id, idea_id);
    if let Some(state) = run_blocked_state {
        run.status = RunStatus::Blocked;
        run.current_state = Some(state.into());
        run.workflow_yaml_path = Some(test_workflow_yaml_path());
        run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    }
    runs::insert(pool, &run).await.unwrap();
    stages::insert(
        pool,
        &StageExecution {
            owner_agent: Some(owner_agent.into()),
            provider: Some("claude".into()),
            model: Some("sonnet".into()),
            stage_type: Some(stage_type.into()),
            ..failed_stage(run_id, old_stage_id, stage_id, label)
        },
    ).await.unwrap();
    if with_release_exec {
        RELEASE_SESSION.insert_failed_execution(pool, old_stage_id, old_exec_id).await;
    }
    (run_id, old_stage_id, old_exec_id)
}

async fn assert_release_retry_blocked(
    owner: &str,
    stage_type: &str,
    stage_id: &str,
    blocked: Option<&str>,
    with_exec: bool,
    targeted: bool,
    with_claim: bool,
) -> (sqlx::PgPool, RunId, StageExecutionId) {
    let pool = setup_memory_pool().await;
    let (run_id, old_stage_id, old_exec_id) =
        seed_release_retry_case(&pool, "P078", "release guard", blocked, owner, stage_type, stage_id, "Release", with_exec).await;
    let claim_k = claim_key(run_id, old_stage_id, old_exec_id, "release-invoke-work-item");
    if with_claim {
        insert_active_claim(&pool, claim_k.clone(), "release-generation-1").await;
    }
    let err = cmd_err(&pool, retry_command(run_id, stage_id, false, targeted.then_some(old_exec_id))).await;
    assert!(err.contains("requires_effect_reconciliation"), "{err}");
    if with_claim {
        let claim = load_claim(&pool, &claim_k).await;
        assert_eq!((claim.claim_state, claim.superseding_work_item_id.as_deref()), (ArtifactSourceClaimState::Active, None));
        assert!(items_by_status(&pool, WorkItemStatus::Pending).await.is_empty());
    }
    (pool, run_id, old_stage_id)
}

#[tokio::test]
async fn proposal_058_claim_start_precreates_execution_and_active_artifact_claim() {
    let (pool, run_id, stage_execution_id) = impl_claim("P058", "claim/start").await;
    enqueue_invoke(&pool, "invoke-work-item-1", run_id, "implementation", Utc::now(), writer_task(stage_execution_id)).await;

    let claimed = claim(&pool).await.expect("claim/start should claim InvokeAgent");
    let claimed_gen = claimed.session_generation_id.as_deref().expect("provisional generation");
    assert_eq!((claimed.source_work_item_id.as_str(), claimed.stage_execution_id, claimed.run_id), ("invoke-work-item-1", stage_execution_id, run_id));
    assert_eq!((claimed.artifact_claim_key.agent_execution_id, claimed_gen.len()), (claimed.agent_execution_id, 36));

    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert_eq!(executions.len(), 1);
    assert_eq!((executions[0].id, executions[0].session_generation_id.as_deref()), (claimed.agent_execution_id, Some(claimed_gen)));

    let mut facts = agent_execution_runtime_facts::find_by_execution_id(&pool, claimed.agent_execution_id).await.unwrap().expect("runtime facts");
    assert_eq!(facts.session_reuse_reason.as_deref(), Some("legacy_unknown"));

    let active_claim = load_claim(&pool, &claimed.artifact_claim_key).await;
    assert_eq!((active_claim.claim_state.to_string().as_str(), active_claim.current_session_generation_id.as_deref()), ("active", Some(claimed_gen)));

    let (_, persisted_payload) = persisted_work_payload(&pool, run_id, &claimed.work_item_id).await;
    assert_eq!(persisted_payload["p058_claimed"]["agent_execution_id"], claimed.agent_execution_id.to_string());
    assert_eq!(persisted_payload["p058_claimed"]["artifact_claim_key"]["source_work_item_id"], "invoke-work-item-1");
    assert_eq!(persisted_payload["p058_claimed"]["session_policy_decision"]["generation"]["id"], claimed_gen);

    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts).await.unwrap();

    work_items::complete(&pool, &claimed.work_item_id).await.unwrap();
    let settled = exec_by_id(&pool, claimed.agent_execution_id).await;
    assert!(settled.status == AgentStatus::Completed && settled.completed_at.is_some());
    assert_eq!(load_claim(&pool, &claimed.artifact_claim_key).await.claim_state.to_string(), "closed");

    work_items::fail(&pool, &claimed.work_item_id, "late transport error").await.unwrap();
    assert_eq!(persisted_work_payload(&pool, run_id, &claimed.work_item_id).await.0.status, WorkItemStatus::Completed);
}

#[tokio::test]
async fn proposal_058_null_scope_and_legacy_preclaim_do_not_fabricate_generation() {
    // Fresh null-scope invoke must not fabricate session generation metadata.
    let (pool, run_id, stage_execution_id) = claim_stage("P058 no session scope", "claim/start without reuse", "docs", "Docs").await;
    enqueue_invoke(&pool, "invoke-work-item-no-session", run_id, "docs", Utc::now(), docs_task(stage_execution_id)).await;
    let claimed = claim(&pool).await.expect("claim/start should claim non-session InvokeAgent");
    assert!(claimed.session_generation_id.is_none());
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert_eq!((executions.len(), executions[0].id), (1, claimed.agent_execution_id));
    assert!(executions[0].session_lineage_id.is_none() && executions[0].session_generation_id.is_none() && executions[0].session_reuse_disposition.is_none());
    let active_claim = load_claim(&pool, &claimed.artifact_claim_key).await;
    assert!(active_claim.claim_state.to_string() == "active" && active_claim.current_session_generation_id.is_none());
    let (persisted_claimed, persisted_payload) = persisted_work_payload(&pool, run_id, &claimed.work_item_id).await;
    assert_eq!(persisted_claimed.status, WorkItemStatus::Running);
    let started: Option<String> = sqlx::query_scalar("SELECT started_at FROM work_items WHERE id = $1").bind(&claimed.work_item_id).fetch_one(&pool).await.unwrap();
    assert!(started.is_some());
    assert_eq!(persisted_payload["p058_claimed"]["agent_execution_id"], claimed.agent_execution_id.to_string());
    assert!(persisted_payload["p058_claimed"].get("session_generation_id").is_none() && persisted_payload["p058_claimed"].get("session_policy_decision").is_none());

    // Reclaimed legacy null-scope payload clears fake session generation.
    let (pool, run_id, stage_execution_id) = claim_stage("P058 legacy no session scope", "claim/start legacy fake generation", "docs", "Docs").await;
    let agent_execution_id = AgentExecutionId::new();
    let key = claim_key(run_id, stage_execution_id, agent_execution_id, "legacy-preclaimed-no-session");
    let now = Utc::now();
    agent_executions::insert(
        &pool,
        &AgentExecution {
            id: agent_execution_id, agent_id: "docs_guardian".into(), provider: "antigravity".into(), model: Some("default".into()),
            started_at: now, session_lineage_id: Some("fake-generation".into()), session_generation_id: Some("fake-generation".into()),
            invocation_owner_key: Some("owner".into()), session_reuse_disposition: Some("fresh".into()),
            owner_execution_lineage_id: Some(stage_execution_id.to_string()), ..crate::test_records::test_execution(Some(stage_execution_id))
        },
    ).await.unwrap();
    insert_active_claim(&pool, key.clone(), "fake-generation").await;
    let mut payload = docs_task(stage_execution_id);
    payload["p058_claimed"] = serde_json::json!({
        "agent_execution_id": agent_execution_id.to_string(), "artifact_claim_key": key,
        "session_generation_id": "fake-generation", "session_policy_decision": { "generation": { "id": "fake-generation" } }
    });
    enqueue_invoke(&pool, "legacy-preclaimed-no-session", run_id, "docs", now, payload).await;
    let claimed = claim(&pool).await.expect("legacy preclaim should be reclaimed");
    assert!(claimed.session_generation_id.is_none());
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert!(executions[0].session_lineage_id.is_none() && executions[0].session_generation_id.is_none() && executions[0].session_reuse_disposition.is_none());
    assert!(load_claim(&pool, &claimed.artifact_claim_key).await.current_session_generation_id.is_none());
    let (_, persisted_payload) = persisted_work_payload(&pool, run_id, &claimed.work_item_id).await;
    assert!(persisted_payload["p058_claimed"].get("session_generation_id").is_none() && persisted_payload["p058_claimed"].get("session_policy_decision").is_none());
}

#[tokio::test]
async fn proposal_058_startup_recovery_and_terminal_settlement_contracts() {
    // Running preclaimed invoke is requeued with fresh execution and old claim superseded.
    let (pool, run_id, stage_execution_id) = impl_claim("P058 recovery", "claim/start crash").await;
    enqueue_invoke(&pool, "invoke-work-item-recovery", run_id, "implementation", Utc::now(), writer_task(stage_execution_id)).await;
    let claimed_before = claim(&pool).await.unwrap();
    assert_eq!(recovery_service(&pool).run_startup_repair().await.unwrap().work_items_requeued, 1);
    assert_eq!(stage_status(&pool, stage_execution_id).await, StageStatus::Running);
    let pending = items_by_status(&pool, WorkItemStatus::Pending).await;
    assert_eq!((pending.len(), pending[0].id.as_str()), (1, "invoke-work-item-recovery"));
    assert!(serde_json::from_str::<serde_json::Value>(&pending[0].payload_json).unwrap().get("p058_claimed").is_none());
    let old_exec = exec_by_id(&pool, claimed_before.agent_execution_id).await;
    assert!(old_exec.status == AgentStatus::Cancelled && old_exec.completed_at.is_some());
    let old_claim = load_claim(&pool, &claimed_before.artifact_claim_key).await;
    assert_eq!((old_claim.claim_state, old_claim.superseding_work_item_id.as_deref()), (ArtifactSourceClaimState::SupersededPendingRetry, Some("invoke-work-item-recovery")));
    let claimed_after = claim(&pool).await.unwrap();
    assert_ne!(claimed_after.agent_execution_id, claimed_before.agent_execution_id);
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert_eq!(executions.len(), 2);
    assert!(executions.iter().any(|e| e.id == claimed_before.agent_execution_id && e.status == AgentStatus::Cancelled));
    assert!(executions.iter().any(|e| e.id == claimed_after.agent_execution_id && e.status == AgentStatus::Running));

    // Terminal failed preclaimed invoke settles its execution on startup repair.
    let (pool, run_id, stage_execution_id) = impl_claim("P058 terminal settlement", "terminal InvokeAgent work item settles its preclaimed execution").await;
    let mut v = writer_task(stage_execution_id);
    for k in ["prompt", "task_name", "task_inputs", "task_outputs", "requested_mcp_server_ids", "worktree_write_enabled"] {
        v.as_object_mut().unwrap().remove(k);
    }
    enqueue_invoke(&pool, "invoke-terminal-before-repair", run_id, "implementation", Utc::now(), v).await;
    let claimed = claim(&pool).await.unwrap();
    work_items::fail(&pool, "invoke-terminal-before-repair", "provider startup failed").await.unwrap();
    assert_eq!(recovery_service(&pool).run_startup_repair().await.unwrap().agent_executions_settled, 1);
    let execution = exec_by_id(&pool, claimed.agent_execution_id).await;
    assert!(execution.status == AgentStatus::Failed && execution.completed_at.is_some());
}

#[tokio::test]
async fn proposal_058_xcode_mcp_invoke_claim_respects_configured_xcode_capacity() {
    let (pool, run_id, stage_execution_id) = impl_claim("P058 Xcode single flight", "startup retry modal guard").await;
    let now = Utc::now();
    for item_id in ["xcode-invoke-1", "xcode-invoke-2", "xcode-invoke-3"] {
        let mut v = invoke_payload("implementation", stage_execution_id, item_id, "claude", "sonnet", Some("same_agent_family_within_run"), Some(item_id));
        v["requested_mcp_server_ids"] = serde_json::json!(["xcode"]);
        v["xcode_broker_required"] = serde_json::json!(true);
        enqueue_invoke(&pool, item_id, run_id, "implementation", now, v).await;
    }
    let capacity = engine::executor::InvokeAgentCapacityConfig {
        max_active_total: 10, max_active_per_run: 10, max_active_xcode_mcp: 2,
        provider_caps: HashMap::from([("claude".to_string(), 10)]),
    };
    let c1 = engine::executor::claim_next_invoke_agent_with_start_with_capacity(&pool, &capacity).await.unwrap().unwrap();
    let c2 = engine::executor::claim_next_invoke_agent_with_start_with_capacity(&pool, &capacity).await.unwrap().unwrap();
    let c3 = engine::executor::claim_next_invoke_agent_with_start_with_capacity(&pool, &capacity).await.unwrap();
    assert_eq!((c1.source_work_item_id.as_str(), c2.source_work_item_id.as_str()), ("xcode-invoke-1", "xcode-invoke-2"));
    assert!(c3.is_none());
}

#[tokio::test]
async fn proposal_058_sessionless_and_declared_output_claim_policies() {
    // Sessionless invoke fails closed under direct claim and production executor.
    let (_dir, pool) = setup_file_pool("sessionless-invoke.sqlite").await;
    let (run_id, stage_execution_id) = seed_claim_stage(&pool, "P058 sessionless", "fallback removal", "implementation", "Implementation").await;
    enqueue_invoke(&pool, "legacy-sessionless-invoke", run_id, "implementation", Utc::now() - Duration::hours(1), sessionless_writer(stage_execution_id)).await;
    assert!(claim(&pool).await.is_none());
    assert_sessionless_rejected(&pool, stage_execution_id, "legacy-sessionless-invoke").await;
    if let Some(non_invoke_item) = WorkQueue::new(pool.clone()).claim_next().await.unwrap() {
        assert_eq!(non_invoke_item.kind, WorkItemKind::AdvanceRun);
    }

    let (_dir, pool) = setup_file_pool("sessionless-production-invoke.sqlite").await;
    let (run_id, stage_execution_id) = seed_claim_stage(&pool, "P058 production sessionless", "production fallback removal", "implementation", "Implementation").await;
    enqueue_invoke(&pool, "legacy-sessionless-production-invoke", run_id, "implementation", Utc::now() - Duration::hours(1), sessionless_writer(stage_execution_id)).await;
    assert!(!make_executor(&pool).process_next_item().await.unwrap());
    assert_sessionless_rejected(&pool, stage_execution_id, "legacy-sessionless-production-invoke").await;

    // Explicit null session_reuse_scope without declared outputs claims with no reuse.
    let (pool, run_id, stage_execution_id) = impl_claim("P058 null reuse", "explicit null session reuse scope").await;
    enqueue_invoke(&pool, "explicit-null-reuse-invoke", run_id, "implementation", Utc::now(), invoke_payload("implementation", stage_execution_id, "docs_guardian", "antigravity", "flash", None, None)).await;
    let claimed = claim(&pool).await.unwrap();
    assert_eq!(claimed.source_work_item_id, "explicit-null-reuse-invoke");
    assert!(items_by_status(&pool, WorkItemStatus::Failed).await.is_empty());
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert!(executions.len() == 1 && executions[0].session_reuse_scope.is_none());

    // Declared outputs receive a durable generation even without reuse scope.
    let (pool, run_id, stage_execution_id) = claim_stage("P058 declared output lineage", "declared outputs need repair-capable session identity", "state_9_implementation_reviewed", "Implementation reviewed").await;
    let mut payload = invoke_payload("state_9_implementation_reviewed", stage_execution_id, "security_checker", "claude", "sonnet", None, None);
    payload["declared_outputs"] = serde_json::json!([{"output_name": "security_report", "target_path": "/tmp/workspace/.chainworks/runs/run/security/report.json"}]);
    enqueue_invoke(&pool, "declared-output-null-reuse-invoke", run_id, "state_9_implementation_reviewed", Utc::now(), payload).await;
    let claimed = claim(&pool).await.unwrap();
    let claimed_gen = claimed.session_generation_id.as_deref().unwrap();
    assert_eq!(claimed_gen.len(), 36);
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert!(executions.len() == 1 && executions[0].session_reuse_scope.is_none() && executions[0].session_generation_id.as_deref() == Some(claimed_gen));
    assert_eq!(load_claim(&pool, &claimed.artifact_claim_key).await.current_session_generation_id.as_deref(), Some(claimed_gen));
    assert_eq!(persisted_work_payload(&pool, run_id, &claimed.work_item_id).await.1["p058_claimed"]["session_policy_decision"]["generation"]["id"], claimed_gen);
}

#[tokio::test]
async fn proposal_058_production_loop_and_concurrent_claim_atomicity() {
    let (_dir, pool) = setup_file_pool("production-loop-invoke.sqlite").await;
    let (run_id, stage_execution_id) = seed_claim_stage(&pool, "P058 production loop", "production loop claims invoke_agent", "implementation", "Implementation").await;
    enqueue_invoke(&pool, "production-loop-invoke", run_id, "implementation", Utc::now() - Duration::minutes(1), invoke_payload("implementation", stage_execution_id, "code_writer", "fixture-missing", "fixture", Some("same_agent_family_within_run"), Some("code_writer"))).await;
    let handle = Arc::new(make_executor(&pool)).start();
    let status = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let (item, _) = persisted_work_payload(&pool, run_id, "production-loop-invoke").await;
            if matches!(item.status, WorkItemStatus::Completed | WorkItemStatus::Failed | WorkItemStatus::Cancelled) {
                return item.status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }).await.unwrap();
    handle.abort();
    assert_ne!(status, WorkItemStatus::Pending);
    let executions = execs_by_stage(&pool, stage_execution_id).await;
    assert!(executions.len() == 1 && executions[0].status == AgentStatus::Failed && executions[0].completed_at.is_some());
    let session_gen_id = executions[0].session_generation_id.as_deref().unwrap();
    let generation = sessions::find_generation_by_id(&pool, session_gen_id).await.unwrap().unwrap();
    assert_eq!((generation.runtime_provider.as_str(), generation.runtime_model.as_str()), ("fixture-missing", "fixture"));
    let key = claim_key(run_id, stage_execution_id, executions[0].id, "production-loop-invoke");
    assert_eq!(load_claim(&pool, &key).await.current_session_generation_id.as_deref(), Some(session_gen_id));

    // Concurrent claimers leave exactly one agent execution.
    let (pool, run_id, stage_id) = impl_claim("P058", "concurrent claim atomicity").await;
    enqueue_invoke(&pool, "invoke-atomic-cas-1", run_id, "implementation", Utc::now(), invoke_payload("implementation", stage_id, "code_writer", "claude", "sonnet", Some("none"), Some("code_writer"))).await;
    let (r1, r2) = tokio::join!(claim(&pool), claim(&pool));
    assert_eq!([r1.is_some(), r2.is_some()].into_iter().filter(|b| *b).count(), 1);
    assert_eq!(execs_by_stage(&pool, stage_id).await.len(), 1);
}

#[tokio::test]
async fn proposal_058_retry_stage_supersedes_old_claim_before_retry_work_is_claimed() {
    let (pool, run_id, old_stage_id, old_exec_id) = seed_failed_writer_retry("P058 retry", "supersession").await;
    let source_work_item_id = "old-invoke-work-item".to_string();
    let old_claim_key = claim_key(run_id, old_stage_id, old_exec_id, &source_work_item_id);
    insert_active_claim(&pool, old_claim_key.clone(), "generation-1").await;

    let commanded = cmd_ok(&pool, retry_command(run_id, "implementation", false, None)).await;
    let claim = load_claim(&pool, &old_claim_key).await;
    assert_eq!((claim.claim_state, claim.supersession_journal_id.as_deref()), (ArtifactSourceClaimState::SupersededPendingRetry, Some(commanded.journal_id.as_str())));
    let superseding_id = claim.superseding_work_item_id.as_deref().unwrap();
    assert!(superseding_id.starts_with("p058-invoke:"));
    assert!(!items_by_status(&pool, WorkItemStatus::Pending).await.iter().any(|i| i.id == superseding_id));

    let decision = artifact_contracts::import_generation_with_claim_cas(
        &pool, &old_claim_key, "generation-1",
        ActiveArtifactGenerationInput {
            run_id, artifact_id: ArtifactId::new(), contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(), raw_path: "review/prepush.json".into(), raw_status: "PASS".into(),
            generation_id: "late-old-generation".into(), source_agent_execution_id: Some(old_exec_id.to_string()),
            source_stage_execution_id: Some(old_stage_id.to_string()), source_session_generation_id: Some("generation-1".into()),
            source_work_item_id: Some(source_work_item_id), output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            ..crate::test_records::artifact_generation()
        },
    ).await.unwrap();
    assert_eq!(decision, SourceGenerationImportDecision::IgnoredLateOutputs);
}

#[tokio::test]
async fn proposal_078_retry_release_stage_requires_effect_reconciliation_before_state_changes() {
    let (pool, run_id, old_stage_id) = assert_release_retry_blocked("commit_and_push_to_github", "release", "commit_and_push_to_github", None, true, false, true).await;
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(stages_after.len() == 1 && stages_after[0].id == old_stage_id && stages_after[0].status == StageStatus::Failed);
}

#[tokio::test]
async fn proposal_078_retry_manual_release_gate_checks_post_approval_release_tasks() {
    let (pool, run_id, old_stage_id) = assert_release_retry_blocked("lead_orchestrator", "manual_gate", "state_11_manual_release", Some("state_11_manual_release"), false, false, false).await;
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(stages_after.len() == 1 && stages_after[0].id == old_stage_id && stages_after[0].status == StageStatus::Failed);
}

#[tokio::test]
async fn proposal_078_targeted_release_retry_records_failed_journal_entry() {
    let (pool, _, _) = assert_release_retry_blocked("lead_orchestrator", "manual_gate", "state_11_manual_release", None, true, true, false).await;
    let failed_journal_count: i64 = pg_test_support::scalar!(&pool, "SELECT COUNT(*) FROM command_journal WHERE command_type = 'RetryStage' AND result_status = 'failed' AND error LIKE '%requires_effect_reconciliation%'");
    assert_eq!(failed_journal_count, 1);
}

/// Freeze the versioned release workflow on a blocked run whose release gate failed.
async fn seed_versioned_release_retry(pool: &sqlx::PgPool) -> (RunId, StageExecutionId, AgentExecutionId) {
    let gate = "state_11_manual_release";
    let seeded = seed_release_retry_case(pool, "P078 versioned", "ledger decides", Some(gate), "lead_orchestrator", "manual_gate", gate, "Release", true).await;
    let plan = workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path()).unwrap();
    assert!(plan.versioned_outputs);
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
        .bind(plan.workflow_snapshot_json).bind(plan.workflow_snapshot_hash)
        .bind(plan.catalog_snapshot_json).bind(plan.catalog_snapshot_hash)
        .bind(seeded.0.to_string()).execute(pool).await.unwrap();
    seeded
}

/// A versioned run records every release step, so its ledger decides whether the
/// stage may run again. The stage type alone no longer refuses it.
#[tokio::test]
async fn proposal_078_versioned_release_stage_is_retried_when_the_ledger_allows_it() {
    let pool = setup_memory_pool().await;
    for (name, effect, allowed) in [
        ("no effect was recorded", None, true),
        ("the commit is settled", Some(("git_commit", "settled", "forge-release-v1:1")), true),
        ("the commit was never made", Some(("git_commit", "reconciled", "released:e:forge-release-v1:2")), true),
        ("the commit happened", Some(("git_commit", "reconciled", "forge-release-v1:3")), false),
        ("the archive happened", Some(("build_archive", "reconciled", "forge-release-v1:4")), false),
        ("a receiver confirmed the push", Some(("git_push", "reconciled", "forge-release-v1:5")), true),
        ("an earlier attempt is unresolved", Some(("git_push", "needs_reconciliation", "forge-release-v1:6")), false),
    ] {
        let (run_id, failed_stage_id, _) = seed_versioned_release_retry(&pool).await;
        if let Some((kind, status, key)) = effect {
            // Recorded by an earlier attempt of the same stage.
            let earlier = StageExecutionId::new();
            let mut attempt = failed_stage(run_id, earlier, "state_11_manual_release", "Release");
            attempt.started_at = Utc::now() - Duration::hours(1);
            stages::insert(&pool, &attempt).await.unwrap();
            sqlx::query("INSERT INTO side_effects(id,run_id,stage_execution_id,effect_kind,status,target_key,idempotency_key,request_fingerprint,external_write_attempted,created_at,updated_at) VALUES($5,$1,$2,$3,$4,'target',$5,'fp',1,$6,$6)")
                .bind(run_id.to_string()).bind(earlier.to_string()).bind(kind).bind(status).bind(key).bind(Utc::now().to_rfc3339())
                .execute(&pool).await.unwrap();
        }
        let before = stages::list_by_run(&pool, run_id).await.unwrap().len();
        let command = retry_command(run_id, "state_11_manual_release", false, None);
        if allowed {
            let retried = command_handler(&pool).handle(command, CallerContext::test_fixture()).await;
            assert!(retried.is_ok(), "{name}: {:?}", retried.err());
            assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), before + 1, "{name}");
        } else {
            let refused = cmd_err(&pool, command).await;
            assert!(refused.contains("requires_effect_reconciliation"), "{name}: {refused}");
            assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), before, "{name}");
            assert_eq!(stage_status(&pool, failed_stage_id).await, StageStatus::Failed, "{name}");
        }
    }
}

/// An effect that was never dispatched holds the stage only until recovery
/// releases it. No operator decision is needed.
#[tokio::test]
async fn proposal_078_versioned_release_stage_is_retried_once_recovery_releases_an_unsent_effect() {
    use domain::side_effect::{EffectKind, PrepareEffectIntent};
    let pool = setup_memory_pool().await;
    let daemon = engine::side_effects::DurableEffectCoordinator::new(pool.clone(), "stopped-daemon".into());
    for kind in [EffectKind::GitPush, EffectKind::ConnectUpload] {
        let (run_id, stage_execution_id, _) = seed_versioned_release_retry(&pool).await;
        let lease = daemon.prepare_and_lease(PrepareEffectIntent {
            run_id, stage_execution_id, agent_execution_id: None, effect_kind: kind.clone(), target_key: "target".into(),
            idempotency_key: format!("forge-release-v1:{run_id}:{kind}"), idempotency_key_version: 1,
            request_fingerprint: "fp".into(), request_fingerprint_version: 1,
            expected_evidence_json: None, evidence_root: None, deadline_at: None,
        }).await.unwrap();

        let refused = cmd_err(&pool, retry_command(run_id, "state_11_manual_release", false, None)).await;
        assert!(refused.contains("requires_effect_reconciliation"), "{kind}: {refused}");
        assert_eq!(daemon.watchdog_pass().await.unwrap(), 0, "{kind}: a live lease protects its owner");
        sqlx::query("UPDATE side_effects SET lease_expires_at=$1 WHERE id=$2")
            .bind((Utc::now() - Duration::seconds(1)).to_rfc3339()).bind(lease.effect_id.as_ref())
            .execute(&pool).await.unwrap();
        assert_eq!(daemon.watchdog_pass().await.unwrap(), 1, "{kind}");

        let retried = command_handler(&pool).handle(retry_command(run_id, "state_11_manual_release", false, None), CallerContext::test_fixture()).await;
        assert!(retried.is_ok(), "{kind}: {:?}", retried.err());
        assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), 2, "{kind}");
    }
}

/// One release agent cannot run alone: its approval belongs to the whole stage.
#[tokio::test]
async fn proposal_078_versioned_release_agent_is_not_retried_alone() {
    let pool = setup_memory_pool().await;
    let (run_id, _, execution) = seed_versioned_release_retry(&pool).await;
    let refused = cmd_err(&pool, retry_command(run_id, "state_11_manual_release", false, Some(execution))).await;
    assert!(refused.contains("requires_effect_reconciliation") && refused.contains("whole stage"), "{refused}");
    assert_eq!(stages::list_by_run(&pool, run_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn proposal_058_retry_stage_requires_explicit_quota_budget_before_reset() {
    let (pool, run_id, old_stage_id, old_exec_id) = seed_failed_writer_retry("P058 quota retry", "quota budget").await;
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(&pool, run_id, old_stage_id, old_exec_id, Some(Utc::now() + Duration::hours(1))).await.unwrap();

    let blocked = cmd_err(&pool, retry_command(run_id, "implementation", false, None)).await;
    assert!(blocked.contains("quota retry_after has not elapsed"), "{blocked}");
    assert!(items_by_status(&pool, WorkItemStatus::Pending).await.is_empty());

    let commanded = cmd_ok(&pool, retry_command(run_id, "implementation", true, None)).await;
    assert!(matches!(commanded.result, engine::command_handler::CommandResult::StageRetryScheduled { .. }));

    let rows = sqlx::query("SELECT normal_budget_consumed, early_retry_journal_id, state FROM agent_retry_budget_ledger WHERE id = $1").bind(&ledger.id).fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    use sqlx::Row;
    assert_eq!(rows[0].get::<i64, _>("normal_budget_consumed"), 1);
    assert_eq!(rows[0].get::<Option<String>, _>("early_retry_journal_id"), Some(commanded.journal_id));
    assert_eq!(rows[0].get::<String, _>("state"), "early_retry_consumed");
}

#[tokio::test]
async fn p058_high_001_claim_uses_payload_backend_profile_for_escalation() {
    let pool = setup_memory_pool().await;
    let catalog_json = r#"{"backend_profiles":{"owner_profile":{"provider":"claude"},"task_profile":{"provider":"claude"},"lead_profile":{"provider":"claude"}},"permission_profiles":{"lead_perm":{}},"contracts":{"lead_contract":{"format":"json"}},"agents":[{"id":"owner_agent","backend_profile":"owner_profile"},{"id":"lead_agent","system_role":"lead","backend_profile":"lead_profile","permission_profile":"lead_perm","lead_resolution_contract":"lead_contract"}],"escalation_policies":[{"policy_id":"task_profile_escalation","schema_version":"escalation_policy_v1","enabled_default":true,"applies_to":{"backend_profile_id":"task_profile"},"max_chain_attempts":3,"max_chain_wall_clock_seconds":1800,"triggers":["contract_output_failure"],"tiers":[{"tier_id":"retry_tier","kind":"same_backend_retry","max_attempts":2}]}]}"#;
    let (run_id, stage_id) = setup_snapshot_run(&pool, "test_workflow_p058_high001", "task_state", "owner_agent", "Task State", "P058 HIGH-001", "payload backend_profile escalation resolution", catalog_json).await;
    insert_stage(&pool, run_id, stage_id, "task_state", "Task State").await;
    let mut payload = invoke_payload("task_state", stage_id, "task_agent", "claude", "sonnet", Some("same_agent_family_within_run"), Some("task_agent"));
    payload["backend_profile_id"] = serde_json::json!("task_profile");
    enqueue_invoke(&pool, "high001-invoke-work-item", run_id, "task_state", Utc::now(), payload).await;
    let claimed = claim(&pool).await.expect("HIGH-001: claim should succeed");
    let executions = execs_by_stage(&pool, stage_id).await;
    assert_eq!(executions.len(), 1);
    let exec = &executions[0];
    assert_eq!((exec.id, exec.escalation_policy_id.as_deref(), exec.escalation_tier_id.as_deref()), (claimed.agent_execution_id, Some("task_profile_escalation"), Some("retry_tier")));
    assert!(exec.escalation_policy_hash.is_some() && exec.escalation_ledger_id.is_some());
}

#[tokio::test]
async fn p058_claim_uses_quota_free_escalation_backend_before_provider_quota_wait() {
    let pool = setup_memory_pool().await;
    let catalog_json = r#"{"backend_profiles":{"claude_builder_high":{"provider":"claude_acp","model":"sonnet","effort":"high","max_turns":24},"codex_builder_high":{"provider":"codex_acp","model":"gpt-5.6","effort":"high","max_turns":24},"lead_profile":{"provider":"claude"}},"permission_profiles":{"lead_perm":{}},"contracts":{"lead_contract":{"format":"json"}},"agents":[{"id":"code_writer","backend_profile":"claude_builder_high"},{"id":"lead_agent","system_role":"lead","backend_profile":"lead_profile","permission_profile":"lead_perm","lead_resolution_contract":"lead_contract"}],"escalation_policies":[{"policy_id":"code_writer_quota_escalation","schema_version":"escalation_policy_v1","enabled_default":true,"applies_to":{"backend_profile_id":"claude_builder_high"},"max_chain_attempts":3,"max_chain_wall_clock_seconds":1800,"triggers":["provider_quota_exhausted"],"tiers":[{"tier_id":"claude_builder_same_backend","kind":"backend_profile","backend_profile_id":"claude_builder_high","max_attempts":1},{"tier_id":"codex_builder_fallback","kind":"backend_profile","backend_profile_id":"codex_builder_high","max_attempts":1},{"tier_id":"human_pause","kind":"pause"}]}]}"#;
    let (run_id, stage_id) = setup_snapshot_run(&pool, "test_workflow_p058_quota_escalation", "impl_state", "code_writer", "Impl", "P058 quota fallback", "quota-aware escalation before provider wait", catalog_json).await;
    let quota_stage_id = StageExecutionId::new();
    stages::insert(&pool, &failed_stage(run_id, quota_stage_id, "impl_state", "Impl quota source")).await.unwrap();
    stages::insert(&pool, &StageExecution { id: stage_id, stage_id: "impl_state".into(), label: "Impl".into(), iteration: 2, attempt_number: 2, ..crate::test_records::test_stage(run_id) }).await.unwrap();
    let quota_exec_id = AgentExecutionId::new();
    agent_executions::insert(
        &pool,
        &AgentExecution {
            id: quota_exec_id, provider: "claude_acp".into(), status: AgentStatus::Failed,
            started_at: Utc::now(), completed_at: Some(Utc::now()), owner_execution_lineage_id: Some(quota_stage_id.to_string()),
            backend_profile_id: Some("claude_builder_high".into()), ..crate::test_records::test_execution(Some(quota_stage_id))
        },
    ).await.unwrap();
    agent_retry_budget_ledger::upsert_quota_failure(&pool, run_id, quota_stage_id, quota_exec_id, Some(Utc::now() + Duration::hours(1))).await.unwrap();
    let mut payload = invoke_payload("impl_state", stage_id, "code_writer", "claude_acp", "sonnet", Some("same_agent_family_within_run"), Some("code_writer"));
    payload["backend_profile_id"] = serde_json::json!("claude_builder_high");
    enqueue_invoke(&pool, "quota-fallback-invoke-work-item", run_id, "impl_state", Utc::now(), payload).await;
    let claimed = claim(&pool).await.expect("quota-aware escalation should choose a free fallback backend");
    let exec = exec_by_id(&pool, claimed.agent_execution_id).await;
    assert_eq!(
        (exec.provider.as_str(), exec.model.as_deref(), exec.backend_profile_id.as_deref(), exec.escalation_policy_id.as_deref(), exec.escalation_tier_id.as_deref(), exec.escalation_trigger_raw.as_deref()),
        ("codex", Some("gpt-5.6"), Some("codex_builder_high"), Some("code_writer_quota_escalation"), Some("codex_builder_fallback"), Some("provider_quota_exhausted")),
    );
}

#[tokio::test]
async fn p058_claim_metadata_and_shutdown_force_detach_contracts() {
    let pool = setup_memory_pool().await;
    let (run_id, stage_id) = setup_snapshot_run(&pool, "test_workflow_p058_meta", "impl_state", "impl_agent", "Impl", "P058 metadata row test", "proves executor writes execution_metadata", IMPL_RETRY_CATALOG).await;
    insert_stage(&pool, run_id, stage_id, "impl_state", "Impl").await;
    enqueue_invoke(&pool, "meta-test-work-item", run_id, "impl_state", Utc::now(), implementation_task(stage_id)).await;
    let claimed = claim(&pool).await.expect("claim should succeed");
    let executions = execs_by_stage(&pool, stage_id).await;
    assert_eq!((executions.len(), executions[0].id), (1, claimed.agent_execution_id));
    let ledger_id = executions[0].escalation_ledger_id.as_deref().expect("escalation_ledger_id must be set");
    let metas = escalation_repo::find_execution_metadata_by_ledger(&pool, ledger_id).await.unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!((metas[0].agent_execution_id, metas[0].escalation_ledger_id.as_str(), metas[0].tier_id.as_str(), metas[0].tier_attempt_index), (executions[0].id, ledger_id, executions[0].escalation_tier_id.as_deref().unwrap_or(""), 0));

    // Startup recovery force-detaches abandoned escalation provider session.
    let pool = setup_memory_pool().await;
    let (run_id, stage_id) = setup_snapshot_run(&pool, "test_workflow_p058_shutdown", "impl_state", "impl_agent", "Impl", "P058 shutdown drain replay", "proves recovery force-detach for abandoned escalation provider sessions", IMPL_RETRY_CATALOG).await;
    insert_stage(&pool, run_id, stage_id, "impl_state", "Impl").await;
    enqueue_invoke(&pool, "shutdown-drain-work-item", run_id, "impl_state", Utc::now(), implementation_task(stage_id)).await;
    let claimed = claim(&pool).await.expect("claim should leave a running provider session");
    let exec_before = exec_by_id(&pool, claimed.agent_execution_id).await;
    assert!(exec_before.status == AgentStatus::Running && exec_before.escalation_ledger_id.is_some());
    assert_eq!(
        pg_test_support::scalar!(i64; &pool, "SELECT COUNT(*) FROM agent_executions ae INNER JOIN stage_executions se ON se.id = ae.stage_execution_id LEFT JOIN escalation_execution_metadata em ON em.agent_execution_id = ae.id WHERE se.run_id = $1 AND se.status = 'running' AND ae.status = 'running' AND ae.escalation_ledger_id IS NOT NULL", run_id.to_string()),
        1
    );
    let _ = recovery_service(&pool).run_startup_repair().await.unwrap();
    assert_eq!(items_by_status(&pool, WorkItemStatus::Pending).await.into_iter().filter(|i| i.kind == WorkItemKind::InvokeAgent).count(), 0);
    let exec = exec_by_id(&pool, claimed.agent_execution_id).await;
    assert!(exec.status == AgentStatus::Failed && exec.completed_at.is_some());
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, claimed.agent_execution_id).await.unwrap().expect("runtime facts written");
    assert_eq!((facts.supervision_classification.as_deref(), facts.failure_kind.as_ref().map(ToString::to_string).as_deref()), (Some("shutdown_drain_timeout"), Some("transport_closed")));
    assert_eq!((stage_status(&pool, stage_id).await, run_status(&pool, run_id).await), (StageStatus::Failed, RunStatus::Blocked));
    let ledger = escalation_repo::find_ledger_by_id(&pool, exec.escalation_ledger_id.as_deref().unwrap()).await.unwrap().unwrap();
    assert_eq!((ledger.status_raw.as_str(), ledger.pause_reason_raw.as_deref()), ("paused", Some("provider_session_force_detached")));
    let events = escalation_repo::find_events_by_ledger(&pool, &ledger.id).await.unwrap();
    assert!(events.iter().any(|e| e.event_kind_raw == "escalation.provider_session_force_detached" && e.pause_reason_raw.as_deref() == Some("provider_session_force_detached")));
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
