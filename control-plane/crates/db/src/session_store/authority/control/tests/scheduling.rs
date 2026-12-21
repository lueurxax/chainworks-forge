use super::*;
use crate::repos::scheduler;
use chrono::Utc;
use domain::provider::InvokeAgentCapacityConfig;
use std::time::Duration;

const RUN: &str = "51edc008-4770-4043-8852-3d30a9e33e21";
const ITEM: &str = "8bbda173-bff0-4777-a2fa-577a11f00005";

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn quota_poll_uses_owner_without_a_writer_when_nothing_can_expire() -> Result<()> {
    use crate::repos::agent_retry_budget_ledger as ledger;
    let f = Fixture::new().await?;
    f.command().await?;
    let stage = domain::ids::StageExecutionId::new();
    let agent = domain::ids::AgentExecutionId::new();
    let now = Utc::now();
    let due = now + chrono::Duration::minutes(10);
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
    sqlx::query(
        "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
                 VALUES($1,$2,'quota','quota','running',$3)",
    )
    .bind(stage.to_string())
    .bind(RUN)
    .bind(now.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at)
                 VALUES($1,$2,$3,'producer','test','failed',$4)")
        .bind(agent.to_string()).bind(stage.to_string()).bind(stage.to_string())
        .bind(now.to_rfc3339()).execute(&mut **tx).await?;
    let entry =
        ledger::upsert_quota_failure_tx(&mut tx, RUN.parse()?, stage, agent, Some(due)).await?;
    tx.commit().await?;
    let poll = |at| ledger::mark_elapsed_provider_quota_waits(&f.pool, at);
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let early = tokio::time::timeout(Duration::from_secs(1), poll(now)).await;
    drop(held);
    assert_eq!(
        early.context("idle quota poll blocked on a local connection")??,
        0
    );
    assert_eq!(poll(due).await?, 1);
    assert_eq!(poll(due).await?, 0);
    let state: String = sqlx::query_scalar(
        "SELECT facts->>'state' FROM public.publication_guards WHERE store_id=$1
           AND relation='control_agent_retry_budget_ledger' AND identity=$2",
    )
    .bind(&f.id)
    .bind(&entry.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(state, "reset_elapsed");
    sqlx::query("UPDATE public.session_stores SET import_sha256=repeat('a',64) WHERE store_id=$1")
        .bind(&f.id)
        .execute(&f.pg)
        .await?;
    assert!(
        poll(due).await.is_err(),
        "lost owner must not look like an empty queue"
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn scheduler_report_shares_decision_commit_and_rollback() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.command().await?;
    for commit in [false, true] {
        let mut tx =
            writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
        sqlx::query("UPDATE approvals SET decision='denied' WHERE run_id=$1")
            .bind(RUN)
            .execute(&mut **tx)
            .await?;
        scheduler::refresh_queue_summaries_for_notification_tx(
            &mut tx,
            &InvokeAgentCapacityConfig::default(),
            Utc::now(),
            "command.ResolveApproval",
            17,
        )
        .await?;
        if commit {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
            assert!(scheduler::latest_health_snapshot(&f.pool).await?.is_none());
        }
    }
    let linked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.scheduler_reports r JOIN public.publication_guards g
           ON g.store_id=r.store_id AND g.xmin=r.xmin
          WHERE r.store_id=$1 AND r.revision=1 AND g.relation='control_approvals'
            AND g.facts->>'decision'='denied' AND r.wait_ms=17",
    )
    .bind(&f.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(linked, 1);
    let first = scheduler::latest_health_snapshot(&f.pool).await?.unwrap();
    assert_eq!(first.db_writer_wait_p95_ms, Some(17));
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    assert_eq!(
        scheduler::latest_health_snapshot(&f.pool).await?,
        Some(first)
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn scheduler_start_and_pressure_survive_restart_with_local_connections_held() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.command().await?;
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
    for (id, status, attempt) in [
        (ITEM, "running", 1),
        ("8bbda173-bff0-4777-a2fa-577a11f00006", "pending", 0),
    ] {
        sqlx::query("INSERT INTO work_items(id,kind,status,run_id,payload_json,created_at,scheduled_at,attempt_count)
           VALUES($1,'invoke_agent',$2,$3,json_build_object('provider','codex','stage_execution_id','stage')::text,
             '2025-01-02T03:04:05Z','2025-01-02T03:04:05Z',$4)")
            .bind(id).bind(status).bind(RUN).bind(attempt).execute(&mut **tx).await?;
    }
    crate::session_store::authority::bind_scheduler_claim(&mut **tx,RUN,ITEM).await?;
    tx.commit().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let now = Utc::now();
    let service = scheduler::SchedulerServiceState {
        scope: "run".into(),
        scope_id: RUN.into(),
        last_claimed_work_item_id: Some(ITEM.into()),
        last_served_at: Some(now),
        updated_at: now,
    };
    let cap = InvokeAgentCapacityConfig::default();
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut other = service.clone();
        other.scope_id = "51edc008-4770-4043-8852-3d30a9e33e20".into();
        assert!(scheduler::commit_invoke_start(&f.pool, &other, &cap)
            .await
            .is_err());
        assert!(scheduler::latest_health_snapshot(&f.pool).await?.is_none());
        scheduler::commit_invoke_start(&f.pool, &service, &cap).await?;
        assert_eq!(
            scheduler::get_service_state(&f.pool, "run", RUN).await?,
            Some(service.clone())
        );
        let start = scheduler::latest_health_snapshot(&f.pool).await?.unwrap();
        assert_eq!(start.sustained_backpressure_state, "pending_active");
        assert_eq!((start.queued_count, start.active_agent_executions), (1, 1));
        assert_eq!(
            scheduler::queue_position_hint_by_run(&f.pool, RUN)
                .await?
                .unwrap()
                .queue_position,
            1
        );
        assert_eq!(
            scheduler::list_active_execution_counts_by_provider(&f.pool).await?[0].active_count,
            1
        );
        assert!(
            scheduler::refresh_queue_summaries_for_notification(&f.pool, &cap)
                .await?
                .notification
                .is_some()
        );
        assert!(
            scheduler::refresh_queue_summaries_for_notification(&f.pool, &cap)
                .await?
                .notification
                .is_none()
        );
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    let copies: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM scheduler_service_state)
       +(SELECT COUNT(*) FROM scheduler_health_snapshots)+(SELECT COUNT(*) FROM scheduler_queue_summaries)")
        .fetch_one(&f.pool).await?;
    assert_eq!(copies, 0);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    assert_eq!(
        scheduler::get_service_state(&f.pool, "run", RUN).await?,
        Some(service)
    );
    assert_eq!(
        scheduler::latest_health_snapshot(&f.pool)
            .await?
            .unwrap()
            .sustained_backpressure_state,
        "active"
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn pressure_rollup_survives_local_pool_exhaustion_and_refuses_owner_loss() -> Result<()> {
    use crate::repos::storage_health::{
        insert_write_pressure_snapshot as save, latest_write_pressure_snapshot as latest,
        StorageWritePressureSnapshot,
    };
    let f = Fixture::new().await?;
    let at = Utc::now();
    let make = |at:chrono::DateTime<Utc>, count:i64| StorageWritePressureSnapshot::new(
        at - chrono::Duration::milliseconds(1), at,
        serde_json::json!({"rollup":{"writeTotal": count, "capacity": count}}),
    );
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let mut expired = make(at - chrono::Duration::hours(48), 1);
    expired.created_at = at - chrono::Duration::hours(48);
    let first = make(at, 3);
    let second = make(at, 2);
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        save(&f.pool, &expired).await?;
        save(&f.pool, &first).await?;
        save(&f.pool, &second).await?;
        latest(&f.pool).await
    }).await;
    drop(held);
    let sample = result.context("write pressure stalled on a local reader")??
        .context("missing durable pressure sample")?;
    assert_eq!(sample.id, first.id);
    assert_eq!(sample.payload_json["rollup"]["writeTotal"], 5);
    assert_eq!(sample.payload_json["rollup"]["capacity"], 3);
    assert_eq!(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM public.storage_write_pressure_snapshots WHERE store_id=$1"
    ).bind(&f.id).fetch_one(&f.pg).await?, 1);
    assert_eq!(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM storage_write_pressure_snapshots"
    ).fetch_one(&f.pool).await?, 0);
    let mut oversized = second.clone();
    oversized.payload_json = serde_json::json!({"rollup":{"note":"x".repeat(65_536)}});
    assert!(save(&f.pool, &oversized).await.is_err());
    sqlx::query("UPDATE public.session_stores SET import_sha256=repeat('a',64) WHERE store_id=$1")
        .bind(&f.id).execute(&f.pg).await?;
    assert!(save(&f.pool, &second).await.is_err());
    assert!(latest(&f.pool).await.is_err());
    f.finish().await
}
