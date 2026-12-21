#![cfg(test)]

use super::*;
use db::repos::{agent_executions, ideas, runs, scheduler, stages};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{IdeaId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};

struct Fixture {
    root: tempfile::TempDir,
    pool: PgPool,
    writer: Arc<DbWriter>,
    run: RunId,
    stage: StageExecutionId,
    work_id: String,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let pool = crate::pg_fixture::open("").await?;
        let writer = Arc::new(DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer.clone()).await?;
        let idea_id = IdeaId::new();
        let run = RunId::new();
        let stage = StageExecutionId::new();
        let now = chrono::Utc::now();
        ideas::insert(
            &pool,
            &Idea {
                id: idea_id,
                title: "Scheduler commit".into(),
                body: "Real claim/start".into(),
                workspace_root_path: None,
                project_key: None,
                status: IdeaStatus::Active,
                created_at: now,
                archived_at: None,
            },
        )
        .await?;
        runs::insert(
            &pool,
            &Run {
                id: run,
                idea_id,
                status: RunStatus::Running,
                workflow_id: "scheduler".into(),
                workflow_title: "Scheduler".into(),
                workspace_root: root.path().display().to_string(),
                artifact_root: root.path().join("artifacts").display().to_string(),
                started_at: now,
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
            },
        )
        .await?;
        stages::insert(
            &pool,
            &StageExecution {
                id: stage,
                run_id: run,
                stage_id: "implementation".into(),
                label: "Implementation".into(),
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
            },
        )
        .await?;
        let work_id = uuid::Uuid::new_v4().to_string();
        work_items::enqueue(&pool, &WorkItem {
            id: work_id.clone(), kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "stage_id":"implementation", "stage_execution_id":stage.to_string(),
                "agent_id":"code_writer", "provider":"claude", "model":"sonnet",
                "prompt":"Read the assigned input", "task_name":"code",
                "task_inputs":[], "task_outputs":[], "declared_outputs":[],
                "requested_mcp_server_ids":[], "session_reuse_scope":"same_agent_family_within_run",
                "session_family_id":"code_writer", "worktree_write_enabled":false
            }).to_string(),
            status: WorkItemStatus::Pending, run_id: Some(run), stage_id: Some("implementation".into()),
            created_at: now, scheduled_at: now, attempt_count: 0, last_error: None,
        }).await?;
        Ok(Self {
            root,
            pool,
            writer,
            run,
            stage,
            work_id,
        })
    }

    async fn barrier(&self) -> Result<()> {
        let mut tx = db::writer::begin_repository_transaction(
            &self.pool,
            "test.invoke_scheduler_commit.barrier",
        )
        .await?;
        let one: i64 = sqlx::query_scalar("SELECT 1::bigint").fetch_one(&mut **tx).await?;
        anyhow::ensure!(one == 1, "physical writer barrier returned wrong value");
        tx.commit().await?;
        Ok(())
    }

    async fn close(self) -> Result<()> {
        let barrier = self.barrier().await;
        self.writer.shutdown().await;
        self.pool.close().await;
        drop(self.root);
        barrier
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Bookkeeping {
    service: Option<scheduler::SchedulerServiceState>,
    summaries: Vec<scheduler::SchedulerQueueSummary>,
    health: Option<scheduler::SchedulerHealthSnapshot>,
    writer_observations: i64,
}

async fn bookkeeping(f: &Fixture) -> Result<Bookkeeping> {
    Ok(Bookkeeping {
        service: scheduler::get_service_state(&f.pool, "run", &f.run.to_string()).await?,
        summaries: scheduler::list_queue_summaries(&f.pool).await?,
        health: scheduler::latest_health_snapshot(&f.pool).await?,
        writer_observations: sqlx::query_scalar(
            "SELECT COUNT(*) FROM public.scheduler_reports WHERE store_id=current_setting('chainworks.store_id') AND wait_ms IS NOT NULL",
        )
        .fetch_one(&f.pool)
        .await?,
    })
}

fn assert_claim_is_committed(
    facts: &(WorkItem, Vec<domain::agent::AgentExecution>, i64),
    f: &(RunId, StageExecutionId, String),
) {
    let (work, executions, provider_sessions) = facts;
    assert_eq!(work.id, f.2);
    assert_eq!(work.status, WorkItemStatus::Running);
    assert_eq!(work.attempt_count, 1);
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, domain::agent::AgentStatus::Running);
    assert_eq!(executions[0].stage_execution_id, Some(f.1));
    assert_eq!(executions[0].provider, "claude");
    let payload: serde_json::Value = serde_json::from_str(&work.payload_json).unwrap();
    assert_eq!(
        payload["p058_claimed"]["agent_execution_id"],
        executions[0].id.to_string()
    );
    assert_eq!(
        payload["p058_claimed"]["artifact_claim_key"]["run_id"],
        f.0.to_string()
    );
    assert_eq!(
        *provider_sessions, 0,
        "claim bookkeeping must not launch a provider"
    );
}

async fn claim_facts(f: &Fixture) -> Result<(WorkItem, Vec<domain::agent::AgentExecution>, i64)> {
    Ok((
        work_items::find_by_id(&f.pool, &f.work_id)
            .await?
            .context("real claimed item vanished")?,
        agent_executions::find_by_stage(&f.pool, f.stage).await?,
        sqlx::query_scalar("SELECT COUNT(*) FROM provider_sessions")
            .fetch_one(&f.pool)
            .await?,
    ))
}

#[tokio::test(flavor = "current_thread")]
async fn invoke_scheduler_commit_refresh_failure_rolls_back_fairness() {
    const FAULT: &str = "invoke_scheduler_health_insert_fault";
    let fixture = Fixture::new().await.unwrap();
    let ids = (fixture.run, fixture.stage, fixture.work_id.clone());
    let observation = async {
        scheduler::refresh_queue_summaries(&fixture.pool, &domain::provider::InvokeAgentCapacityConfig::default()).await?;
        let before = bookkeeping(&fixture).await?;
        let fault=crate::pg_fixture::WriteProbe::install(&fixture.pool,"scheduler_reports","INSERT",
           "NEW.snapshot IS NOT NULL","RAISE EXCEPTION 'invoke_scheduler_health_insert_fault'").await?;
        let result = claim_next_invoke_agent_with_start(&fixture.pool).await;
        fixture.barrier().await?;
        let after = bookkeeping(&fixture).await?;
        let facts = claim_facts(&fixture).await?;
        fault.remove().await?;
        Ok::<_, anyhow::Error>((before, after, result, facts))
    }.await;
    let closed = fixture.close().await;
    closed.expect("physical writer/connection cleanup did not finish");
    let (before, after, result, facts) =
        observation.expect("real scheduler fault fixture did not finish");
    let error = result.expect_err("real health INSERT trigger did not reject refresh");
    assert!(
        error.chain().any(|e| e.to_string().contains(FAULT)),
        "unexpected failure chain: {error:#}"
    );
    assert!(
        error
            .chain()
            .any(|e| e.to_string() == "insert refreshed scheduler health snapshot")
    );
    assert_claim_is_committed(&facts, &ids);
    assert_eq!(
        before.summaries, after.summaries,
        "failed refresh changed queue summaries"
    );
    assert_eq!(
        before.health, after.health,
        "failed refresh changed health history"
    );
    assert_eq!(
        before.writer_observations, after.writer_observations,
        "failed refresh retained a wait observation"
    );
    assert_eq!(
        before.service, after.service,
        "invoke_scheduler_commit_refresh_failure_left_fairness"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn invoke_scheduler_commit_records_fresh_health_and_claim_once() {
    let fixture = Fixture::new().await.unwrap();
    let ids = (fixture.run, fixture.stage, fixture.work_id.clone());
    let observation = async {
        let before = chrono::Utc::now();
        let capacity = InvokeAgentCapacityConfig {
            max_active_total: 1,
            max_active_per_run: 1,
            max_active_xcode_mcp: 1,
            provider_caps: std::collections::HashMap::new(),
        };
        let claim = claim_next_invoke_agent_with_start_with_capacity(&fixture.pool, &capacity)
            .await?
            .context("real InvokeAgent was not claimed")?;
        fixture.barrier().await?;
        let committed = bookkeeping(&fixture).await?;
        let first = claim_facts(&fixture).await?;
        let replay =
            claim_next_invoke_agent_with_start_with_capacity(&fixture.pool, &capacity).await?;
        fixture.barrier().await?;
        let after_replay = bookkeeping(&fixture).await?;
        let final_facts = claim_facts(&fixture).await?;
        let observed_at = chrono::Utc::now();
        Ok::<_, anyhow::Error>((
            before,
            observed_at,
            claim,
            committed,
            first,
            replay,
            after_replay,
            final_facts,
        ))
    }
    .await;
    let closed = fixture.close().await;
    closed.expect("physical writer/connection cleanup did not finish");
    let (before, observed_at, claim, committed, first, replay, after_replay, final_facts) =
        observation.unwrap();
    assert_claim_is_committed(&first, &ids);
    assert_claim_is_committed(&final_facts, &ids);
    assert_eq!(claim.work_item_id, ids.2);
    assert_eq!(claim.agent_execution_id, first.1[0].id);
    assert_eq!(first.0.payload_json, final_facts.0.payload_json);
    assert_eq!(first.1[0].id, final_facts.1[0].id);
    assert!(replay.is_none(), "already claimed work was applied twice");
    assert_eq!(
        committed, after_replay,
        "no new claim must not rewrite scheduler history"
    );
    let service = committed.service.unwrap();
    assert_eq!(
        service.last_claimed_work_item_id.as_deref(),
        Some(ids.2.as_str())
    );
    assert_eq!(service.last_served_at, Some(service.updated_at));
    assert!(service.updated_at >= before && service.updated_at <= observed_at);
    let health = committed.health.unwrap();
    assert_eq!(health.queued_count, 0);
    assert_eq!(health.active_agent_executions, 1);
    assert_eq!(health.sustained_backpressure_state, "clear");
    assert!(health.updated_at >= service.updated_at && health.updated_at <= observed_at);
    assert_eq!(committed.writer_observations, 1);
    assert!(health.db_writer_wait_p95_ms.is_some_and(|wait| wait >= 0));
}

#[tokio::test(flavor = "current_thread")]
async fn invoke_scheduler_commit_legacy_preclaimed_null_run_uses_original_refresh() {
    let fixture = Fixture::new().await.unwrap();
    let ids = (fixture.run, fixture.stage, fixture.work_id.clone());
    let observation = async {
        let first = claim_next_invoke_agent_with_start(&fixture.pool).await?
            .context("original real Invoke claim did not commit")?;
        let original = claim_facts(&fixture).await?;
        let before = bookkeeping(&fixture).await?;
        // Restore the historical row shape consumed by the existing preclaimed
        // path. Claim UUIDs, payload, created_at, scheduled_at and the attempt
        // are retained. The pending row clears started_at; its consumer samples
        // started_at again. Authority/session IDs come from the real first claim.
        let mut tx = db::writer::begin_repository_transaction(
            &fixture.pool, "test.invoke_scheduler_commit.restore_legacy_row",
        ).await?;
        let restored = sqlx::query(
            "UPDATE work_items SET run_id=NULL, status='pending', started_at=NULL WHERE id=$1 AND status='running'",
        ).bind(&fixture.work_id).execute(&mut **tx).await?.rows_affected();
        anyhow::ensure!(restored == 1, "historical preclaimed fixture did not restore its original row");
        tx.commit().await?;
        let pending = work_items::find_by_id(&fixture.pool, &fixture.work_id).await?
            .context("original restored preclaim disappeared")?;
        let second = claim_next_invoke_agent_with_start(&fixture.pool).await?
            .context("legacy preclaimed None-run item was not claimed")?;
        fixture.barrier().await?;
        let after = bookkeeping(&fixture).await?;
        let final_facts = claim_facts(&fixture).await?;
        Ok::<_, anyhow::Error>((first, original, before, pending, second, after, final_facts))
    }.await;
    let closed = fixture.close().await;
    closed.expect("physical legacy claim/writer/pool cleanup did not finish");
    let (first, original, before, pending, second, after, final_facts) = observation.unwrap();
    assert_claim_is_committed(&original, &ids);
    assert_eq!(pending.id, original.0.id);
    assert_eq!(pending.run_id, None);
    assert_eq!(pending.attempt_count, 1);
    assert_eq!(pending.payload_json, original.0.payload_json);
    assert_eq!(first, second, "legacy path replaced a real claim identity");
    assert_eq!(final_facts.0.id, original.0.id);
    assert_eq!(final_facts.0.run_id, None);
    assert_eq!(final_facts.0.status, WorkItemStatus::Running);
    assert_eq!(final_facts.0.attempt_count, 2);
    assert_eq!(final_facts.0.payload_json, original.0.payload_json);
    assert_eq!(final_facts.1.len(), 1);
    assert_eq!(final_facts.1[0].id, original.1[0].id);
    assert_eq!(final_facts.2, 0);
    assert_eq!(
        before.service, after.service,
        "None-run path rewrote fairness history"
    );
    assert_eq!(after.writer_observations, before.writer_observations + 1);
    let before_health = before.health.unwrap();
    let after_health = after.health.unwrap();
    assert_ne!(before_health.id, after_health.id);
    assert!(after_health.updated_at >= before_health.updated_at);
    assert_eq!(after_health.active_agent_executions, 1);
    assert_eq!(after_health.queued_count, 0);
    assert_eq!(
        after_health.sustained_backpressure_state,
        before_health.sustained_backpressure_state
    );
}
