use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use sqlx::{Row, Postgres, PgPool, Transaction};

use crate::repos::agent_retry_budget_ledger;
use crate::writer::{
    begin_registered_immediate_transaction, execute_repository_transaction_operation,
    repository_transaction_operation,
};
use domain::provider::{InvokeAgentCapacityConfig, ProviderFamily};

mod inputs;
mod service;
pub use service::last_served_by_run;
pub(crate) mod owner;

pub(crate) const STALE_AFTER_MS: i64 = 60_000;
const SUSTAINED_BACKPRESSURE_THRESHOLD_MS: i64 = 5 * 60_000;
const SUSTAINED_BACKPRESSURE_CLEAR_MS: i64 = 2 * 60_000;
pub(crate) const DB_WRITER_OBSERVATION_LIMIT: i64 = 200;
const COMMAND_LATENCY_OBSERVATION_LIMIT: i64 = 500;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerServiceState {
    pub scope: String,
    pub scope_id: String,
    pub last_served_at: Option<DateTime<Utc>>,
    pub last_claimed_work_item_id: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerQueueSummary {
    pub scope: String,
    pub scope_id: String,
    pub run_id: Option<String>,
    pub stage_execution_id: Option<String>,
    pub provider_family: Option<String>,
    pub top_reason: String,
    pub queued_count: i64,
    pub oldest_queued_age_ms: i64,
    pub global_queue_depth: i64,
    pub stale_after_ms: i64,
    pub updated_at: DateTime<Utc>,
}

impl SchedulerQueueSummary {
    pub fn is_stale_at(&self, now: DateTime<Utc>) -> bool {
        self.updated_at + Duration::milliseconds(self.stale_after_ms) <= now
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerHealthSnapshot {
    pub id: String,
    pub queued_count: i64,
    pub oldest_queued_age_ms: i64,
    pub global_queue_depth: i64,
    pub active_agent_executions: i64,
    pub db_writer_wait_p95_ms: Option<i64>,
    pub command_latency_p95_ms_json: Option<String>,
    pub last_host_interruption_epoch_id: Option<String>,
    pub sustained_backpressure_state: String,
    pub fire_consecutive_snapshots: i64,
    pub clear_consecutive_snapshots: i64,
    pub stale_after_ms: i64,
    pub updated_at: DateTime<Utc>,
}

impl SchedulerHealthSnapshot {
    pub fn is_stale_at(&self, now: DateTime<Utc>) -> bool {
        self.updated_at + Duration::milliseconds(self.stale_after_ms) <= now
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchedulerProviderActiveCount {
    pub provider_family: String,
    pub active_count: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchedulerQueuePositionHint {
    pub scope: String,
    pub scope_id: String,
    pub run_id: Option<String>,
    pub stage_execution_id: Option<String>,
    pub queue_position: i64,
    pub global_queue_depth: i64,
    pub queued_ahead_count: i64,
    pub scoped_queued_count: i64,
    pub oldest_queued_age_ms: i64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HostInterruptionEpoch {
    pub id: String,
    pub kind: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub monotonic_gap_ms: Option<i64>,
    pub wall_clock_gap_ms: Option<i64>,
    pub details_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostInterruptionAffectedExecution {
    pub epoch_id: String,
    pub agent_execution_id: String,
    pub run_id: Option<String>,
    pub stage_execution_id: String,
    pub provider_family: Option<String>,
    pub action: String,
    pub previous_status: String,
    pub settlement_status: String,
    pub cleanup_status: String,
    pub quota_budget_effect: String,
    pub retry_enqueued_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostInterruptionEpochReadback {
    pub epoch: HostInterruptionEpoch,
    pub affected_executions: Vec<HostInterruptionAffectedExecution>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchedulerBackpressureNotification {
    pub run_id: Option<String>,
    pub stage_execution_id: Option<String>,
    pub provider_family: Option<String>,
    pub top_reason: String,
    pub queued_count: i64,
    pub oldest_queued_age_ms: i64,
    pub global_queue_depth: i64,
    pub state: String,
    pub updated_at: DateTime<Utc>,
    pub stale_after_ms: i64,
}

impl SchedulerBackpressureNotification {
    pub fn is_stale_at(&self, now: DateTime<Utc>) -> bool {
        self.updated_at + Duration::milliseconds(self.stale_after_ms) <= now
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RefreshQueueSummariesResult {
    pub notification: Option<SchedulerBackpressureNotification>,
}

/// Commit post-claim fairness and queue/health bookkeeping as one durable unit.
/// The caller has already committed the real Invoke claim. If refresh fails,
/// this unit rolls back all bookkeeping; it does not roll back that claim.
pub async fn commit_invoke_start(
    pool: &PgPool,
    service_state: &SchedulerServiceState,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<()> {
    let key = service_state
        .last_claimed_work_item_id
        .as_deref()
        .filter(|key| !key.is_empty())
        .context("invoke scheduler bookkeeping requires claimed work item id")?;
    if let Some(store) = crate::session_store::get(pool) {
        return owner::refresh(pool, &store, capacity, Some(service_state))
            .await
            .map(|_| ());
    }
    let writer_wait_started_at = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "scheduler.commit_invoke_start",
            crate::write_class::WriteLane::CriticalBarrier,
            format!("scheduler.commit_invoke_start:{key}"),
        ),
        "scheduler.commit_invoke_start",
    )
    .await
    .context("begin invoke scheduler bookkeeping")?;
    let writer_wait_ms = elapsed_millis_i64(writer_wait_started_at);
    upsert_service_state_tx(&mut tx, service_state).await?;
    // Use the real refresh clock immediately before reading the queue snapshot.
    // The logical wait observation records this unit's actual writer admission.
    let now = Utc::now();
    refresh_queue_summaries_for_notification_tx(
        &mut tx,
        capacity,
        now,
        "refresh_queue_summaries",
        writer_wait_ms,
    )
    .await?;
    tx.commit()
        .await
        .context("commit invoke scheduler bookkeeping")?;
    Ok(())
}

pub async fn upsert_service_state(pool: &PgPool, state: &SchedulerServiceState) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "scheduler.upsert_service_state",
            crate::write_class::WriteLane::CriticalBarrier,
            "scheduler.upsert_service_state",
        ),
        "scheduler.upsert_service_state",
    )
    .await?;
    upsert_service_state_tx(&mut tx, state).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn upsert_service_state_tx(
    tx: &mut Transaction<'_, Postgres>,
    state: &SchedulerServiceState,
) -> Result<()> {
    sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS scope, ($2)::text AS scope_id, ($3)::text AS last_served_at, ($4)::text AS last_claimed_work_item_id, ($5)::text AS updated_at
), changed AS (
    UPDATE scheduler_service_state SET last_served_at = excluded.last_served_at, last_claimed_work_item_id = excluded.last_claimed_work_item_id, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (scheduler_service_state.scope=excluded.scope AND scheduler_service_state.scope_id=excluded.scope_id) RETURNING 1
), added AS (
    INSERT INTO scheduler_service_state (scope,scope_id,last_served_at,last_claimed_work_item_id,updated_at)
    SELECT excluded.scope,excluded.scope_id,excluded.last_served_at,excluded.last_claimed_work_item_id,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM scheduler_service_state WHERE (scheduler_service_state.scope=excluded.scope AND scheduler_service_state.scope_id=excluded.scope_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(&state.scope)
    .bind(&state.scope_id)
    .bind(state.last_served_at.map(|value| value.to_rfc3339()))
    .bind(&state.last_claimed_work_item_id)
    .bind(state.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("upsert scheduler service state")?;
    Ok(())
}

pub async fn get_service_state(
    pool: &PgPool,
    scope: &str,
    scope_id: &str,
) -> Result<Option<SchedulerServiceState>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(service::latest(&store, scope, &[scope_id.to_owned()])
            .await?
            .pop());
    }
    read_service_state(&mut *pool.acquire().await?, scope, scope_id).await
}

pub async fn get_service_state_tx(
    tx: &mut Transaction<'_, Postgres>,
    scope: &str,
    scope_id: &str,
) -> Result<Option<SchedulerServiceState>> {
    read_service_state(tx, scope, scope_id).await
}

async fn read_service_state(
    conn: &mut sqlx::PgConnection,
    scope: &str,
    scope_id: &str,
) -> Result<Option<SchedulerServiceState>> {
    let row = sqlx::query(
        r#"SELECT scope, scope_id, last_served_at, last_claimed_work_item_id, updated_at
           FROM scheduler_service_state
           WHERE scope = $1 AND scope_id = $2"#,
    )
    .bind(scope)
    .bind(scope_id)
    .fetch_optional(conn)
    .await
    .context("get scheduler service state")?;

    row.map(parse_service_state_row).transpose()
}

pub async fn list_queue_summaries(pool: &PgPool) -> Result<Vec<SchedulerQueueSummary>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::current(&store).await?.1);
    }
    let rows = sqlx::query(
        r#"SELECT scope, scope_id, run_id, stage_execution_id, provider_family, top_reason,
                  queued_count, oldest_queued_age_ms, global_queue_depth, stale_after_ms, updated_at
           FROM scheduler_queue_summaries
           ORDER BY updated_at DESC, scope ASC, scope_id ASC"#,
    )
    .fetch_all(pool)
    .await
    .context("list scheduler queue summaries")?;

    rows.into_iter().map(parse_queue_summary_row).collect()
}

pub async fn upsert_queue_summary(
    pool: &PgPool,
    summary: &SchedulerQueueSummary,
) -> Result<()> {
    let provider_family = summary.provider_family.as_deref().unwrap_or("");

    if summary.queued_count <= 0 {
        crate::execute_repository_write!(
            pool,
            "scheduler.upsert_queue_summary",
            sqlx::query(
                r#"DELETE FROM scheduler_queue_summaries
               WHERE scope = $1
                 AND scope_id = $2
                 AND provider_family = $3
                 AND top_reason = $4"#,
            )
            .bind(&summary.scope)
            .bind(&summary.scope_id)
            .bind(provider_family)
            .bind(&summary.top_reason)
        )
        .context("clear zero-count scheduler queue summary")?;
        return Ok(());
    }

    crate::execute_repository_write!(
        pool,
        "scheduler.upsert_queue_summary",
        sqlx::query(
            r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS scope, ($2)::text AS scope_id, ($3)::text AS run_id, ($4)::text AS stage_execution_id, ($5)::text AS provider_family, ($6)::text AS top_reason, ($7)::bigint AS queued_count, ($8)::bigint AS oldest_queued_age_ms, ($9)::bigint AS global_queue_depth, ($10)::bigint AS stale_after_ms, ($11)::text AS updated_at
), changed AS (
    UPDATE scheduler_queue_summaries SET run_id = excluded.run_id, stage_execution_id = excluded.stage_execution_id, queued_count = excluded.queued_count, oldest_queued_age_ms = excluded.oldest_queued_age_ms, global_queue_depth = excluded.global_queue_depth, stale_after_ms = excluded.stale_after_ms, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (scheduler_queue_summaries.scope=excluded.scope AND scheduler_queue_summaries.scope_id=excluded.scope_id AND scheduler_queue_summaries.provider_family=excluded.provider_family AND scheduler_queue_summaries.top_reason=excluded.top_reason) RETURNING 1
), added AS (
    INSERT INTO scheduler_queue_summaries (scope,scope_id,run_id,stage_execution_id,provider_family,top_reason,queued_count,oldest_queued_age_ms,global_queue_depth,stale_after_ms,updated_at)
    SELECT excluded.scope,excluded.scope_id,excluded.run_id,excluded.stage_execution_id,excluded.provider_family,excluded.top_reason,excluded.queued_count,excluded.oldest_queued_age_ms,excluded.global_queue_depth,excluded.stale_after_ms,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM scheduler_queue_summaries WHERE (scheduler_queue_summaries.scope=excluded.scope AND scheduler_queue_summaries.scope_id=excluded.scope_id AND scheduler_queue_summaries.provider_family=excluded.provider_family AND scheduler_queue_summaries.top_reason=excluded.top_reason)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
        )
        .bind(&summary.scope)
        .bind(&summary.scope_id)
        .bind(&summary.run_id)
        .bind(&summary.stage_execution_id)
        .bind(provider_family)
        .bind(&summary.top_reason)
        .bind(summary.queued_count)
        .bind(summary.oldest_queued_age_ms)
        .bind(summary.global_queue_depth)
        .bind(summary.stale_after_ms)
        .bind(summary.updated_at.to_rfc3339())
    )
    .context("upsert scheduler queue summary")?;
    Ok(())
}

pub async fn list_queue_summaries_by_run(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<SchedulerQueueSummary>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::current(&store)
            .await?
            .1
            .into_iter()
            .filter(|s| s.run_id.as_deref() == Some(run_id))
            .collect());
    }
    let rows = sqlx::query(
        r#"SELECT scope, scope_id, run_id, stage_execution_id, provider_family, top_reason,
                  queued_count, oldest_queued_age_ms, global_queue_depth, stale_after_ms, updated_at
           FROM scheduler_queue_summaries
           WHERE run_id = $1
           ORDER BY updated_at DESC, scope ASC, scope_id ASC"#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .context("list scheduler queue summaries by run")?;

    rows.into_iter().map(parse_queue_summary_row).collect()
}

pub async fn list_queue_summaries_by_stage(
    pool: &PgPool,
    stage_execution_id: &str,
) -> Result<Vec<SchedulerQueueSummary>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::current(&store)
            .await?
            .1
            .into_iter()
            .filter(|s| s.stage_execution_id.as_deref() == Some(stage_execution_id))
            .collect());
    }
    let rows = sqlx::query(
        r#"SELECT scope, scope_id, run_id, stage_execution_id, provider_family, top_reason,
                  queued_count, oldest_queued_age_ms, global_queue_depth, stale_after_ms, updated_at
           FROM scheduler_queue_summaries
           WHERE stage_execution_id = $1
           ORDER BY updated_at DESC, scope ASC, scope_id ASC"#,
    )
    .bind(stage_execution_id)
    .fetch_all(pool)
    .await
    .context("list scheduler queue summaries by stage")?;

    rows.into_iter().map(parse_queue_summary_row).collect()
}

pub async fn insert_health_snapshot(
    pool: &PgPool,
    snapshot: &SchedulerHealthSnapshot,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "scheduler.insert_health_snapshot",
        sqlx::query(
            r#"INSERT INTO scheduler_health_snapshots
           (id, queued_count, oldest_queued_age_ms, global_queue_depth, active_agent_executions,
            db_writer_wait_p95_ms, command_latency_p95_ms_json, last_host_interruption_epoch_id,
            sustained_backpressure_state, fire_consecutive_snapshots, clear_consecutive_snapshots,
            stale_after_ms, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#,
        )
        .bind(&snapshot.id)
        .bind(snapshot.queued_count)
        .bind(snapshot.oldest_queued_age_ms)
        .bind(snapshot.global_queue_depth)
        .bind(snapshot.active_agent_executions)
        .bind(snapshot.db_writer_wait_p95_ms)
        .bind(&snapshot.command_latency_p95_ms_json)
        .bind(&snapshot.last_host_interruption_epoch_id)
        .bind(&snapshot.sustained_backpressure_state)
        .bind(snapshot.fire_consecutive_snapshots)
        .bind(snapshot.clear_consecutive_snapshots)
        .bind(snapshot.stale_after_ms)
        .bind(snapshot.updated_at.to_rfc3339())
    )
    .context("insert scheduler health snapshot")?;
    Ok(())
}

pub async fn latest_health_snapshot(pool: &PgPool) -> Result<Option<SchedulerHealthSnapshot>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::current(&store).await?.0);
    }
    let row = sqlx::query(
        r#"SELECT id, queued_count, oldest_queued_age_ms, global_queue_depth,
                  active_agent_executions, db_writer_wait_p95_ms, command_latency_p95_ms_json,
                  last_host_interruption_epoch_id, sustained_backpressure_state,
                  fire_consecutive_snapshots, clear_consecutive_snapshots, stale_after_ms, updated_at
           FROM scheduler_health_snapshots
           ORDER BY updated_at DESC
           LIMIT 1"#,
    )
    .fetch_optional(pool)
    .await
    .context("latest scheduler health snapshot")?;

    row.map(parse_health_snapshot_row).transpose()
}

pub async fn latest_backpressure_notification(
    pool: &PgPool,
) -> Result<Option<SchedulerBackpressureNotification>> {
    if let Some(store) = crate::session_store::get(pool) {
        let (snapshot, summaries) = owner::current(&store).await?;
        let selected = select_notification_summary(summaries);
        return Ok(snapshot.map(|s| backpressure_notification_from_parts(&s, selected.as_ref())));
    }
    let Some(snapshot) = latest_health_snapshot(pool).await? else {
        return Ok(None);
    };

    let selected_summary = select_notification_summary(list_queue_summaries(pool).await?);
    Ok(Some(backpressure_notification_from_parts(
        &snapshot,
        selected_summary.as_ref(),
    )))
}

pub async fn record_db_writer_wait_observation(
    pool: &PgPool,
    operation: &str,
    wait_ms: i64,
    observed_at: DateTime<Utc>,
) -> Result<()> {
    let mut op = repository_transaction_operation("scheduler.record_db_writer_wait_observation");
    op.idempotency_key = format!(
        "scheduler:db_writer_wait:{}:{}",
        operation,
        observed_at.timestamp_millis()
    );
    let id = uuid::Uuid::new_v4().to_string();
    let operation = operation.to_string();
    let observed_at = observed_at.to_rfc3339();
    execute_repository_transaction_operation(
        pool,
        op,
        "scheduler.record_db_writer_wait_observation",
        Box::new(move |tx| {
            Box::pin(async move {
                let rows = sqlx::query(
                    r#"INSERT INTO scheduler_db_writer_observations
                   (id, operation, wait_ms, observed_at)
                   VALUES ($1, $2, $3, $4)"#,
                )
                .bind(id)
                .bind(operation)
                .bind(wait_ms.max(0))
                .bind(observed_at)
                .execute(&mut **tx)
                .await?
                .rows_affected() as u32;
                Ok(((), rows))
            })
        }),
    )
    .await
    .context("record scheduler DB writer wait observation")?;
    Ok(())
}

pub async fn latest_db_writer_wait_p95_ms(pool: &PgPool) -> Result<Option<i64>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::current(&store)
            .await?
            .0
            .and_then(|s| s.db_writer_wait_p95_ms));
    }
    let rows = sqlx::query(
        r#"SELECT wait_ms
           FROM scheduler_db_writer_observations
           ORDER BY observed_at DESC
           LIMIT $1"#,
    )
    .bind(DB_WRITER_OBSERVATION_LIMIT)
    .fetch_all(pool)
    .await
    .context("load scheduler DB writer wait observations")?;

    Ok(p95_ms(
        rows.into_iter().map(|row| row.get("wait_ms")).collect(),
    ))
}

pub async fn command_latency_p95_ms_json(pool: &PgPool) -> Result<Option<String>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(owner::observations(&store, Utc::now()).await?.2);
    }
    let rows = sqlx::query(
        r#"SELECT command_type, created_at, completed_at
           FROM command_journal
           WHERE completed_at IS NOT NULL
             AND command_type IN ('ApproveStage', 'RetryStage', 'CancelRun')
           ORDER BY completed_at DESC
           LIMIT $1"#,
    )
    .bind(COMMAND_LATENCY_OBSERVATION_LIMIT)
    .fetch_all(pool)
    .await
    .context("load command latency observations")?;

    command_latency_json_from_rows(rows)
}

pub async fn list_active_execution_counts_by_provider(
    pool: &PgPool,
) -> Result<Vec<SchedulerProviderActiveCount>> {
    let counts = match crate::session_store::get(pool) {
        Some(store) => owner::observations(&store, Utc::now()).await?.1,
        None => ActiveCounts::load(pool).await?,
    };
    Ok(counts
        .by_provider
        .into_iter()
        .map(
            |(provider_family, active_count)| SchedulerProviderActiveCount {
                provider_family,
                active_count,
            },
        )
        .collect())
}

pub async fn queue_position_hint_by_run(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<SchedulerQueuePositionHint>> {
    queue_position_hint_by_scope(pool, QueuePositionScope::Run(run_id)).await
}

pub async fn queue_position_hint_by_stage(
    pool: &PgPool,
    stage_execution_id: &str,
) -> Result<Option<SchedulerQueuePositionHint>> {
    queue_position_hint_by_scope(pool, QueuePositionScope::Stage(stage_execution_id)).await
}

pub async fn insert_host_interruption_epoch(
    pool: &PgPool,
    epoch: &HostInterruptionEpoch,
) -> Result<()> {
    if epoch.kind=="network_migration" {
        if let Some(store)=crate::session_store::get(pool){
            crate::session_store::authority::native::network::record(&store,epoch,None).await?;
            return Ok(());
        }
        anyhow::ensure!(!crate::session_store::bound(pool).await?,"scheduler_owner_required");
    }
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "scheduler.insert_host_interruption_epoch",
    )
    .await?;
    insert_host_interruption_epoch_tx(&mut tx, epoch).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_host_interruption_epoch_tx(
    tx: &mut Transaction<'_, Postgres>,
    epoch: &HostInterruptionEpoch,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO host_interruption_epochs
           (id, kind, started_at, ended_at, monotonic_gap_ms, wall_clock_gap_ms, details_json, created_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
    )
    .bind(&epoch.id)
    .bind(&epoch.kind)
    .bind(epoch.started_at.to_rfc3339())
    .bind(epoch.ended_at.map(|value| value.to_rfc3339()))
    .bind(epoch.monotonic_gap_ms)
    .bind(epoch.wall_clock_gap_ms)
    .bind(&epoch.details_json)
    .bind(epoch.created_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("insert host interruption epoch")?;
    Ok(())
}

pub async fn insert_host_interruption_affected_execution(
    pool: &PgPool,
    affected: &HostInterruptionAffectedExecution,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(
        pool,
        "scheduler.insert_host_interruption_affected_execution",
    )
    .await?;
    insert_host_interruption_affected_execution_tx(&mut tx, affected).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_host_interruption_affected_execution_tx(
    tx: &mut Transaction<'_, Postgres>,
    affected: &HostInterruptionAffectedExecution,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO host_interruption_affected_executions
           (epoch_id, agent_execution_id, run_id, stage_execution_id, provider_family,
            action, previous_status, settlement_status, cleanup_status, quota_budget_effect,
            retry_enqueued_at, created_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)"#,
    )
    .bind(&affected.epoch_id)
    .bind(&affected.agent_execution_id)
    .bind(&affected.run_id)
    .bind(&affected.stage_execution_id)
    .bind(&affected.provider_family)
    .bind(&affected.action)
    .bind(&affected.previous_status)
    .bind(&affected.settlement_status)
    .bind(&affected.cleanup_status)
    .bind(&affected.quota_budget_effect)
    .bind(affected.retry_enqueued_at.map(|value| value.to_rfc3339()))
    .bind(affected.created_at.to_rfc3339())
    .execute(&mut **tx)
    .await
    .context("insert host interruption affected execution")?;
    Ok(())
}

pub async fn settle_host_interruption_affected_execution_tx(
    tx: &mut Transaction<'_, Postgres>,
    affected: &HostInterruptionAffectedExecution,
) -> Result<()> {
    let updated = sqlx::query(
        r#"UPDATE host_interruption_affected_executions
           SET settlement_status = $1, cleanup_status = $2, retry_enqueued_at = $3
           WHERE epoch_id = $4 AND agent_execution_id = $5
             AND settlement_status = 'cleanup_pending' AND cleanup_status = 'pending'"#,
    )
    .bind(&affected.settlement_status)
    .bind(&affected.cleanup_status)
    .bind(affected.retry_enqueued_at.map(|value| value.to_rfc3339()))
    .bind(&affected.epoch_id)
    .bind(&affected.agent_execution_id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    anyhow::ensure!(
        updated == 1,
        "host interruption cleanup fence lost before settlement"
    );
    Ok(())
}

pub async fn list_host_interruption_epochs_by_run(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<HostInterruptionEpochReadback>> {
    let epoch_rows = sqlx::query(
        r#"SELECT DISTINCT e.id, e.kind, e.started_at, e.ended_at, e.monotonic_gap_ms,
                  e.wall_clock_gap_ms, e.details_json, e.created_at
           FROM host_interruption_epochs e
           INNER JOIN host_interruption_affected_executions a ON a.epoch_id = e.id
           WHERE a.run_id = $1
           ORDER BY e.started_at DESC, e.id ASC"#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
    .context("list host interruption epochs by run")?;

    let mut readbacks = Vec::with_capacity(epoch_rows.len());
    for row in epoch_rows {
        let epoch = parse_host_interruption_epoch_row(row)?;
        let affected_rows = sqlx::query(
            r#"SELECT epoch_id, agent_execution_id, run_id, stage_execution_id, provider_family,
                      action, previous_status, settlement_status, cleanup_status,
                      quota_budget_effect, retry_enqueued_at, created_at
               FROM host_interruption_affected_executions
               WHERE epoch_id = $1 AND run_id = $2
               ORDER BY created_at ASC, agent_execution_id ASC"#,
        )
        .bind(&epoch.id)
        .bind(run_id)
        .fetch_all(pool)
        .await
        .context("list host interruption affected executions by epoch and run")?;
        let affected_executions = affected_rows
            .into_iter()
            .map(parse_host_interruption_affected_execution_row)
            .collect::<Result<Vec<_>>>()?;
        readbacks.push(HostInterruptionEpochReadback {
            epoch,
            affected_executions,
        });
    }

    Ok(readbacks)
}

pub async fn list_host_interruption_affected_executions_by_epoch(
    pool: &PgPool,
    epoch_id: &str,
) -> Result<Vec<HostInterruptionAffectedExecution>> {
    let rows = sqlx::query(
        r#"SELECT epoch_id, agent_execution_id, run_id, stage_execution_id, provider_family,
                  action, previous_status, settlement_status, cleanup_status,
                  quota_budget_effect, retry_enqueued_at, created_at
           FROM host_interruption_affected_executions
           WHERE epoch_id = $1
           ORDER BY created_at ASC, agent_execution_id ASC"#,
    )
    .bind(epoch_id)
    .fetch_all(pool)
    .await
    .context("list host interruption affected executions by epoch")?;

    rows.into_iter()
        .map(parse_host_interruption_affected_execution_row)
        .collect()
}

pub async fn refresh_queue_summaries(
    pool: &PgPool,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<()> {
    refresh_queue_summaries_for_notification(pool, capacity)
        .await
        .map(|_| ())
}

pub async fn refresh_queue_summaries_for_notification(
    pool: &PgPool,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<RefreshQueueSummariesResult> {
    if let Some(store) = crate::session_store::get(pool) {
        return owner::refresh(pool, &store, capacity, None).await;
    }
    let now = Utc::now();
    let writer_wait_started_at = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "scheduler.refresh_queue_summaries",
            crate::write_class::WriteLane::CriticalBarrier,
            "scheduler.refresh_queue_summaries",
        ),
        "scheduler.refresh_queue_summaries",
    )
    .await
    .context("begin refresh scheduler queue summaries")?;
    let writer_wait_ms = elapsed_millis_i64(writer_wait_started_at);
    let result = refresh_queue_summaries_for_notification_tx(
        &mut tx,
        capacity,
        now,
        "refresh_queue_summaries",
        writer_wait_ms,
    )
    .await?;
    tx.commit()
        .await
        .context("commit refresh scheduler queue summaries")?;
    Ok(result)
}

pub async fn refresh_queue_summaries_for_notification_tx(
    tx: &mut crate::writer::QueuedTransaction,
    capacity: &InvokeAgentCapacityConfig,
    now: DateTime<Utc>,
    operation: &str,
    writer_wait_ms: i64,
) -> Result<RefreshQueueSummariesResult> {
    let pending = load_pending_invoke_agent_work_tx(tx, now).await?;
    let active = ActiveCounts::load_tx(tx).await?;
    let commands = command_latency_p95_ms_json_tx(tx).await?;
    let epoch = latest_host_interruption_epoch_id_tx(tx).await?;
    if let Some(store) = tx.scheduler_store() {
        let baseline = owner::baseline(&store, writer_wait_ms).await?;
        let (snapshot, summaries, refresh) = summarize(
            &pending,
            &active,
            capacity,
            now,
            baseline.previous,
            baseline.p95,
            commands,
            epoch,
        );
        tx.stage_scheduler(owner::encode(
            baseline.revision,
            &snapshot,
            &summaries,
            operation,
            writer_wait_ms,
            None,
        )?)?;
        return Ok(refresh);
    }
    let previous = latest_health_snapshot_tx(tx).await?;
    sqlx::query("DELETE FROM scheduler_queue_summaries")
        .execute(&mut ***tx)
        .await
        .context("clear scheduler queue summaries")?;
    insert_db_writer_wait_observation_tx(tx, operation, writer_wait_ms, now)
        .await
        .context("record scheduler refresh DB writer wait")?;

    let p95 = db_writer_wait_p95_ms_tx(tx).await?;
    let (snapshot, summaries, refresh) = summarize(
        &pending, &active, capacity, now, previous, p95, commands, epoch,
    );
    for summary in &summaries {
        insert_queue_summary_tx(tx, summary)
            .await
            .context("insert refreshed scheduler queue summary")?;
    }
    insert_health_snapshot_tx(tx, &snapshot)
        .await
        .context("insert refreshed scheduler health snapshot")?;
    Ok(refresh)
}

// Both the historical control and the owner use exactly the same capacity,
// grouping, age, hysteresis and notification rules.
fn summarize(
    pending: &[PendingInvokeAgentWork],
    active: &ActiveCounts,
    capacity: &InvokeAgentCapacityConfig,
    now: DateTime<Utc>,
    previous_snapshot: Option<SchedulerHealthSnapshot>,
    db_writer_wait_p95_ms: Option<i64>,
    command_latency_p95_ms_json: Option<String>,
    last_host_interruption_epoch_id: Option<String>,
) -> (
    SchedulerHealthSnapshot,
    Vec<SchedulerQueueSummary>,
    RefreshQueueSummariesResult,
) {
    let global_queue_depth = pending.len() as i64;
    let mut grouped: BTreeMap<SummaryKey, SummaryAccumulator> = BTreeMap::new();

    for item in pending {
        let reason = top_reason_for_item(item, active, capacity);
        let age_ms = (now - item.scheduled_at).num_milliseconds().max(0);

        let global_key = SummaryKey {
            scope: "global".to_string(),
            scope_id: String::new(),
            run_id: None,
            stage_execution_id: None,
            provider_family: item.provider_family.clone(),
            top_reason: reason.clone(),
        };
        grouped
            .entry(global_key)
            .or_default()
            .add(age_ms, global_queue_depth);

        if let Some(run_id) = item.run_id.clone() {
            let run_key = SummaryKey {
                scope: "run".to_string(),
                scope_id: run_id.clone(),
                run_id: Some(run_id),
                stage_execution_id: None,
                provider_family: item.provider_family.clone(),
                top_reason: reason.clone(),
            };
            grouped
                .entry(run_key)
                .or_default()
                .add(age_ms, global_queue_depth);
        }

        if let Some(stage_execution_id) = item.stage_execution_id.clone() {
            let stage_key = SummaryKey {
                scope: "stage".to_string(),
                scope_id: stage_execution_id.clone(),
                run_id: item.run_id.clone(),
                stage_execution_id: Some(stage_execution_id),
                provider_family: item.provider_family.clone(),
                top_reason: reason,
            };
            grouped
                .entry(stage_key)
                .or_default()
                .add(age_ms, global_queue_depth);
        }
    }

    let mut refreshed_summaries = Vec::with_capacity(grouped.len());
    for (key, accumulator) in grouped {
        let summary = SchedulerQueueSummary {
            scope: key.scope,
            scope_id: key.scope_id,
            run_id: key.run_id,
            stage_execution_id: key.stage_execution_id,
            provider_family: key.provider_family,
            top_reason: key.top_reason,
            queued_count: accumulator.queued_count,
            oldest_queued_age_ms: accumulator.oldest_queued_age_ms,
            global_queue_depth: accumulator.global_queue_depth,
            stale_after_ms: STALE_AFTER_MS,
            updated_at: now,
        };
        refreshed_summaries.push(summary);
    }

    let oldest_queued_age_ms = pending
        .iter()
        .map(|item| (now - item.scheduled_at).num_milliseconds().max(0))
        .max()
        .unwrap_or(0);
    let previous_state = previous_snapshot
        .as_ref()
        .map(|snapshot| snapshot.sustained_backpressure_state.as_str())
        .unwrap_or("clear");
    let hysteresis = next_sustained_backpressure_state(
        previous_snapshot.as_ref(),
        global_queue_depth,
        oldest_queued_age_ms,
    );
    let snapshot = SchedulerHealthSnapshot {
        id: uuid::Uuid::new_v4().to_string(),
        queued_count: global_queue_depth,
        oldest_queued_age_ms,
        global_queue_depth,
        active_agent_executions: active.global,
        db_writer_wait_p95_ms,
        command_latency_p95_ms_json,
        last_host_interruption_epoch_id,
        sustained_backpressure_state: hysteresis.state,
        fire_consecutive_snapshots: hysteresis.fire_consecutive_snapshots,
        clear_consecutive_snapshots: hysteresis.clear_consecutive_snapshots,
        stale_after_ms: STALE_AFTER_MS,
        updated_at: now,
    };
    let notification =
        notification_for_state_transition(previous_state, &snapshot, refreshed_summaries.clone());
    (
        snapshot,
        refreshed_summaries,
        RefreshQueueSummariesResult { notification },
    )
}

async fn latest_host_interruption_epoch_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        r#"SELECT id
           FROM host_interruption_epochs
           ORDER BY started_at DESC, created_at DESC, id ASC
           LIMIT 1"#,
    )
    .fetch_optional(&mut **tx)
    .await
    .context("load latest host interruption epoch id")
}

async fn latest_health_snapshot_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<SchedulerHealthSnapshot>> {
    let row = sqlx::query(
        r#"SELECT id, queued_count, oldest_queued_age_ms, global_queue_depth,
                  active_agent_executions, db_writer_wait_p95_ms, command_latency_p95_ms_json,
                  last_host_interruption_epoch_id, sustained_backpressure_state,
                  fire_consecutive_snapshots, clear_consecutive_snapshots, stale_after_ms, updated_at
           FROM scheduler_health_snapshots
           ORDER BY updated_at DESC
           LIMIT 1"#,
    )
    .fetch_optional(&mut **tx)
    .await
    .context("latest scheduler health snapshot in transaction")?;

    row.map(parse_health_snapshot_row).transpose()
}

async fn insert_queue_summary_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    summary: &SchedulerQueueSummary,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO scheduler_queue_summaries
           (scope, scope_id, run_id, stage_execution_id, provider_family, top_reason,
            queued_count, oldest_queued_age_ms, global_queue_depth, stale_after_ms, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
    )
    .bind(&summary.scope)
    .bind(&summary.scope_id)
    .bind(&summary.run_id)
    .bind(&summary.stage_execution_id)
    .bind(summary.provider_family.as_deref().unwrap_or(""))
    .bind(&summary.top_reason)
    .bind(summary.queued_count)
    .bind(summary.oldest_queued_age_ms)
    .bind(summary.global_queue_depth)
    .bind(summary.stale_after_ms)
    .bind(summary.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_health_snapshot_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    snapshot: &SchedulerHealthSnapshot,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO scheduler_health_snapshots
           (id, queued_count, oldest_queued_age_ms, global_queue_depth, active_agent_executions,
            db_writer_wait_p95_ms, command_latency_p95_ms_json, last_host_interruption_epoch_id,
            sustained_backpressure_state, fire_consecutive_snapshots, clear_consecutive_snapshots,
            stale_after_ms, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#,
    )
    .bind(&snapshot.id)
    .bind(snapshot.queued_count)
    .bind(snapshot.oldest_queued_age_ms)
    .bind(snapshot.global_queue_depth)
    .bind(snapshot.active_agent_executions)
    .bind(snapshot.db_writer_wait_p95_ms)
    .bind(&snapshot.command_latency_p95_ms_json)
    .bind(&snapshot.last_host_interruption_epoch_id)
    .bind(&snapshot.sustained_backpressure_state)
    .bind(snapshot.fire_consecutive_snapshots)
    .bind(snapshot.clear_consecutive_snapshots)
    .bind(snapshot.stale_after_ms)
    .bind(snapshot.updated_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_db_writer_wait_observation_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    operation: &str,
    wait_ms: i64,
    observed_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO scheduler_db_writer_observations
           (id, operation, wait_ms, observed_at)
           VALUES ($1, $2, $3, $4)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(operation)
    .bind(wait_ms.max(0))
    .bind(observed_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn db_writer_wait_p95_ms_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<i64>> {
    let rows = sqlx::query(
        r#"SELECT wait_ms
           FROM scheduler_db_writer_observations
           ORDER BY observed_at DESC
           LIMIT $1"#,
    )
    .bind(DB_WRITER_OBSERVATION_LIMIT)
    .fetch_all(&mut **tx)
    .await
    .context("load scheduler DB writer wait observations")?;

    Ok(p95_ms(
        rows.into_iter().map(|row| row.get("wait_ms")).collect(),
    ))
}

async fn command_latency_p95_ms_json_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<String>> {
    let rows = sqlx::query(
        r#"SELECT command_type, created_at, completed_at
           FROM command_journal
           WHERE completed_at IS NOT NULL
             AND command_type IN ('ApproveStage', 'RetryStage', 'CancelRun')
           ORDER BY completed_at DESC
           LIMIT $1"#,
    )
    .bind(COMMAND_LATENCY_OBSERVATION_LIMIT)
    .fetch_all(&mut **tx)
    .await
    .context("load command latency observations")?;

    command_latency_json_from_rows(rows)
}

#[derive(Clone, Debug)]
struct PendingInvokeAgentWork {
    run_id: Option<String>,
    stage_execution_id: Option<String>,
    provider_family: Option<String>,
    model: Option<String>,
    scheduled_at: DateTime<Utc>,
    requires_xcode_mcp: bool,
    startup_recovery_requeued: bool,
}

#[derive(Clone, Debug)]
struct QueuePositionCandidate {
    run_id: Option<String>,
    stage_execution_id: Option<String>,
    scheduled_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug)]
enum QueuePositionScope<'a> {
    Run(&'a str),
    Stage(&'a str),
}

impl QueuePositionScope<'_> {
    fn scope_name(&self) -> &'static str {
        match self {
            Self::Run(_) => "run",
            Self::Stage(_) => "stage",
        }
    }

    fn scope_id(&self) -> &str {
        match self {
            Self::Run(run_id) => run_id,
            Self::Stage(stage_execution_id) => stage_execution_id,
        }
    }

    fn matches(&self, candidate: &QueuePositionCandidate) -> bool {
        match self {
            Self::Run(run_id) => candidate.run_id.as_deref() == Some(*run_id),
            Self::Stage(stage_execution_id) => {
                candidate.stage_execution_id.as_deref() == Some(*stage_execution_id)
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SummaryKey {
    scope: String,
    scope_id: String,
    run_id: Option<String>,
    stage_execution_id: Option<String>,
    provider_family: Option<String>,
    top_reason: String,
}

#[derive(Clone, Debug, Default)]
struct SummaryAccumulator {
    queued_count: i64,
    oldest_queued_age_ms: i64,
    global_queue_depth: i64,
}

impl SummaryAccumulator {
    fn add(&mut self, age_ms: i64, global_queue_depth: i64) {
        self.queued_count += 1;
        self.oldest_queued_age_ms = self.oldest_queued_age_ms.max(age_ms);
        self.global_queue_depth = global_queue_depth;
    }
}

#[derive(Clone, Debug, Default)]
struct ActiveCounts {
    global: i64,
    xcode_mcp: i64,
    by_run: BTreeMap<String, i64>,
    by_provider: BTreeMap<String, i64>,
    provider_quota_wait_scopes: BTreeSet<String>,
}

impl ActiveCounts {
    async fn load(pool: &PgPool) -> Result<Self> {
        let mut counts = Self::default();
        let now = Utc::now();
        agent_retry_budget_ledger::mark_elapsed_provider_quota_waits(pool, now).await?;

        let global_agent_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_executions WHERE status = 'running'")
                .fetch_one(pool)
                .await
                .context("count running agent executions")?;
        counts.global = global_agent_count;

        let provider_rows = sqlx::query(
            r#"SELECT COALESCE(provider_family, '') AS provider_family, COUNT(*) AS count
               FROM agent_executions
               WHERE status = 'running'
               GROUP BY COALESCE(provider_family, '')"#,
        )
        .fetch_all(pool)
        .await
        .context("count running agent executions by provider")?;
        for row in provider_rows {
            let provider_family: String = row.get("provider_family");
            if !provider_family.is_empty() {
                counts
                    .by_provider
                    .insert(provider_family, row.get::<i64, _>("count"));
            }
        }

        let run_rows = sqlx::query(
            r#"SELECT se.run_id AS run_id, COUNT(*) AS count
               FROM agent_executions ae
               JOIN stage_executions se ON se.id = ae.stage_execution_id
               WHERE ae.status = 'running'
               GROUP BY se.run_id"#,
        )
        .fetch_all(pool)
        .await
        .context("count running agent executions by run")?;
        for row in run_rows {
            counts
                .by_run
                .insert(row.get("run_id"), row.get::<i64, _>("count"));
        }

        let running_work = load_running_invoke_agent_work(pool).await?;
        let mut running_work_by_run = BTreeMap::new();
        let mut running_work_by_provider = BTreeMap::new();
        counts.global = counts.global.max(running_work.len() as i64);
        for item in running_work {
            if item.requires_xcode_mcp {
                counts.xcode_mcp += 1;
            }
            if let Some(run_id) = item.run_id {
                *running_work_by_run.entry(run_id).or_insert(0) += 1;
            }
            if let Some(provider_family) = item.provider_family {
                *running_work_by_provider.entry(provider_family).or_insert(0) += 1;
            }
        }
        for (run_id, count) in running_work_by_run {
            let entry = counts.by_run.entry(run_id).or_insert(0);
            *entry = (*entry).max(count);
        }
        for (provider_family, count) in running_work_by_provider {
            let entry = counts.by_provider.entry(provider_family).or_insert(0);
            *entry = (*entry).max(count);
        }
        counts.provider_quota_wait_scopes = load_provider_quota_wait_scopes(pool, now).await?;

        Ok(counts)
    }

    async fn load_tx(tx: &mut Transaction<'_, Postgres>) -> Result<Self> {
        let mut counts = Self::default();
        let now = Utc::now();
        agent_retry_budget_ledger::mark_elapsed_provider_quota_waits_tx(tx, now).await?;

        let global_agent_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_executions WHERE status = 'running'")
                .fetch_one(&mut **tx)
                .await
                .context("count running agent executions")?;
        counts.global = global_agent_count;

        let provider_rows = sqlx::query(
            r#"SELECT COALESCE(provider_family, '') AS provider_family, COUNT(*) AS count
               FROM agent_executions
               WHERE status = 'running'
               GROUP BY COALESCE(provider_family, '')"#,
        )
        .fetch_all(&mut **tx)
        .await
        .context("count running agent executions by provider")?;
        for row in provider_rows {
            let provider_family: String = row.get("provider_family");
            if !provider_family.is_empty() {
                counts
                    .by_provider
                    .insert(provider_family, row.get::<i64, _>("count"));
            }
        }

        let run_rows = sqlx::query(
            r#"SELECT se.run_id AS run_id, COUNT(*) AS count
               FROM agent_executions ae
               JOIN stage_executions se ON se.id = ae.stage_execution_id
               WHERE ae.status = 'running'
               GROUP BY se.run_id"#,
        )
        .fetch_all(&mut **tx)
        .await
        .context("count running agent executions by run")?;
        for row in run_rows {
            counts
                .by_run
                .insert(row.get("run_id"), row.get::<i64, _>("count"));
        }

        let running_work = load_running_invoke_agent_work_tx(tx).await?;
        let mut running_work_by_run = BTreeMap::new();
        let mut running_work_by_provider = BTreeMap::new();
        counts.global = counts.global.max(running_work.len() as i64);
        for item in running_work {
            if item.requires_xcode_mcp {
                counts.xcode_mcp += 1;
            }
            if let Some(run_id) = item.run_id {
                *running_work_by_run.entry(run_id).or_insert(0) += 1;
            }
            if let Some(provider_family) = item.provider_family {
                *running_work_by_provider.entry(provider_family).or_insert(0) += 1;
            }
        }
        for (run_id, count) in running_work_by_run {
            let entry = counts.by_run.entry(run_id).or_insert(0);
            *entry = (*entry).max(count);
        }
        for (provider_family, count) in running_work_by_provider {
            let entry = counts.by_provider.entry(provider_family).or_insert(0);
            *entry = (*entry).max(count);
        }
        counts.provider_quota_wait_scopes = load_provider_quota_wait_scopes_tx(tx, now).await?;

        Ok(counts)
    }
}

async fn load_provider_quota_wait_scopes(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> Result<BTreeSet<String>> {
    let rows = sqlx::query(
        r#"SELECT DISTINCT COALESCE(ae.provider_family, ae.provider) AS provider_family,
                  lower(nullif(trim(ae.model), '')) AS model
           FROM agent_retry_budget_ledger ledger
           INNER JOIN agent_executions ae ON ae.id = ledger.agent_execution_id
           WHERE ledger.failure_kind = 'provider_quota'
             AND ledger.normal_budget_consumed = 0
             AND ledger.state = 'waiting_for_reset'
             AND ledger.retry_after IS NOT NULL
             AND ledger.retry_after > $1"#,
    )
    .bind(now.to_rfc3339())
    .fetch_all(pool)
    .await
    .context("load provider quota wait families")?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let provider_family: String = row.get("provider_family");
            let model: Option<String> = row.get("model");
            (!provider_family.is_empty())
                .then(|| provider_quota_wait_scope_key(&provider_family, model.as_deref()))
        })
        .collect())
}

async fn load_provider_quota_wait_scopes_tx(
    tx: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
) -> Result<BTreeSet<String>> {
    let rows = sqlx::query(
        r#"SELECT DISTINCT COALESCE(ae.provider_family, ae.provider) AS provider_family,
                  lower(nullif(trim(ae.model), '')) AS model
           FROM agent_retry_budget_ledger ledger
           INNER JOIN agent_executions ae ON ae.id = ledger.agent_execution_id
           WHERE ledger.failure_kind = 'provider_quota'
             AND ledger.normal_budget_consumed = 0
             AND ledger.state = 'waiting_for_reset'
             AND ledger.retry_after IS NOT NULL
             AND ledger.retry_after > $1"#,
    )
    .bind(now.to_rfc3339())
    .fetch_all(&mut **tx)
    .await
    .context("load provider quota wait families")?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let provider_family: String = row.get("provider_family");
            let model: Option<String> = row.get("model");
            (!provider_family.is_empty())
                .then(|| provider_quota_wait_scope_key(&provider_family, model.as_deref()))
        })
        .collect())
}

fn provider_quota_wait_scope_key(provider_family: &str, model: Option<&str>) -> String {
    let normalized_model = model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "*".to_string());
    format!("{provider_family}::{normalized_model}")
}

fn top_reason_for_item(
    item: &PendingInvokeAgentWork,
    active: &ActiveCounts,
    capacity: &InvokeAgentCapacityConfig,
) -> String {
    if item.startup_recovery_requeued {
        return "startup_recovery_backpressure".to_string();
    }

    if item.requires_xcode_mcp && active.xcode_mcp >= capacity.xcode_mcp_active_invocations as i64 {
        return "xcode_mcp_capacity".to_string();
    }

    if let Some(run_id) = item.run_id.as_deref() {
        if active.by_run.get(run_id).copied().unwrap_or(0)
            >= capacity.per_run_active_agent_executions as i64
        {
            return "run_capacity".to_string();
        }
    }

    if let Some(provider_family) = item.provider_family.as_deref() {
        if active
            .provider_quota_wait_scopes
            .contains(&provider_quota_wait_scope_key(provider_family, None))
            || active
                .provider_quota_wait_scopes
                .contains(&provider_quota_wait_scope_key(
                    provider_family,
                    item.model.as_deref(),
                ))
        {
            return "provider_quota_wait".to_string();
        }
        if let Ok(family) = provider_family.parse::<ProviderFamily>() {
            if active
                .by_provider
                .get(provider_family)
                .copied()
                .unwrap_or(0)
                >= capacity.provider_cap(family) as i64
            {
                return "provider_capacity".to_string();
            }
        }
    }

    if active.global >= capacity.global_active_agent_executions as i64 {
        return "global_capacity".to_string();
    }

    "queued".to_string()
}

pub(crate) struct BackpressureHysteresis {
    pub(crate) state: String,
    pub(crate) fire_consecutive_snapshots: i64,
    pub(crate) clear_consecutive_snapshots: i64,
}

pub(crate) fn next_sustained_backpressure_state(
    previous_snapshot: Option<&SchedulerHealthSnapshot>,
    queued_count: i64,
    oldest_queued_age_ms: i64,
) -> BackpressureHysteresis {
    let pressure_high =
        queued_count > 0 && oldest_queued_age_ms >= SUSTAINED_BACKPRESSURE_THRESHOLD_MS;
    let pressure_clear =
        queued_count == 0 || oldest_queued_age_ms < SUSTAINED_BACKPRESSURE_CLEAR_MS;
    let previous_state = previous_snapshot
        .map(|snapshot| snapshot.sustained_backpressure_state.as_str())
        .unwrap_or("clear");
    let previous_fire = previous_snapshot
        .map(|snapshot| snapshot.fire_consecutive_snapshots)
        .unwrap_or(0);
    let previous_clear = previous_snapshot
        .map(|snapshot| snapshot.clear_consecutive_snapshots)
        .unwrap_or(0);

    if pressure_high {
        let fire_consecutive_snapshots = if matches!(previous_state, "pending_active" | "active") {
            (previous_fire + 1).min(2)
        } else {
            1
        };
        let state = if fire_consecutive_snapshots >= 2 {
            "active"
        } else {
            "pending_active"
        };
        BackpressureHysteresis {
            state: state.to_string(),
            fire_consecutive_snapshots,
            clear_consecutive_snapshots: 0,
        }
    } else if pressure_clear {
        if matches!(previous_state, "active" | "pending_clear") {
            let clear_consecutive_snapshots = (previous_clear + 1).min(2);
            let state = if clear_consecutive_snapshots >= 2 {
                "clear"
            } else {
                "pending_clear"
            };
            BackpressureHysteresis {
                state: state.to_string(),
                fire_consecutive_snapshots: 0,
                clear_consecutive_snapshots,
            }
        } else {
            BackpressureHysteresis {
                state: "clear".to_string(),
                fire_consecutive_snapshots: 0,
                clear_consecutive_snapshots: 2,
            }
        }
    } else {
        if matches!(previous_state, "active" | "pending_clear") {
            BackpressureHysteresis {
                state: "active".to_string(),
                fire_consecutive_snapshots: 2,
                clear_consecutive_snapshots: 0,
            }
        } else {
            BackpressureHysteresis {
                state: "clear".to_string(),
                fire_consecutive_snapshots: 0,
                clear_consecutive_snapshots: 0,
            }
        }
    }
}

fn select_notification_summary(
    summaries: Vec<SchedulerQueueSummary>,
) -> Option<SchedulerQueueSummary> {
    summaries.into_iter().max_by(|left, right| {
        reason_priority(&left.top_reason)
            .cmp(&reason_priority(&right.top_reason))
            .then_with(|| left.oldest_queued_age_ms.cmp(&right.oldest_queued_age_ms))
            .then_with(|| left.queued_count.cmp(&right.queued_count))
            .then_with(|| scope_priority(&left.scope).cmp(&scope_priority(&right.scope)))
            .then_with(|| right.scope_id.cmp(&left.scope_id))
    })
}

fn reason_priority(reason: &str) -> i64 {
    match reason {
        "provider_quota_wait" => 7,
        "xcode_mcp_capacity" => 6,
        "run_capacity" => 5,
        "provider_capacity" => 4,
        "global_capacity" => 3,
        "startup_recovery_backpressure" => 2,
        "db_writer_capacity" => 1,
        _ => 0,
    }
}

fn scope_priority(scope: &str) -> i64 {
    match scope {
        "stage" => 2,
        "run" => 1,
        _ => 0,
    }
}

fn backpressure_notification_from_parts(
    snapshot: &SchedulerHealthSnapshot,
    summary: Option<&SchedulerQueueSummary>,
) -> SchedulerBackpressureNotification {
    SchedulerBackpressureNotification {
        run_id: summary.and_then(|value| value.run_id.clone()),
        stage_execution_id: summary.and_then(|value| value.stage_execution_id.clone()),
        provider_family: summary.and_then(|value| value.provider_family.clone()),
        top_reason: summary
            .map(|value| value.top_reason.clone())
            .unwrap_or_else(|| "clear".to_string()),
        queued_count: summary
            .map(|value| value.queued_count)
            .unwrap_or(snapshot.queued_count),
        oldest_queued_age_ms: snapshot.oldest_queued_age_ms,
        global_queue_depth: snapshot.global_queue_depth,
        state: snapshot.sustained_backpressure_state.clone(),
        updated_at: snapshot.updated_at,
        stale_after_ms: snapshot.stale_after_ms,
    }
}

fn notification_for_state_transition(
    previous_state: &str,
    snapshot: &SchedulerHealthSnapshot,
    summaries: Vec<SchedulerQueueSummary>,
) -> Option<SchedulerBackpressureNotification> {
    let next_state = snapshot.sustained_backpressure_state.as_str();
    let crossed_notification_boundary = (next_state == "active"
        && previous_state == "pending_active"
        && snapshot.fire_consecutive_snapshots >= 2)
        || (next_state == "clear"
            && previous_state == "pending_clear"
            && snapshot.clear_consecutive_snapshots >= 2);
    if !crossed_notification_boundary {
        return None;
    }

    let selected_summary = select_notification_summary(summaries);
    Some(backpressure_notification_from_parts(
        snapshot,
        selected_summary.as_ref(),
    ))
}

async fn load_pending_invoke_agent_work_tx(
    tx: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
) -> Result<Vec<PendingInvokeAgentWork>> {
    let rows = sqlx::query(
        r#"SELECT payload_json, run_id, scheduled_at
           FROM work_items
           WHERE kind = 'invoke_agent' AND status = 'pending' AND scheduled_at <= $1
           ORDER BY scheduled_at ASC, rowid ASC"#,
    )
    .bind(now.to_rfc3339())
    .fetch_all(&mut **tx)
    .await
    .context("load pending InvokeAgent work for scheduler summaries")?;

    rows.into_iter().map(parse_invoke_agent_work_row).collect()
}

async fn queue_position_hint_by_scope(
    pool: &PgPool,
    scope: QueuePositionScope<'_>,
) -> Result<Option<SchedulerQueuePositionHint>> {
    let now = Utc::now();
    let rows: Vec<QueuePositionCandidate> = if let Some(store) = crate::session_store::get(pool) {
        owner::observations(&store, now)
            .await?
            .0
            .into_iter()
            .map(|item| QueuePositionCandidate {
                run_id: item.run_id,
                stage_execution_id: item.stage_execution_id,
                scheduled_at: item.scheduled_at,
            })
            .collect()
    } else {
        sqlx::query(
            r#"SELECT payload_json, run_id, scheduled_at
           FROM work_items
           WHERE kind = 'invoke_agent' AND status = 'pending' AND scheduled_at <= $1
           ORDER BY scheduled_at ASC, rowid ASC"#,
        )
        .bind(now.to_rfc3339())
        .fetch_all(pool)
        .await
        .context("load pending InvokeAgent queue for position hint")?
        .into_iter()
        .map(parse_queue_position_candidate_row)
        .collect::<Result<_>>()?
    };

    let global_queue_depth = rows.len() as i64;
    let mut first_position = None;
    let mut scoped_queued_count = 0_i64;
    let mut oldest_queued_age_ms = 0_i64;
    let mut run_id = None;
    let mut stage_execution_id = None;

    for (index, candidate) in rows.into_iter().enumerate() {
        if !scope.matches(&candidate) {
            continue;
        }

        let age_ms = (now - candidate.scheduled_at).num_milliseconds().max(0);
        oldest_queued_age_ms = oldest_queued_age_ms.max(age_ms);
        scoped_queued_count += 1;
        run_id = run_id.or(candidate.run_id.clone());
        stage_execution_id = stage_execution_id.or(candidate.stage_execution_id.clone());
        first_position.get_or_insert(index as i64 + 1);
    }

    let Some(queue_position) = first_position else {
        return Ok(None);
    };

    Ok(Some(SchedulerQueuePositionHint {
        scope: scope.scope_name().to_string(),
        scope_id: scope.scope_id().to_string(),
        run_id,
        stage_execution_id,
        queue_position,
        global_queue_depth,
        queued_ahead_count: queue_position - 1,
        scoped_queued_count,
        oldest_queued_age_ms,
        updated_at: now,
    }))
}

async fn load_running_invoke_agent_work(pool: &PgPool) -> Result<Vec<PendingInvokeAgentWork>> {
    let rows = sqlx::query(
        r#"SELECT payload_json, run_id, scheduled_at
           FROM work_items
           WHERE kind = 'invoke_agent' AND status = 'running'"#,
    )
    .fetch_all(pool)
    .await
    .context("load running InvokeAgent work for scheduler active counts")?;

    rows.into_iter().map(parse_invoke_agent_work_row).collect()
}

async fn load_running_invoke_agent_work_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<PendingInvokeAgentWork>> {
    let rows = sqlx::query(
        r#"SELECT payload_json, run_id, scheduled_at
           FROM work_items
           WHERE kind = 'invoke_agent' AND status = 'running'"#,
    )
    .fetch_all(&mut **tx)
    .await
    .context("load running InvokeAgent work for scheduler active counts")?;

    rows.into_iter().map(parse_invoke_agent_work_row).collect()
}

fn parse_queue_position_candidate_row(
    row: sqlx::postgres::PgRow,
) -> Result<QueuePositionCandidate> {
    let payload_json: String = row.get("payload_json");
    let payload: serde_json::Value =
        serde_json::from_str(&payload_json).context("parse InvokeAgent work payload")?;
    let stage_execution_id = payload["stage_execution_id"].as_str().map(String::from);
    let scheduled_at = parse_datetime(row.get("scheduled_at"))?;

    Ok(QueuePositionCandidate {
        run_id: row.get("run_id"),
        stage_execution_id,
        scheduled_at,
    })
}

fn parse_invoke_agent_work_row(row: sqlx::postgres::PgRow) -> Result<PendingInvokeAgentWork> {
    parse_invoke_agent_work(
        row.get("payload_json"),
        row.get("run_id"),
        row.get("scheduled_at"),
    )
}

fn parse_invoke_agent_work(
    payload_json: &str,
    run_id: Option<String>,
    scheduled_at: &str,
) -> Result<PendingInvokeAgentWork> {
    let payload: serde_json::Value =
        serde_json::from_str(payload_json).context("parse InvokeAgent work payload")?;
    let provider_family = payload["provider"]
        .as_str()
        .and_then(ProviderFamily::canonicalize_known_alias);
    let model = payload["model"].as_str().map(str::to_string);
    let stage_execution_id = payload["stage_execution_id"].as_str().map(String::from);
    let scheduled_at = parse_datetime(scheduled_at.into())?;

    Ok(PendingInvokeAgentWork {
        run_id,
        stage_execution_id,
        provider_family,
        model,
        scheduled_at,
        requires_xcode_mcp: invoke_payload_requires_xcode_mcp(&payload),
        startup_recovery_requeued: payload.get("p061_startup_recovery").is_some(),
    })
}

fn invoke_payload_requires_xcode_mcp(payload: &serde_json::Value) -> bool {
    payload
        .get("xcode_broker_required")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || payload
            .get("xcode_shim_injection_signal")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || payload
            .get("requires_xcode_host_execution")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || payload
            .get("requested_mcp_server_ids")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|servers| {
                servers
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .any(|server| server == "xcode" || server == "xcode_broker")
            })
}

fn parse_service_state_row(row: sqlx::postgres::PgRow) -> Result<SchedulerServiceState> {
    Ok(SchedulerServiceState {
        scope: row.get("scope"),
        scope_id: row.get("scope_id"),
        last_served_at: parse_optional_datetime(row.get("last_served_at"))?,
        last_claimed_work_item_id: row.get("last_claimed_work_item_id"),
        updated_at: parse_datetime(row.get("updated_at"))?,
    })
}

fn parse_queue_summary_row(row: sqlx::postgres::PgRow) -> Result<SchedulerQueueSummary> {
    let provider_family: String = row.get("provider_family");
    Ok(SchedulerQueueSummary {
        scope: row.get("scope"),
        scope_id: row.get("scope_id"),
        run_id: row.get("run_id"),
        stage_execution_id: row.get("stage_execution_id"),
        provider_family: if provider_family.is_empty() {
            None
        } else {
            Some(provider_family)
        },
        top_reason: row.get("top_reason"),
        queued_count: row.get("queued_count"),
        oldest_queued_age_ms: row.get("oldest_queued_age_ms"),
        global_queue_depth: row.get("global_queue_depth"),
        stale_after_ms: row.get("stale_after_ms"),
        updated_at: parse_datetime(row.get("updated_at"))?,
    })
}

fn parse_health_snapshot_row(row: sqlx::postgres::PgRow) -> Result<SchedulerHealthSnapshot> {
    Ok(SchedulerHealthSnapshot {
        id: row.get("id"),
        queued_count: row.get("queued_count"),
        oldest_queued_age_ms: row.get("oldest_queued_age_ms"),
        global_queue_depth: row.get("global_queue_depth"),
        active_agent_executions: row.get("active_agent_executions"),
        db_writer_wait_p95_ms: row.get("db_writer_wait_p95_ms"),
        command_latency_p95_ms_json: row.get("command_latency_p95_ms_json"),
        last_host_interruption_epoch_id: row.get("last_host_interruption_epoch_id"),
        sustained_backpressure_state: row.get("sustained_backpressure_state"),
        fire_consecutive_snapshots: row.get("fire_consecutive_snapshots"),
        clear_consecutive_snapshots: row.get("clear_consecutive_snapshots"),
        stale_after_ms: row.get("stale_after_ms"),
        updated_at: parse_datetime(row.get("updated_at"))?,
    })
}

fn parse_host_interruption_epoch_row(
    row: sqlx::postgres::PgRow,
) -> Result<HostInterruptionEpoch> {
    Ok(HostInterruptionEpoch {
        id: row.get("id"),
        kind: row.get("kind"),
        started_at: parse_datetime(row.get("started_at"))?,
        ended_at: parse_optional_datetime(row.get("ended_at"))?,
        monotonic_gap_ms: row.get("monotonic_gap_ms"),
        wall_clock_gap_ms: row.get("wall_clock_gap_ms"),
        details_json: row.get("details_json"),
        created_at: parse_datetime(row.get("created_at"))?,
    })
}

fn parse_host_interruption_affected_execution_row(
    row: sqlx::postgres::PgRow,
) -> Result<HostInterruptionAffectedExecution> {
    Ok(HostInterruptionAffectedExecution {
        epoch_id: row.get("epoch_id"),
        agent_execution_id: row.get("agent_execution_id"),
        run_id: row.get("run_id"),
        stage_execution_id: row.get("stage_execution_id"),
        provider_family: row.get("provider_family"),
        action: row.get("action"),
        previous_status: row.get("previous_status"),
        settlement_status: row.get("settlement_status"),
        cleanup_status: row.get("cleanup_status"),
        quota_budget_effect: row.get("quota_budget_effect"),
        retry_enqueued_at: parse_optional_datetime(row.get("retry_enqueued_at"))?,
        created_at: parse_datetime(row.get("created_at"))?,
    })
}

fn command_latency_json_from_rows(rows: Vec<sqlx::postgres::PgRow>) -> Result<Option<String>> {
    command_latency_json(
        rows.into_iter()
            .filter_map(|row| {
                let completed: Option<String> = row.get("completed_at");
                Some((row.get("command_type"), row.get("created_at"), completed?))
            })
            .collect(),
    )
}

fn command_latency_json(rows: Vec<(String, String, String)>) -> Result<Option<String>> {
    let mut grouped: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (command_type, created_at, completed_at) in rows {
        let Some(label) = command_latency_label(&command_type) else {
            continue;
        };
        let created_at = parse_datetime(created_at)?;
        let completed_at = parse_datetime(completed_at)?;
        let latency_ms = (completed_at - created_at).num_milliseconds().max(0);
        grouped
            .entry(label.to_string())
            .or_default()
            .push(latency_ms);
    }

    let mut summary = BTreeMap::new();
    for (command_type, values) in grouped {
        if let Some(p95) = p95_ms(values) {
            summary.insert(command_type, p95);
        }
    }

    if summary.is_empty() {
        return Ok(None);
    }

    Ok(Some(serde_json::to_string(&summary)?))
}

fn command_latency_label(command_type: &str) -> Option<&'static str> {
    match command_type {
        "ApproveStage" => Some("approve_stage"),
        "RetryStage" => Some("retry_stage"),
        "CancelRun" => Some("cancel_run"),
        _ => None,
    }
}

pub(crate) fn p95_ms(mut values: Vec<i64>) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let rank = ((values.len() * 95).div_ceil(100)).max(1);
    values.get(rank - 1).copied()
}

fn elapsed_millis_i64(started_at: Instant) -> i64 {
    i64::try_from(started_at.elapsed().as_millis()).unwrap_or(i64::MAX)
}

fn parse_optional_datetime(value: Option<String>) -> Result<Option<DateTime<Utc>>> {
    value.map(parse_datetime).transpose()
}

fn parse_datetime(value: String) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(&value)
        .context("parse scheduler datetime")?
        .with_timezone(&Utc))
}
