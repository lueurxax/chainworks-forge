use std::future::Future;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use domain::ids::RunId;
use futures_util::{stream, StreamExt};
use serde::Serialize;
use sqlx::{Row, Postgres, PgPool, Transaction};
use tracing::info;

use super::{artifact_contracts, projection_invalidation};
use crate::writer::{
    execute_repository_transaction_operation, repository_transaction_operation, TransactionWork,
};

pub(crate) mod operator;
#[cfg(test)]
mod operator_tests;
pub(crate) mod postgres;
pub(crate) mod artifact_readback;
#[cfg(test)]
mod postgres_tests;

const RUN_SUMMARY_KEY: &str = "run_summary:upsert";
const STAGE_SUMMARIES_KEY: &str = "stage_summaries";
const APPROVAL_INBOX_KEY: &str = "approval_inbox";
const ARTIFACT_INDEX_KEY: &str = "artifact_index";
const ARTIFACT_NOISE_KEY: &str = "artifact_noise";

fn run_projection_key(run: &str, part: &str) -> String {
    format!("run:{run}:projection:{part}")
}

async fn execute_projection_write(
    pool: &PgPool,
    operation_name: &'static str,
    idempotency_key: impl Into<String>,
    work: TransactionWork<()>,
) -> Result<()> {
    let mut op = repository_transaction_operation(operation_name);
    op.idempotency_key = idempotency_key.into();
    op.observed_at = Some(Utc::now().timestamp_millis().max(0) as u64);
    execute_repository_transaction_operation(pool, op, operation_name, work).await
}

const PROJECTION_REBUILD_STACK_BYTES: usize = 16 * 1024 * 1024;

async fn run_projection_rebuild_on_dedicated_stack<F, Fut, T>(
    name: &'static str,
    future: F,
) -> Result<T>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    let start = std::time::Instant::now();
    // SQLx returns pooled connections in tasks spawned on the current runtime.
    // Keep those tasks on the caller's runtime when the dedicated stack exits.
    let runtime = tokio::runtime::Handle::current();
    let owner = crate::writer::owner::capture_current();
    let res = tokio::task::spawn_blocking(move || {
        let worker = std::thread::Builder::new()
            .name(format!("projection-rebuild-{name}"))
            .stack_size(PROJECTION_REBUILD_STACK_BYTES)
            .spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.block_on(crate::writer::owner::with_cancellable_context(owner, future()))
                }))
            })
            .with_context(|| format!("spawn projection rebuild worker for {name}"))?;

        match worker.join() {
            Ok(Ok(result)) => result,
            Ok(Err(payload)) => Err(anyhow!(
                "projection rebuild {name} panicked: {}",
                panic_payload_to_string(payload)
            )),
            Err(payload) => Err(anyhow!(
                "projection rebuild {name} worker panicked: {}",
                panic_payload_to_string(payload)
            )),
        }
    })
    .await
    .with_context(|| format!("join projection rebuild task for {name}"))?;

    crate::metrics::record_projection_rebuild(name, start.elapsed());
    res
}

/// P087: Trigger projection invalidation for a terminal run state change.
/// Records the invalidation in the log and freezes the cursor watermark.
///
/// A full projection backlog (ProjectionInvalidationThrottle) is absorbed here — the
/// canonical terminal write must commit regardless of backlog state. The projection
/// will remain stale (cursor poisoned, freshness = stale) until the backlog drains.
pub async fn invalidate_projections_terminal(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
) -> Result<()> {
    let now = Utc::now().timestamp_millis();
    let run_id_str = run_id.to_string();

    // 1. Record invalidation for all projections watching 'runs'.
    // P087: absorb ProjectionInvalidationThrottle — a full backlog must not abort
    // the canonical terminal status update. The projection degrades gracefully.
    let invalidation_result = crate::repos::projection_invalidation::record_invalidation_internal(
        &mut **tx,
        "run_summaries",
        "runs",
        &run_id_str,
        "upsert",
        None,
    )
    .await;

    if let Err(ref e) = invalidation_result {
        if e.downcast_ref::<crate::repos::projection_invalidation::ProjectionInvalidationThrottle>()
            .is_some()
        {
            crate::metrics::increment_counter(
                "projection_invalidation_backlog_exceeded_terminal_total",
            );
            tracing::warn!(
                event = "projection_invalidation_backlog_exceeded_terminal",
                run_id = %run_id,
                "Projection backlog full at terminal transition; canonical write proceeds, projection stays stale"
            );
        } else {
            invalidation_result?;
        }
    }

    record_terminal_cursor(tx,run_id,now).await
}

/// A native terminal revision is itself a durable invalidation. It marks
/// the summary stale until materialization and export acknowledge that
/// exact revision. Preserve the cursor without inventing a second log ID.
pub(crate) async fn record_terminal_cursor(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    now: i64,
) -> Result<()> {
    // 2. Cursor watermark: record position so background rebuilder can resume correctly.
    // Set first_healthy_at_ms on first healthy advance (COALESCE keeps the earliest timestamp).
    // A cursor that becomes poisoned will have first_healthy_at_ms reset to NULL there.
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ('run_summaries')::text AS projection_name, ('runs')::text AS source_name, ($1)::bigint AS watermark_ms, ($2)::bigint AS updated_at_ms, ($3)::bigint AS first_healthy_at_ms
), changed AS (
    UPDATE projection_cursors SET watermark_ms = excluded.watermark_ms, updated_at_ms = excluded.updated_at_ms, first_healthy_at_ms = CASE WHEN projection_cursors.is_poisoned = 0 THEN COALESCE(projection_cursors.first_healthy_at_ms, excluded.first_healthy_at_ms) ELSE NULL END
    FROM proposed excluded WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name) RETURNING 1
), added AS (
    INSERT INTO projection_cursors (projection_name,source_name,watermark_ms,updated_at_ms,first_healthy_at_ms)
    SELECT excluded.projection_name,excluded.source_name,excluded.watermark_ms,excluded.updated_at_ms,excluded.first_healthy_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM projection_cursors WHERE (projection_cursors.projection_name=excluded.projection_name AND projection_cursors.source_name=excluded.source_name)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    tracing::debug!(
        event = "projection_invalidation_terminal",
        run_id = %run_id,
        "Registered terminal projection invalidation"
    );

    Ok(())
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn parse_projection_json(raw: Option<String>) -> Result<Option<serde_json::Value>> {
    raw.map(|raw| serde_json::from_str(&raw).context("parse run summary projection JSON"))
        .transpose()
}

// ---------------------------------------------------------------------------
// Projection read types (ARCH-002 fix)
// ---------------------------------------------------------------------------

/// A run row produced by joining `runs` with `run_summaries`.
/// Used by the GraphQL list resolvers so reads go through the projection layer.
#[derive(Clone, Debug, Serialize)]
pub struct RunProjectionRow {
    pub id: String,
    pub idea_id: String,
    pub workflow_id: String,
    pub workflow_title: String,
    pub status: String,
    pub workspace_root: String,
    pub artifact_root: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub cancellation_requested_at: Option<String>,
    pub cancellation_settled_at: Option<String>,
    pub cancellation_settlement_summary: Option<String>,
    /// Total stage count from run_summaries (0 if projection not yet built).
    pub total_stages: i64,
    pub completed_stages: i64,
    pub failed_stages: i64,
    pub pending_approvals: i64,
    /// P050: Per-run meta root (read-only, nullable for legacy runs).
    pub chainworks_meta_root: Option<String>,
    pub projection_present: bool,
    pub projection_updated_at: Option<String>,
    pub projection_lag: bool,
    /// P087/P088: compact projection-backed list readback, not per-row detail loading.
    #[serde(rename = "implementationCompletion")]
    pub implementation_completion: Option<serde_json::Value>,
    /// P087/P077: compact projection-backed list readback, not per-row detail loading.
    pub closeout_readiness_summary: Option<serde_json::Value>,
    /// P077 documented alias for closeout_readiness_summary.
    pub implementation_closeout_readiness_summary: Option<serde_json::Value>,
}

/// A stage row produced by joining `stage_executions` with `stage_summaries`.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct StageSummaryRow {
    pub id: String,
    pub run_id: String,
    pub stage_id: String,
    pub label: String,
    pub status: String,
    pub iteration: i64,
    pub attempt_number: i64,
    pub settlement_kind: Option<String>,
    pub started_at: String,
    pub completed_at: Option<String>,
    /// Populated from stage_summaries; false if projection not yet built.
    pub has_artifacts: bool,
    pub has_pending_approval: bool,
    pub has_validation_failure: bool,
    pub terminal_reason: Option<String>,
    pub retry_authority_id: Option<String>,
    pub is_retry_authoritative: bool,
    pub retry_authority_state: Option<String>,
    pub projection_present: bool,
    pub projection_updated_at: Option<String>,
    pub projection_lag: bool,
}

/// List all runs (active and terminal) via the projection layer.
///
/// Primary table is `runs`; `run_summaries` is LEFT-JOINed so that runs whose
/// projection hasn't been rebuilt yet are still returned (with zero counts).
/// Status is sourced from canonical `runs`; summary lag is exposed separately.
/// Used by `runs.list` MCP tool — returns all runs so operators have full history.
pub async fn list_all_projection(pool: &PgPool) -> Result<Vec<RunProjectionRow>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::read(&owner, postgres::Selection::All).await;
    }
    let rows = sqlx::query(
        r#"WITH live_approvals AS (
             SELECT a.run_id, COUNT(*) AS count
             FROM approvals a
             JOIN runs ar ON ar.id = a.run_id
             WHERE a.decision IN ('pending', 'requested')
               AND ar.status NOT IN ('completed', 'failed', 'cancelled')
             GROUP BY a.run_id
           )
           SELECT r.id, r.idea_id,
                  COALESCE(rs.workflow_id, r.workflow_id) AS workflow_id,
                  COALESCE(rs.workflow_title, r.workflow_title) AS workflow_title,
                  COALESCE(rs.workspace_root, r.workspace_root) AS workspace_root,
                  COALESCE(rs.artifact_root, r.artifact_root) AS artifact_root,
                  r.started_at,
                  COALESCE(rs.completed_at, r.completed_at) AS completed_at,
                  COALESCE(rs.cancellation_requested_at, r.cancellation_requested_at) AS cancellation_requested_at,
                  COALESCE(rs.cancellation_settled_at, r.cancellation_settled_at) AS cancellation_settled_at,
                  rs.cancellation_settlement_summary,
                  rs.implementation_completion_json,
                  rs.closeout_readiness_summary_json,
                  r.status,
                  COALESCE(rs.total_stages, 0) AS total_stages,
                  COALESCE(rs.completed_stages, 0) AS completed_stages,
                  COALESCE(rs.failed_stages, 0) AS failed_stages,
                  COALESCE(la.count, 0) AS pending_approvals,
                  COALESCE(rs.chainworks_meta_root, r.chainworks_meta_root) AS chainworks_meta_root,
                  CASE WHEN rs.run_id IS NULL THEN 0 ELSE 1 END AS projection_present,
                  rs.updated_at AS projection_updated_at,
                  CASE WHEN rs.run_id IS NULL
                            OR EXISTS (SELECT 1 FROM projection_invalidation_log pi
                                  WHERE pi.projection_name = 'run_summaries' AND pi.source_name = 'runs'
                                    AND pi.primary_key = r.id AND pi.is_consumed = 0)
                            OR rs.status != r.status
                            OR COALESCE(rs.pending_approvals, 0) != COALESCE(la.count, 0)
                       THEN 1 ELSE 0 END AS projection_lag
           FROM runs r
           LEFT JOIN run_summaries rs ON rs.run_id = r.id
           LEFT JOIN live_approvals la ON la.run_id = r.id
           ORDER BY r.started_at DESC"#,
    )
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(RunProjectionRow {
                id: r.get("id"),
                idea_id: r.get("idea_id"),
                workflow_id: r
                    .get::<Option<String>, _>("workflow_id")
                    .unwrap_or_default(),
                workflow_title: r.get("workflow_title"),
                status: r.get("status"),
                workspace_root: r
                    .get::<Option<String>, _>("workspace_root")
                    .unwrap_or_default(),
                artifact_root: r
                    .get::<Option<String>, _>("artifact_root")
                    .unwrap_or_default(),
                started_at: r.get("started_at"),
                completed_at: r.get("completed_at"),
                cancellation_requested_at: r.get("cancellation_requested_at"),
                cancellation_settled_at: r.get("cancellation_settled_at"),
                cancellation_settlement_summary: r.get("cancellation_settlement_summary"),
                total_stages: r.get("total_stages"),
                completed_stages: r.get("completed_stages"),
                failed_stages: r.get("failed_stages"),
                pending_approvals: r.get("pending_approvals"),
                chainworks_meta_root: r.get("chainworks_meta_root"),
                projection_present: r.get::<i64, _>("projection_present") != 0,
                projection_updated_at: r.get("projection_updated_at"),
                projection_lag: r.get::<i64, _>("projection_lag") != 0,
                implementation_completion: parse_projection_json(
                    r.get("implementation_completion_json"),
                )?,
                closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
                implementation_closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
            })
        })
        .collect()
}

/// List active (non-terminal) runs via the projection layer.
///
/// Primary table is `runs`; `run_summaries` is LEFT-JOINed so that runs whose
/// projection hasn't been rebuilt yet are still returned (with zero counts).
/// Status is sourced from canonical `runs`; summary lag is exposed separately.
pub async fn list_active_projection(pool: &PgPool) -> Result<Vec<RunProjectionRow>> {
    list_active_with_wait(pool, &mut 0).await
}

/// Includes the publication barrier and pool wait in the original read deadline.
pub async fn list_active_with_wait(pool: &PgPool, wait_us: &mut u64) -> Result<Vec<RunProjectionRow>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::read_timed(&owner, postgres::Selection::Active, wait_us).await;
    }
    let rows = sqlx::query(
        r#"WITH live_approvals AS (
             SELECT a.run_id, COUNT(*) AS count
             FROM approvals a
             JOIN runs ar ON ar.id = a.run_id
             WHERE a.decision IN ('pending', 'requested')
               AND ar.status NOT IN ('completed', 'failed', 'cancelled')
             GROUP BY a.run_id
           )
           SELECT r.id, r.idea_id,
                  COALESCE(rs.workflow_id, r.workflow_id) AS workflow_id,
                  COALESCE(rs.workflow_title, r.workflow_title) AS workflow_title,
                  COALESCE(rs.workspace_root, r.workspace_root) AS workspace_root,
                  COALESCE(rs.artifact_root, r.artifact_root) AS artifact_root,
                  r.started_at,
                  COALESCE(rs.completed_at, r.completed_at) AS completed_at,
                  COALESCE(rs.cancellation_requested_at, r.cancellation_requested_at) AS cancellation_requested_at,
                  COALESCE(rs.cancellation_settled_at, r.cancellation_settled_at) AS cancellation_settled_at,
                  rs.cancellation_settlement_summary,
                  rs.implementation_completion_json,
                  rs.closeout_readiness_summary_json,
                  r.status,
                  COALESCE(rs.total_stages, 0) AS total_stages,
                  COALESCE(rs.completed_stages, 0) AS completed_stages,
                  COALESCE(rs.failed_stages, 0) AS failed_stages,
                  COALESCE(la.count, 0) AS pending_approvals,
                  COALESCE(rs.chainworks_meta_root, r.chainworks_meta_root) AS chainworks_meta_root,
                  CASE WHEN rs.run_id IS NULL THEN 0 ELSE 1 END AS projection_present,
                  rs.updated_at AS projection_updated_at,
                  CASE WHEN rs.run_id IS NULL
                            OR EXISTS (SELECT 1 FROM projection_invalidation_log pi
                                  WHERE pi.projection_name = 'run_summaries' AND pi.source_name = 'runs'
                                    AND pi.primary_key = r.id AND pi.is_consumed = 0)
                            OR rs.status != r.status
                            OR COALESCE(rs.pending_approvals, 0) != COALESCE(la.count, 0)
                       THEN 1 ELSE 0 END AS projection_lag
           FROM runs r
           LEFT JOIN run_summaries rs ON rs.run_id = r.id
           LEFT JOIN live_approvals la ON la.run_id = r.id
           WHERE r.status NOT IN ('completed', 'failed', 'cancelled')
           ORDER BY r.started_at DESC"#,
    )
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(RunProjectionRow {
                id: r.get("id"),
                idea_id: r.get("idea_id"),
                workflow_id: r
                    .get::<Option<String>, _>("workflow_id")
                    .unwrap_or_default(),
                workflow_title: r.get("workflow_title"),
                status: r.get("status"),
                workspace_root: r
                    .get::<Option<String>, _>("workspace_root")
                    .unwrap_or_default(),
                artifact_root: r
                    .get::<Option<String>, _>("artifact_root")
                    .unwrap_or_default(),
                started_at: r.get("started_at"),
                completed_at: r.get("completed_at"),
                cancellation_requested_at: r.get("cancellation_requested_at"),
                cancellation_settled_at: r.get("cancellation_settled_at"),
                cancellation_settlement_summary: r.get("cancellation_settlement_summary"),
                total_stages: r.get("total_stages"),
                completed_stages: r.get("completed_stages"),
                failed_stages: r.get("failed_stages"),
                pending_approvals: r.get("pending_approvals"),
                chainworks_meta_root: r.get("chainworks_meta_root"),
                projection_present: r.get::<i64, _>("projection_present") != 0,
                projection_updated_at: r.get("projection_updated_at"),
                projection_lag: r.get::<i64, _>("projection_lag") != 0,
                implementation_completion: parse_projection_json(
                    r.get("implementation_completion_json"),
                )?,
                closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
                implementation_closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
            })
        })
        .collect()
}

/// List runs for a specific idea via the projection layer.
pub async fn list_by_idea_projection(
    pool: &PgPool,
    idea_id: &str,
) -> Result<Vec<RunProjectionRow>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::read(&owner, postgres::Selection::Idea(idea_id)).await;
    }
    let rows = sqlx::query(
        r#"WITH live_approvals AS (
             SELECT a.run_id, COUNT(*) AS count
             FROM approvals a
             JOIN runs ar ON ar.id = a.run_id
             WHERE a.decision IN ('pending', 'requested')
               AND ar.status NOT IN ('completed', 'failed', 'cancelled')
             GROUP BY a.run_id
           )
           SELECT r.id, r.idea_id,
                  COALESCE(rs.workflow_id, r.workflow_id) AS workflow_id,
                  COALESCE(rs.workflow_title, r.workflow_title) AS workflow_title,
                  COALESCE(rs.workspace_root, r.workspace_root) AS workspace_root,
                  COALESCE(rs.artifact_root, r.artifact_root) AS artifact_root,
                  r.started_at,
                  COALESCE(rs.completed_at, r.completed_at) AS completed_at,
                  COALESCE(rs.cancellation_requested_at, r.cancellation_requested_at) AS cancellation_requested_at,
                  COALESCE(rs.cancellation_settled_at, r.cancellation_settled_at) AS cancellation_settled_at,
                  rs.cancellation_settlement_summary,
                  rs.implementation_completion_json,
                  rs.closeout_readiness_summary_json,
                  r.status,
                  COALESCE(rs.total_stages, 0) AS total_stages,
                  COALESCE(rs.completed_stages, 0) AS completed_stages,
                  COALESCE(rs.failed_stages, 0) AS failed_stages,
                  COALESCE(la.count, 0) AS pending_approvals,
                  COALESCE(rs.chainworks_meta_root, r.chainworks_meta_root) AS chainworks_meta_root,
                  CASE WHEN rs.run_id IS NULL THEN 0 ELSE 1 END AS projection_present,
                  rs.updated_at AS projection_updated_at,
                  CASE WHEN rs.run_id IS NULL
                            OR EXISTS (SELECT 1 FROM projection_invalidation_log pi
                                  WHERE pi.projection_name = 'run_summaries' AND pi.source_name = 'runs'
                                    AND pi.primary_key = r.id AND pi.is_consumed = 0)
                            OR rs.status != r.status
                            OR COALESCE(rs.pending_approvals, 0) != COALESCE(la.count, 0)
                       THEN 1 ELSE 0 END AS projection_lag
           FROM runs r
           LEFT JOIN run_summaries rs ON rs.run_id = r.id
           LEFT JOIN live_approvals la ON la.run_id = r.id
           WHERE r.idea_id = $1
           ORDER BY r.started_at DESC"#,
    )
    .bind(idea_id)
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(RunProjectionRow {
                id: r.get("id"),
                idea_id: r.get("idea_id"),
                workflow_id: r
                    .get::<Option<String>, _>("workflow_id")
                    .unwrap_or_default(),
                workflow_title: r.get("workflow_title"),
                status: r.get("status"),
                workspace_root: r
                    .get::<Option<String>, _>("workspace_root")
                    .unwrap_or_default(),
                artifact_root: r
                    .get::<Option<String>, _>("artifact_root")
                    .unwrap_or_default(),
                started_at: r.get("started_at"),
                completed_at: r.get("completed_at"),
                cancellation_requested_at: r.get("cancellation_requested_at"),
                cancellation_settled_at: r.get("cancellation_settled_at"),
                cancellation_settlement_summary: r.get("cancellation_settlement_summary"),
                total_stages: r.get("total_stages"),
                completed_stages: r.get("completed_stages"),
                failed_stages: r.get("failed_stages"),
                pending_approvals: r.get("pending_approvals"),
                chainworks_meta_root: r.get("chainworks_meta_root"),
                projection_present: r.get::<i64, _>("projection_present") != 0,
                projection_updated_at: r.get("projection_updated_at"),
                projection_lag: r.get::<i64, _>("projection_lag") != 0,
                implementation_completion: parse_projection_json(
                    r.get("implementation_completion_json"),
                )?,
                closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
                implementation_closeout_readiness_summary: parse_projection_json(
                    r.get("closeout_readiness_summary_json"),
                )?,
            })
        })
        .collect()
}

/// List stages for a run via the projection layer.
///
/// Primary table is `stage_executions`; `stage_summaries` is LEFT-JOINed so
/// that stages whose projection hasn't been rebuilt yet are still returned.
pub async fn list_stages_projection(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<StageSummaryRow>> {
    if let Some(store) = postgres::owner(pool).await? {
        return operator::stages(&store, run_id).await;
    }
    let rows = sqlx::query(
        r#"SELECT se.id, se.run_id, se.stage_id, se.label, se.iteration, se.settlement_kind,
                  se.started_at, se.completed_at,
                  se.status AS status,
                  se.attempt_number AS attempt_number,
                  COALESCE(ss.has_artifacts, 0) AS has_artifacts,
                  COALESCE(ss.has_pending_approval, 0) AS has_pending_approval,
                  COALESCE(ss.has_validation_failure, 0) AS has_validation_failure,
                  se.terminal_reason AS terminal_reason,
                  ss.retry_authority_id,
                  COALESCE(ss.is_retry_authoritative, 0) AS is_retry_authoritative,
                  ss.retry_authority_state,
                  CASE WHEN ss.stage_execution_id IS NULL THEN 0 ELSE 1 END AS projection_present,
                  ss.updated_at AS projection_updated_at,
                  CASE WHEN ss.stage_execution_id IS NULL OR ss.status != se.status OR ss.attempt_number != se.attempt_number
                       OR EXISTS (SELECT 1 FROM projection_invalidation_log pi
                                  WHERE pi.projection_name = 'stage_summaries' AND pi.source_name = 'stages'
                                    AND pi.primary_key = se.run_id AND pi.is_consumed = 0) THEN 1 ELSE 0 END AS projection_lag
           FROM stage_executions se
           LEFT JOIN stage_summaries ss ON ss.stage_execution_id = se.id
           WHERE se.run_id = $1
           ORDER BY se.started_at ASC"#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(StageSummaryRow {
                id: r.get("id"),
                run_id: r.get("run_id"),
                stage_id: r.get("stage_id"),
                label: r.get("label"),
                status: r.get("status"),
                iteration: r.get("iteration"),
                attempt_number: r.get("attempt_number"),
                settlement_kind: r.get("settlement_kind"),
                started_at: r.get("started_at"),
                completed_at: r.get("completed_at"),
                has_artifacts: r.get::<i64, _>("has_artifacts") != 0,
                has_pending_approval: r.get::<i64, _>("has_pending_approval") != 0,
                has_validation_failure: r.get::<i64, _>("has_validation_failure") != 0,
                terminal_reason: r.get("terminal_reason"),
                retry_authority_id: r.get("retry_authority_id"),
                is_retry_authoritative: r.get::<i64, _>("is_retry_authoritative") != 0,
                retry_authority_state: r.get("retry_authority_state"),
                projection_present: r.get::<i64, _>("projection_present") != 0,
                projection_updated_at: r.get("projection_updated_at"),
                projection_lag: r.get::<i64, _>("projection_lag") != 0,
            })
        })
        .collect()
}

/// Find a single run via the projection layer.
///
/// LEFT-JOINs `run_summaries` so that a run whose projection hasn't been
/// rebuilt yet is still returned (with zero counts). Returns `None` only if
/// the run does not exist in the canonical `runs` table.
pub async fn find_run_projection(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunProjectionRow>> {
    if let Some(owner) = postgres::owner(pool).await? {
        let mut rows = postgres::read(&owner, postgres::Selection::Run(run_id)).await?;
        anyhow::ensure!(rows.len() <= 1, "duplicate_run_projection");
        return Ok(rows.pop());
    }
    let row = sqlx::query(
        r#"WITH canonical_pending AS (
             SELECT a.run_id, COUNT(*) AS pending_approvals
             FROM approvals a
             JOIN runs ar ON ar.id = a.run_id
             WHERE a.decision IN ('pending','requested')
               AND ar.status NOT IN ('completed', 'failed', 'cancelled')
             GROUP BY a.run_id
           )
           SELECT r.id, r.idea_id, r.workflow_id, r.workflow_title, r.workspace_root,
                  r.artifact_root, r.started_at, r.completed_at,
                  r.cancellation_requested_at, r.cancellation_settled_at,
                  rs.cancellation_settlement_summary,
                  rs.implementation_completion_json,
                  rs.closeout_readiness_summary_json,
                  r.status AS status,
                  COALESCE(rs.total_stages, 0) AS total_stages,
                  COALESCE(rs.completed_stages, 0) AS completed_stages,
                  COALESCE(rs.failed_stages, 0) AS failed_stages,
                  COALESCE(cp.pending_approvals, 0) AS pending_approvals,
                  r.chainworks_meta_root,
                  CASE WHEN rs.run_id IS NULL THEN 0 ELSE 1 END AS projection_present,
                  rs.updated_at AS projection_updated_at,
                  CASE
                    WHEN rs.run_id IS NULL
                      OR EXISTS (SELECT 1 FROM projection_invalidation_log pi
                                  WHERE pi.projection_name = 'run_summaries' AND pi.source_name = 'runs'
                                    AND pi.primary_key = r.id AND pi.is_consumed = 0)
                            OR rs.status != r.status
                      OR COALESCE(rs.pending_approvals, 0) != COALESCE(cp.pending_approvals, 0)
                    THEN 1 ELSE 0
                  END AS projection_lag
           FROM runs r
           LEFT JOIN run_summaries rs ON rs.run_id = r.id
           LEFT JOIN canonical_pending cp ON cp.run_id = r.id
           WHERE r.id = $1"#,
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await?;

    row.map(|r| {
        Ok(RunProjectionRow {
            id: r.get("id"),
            idea_id: r.get("idea_id"),
            workflow_id: r.get("workflow_id"),
            workflow_title: r.get("workflow_title"),
            status: r.get("status"),
            workspace_root: r.get("workspace_root"),
            artifact_root: r.get("artifact_root"),
            started_at: r.get("started_at"),
            completed_at: r.get("completed_at"),
            cancellation_requested_at: r.get("cancellation_requested_at"),
            cancellation_settled_at: r.get("cancellation_settled_at"),
            cancellation_settlement_summary: r.get("cancellation_settlement_summary"),
            total_stages: r.get("total_stages"),
            completed_stages: r.get("completed_stages"),
            failed_stages: r.get("failed_stages"),
            pending_approvals: r.get("pending_approvals"),
            chainworks_meta_root: r.get("chainworks_meta_root"),
            projection_present: r.get::<i64, _>("projection_present") != 0,
            projection_updated_at: r.get("projection_updated_at"),
            projection_lag: r.get::<i64, _>("projection_lag") != 0,
            implementation_completion: parse_projection_json(
                r.get("implementation_completion_json"),
            )?,
            closeout_readiness_summary: parse_projection_json(
                r.get("closeout_readiness_summary_json"),
            )?,
            implementation_closeout_readiness_summary: parse_projection_json(
                r.get("closeout_readiness_summary_json"),
            )?,
        })
    })
    .transpose()
}

/// Rebuild run_summary for a single run from canonical tables.
pub async fn rebuild_run_summary(pool: &PgPool, run_id: RunId) -> Result<()> {
    let pool = pool.clone();
    run_projection_rebuild_on_dedicated_stack("run-summary", move || async move {
        rebuild_run_summary_on_current_thread(&pool, run_id).await
    })
    .await
}

/// Update the run row from canonical counts without replacing cached payloads.
async fn upsert_run_summary_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    now: &str,
) -> Result<u32> {
    let rows = sqlx::query(
        r#"WITH stage_counts AS (
               SELECT COUNT(*) AS total,
                      COUNT(*) FILTER (WHERE status = 'completed') AS completed,
                      COUNT(*) FILTER (WHERE status = 'failed') AS failed
               FROM stage_executions WHERE run_id = $1
           ),
proposed AS MATERIALIZED (
    SELECT base.run_id::text AS run_id, base.idea_id::text AS idea_id, base.workflow_id::text AS workflow_id, base.workflow_title::text AS workflow_title, base.status::text AS status, base.workspace_root::text AS workspace_root, base.artifact_root::text AS artifact_root, base.started_at::text AS started_at, base.completed_at::text AS completed_at, base.cancellation_requested_at::text AS cancellation_requested_at, base.cancellation_settled_at::text AS cancellation_settled_at, base.chainworks_meta_root::text AS chainworks_meta_root, base.total_stages::bigint AS total_stages, base.completed_stages::bigint AS completed_stages, base.failed_stages::bigint AS failed_stages, base.pending_approvals::bigint AS pending_approvals, base.updated_at::text AS updated_at FROM (SELECT r.id, r.idea_id, r.workflow_id, r.workflow_title, r.status, r.workspace_root,
                  r.artifact_root, r.started_at, r.completed_at, r.cancellation_requested_at,
                  r.cancellation_settled_at, r.chainworks_meta_root, sc.total, sc.completed, sc.failed,
                  CASE WHEN r.status IN ('completed', 'failed', 'cancelled') THEN 0
                       ELSE (SELECT COUNT(*) FROM approvals
                             WHERE run_id = r.id AND decision IN ('pending', 'requested')) END, $2
           FROM runs r CROSS JOIN stage_counts sc WHERE r.id = $1) AS base(run_id,idea_id,workflow_id,workflow_title,status,workspace_root,artifact_root,started_at,completed_at,cancellation_requested_at,cancellation_settled_at,chainworks_meta_root,total_stages,completed_stages,failed_stages,pending_approvals,updated_at)
), changed AS (
    UPDATE run_summaries SET idea_id = excluded.idea_id, workflow_id = excluded.workflow_id, workflow_title = excluded.workflow_title, status = excluded.status, workspace_root = excluded.workspace_root, artifact_root = excluded.artifact_root, started_at = excluded.started_at, completed_at = excluded.completed_at, cancellation_requested_at = excluded.cancellation_requested_at, cancellation_settled_at = excluded.cancellation_settled_at, chainworks_meta_root = excluded.chainworks_meta_root, total_stages = excluded.total_stages, completed_stages = excluded.completed_stages, failed_stages = excluded.failed_stages, pending_approvals = excluded.pending_approvals, updated_at = excluded.updated_at
    FROM proposed excluded WHERE (run_summaries.run_id=excluded.run_id) RETURNING 1
), added AS (
    INSERT INTO run_summaries (run_id,idea_id,workflow_id,workflow_title,status,workspace_root,artifact_root,started_at,completed_at,cancellation_requested_at,cancellation_settled_at,chainworks_meta_root,total_stages,completed_stages,failed_stages,pending_approvals,updated_at)
    SELECT excluded.run_id,excluded.idea_id,excluded.workflow_id,excluded.workflow_title,excluded.status,excluded.workspace_root,excluded.artifact_root,excluded.started_at,excluded.completed_at,excluded.cancellation_requested_at,excluded.cancellation_settled_at,excluded.chainworks_meta_root,excluded.total_stages,excluded.completed_stages,excluded.failed_stages,excluded.pending_approvals,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM run_summaries WHERE (run_summaries.run_id=excluded.run_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(run_id)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(rows as u32)
}

async fn rebuild_run_summary_on_current_thread(pool: &PgPool, run_id: RunId) -> Result<()> {
    let frontier = projection_invalidation::frontier(pool).await?;
    let observed = Utc::now();
    rebuild_run_summary_row(pool, run_id, observed).await?;
    finish_run_summary_readbacks(pool, run_id, frontier).await
}

async fn rebuild_run_summary_row(
    pool: &PgPool,
    run_id: RunId,
    observed: chrono::DateTime<Utc>,
) -> Result<()> {
    let now = observed.to_rfc3339();
    let run_id_string = run_id.to_string();

    // Both updates publish the same row from the same canonical snapshot.
    execute_projection_write(
        pool,
        "projections.rebuild_run_summary",
        run_projection_key(&run_id_string, RUN_SUMMARY_KEY),
        {
            let run_id_string = run_id_string.clone();
            Box::new(move |tx| {
                Box::pin(async move {
                    let mut rows = upsert_run_summary_tx(tx, &run_id_string, &now).await?;
                    let settlement_log = sqlx::query_scalar::<_, Option<String>>(
                        "SELECT cancellation_settlement_log FROM runs WHERE id = $1",
                    )
                    .bind(&run_id_string)
                    .fetch_one(&mut **tx)
                    .await?;
                    rows += sqlx::query(
                        "UPDATE run_summaries SET cancellation_settlement_summary = $1 WHERE run_id = $2",
                    )
                    .bind(settlement_log.as_deref().and_then(build_cancellation_settlement_summary))
                    .bind(&run_id_string)
                    .execute(&mut **tx)
                    .await?
                    .rows_affected() as u32;
                    Ok(((), rows))
                })
            })
        },
    )
    .await
}

async fn finish_run_summary_readbacks(pool: &PgPool, run_id: RunId, frontier: i64) -> Result<()> {
    refresh_run_list_readbacks(pool, run_id).await?;

    // P087: Mark invalidation log rows for this run as consumed
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "projection.invalidation.mark_consumed")
            .await?;
    projection_invalidation::acknowledge_frontier_tx(
        &mut tx,
        "run_summaries",
        "runs",
        Some(&run_id.to_string()),
        frontier,
    )
    .await?;
    tx.commit().await?;

    info!(run_id = %run_id, "Rebuilt run_summary projection");
    Ok(())
}

/// P087: Rebuild artifact_noise_summary for a single run.
pub async fn rebuild_artifact_noise_summary(pool: &PgPool, run_id: RunId) -> Result<()> {
    let run_id_string = run_id.to_string();
    let now = Utc::now().timestamp_millis();

    execute_projection_write(
        pool,
        "projections.rebuild_artifact_noise_summary",
        run_projection_key(&run_id_string, ARTIFACT_NOISE_KEY),
        Box::new(move |tx| {
            Box::pin(async move {
                let rows = sqlx::query(
                    r#"WITH proposed AS MATERIALIZED (
    SELECT base.run_id::text AS run_id, base.artifact_count::bigint AS artifact_count, base.superseded_count::bigint AS superseded_count, base.duplicate_candidate_count::bigint AS duplicate_candidate_count, base.archive_eligible_count::bigint AS archive_eligible_count, base.updated_at_ms::bigint AS updated_at_ms FROM (WITH duplicate_names AS (
                         SELECT run_id, name, COUNT(*) AS duplicate_count
                         FROM artifacts
                         WHERE run_id = $1
                         GROUP BY run_id, name
                         HAVING COUNT(*) > 1
                       ),
                       duplicate_rollup AS (
                         SELECT run_id,
                                COUNT(*) AS duplicate_candidate_count,
                                SUM(duplicate_count - 1)::bigint AS superseded_count
                         FROM duplicate_names
                         GROUP BY run_id
                       )
                       SELECT
                         a.run_id,
                         COUNT(*) AS artifact_count,
                         COALESCE(dr.superseded_count, 0) AS superseded_count,
                         COALESCE(dr.duplicate_candidate_count, 0) AS duplicate_candidate_count,
                         SUM(CASE WHEN a.is_pinned = 0 THEN 1 ELSE 0 END) AS archive_eligible_count,
                         $2
                       FROM artifacts a
                       LEFT JOIN duplicate_rollup dr ON dr.run_id = a.run_id
                       WHERE a.run_id = $1
                       GROUP BY a.run_id,dr.superseded_count,dr.duplicate_candidate_count) AS base(run_id,artifact_count,superseded_count,duplicate_candidate_count,archive_eligible_count,updated_at_ms)
), changed AS (
    UPDATE artifact_noise_summary SET artifact_count=excluded.artifact_count, superseded_count=excluded.superseded_count, duplicate_candidate_count=excluded.duplicate_candidate_count, archive_eligible_count=excluded.archive_eligible_count, updated_at_ms=excluded.updated_at_ms
    FROM proposed excluded WHERE (artifact_noise_summary.run_id=excluded.run_id) RETURNING 1
), added AS (
    INSERT INTO artifact_noise_summary (run_id,artifact_count,superseded_count,duplicate_candidate_count,archive_eligible_count,updated_at_ms)
    SELECT excluded.run_id,excluded.artifact_count,excluded.superseded_count,excluded.duplicate_candidate_count,excluded.archive_eligible_count,excluded.updated_at_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM artifact_noise_summary WHERE (artifact_noise_summary.run_id=excluded.run_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#
                )
                .bind(&run_id_string)
                .bind(now)
                .execute(&mut **tx)
                .await?
                .rows_affected() as u32;

                // P087: Mark invalidation log rows for this run as consumed
                crate::repos::projection_invalidation::mark_consumed_entity_tx(
                    tx,
                    "artifact_noise_summary",
                    "artifacts",
                    &run_id_string,
                    now,
                )
                .await?;

                Ok(((), rows))
            })
        })
    ).await
}

/// P087: Rebuild the global runtime_health_summary projection.
pub async fn rebuild_runtime_health_summary(pool: &PgPool) -> Result<()> {
    let frontier = projection_invalidation::frontier(pool).await?;
    execute_projection_write(
        pool,
        "projections.rebuild_runtime_health_summary",
        "global:projection:runtime_health",
        Box::new(move |tx| {
            Box::pin(async move {
                // Sample after admission. The coalescing queue may span an
                // entire backup, so neither the time nor the counts from
                // before enqueue describe the image being acknowledged.
                use crate::session_store::{authority::native::transition::readback, connection};
                let store = connection::identity(tx).await?;
                let image = readback::health_sample(tx, &store).await?;
                let rows = sqlx::query(
                    r#"UPDATE runtime_health_summary h
                       SET active_sessions = sample.active_sessions,
                           open_hot_read_circuits = sample.open_hot_read_circuits,
                           side_effect_unresolved_count = sample.side_effect_unresolved_count,
                           continuation_active_count = sample.continuation_active_count,
                           runtime_families_json = sample.runtime_families_json,
                           updated_at_ms = sample.updated_at_ms
                       FROM jsonb_to_record($1::jsonb) AS sample(
                           active_sessions bigint, open_hot_read_circuits bigint,
                           side_effect_unresolved_count bigint, continuation_active_count bigint,
                           runtime_families_json text, updated_at_ms bigint)
                       WHERE h.id = 1 AND NOT EXISTS (
                           SELECT 1 FROM projection_invalidation_log WHERE projection_name = 'runtime_health_summary'
                             AND source_name = 'runtime' AND id > $2 AND is_consumed = 1)"#,
                )
                .bind(image.to_string())
                .bind(frontier)
                .execute(&mut **tx)
                .await?
                .rows_affected() as u32;

                // P087: Mark invalidation log rows for this global projection as consumed
                projection_invalidation::acknowledge_frontier_tx(
                    tx,
                    "runtime_health_summary",
                    "runtime",
                    None,
                    frontier,
                )
                .await?;

                Ok(((), rows))
            })
        }),
    )
    .await
}

async fn load_run_list_readbacks(
    pool: &PgPool,
    run_id: RunId,
) -> Result<(String, Option<String>)> {
    let implementation_completion_json = {
        let readbacks =
            crate::repos::code_writer_completion_receipts::list_canonical_by_run(pool, run_id)
                .await?;
        let summary = domain::code_writer_completion::project_implementation_completion(&readbacks);
        serde_json::to_string(&summary).context("serialize implementation completion summary")?
    };
    let closeout_summary_json = if let Some(summary) =
        crate::repos::closeout::load_closeout_readiness_summary(pool, &run_id.to_string()).await?
    {
        Some(serde_json::to_string(&summary).context("serialize closeout readiness summary")?)
    } else {
        None
    };

    Ok((implementation_completion_json, closeout_summary_json))
}

pub async fn refresh_run_list_readbacks(pool: &PgPool, run_id: RunId) -> Result<()> {
    let started = Utc::now().to_rfc3339();
    let run_id_string = run_id.to_string();
    let (implementation_completion_json, closeout_summary_json) = load_run_list_readbacks(pool, run_id).await?;
    execute_projection_write(
        pool,
        "projections.refresh_run_list_readbacks",
        format!("run:{run_id_string}:projection:run_list_readbacks"),
        Box::new(move |tx| {
            Box::pin(async move {
                let rows = sqlx::query(
                    r#"UPDATE run_summaries
                       SET implementation_completion_json = $1,
                           closeout_readiness_summary_json = $2
                       WHERE run_id = $3 AND updated_at <= $4"#,
                )
                .bind(implementation_completion_json)
                .bind(closeout_summary_json)
                .bind(run_id_string)
                .bind(started)
                .execute(&mut **tx)
                .await?
                .rows_affected() as u32;
                Ok(((), rows))
            })
        }),
    )
    .await
}

fn build_cancellation_settlement_summary(raw: &str) -> Option<String> {
    let entries = serde_json::from_str::<Vec<serde_json::Value>>(raw).ok()?;
    if entries.is_empty() {
        return None;
    }

    let settled_count = entries
        .iter()
        .filter(|entry| entry.get("terminal_status").and_then(|v| v.as_str()) == Some("cancelled"))
        .count();
    let total_count = entries.len();
    let close_ok = entries
        .iter()
        .filter(|entry| {
            entry
                .get("session_close_succeeded")
                .and_then(|v| v.as_bool())
                == Some(true)
        })
        .count();

    Some(format!(
        "{settled_count}/{total_count} agents settled, {close_ok} sessions closed"
    ))
}

/// Rebuild stage_summaries for all stages in a run.
pub async fn rebuild_stage_summaries(pool: &PgPool, run_id: RunId) -> Result<()> {
    let pool = pool.clone();
    run_projection_rebuild_on_dedicated_stack("stage-summaries", move || async move {
        rebuild_stage_summaries_on_current_thread(&pool, run_id).await
    })
    .await
}

async fn upsert_stage_summaries_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    stage_id: Option<&str>,
    now: &str,
) -> Result<u32> {
    // REPLACE emitted a DELETE and an INSERT for every stage in every
    // checkpoint. Preserve row identity and send one guarded update.
    let rows = sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT base.stage_execution_id::text AS stage_execution_id, base.run_id::text AS run_id, base.stage_id::text AS stage_id, base.label::text AS label, base.status::text AS status, base.attempt_number::bigint AS attempt_number, base.has_artifacts::integer::bigint AS has_artifacts, base.has_pending_approval::integer::bigint AS has_pending_approval, base.has_validation_failure::integer::bigint AS has_validation_failure, base.terminal_reason::text AS terminal_reason, base.retry_authority_id::text AS retry_authority_id, base.is_retry_authoritative::bigint AS is_retry_authoritative, base.retry_authority_state::text AS retry_authority_state, base.updated_at::text AS updated_at FROM (SELECT
             se.id,
             se.run_id,
             se.stage_id,
             se.label,
             se.status,
             se.attempt_number,
             EXISTS(SELECT 1 FROM artifacts art WHERE art.run_id = se.run_id AND art.stage_id = se.stage_id),
             EXISTS(
               SELECT 1
                 FROM approvals ap
                 JOIN runs ar ON ar.id = ap.run_id
                WHERE ap.run_id = se.run_id
                  AND ap.stage_id = se.stage_id
                  AND ap.decision IN ('pending','requested')
                  AND ar.status NOT IN ('completed', 'failed', 'cancelled')
             ),
             EXISTS(SELECT 1 FROM validation_failure_records vfr WHERE vfr.run_id = se.run_id AND vfr.stage_execution_id = se.id),
             se.terminal_reason,
             rsa.id,
             CASE WHEN rsa.id IS NULL THEN 0 ELSE 1 END,
             rsa.authority_state,
             $2
           FROM stage_executions se
           LEFT JOIN retry_stage_execution_authorities rsa
             ON rsa.target_stage_execution_id = se.id
            AND rsa.authority_state = 'active'
           WHERE se.run_id = $1 AND ($3::text IS NULL OR se.stage_id = $3)) AS base(stage_execution_id,run_id,stage_id,label,status,attempt_number,has_artifacts,has_pending_approval,has_validation_failure,terminal_reason,retry_authority_id,is_retry_authoritative,retry_authority_state,updated_at)
), changed AS (
    UPDATE stage_summaries SET run_id=excluded.run_id, stage_id=excluded.stage_id, label=excluded.label, status=excluded.status, attempt_number=excluded.attempt_number, has_artifacts=excluded.has_artifacts, has_pending_approval=excluded.has_pending_approval, has_validation_failure=excluded.has_validation_failure, terminal_reason=excluded.terminal_reason, retry_authority_id=excluded.retry_authority_id, is_retry_authoritative=excluded.is_retry_authoritative, retry_authority_state=excluded.retry_authority_state, updated_at=excluded.updated_at
    FROM proposed excluded WHERE (stage_summaries.stage_execution_id=excluded.stage_execution_id) RETURNING 1
), added AS (
    INSERT INTO stage_summaries (stage_execution_id,run_id,stage_id,label,status,attempt_number,has_artifacts,has_pending_approval,has_validation_failure,terminal_reason,retry_authority_id,is_retry_authoritative,retry_authority_state,updated_at)
    SELECT excluded.stage_execution_id,excluded.run_id,excluded.stage_id,excluded.label,excluded.status,excluded.attempt_number,excluded.has_artifacts,excluded.has_pending_approval,excluded.has_validation_failure,excluded.terminal_reason,excluded.retry_authority_id,excluded.is_retry_authoritative,excluded.retry_authority_state,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM stage_summaries WHERE (stage_summaries.stage_execution_id=excluded.stage_execution_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(run_id)
    .bind(now)
    .bind(stage_id)
    .execute(&mut **tx)
    .await?
    .rows_affected() as u32;
    Ok(rows)
}

async fn rebuild_stage_summaries_on_current_thread(pool: &PgPool, run_id: RunId) -> Result<()> {
    let now_dt = Utc::now();
    let now = now_dt.to_rfc3339();
    let now_ms = now_dt.timestamp_millis();
    let run_id_string = run_id.to_string();

    execute_projection_write(
        pool,
        "projections.rebuild_stage_summaries",
        run_projection_key(&run_id_string, STAGE_SUMMARIES_KEY),
        {
            let now = now.clone();
            let run_id_string = run_id_string.clone();
            Box::new(move |tx| {
                Box::pin(async move {
                    let rows = upsert_stage_summaries_tx(tx, &run_id_string, None, &now).await?;

                    // P087: Mark invalidation log rows for this run as consumed
                    crate::repos::projection_invalidation::mark_consumed_entity_tx(
                        tx,
                        "stage_summaries",
                        "stages",
                        &run_id_string,
                        now_ms,
                    )
                    .await?;

                    Ok(((), rows))
                })
            })
        },
    )
    .await?;

    Ok(())
}

/// Publish the operator-visible consequences of a decision in the settlement transaction.
/// Approval flags belong to the logical stage, including its previous attempts.
pub async fn refresh_approval_resolution_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<()> {
    let run_id = run_id.to_string();
    let now = now.to_rfc3339();
    upsert_run_summary_tx(tx, &run_id, &now).await?;
    upsert_stage_summaries_tx(tx, &run_id, Some(stage_id), &now).await?;
    rebuild_approval_inbox_tx(tx, &run_id, &now).await?;
    Ok(())
}

/// Rebuild approval_inbox for a run.
pub async fn rebuild_approval_inbox(pool: &PgPool, run_id: RunId) -> Result<()> {
    let pool = pool.clone();
    run_projection_rebuild_on_dedicated_stack("approval-inbox", move || async move {
        rebuild_approval_inbox_on_current_thread(&pool, run_id).await
    })
    .await
}

async fn rebuild_approval_inbox_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    now: &str,
) -> Result<u32> {
    let mut rows = sqlx::query(
        "DELETE FROM approval_inbox WHERE run_id = $1 AND NOT EXISTS (
           SELECT 1 FROM approvals a JOIN runs r ON r.id=a.run_id
           WHERE a.id=approval_inbox.approval_id AND a.run_id=approval_inbox.run_id
             AND a.decision IN ('pending','requested')
             AND r.status NOT IN ('completed','failed','cancelled'))"
    )
        .bind(run_id)
        .execute(&mut **tx)
        .await?
        .rows_affected() as u32;
    rows += sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT base.approval_id::text AS approval_id, base.run_id::text AS run_id, base.stage_id::text AS stage_id, base.workflow_title::text AS workflow_title, base.requested_at::text AS requested_at, base.expires_at::text AS expires_at, base.updated_at::text AS updated_at FROM (SELECT
             a.id,
             a.run_id,
             a.stage_id,
             r.workflow_title,
             a.requested_at,
             a.expires_at,
             $1
           FROM approvals a
           JOIN runs r ON r.id = a.run_id
           WHERE a.run_id = $2
             AND a.decision IN ('pending','requested')
             AND r.status NOT IN ('completed', 'failed', 'cancelled')) AS base(approval_id,run_id,stage_id,workflow_title,requested_at,expires_at,updated_at)
), changed AS (
    UPDATE approval_inbox SET stage_id=excluded.stage_id, workflow_title=excluded.workflow_title, requested_at=excluded.requested_at, expires_at=excluded.expires_at, updated_at=excluded.updated_at
    FROM proposed excluded WHERE ((approval_inbox.approval_id=excluded.approval_id)) AND (approval_inbox.run_id=excluded.run_id) RETURNING 1
), added AS (
    INSERT INTO approval_inbox (approval_id,run_id,stage_id,workflow_title,requested_at,expires_at,updated_at)
    SELECT excluded.approval_id,excluded.run_id,excluded.stage_id,excluded.workflow_title,excluded.requested_at,excluded.expires_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM approval_inbox WHERE (approval_inbox.approval_id=excluded.approval_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
    )
    .bind(now)
    .bind(run_id)
    .execute(&mut **tx)
    .await?
    .rows_affected() as u32;
    Ok(rows)
}

async fn rebuild_approval_inbox_on_current_thread(pool: &PgPool, run_id: RunId) -> Result<()> {
    let now_dt = Utc::now();
    let now = now_dt.to_rfc3339();
    let now_ms = now_dt.timestamp_millis();
    let run_id_string = run_id.to_string();

    execute_projection_write(
        pool,
        "projections.rebuild_approval_inbox",
        run_projection_key(&run_id_string, APPROVAL_INBOX_KEY),
        {
            let now = now.clone();
            let run_id_string = run_id_string.clone();
            Box::new(move |tx| {
                Box::pin(async move {
                    let rows = rebuild_approval_inbox_tx(tx, &run_id_string, &now).await?;

                    // P087: Mark invalidation log rows for this run as consumed
                    crate::repos::projection_invalidation::mark_consumed_entity_tx(
                        tx,
                        "approval_inbox",
                        "approvals",
                        &run_id_string,
                        now_ms,
                    )
                    .await?;

                    Ok(((), rows))
                })
            })
        },
    )
    .await?;

    Ok(())
}

/// Rebuild artifact_index entries for new artifacts in a run.
pub async fn upsert_artifact_index_entry(pool: &PgPool, run_id: RunId) -> Result<()> {
    let pool = pool.clone();
    run_projection_rebuild_on_dedicated_stack("artifact-index", move || async move {
        upsert_artifact_index_entry_on_current_thread(&pool, run_id).await
    })
    .await
}

pub(crate) async fn upsert_artifact_index_tx(tx: &mut Transaction<'_, Postgres>, run_id: &str) -> Result<u32> {
    let mut rows = sqlx::query(
        r#"WITH proposed AS MATERIALIZED (
    SELECT base.artifact_id::text AS artifact_id, base.run_id::text AS run_id, base.stage_id::text AS stage_id, base.name::text AS name, base.format::text AS format, base.file_path::text AS file_path, base.is_pinned::bigint AS is_pinned, base.report_kind::text AS report_kind, base.created_at::text AS created_at FROM (SELECT id, run_id, stage_id, name, format, file_path, is_pinned, report_kind, created_at
           FROM artifacts WHERE run_id = $1) AS base(artifact_id,run_id,stage_id,name,format,file_path,is_pinned,report_kind,created_at)
)
INSERT INTO artifact_index (artifact_id,run_id,stage_id,name,format,file_path,is_pinned,report_kind,created_at)
    SELECT excluded.artifact_id,excluded.run_id,excluded.stage_id,excluded.name,excluded.format,excluded.file_path,excluded.is_pinned,excluded.report_kind,excluded.created_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM artifact_index WHERE (artifact_index.artifact_id=excluded.artifact_id))"#,
    )
    .bind(run_id)
    .execute(&mut **tx)
    .await?
    .rows_affected() as u32;
    rows += sqlx::query(
        "UPDATE artifact_index SET is_pinned = a.is_pinned FROM artifacts a
         WHERE artifact_index.run_id = $1 AND a.id = artifact_index.artifact_id
           AND a.is_pinned IS DISTINCT FROM artifact_index.is_pinned",
    )
    .bind(run_id)
    .execute(&mut **tx)
    .await?
    .rows_affected() as u32;

    Ok(rows)
}

async fn upsert_artifact_index_entry_on_current_thread(
    pool: &PgPool,
    run_id: RunId,
) -> Result<()> {
    let now_ms = Utc::now().timestamp_millis();
    let run_id_string = run_id.to_string();
    execute_projection_write(
        pool,
        "projections.upsert_artifact_index_entry",
        run_projection_key(&run_id_string, ARTIFACT_INDEX_KEY),
        {
            let run_id_string = run_id_string.clone();
            Box::new(move |tx| {
                Box::pin(async move {
                    let rows = upsert_artifact_index_tx(tx, &run_id_string).await?;
                // P087: Mark invalidation log rows for this run as consumed
                crate::repos::projection_invalidation::mark_consumed_entity_tx(
                    tx,
                    "artifact_index",
                    "artifacts",
                    &run_id_string,
                    now_ms,
                )
                .await?;

                Ok(((), rows))
                })
            })
        },
    )
    .await?;
    Ok(())
}

/// Query the approval inbox via the projection layer.
///
/// Reads from `approval_inbox` (projection) and JOINs with `approvals` for
/// full field set. Only pending/requested approvals appear in the inbox.
pub async fn list_pending_inbox_projection(pool: &PgPool) -> Result<Vec<ApprovalInboxRow>> {
    if let Some(store) = postgres::owner(pool).await? {
        return operator::inbox(&store).await;
    }
    let rows = sqlx::query(
        r#"SELECT a.id, a.run_id, a.stage_id, a.decision, a.requested_at, a.decided_at,
                  a.comment, a.expires_at
           FROM approval_inbox ai
           JOIN approvals a ON a.id = ai.approval_id
           JOIN runs r ON r.id = a.run_id
                    AND r.status NOT IN ('completed', 'failed', 'cancelled')
           ORDER BY ai.requested_at ASC"#,
    )
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(ApprovalInboxRow {
                id: r.get("id"),
                run_id: r.get("run_id"),
                stage_id: r.get("stage_id"),
                decision: r.get("decision"),
                requested_at: r.get("requested_at"),
                decided_at: r.get("decided_at"),
                comment: r.get("comment"),
                expires_at: r.get("expires_at"),
            })
        })
        .collect()
}

/// Query artifacts for a run via the projection layer.
///
/// Reads from `artifact_index` (projection) and JOINs with `artifacts` for
/// full field set. The projection's `is_pinned` is authoritative.
pub async fn list_artifacts_projection(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<ArtifactIndexRow>> {
    if let Some(store) = postgres::owner(pool).await? {
        return artifact_readback::list(&store, run_id).await;
    }
    let rows = sqlx::query(
        r#"SELECT ai.artifact_id AS id, ai.run_id, ai.stage_id, a.agent_id, ai.name,
                  a.contract_id, ai.format, ai.file_path, a.checksum_sha256, a.size_bytes,
                  a.provider, a.model, ai.created_at, ai.is_pinned, ai.report_kind,
                  a.report_version, g.generation_id AS artifact_generation_id,
                  g.source_agent_execution_id, g.source_stage_execution_id,
                  g.source_session_generation_id, g.source_work_item_id,
                  g.supersedes_generation_id AS supersedes_artifact_generation_id,
                  g.output_settlement, g.source_generation_verified
           FROM artifact_index ai
           JOIN artifacts a ON a.id = ai.artifact_id
           LEFT JOIN artifact_contract_generations g ON g.artifact_id = ai.artifact_id
           WHERE ai.run_id = $1
           ORDER BY ai.created_at ASC"#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|r| {
            Ok(ArtifactIndexRow {
                id: r.get("id"),
                run_id: r.get("run_id"),
                stage_id: r.get("stage_id"),
                agent_id: r.get("agent_id"),
                name: r.get("name"),
                contract_id: r.get("contract_id"),
                format: r.get("format"),
                file_path: r.get("file_path"),
                checksum_sha256: r.get("checksum_sha256"),
                size_bytes: r.get("size_bytes"),
                provider: r.get("provider"),
                model: r.get("model"),
                created_at: r.get("created_at"),
                is_pinned: r.get::<i64, _>("is_pinned") != 0,
                report_kind: r.get("report_kind"),
                report_version: r.get("report_version"),
                artifact_generation_id: r.get("artifact_generation_id"),
                source_agent_execution_id: r.get("source_agent_execution_id"),
                source_stage_execution_id: r.get("source_stage_execution_id"),
                source_session_generation_id: r.get("source_session_generation_id"),
                source_work_item_id: r.get("source_work_item_id"),
                supersedes_artifact_generation_id: r.get("supersedes_artifact_generation_id"),
                output_settlement: r.get("output_settlement"),
                source_generation_verified: r
                    .get::<Option<i64>, _>("source_generation_verified")
                    .map(|value| value != 0),
            })
        })
        .collect()
}

/// Preserve both P031 report discriminators. Only the indexed report rows and
/// their directly linked artifacts are read. Generation history and payloads
/// are unnecessary for this projection.
#[derive(sqlx::FromRow)]
pub struct ReportIndexRow {
    pub id: String,
    pub name: String,
    pub format: String,
    pub report_kind: Option<String>,
    pub report_version: Option<i64>,
    pub file_path: String,
    pub checksum_sha256: Option<String>,
}

pub async fn list_report_metadata_projection(pool: &PgPool, run_id: &str) -> Result<Vec<ReportIndexRow>> {
    if let Some(store) = postgres::owner(pool).await? {
        return artifact_readback::reports(&store, run_id).await;
    }
    Ok(sqlx::query_as("SELECT ai.artifact_id AS id, ai.name, ai.format, ai.report_kind,
               a.report_version, ai.file_path, a.checksum_sha256
        FROM artifact_index ai JOIN artifacts a ON a.id=ai.artifact_id AND a.run_id=ai.run_id
        WHERE ai.run_id=$1 AND (ai.report_kind IS NOT NULL OR ai.format='report')
        ORDER BY ai.created_at ASC")
        .bind(run_id).fetch_all(pool).await?)
}

/// A row from the approval_inbox projection (pending approvals only).
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct ApprovalInboxRow {
    pub id: String,
    pub run_id: String,
    pub stage_id: String,
    pub decision: String,
    pub requested_at: String,
    pub decided_at: Option<String>,
    pub comment: Option<String>,
    pub expires_at: Option<String>,
}

/// A row from the artifact_index projection.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct ArtifactIndexRow {
    pub id: String,
    pub run_id: String,
    pub stage_id: String,
    pub agent_id: String,
    pub name: String,
    pub contract_id: String,
    pub format: String,
    pub file_path: String,
    pub checksum_sha256: Option<String>,
    pub size_bytes: Option<i64>,
    pub provider: String,
    pub model: Option<String>,
    pub created_at: String,
    pub is_pinned: bool,
    pub report_kind: Option<String>,
    pub report_version: Option<i64>,
    pub artifact_generation_id: Option<String>,
    pub source_agent_execution_id: Option<String>,
    pub source_stage_execution_id: Option<String>,
    pub source_session_generation_id: Option<String>,
    pub source_work_item_id: Option<String>,
    pub supersedes_artifact_generation_id: Option<String>,
    pub output_settlement: Option<String>,
    pub source_generation_verified: Option<bool>,
}

/// A bound store must persist the progress revision before the executor returns.
/// Checkpoints also refresh the operator readback before acknowledging the step.
pub async fn publish_run_progress(pool: &PgPool, run_id: RunId) -> Result<()> {
    if Box::pin(crate::session_store::progress::publish(pool, run_id)).await? {
        return Ok(());
    }
    Box::pin(materialize_run_progress(pool, run_id, None)).await
}

/// A pending checkpoint may follow a crash between the PostgreSQL
/// commit and file export. Rebuild and export before advancing its cursor.
pub(crate) async fn materialize_run_progress(
    pool: &PgPool,
    run_id: RunId,
    expected: Option<crate::session_store::progress::Checkpoint<'_>>,
) -> Result<()> {
    let key = run_id.to_string();
    let (checkpoint, needs_refresh, frontier): (bool, bool, i64) = sqlx::query_as(
        "SELECT r.status IN ('completed','cancelled','failed','waiting_approval','blocked'),
                CASE WHEN r.status IN ('completed','cancelled','failed','waiting_approval','blocked') THEN
                   rs.status IS DISTINCT FROM r.status OR rs.completed_at IS DISTINCT FROM r.completed_at OR
                   NOT forge.valid_json(p.run_state_json) OR
                   forge.field(CASE WHEN forge.valid_json(p.run_state_json) THEN p.run_state_json END,'$.status') IS DISTINCT FROM r.status OR
                   forge.field(CASE WHEN forge.valid_json(p.run_state_json) THEN p.run_state_json END,'$.current_state') IS DISTINCT FROM r.current_state OR
                   EXISTS (SELECT 1 FROM projection_invalidation_log i
                           WHERE i.projection_name = 'run_summaries' AND i.source_name = 'runs'
                             AND i.primary_key = r.id AND i.is_consumed = 0)
                ELSE false END,
                (SELECT COALESCE(MAX(id), 0) FROM projection_invalidation_log)
         FROM runs r LEFT JOIN run_summaries rs ON rs.run_id = r.id
                     LEFT JOIN run_state_projections p ON p.run_id = r.id
         WHERE r.id = $1",
    )
    .bind(&key)
    .fetch_one(pool)
    .await?;
    // A native terminal commit can be ahead of this read model. Writer
    // admission replays the prefix before the exact source CAS below.
    let checkpoint_readbacks = if expected.is_some() || (checkpoint && needs_refresh) {
        Some(load_run_list_readbacks(pool, run_id).await?)
    } else {
        None
    };

    let mut tx = crate::writer::begin_repository_transaction(pool, "run_progress.publish").await?;
    let now = Utc::now();
    crate::session_store::progress::sample_backlog(pool, &mut tx).await?;
    let checkpoint_log: Option<(Option<String>,)> = if checkpoint_readbacks.is_some() {
        sqlx::query_as("SELECT cancellation_settlement_log FROM runs WHERE id = $1
                        AND status IN ('completed','cancelled','failed','waiting_approval','blocked')
                        AND ($2::text IS NULL OR (status = $2 AND current_state IS NOT DISTINCT FROM $3 AND completed_at IS NOT DISTINCT FROM $4))")
            .bind(&key)
            .bind(expected.as_ref().map(|value|value.status))
            .bind(expected.as_ref().and_then(|value|value.state))
            .bind(expected.as_ref().and_then(|value|value.completed_at))
            .fetch_optional(&mut **tx)
            .await?
    } else {
        None
    };
    anyhow::ensure!(
        expected.is_none() || checkpoint_log.is_some(),
        "progress_checkpoint_source_changed"
    );
    let mut pending = vec![
        ("artifact_noise_summary", "artifacts", key.as_str()),
        ("runtime_health_summary", "runtime", "global"),
    ];
    let mut needs_file_export = false;
    if let (Some((settlement_log,)), Some((implementation, closeout))) =
        (checkpoint_log, checkpoint_readbacks)
    {
        // Connect/finalization publishes its terminal readback before acknowledging
        // the advance. Keep the summary, stage flags and contract snapshot together.
        upsert_run_summary_tx(&mut tx, &key, &now.to_rfc3339()).await?;
        sqlx::query(
            "UPDATE run_summaries SET cancellation_settlement_summary = $1,
                     implementation_completion_json = $2, closeout_readiness_summary_json = $3
                     WHERE run_id = $4",
        )
        .bind(
            settlement_log
                .as_deref()
                .and_then(build_cancellation_settlement_summary),
        )
        .bind(implementation)
        .bind(closeout)
        .bind(&key)
        .execute(&mut **tx)
        .await?;
        upsert_stage_summaries_tx(&mut tx, &key, None, &now.to_rfc3339()).await?;
        for (projection, source) in [("run_summaries", "runs"), ("stage_summaries", "stages")] {
            projection_invalidation::acknowledge_frontier_tx(
                &mut tx,
                projection,
                source,
                Some(&key),
                frontier,
            )
            .await?;
        }
        upsert_artifact_index_tx(&mut tx, &key).await?;
        rebuild_approval_inbox_tx(&mut tx, &key, &now.to_rfc3339()).await?;
        needs_file_export =
            artifact_contracts::rebuild_run_state_and_check_export_tx(&mut tx, run_id).await?;
        if needs_file_export {
            pending.push(("run_state_projections", "runs", key.as_str()));
        }
    } else {
        pending.extend([
            ("artifact_index", "artifacts", key.as_str()),
            ("approval_inbox", "approvals", key.as_str()),
            ("run_state_projections", "runs", key.as_str()),
        ]);
        if !checkpoint || needs_refresh {
            pending.extend([
                ("run_summaries", "runs", key.as_str()),
                ("stage_summaries", "stages", key.as_str()),
            ]);
        }
    }

    if let Some((index, error)) =
        projection_invalidation::record_checkpoint_keys_tx(&mut tx, &pending).await?
    {
        // A throttled checkpoint must roll back its summaries and frontiers.
        // Persist the original source's diagnostic separately before retry.
        let (projection, source, entity) = pending[index];
        tx.rollback().await?;
        projection_invalidation::record_invalidation(
            pool, projection, source, entity, "upsert", None,
        )
        .await?;
        return Err(error.into());
    }
    let export_frontier: Option<i64> = if needs_file_export {
        Some(
            sqlx::query_scalar("SELECT MAX(id) FROM projection_invalidation_log")
                .fetch_one(&mut **tx)
                .await?,
        )
    } else {
        None
    };
    tx.commit().await?;
    if let Some(frontier) = export_frontier {
        artifact_contracts::export_projection_files(pool, run_id).await?;
        let mut tx = crate::writer::begin_repository_transaction(
            pool,
            "projection.invalidation.mark_consumed",
        )
        .await?;
        projection_invalidation::acknowledge_frontier_tx(
            &mut tx,
            "run_state_projections",
            "runs",
            Some(&key),
            frontier,
        )
        .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Historical projection of a PostgreSQL checkpoint. Apply only the
/// invalidations observed by that checkpoint and preserve the original
/// downstream pressure checks for derived health and noise summaries.
pub(crate) async fn project_versioned_checkpoint(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    at: &str,
    implementation: &str,
    frontier: i64,
) -> Result<()> {
    upsert_run_summary_tx(tx,key,at).await?;
    sqlx::query("UPDATE run_summaries SET cancellation_settlement_summary=NULL,
            implementation_completion_json=$1,closeout_readiness_summary_json=NULL WHERE run_id=$2")
        .bind(implementation).bind(key).execute(&mut **tx).await?;
    upsert_stage_summaries_tx(tx,key,None,at).await?;
    rebuild_approval_inbox_tx(tx,key,at).await?;
    for (projection,source) in [("run_summaries","runs"),("stage_summaries","stages")] {
        projection_invalidation::acknowledge_frontier_tx(tx,projection,source,Some(key),frontier).await?;
    }
    Ok(())
}

pub(crate) async fn defer_checkpoint_summaries(tx: &mut Transaction<'_, Postgres>, key: &str) -> Result<()> {
    let pending=[("artifact_noise_summary","artifacts",key),("runtime_health_summary","runtime","global")];
    if let Some((_,error))=projection_invalidation::record_checkpoint_keys_tx(tx,&pending).await? {
        return Err(error.into());
    }
    Ok(())
}

/// Only recovery can take this shortcut. Explicit rebuilds must also support
/// file exports and rehydrating a damaged local readback.
pub async fn rebuild_after_recovery(pool: &PgPool, run_id: RunId) -> Result<()> {
    use crate::session_store::authority::native;
    let result = async {
        if let Some(tx) = native::begin(pool).await? {
            return native::transition::readback::rebuild(tx, run_id, true).await;
        }
        Ok(false)
    }.await;
    match result {
        Ok(false) => rebuild_all_for_run(pool, run_id).await,
        Ok(true) => {
            info!(%run_id, "Startup projection rebuilt in PostgreSQL");
            Ok(())
        }
        Err(error) => finish_rebuild(pool, run_id, Err(error)).await,
    }
}

/// Full projection rebuild for a run (all tables).
pub async fn rebuild_all_for_run(pool: &PgPool, run_id: RunId) -> Result<()> {
    let owner = pool;
    let pool = pool.clone();
    let result = run_projection_rebuild_on_dedicated_stack("all-for-run", move || async move {
        rebuild_all_for_run_on_current_thread(&pool, run_id).await
    })
    .await;

    finish_rebuild(owner, run_id, result).await
}

async fn finish_rebuild(pool_for_freeze: &PgPool, run_id: RunId, result: Result<()>) -> Result<()> {
    // P087: On rebuild failure, freeze the run_summaries/runs cursor so operators must
    // explicitly clear the poison before the backlog can resume draining.
    if let Err(ref e) = result {
        tracing::warn!(
            event = "projection_rebuild_failed_freeze_cursor",
            run_id = %run_id,
            error = %e,
            "Projection rebuild failed; freezing run_summaries/runs cursor"
        );
        if let Err(freeze_err) =
            crate::repos::projection_invalidation::freeze_cursor_after_retry_exhaustion(
                pool_for_freeze,
                "run_summaries",
                "runs",
                1,
            )
            .await
        {
            tracing::warn!(
                event = "projection_cursor_freeze_failed",
                run_id = %run_id,
                error = %freeze_err,
                "Failed to freeze cursor after rebuild failure"
            );
        }
    }

    result
}

/// Drain one pending projection invalidation group using the oldest source
/// watermark first. This is the production consumer paired with
/// `projection_invalidation_log`; successful rebuilds mark rows consumed inside
/// each projection writer, while failed rebuilds freeze the cursor so operators
/// see a poisoned/stale projection instead of an unbounded silent backlog.
pub async fn drain_oldest_pending_invalidation(
    pool: &PgPool,
) -> Result<Option<(String, String)>> {
    let queue = crate::repos::projection_invalidation::get_drain_priority_queue(pool).await?;
    for (projection_name, source_name) in queue {
        let result = crate::writer::PROJECTION_DRAIN
            .scope((), drain_projection_source(pool, &projection_name, &source_name))
            .await;
        match result {
            Ok(true) => return Ok(Some((projection_name, source_name))),
            Ok(false) => {
                crate::repos::projection_invalidation::freeze_cursor_after_retry_exhaustion(
                    pool,
                    &projection_name,
                    &source_name,
                    1,
                )
                .await?;
                tracing::warn!(
                    event = "projection_invalidation_unknown_source_frozen",
                    projection_name = %projection_name,
                    source_name = %source_name,
                    "Unknown projection invalidation source frozen for operator clear"
                );
                return Ok(Some((projection_name, source_name)));
            }
            Err(error) if error.is::<crate::writer::ProjectionSnapshotBusy>() => {
                tracing::debug!(%projection_name, %source_name, "Snapshot holds projection admission");
                return Ok(None);
            }
            Err(error) => {
                let _ =
                    crate::repos::projection_invalidation::freeze_cursor_after_retry_exhaustion(
                        pool,
                        &projection_name,
                        &source_name,
                        1,
                    )
                    .await;
                return Err(error).with_context(|| {
                    format!("drain projection invalidation {projection_name}/{source_name}")
                });
            }
        }
    }
    Ok(None)
}

async fn drain_projection_source(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
) -> Result<bool> {
    if projection_name == "runtime_health_summary" && source_name == "runtime" {
        rebuild_runtime_health_summary(pool).await?;
        return Ok(true);
    }

    // Return false (unknown) before fetching keys so unknown projections are
    // immediately frozen rather than producing a misleading RunId parse error.
    let is_run_scoped = matches!(
        (projection_name, source_name),
        ("run_summaries", "runs")
            | ("stage_summaries", "stages")
            | ("approval_inbox", "approvals")
            | ("run_state_projections", "runs")
            | ("artifact_index", "artifacts")
            | ("artifact_noise_summary", "artifacts")
    );
    if !is_run_scoped {
        return Ok(false);
    }

    let keys = pending_invalidation_keys(pool, projection_name, source_name, 128).await?;
    if keys.is_empty() {
        return Ok(true);
    }

    // Independent run keys share a writer flush. Bound the outstanding rebuilds
    // and let every submitted key finish even if another key fails.
    let results = stream::iter(keys)
        .map(|key| async move {
            let run_id: RunId = key
                .parse()
                .with_context(|| format!("invalid run id in projection invalidation key: {key}"))?;
            match (projection_name, source_name) {
                ("run_summaries", "runs") => rebuild_run_summary(pool, run_id).await?,
                ("stage_summaries", "stages") => rebuild_stage_summaries(pool, run_id).await?,
                ("approval_inbox", "approvals") => rebuild_approval_inbox(pool, run_id).await?,
                ("run_state_projections", "runs") => {
                    let frontier = projection_invalidation::frontier(pool).await?;
                    artifact_contracts::rebuild_projection_and_exports(pool, run_id).await?;
                    let mut tx = crate::writer::begin_repository_transaction(
                        pool,
                        "projection.invalidation.mark_consumed",
                    )
                    .await?;
                    projection_invalidation::acknowledge_frontier_tx(
                        &mut tx,
                        projection_name,
                        source_name,
                        Some(&key),
                        frontier,
                    )
                    .await?;
                    tx.commit().await?;
                }
                ("artifact_index", "artifacts") => {
                    upsert_artifact_index_entry(pool, run_id).await?
                }
                ("artifact_noise_summary", "artifacts") => {
                    rebuild_artifact_noise_summary(pool, run_id).await?
                }
                _ => unreachable!("already guarded by is_run_scoped"),
            }
            Ok::<(), anyhow::Error>(())
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    // A concurrent deferral cannot hide a genuine failure of another key.
    let mut deferred = false;
    for result in results {
        match result {
            Err(error) if error.is::<crate::writer::ProjectionSnapshotBusy>() => deferred = true,
            other => other?,
        }
    }
    if deferred {
        return Err(crate::writer::ProjectionSnapshotBusy.into());
    }
    Ok(true)
}

async fn pending_invalidation_keys(
    pool: &PgPool,
    projection_name: &str,
    source_name: &str,
    limit: i64,
) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT primary_key
         FROM projection_invalidation_log
         WHERE projection_name = $1 AND source_name = $2 AND is_consumed = 0
         GROUP BY primary_key
         ORDER BY MIN(created_at_ms),primary_key
         LIMIT $3",
    )
    .bind(projection_name)
    .bind(source_name)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| row.get::<String, _>("primary_key"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::idea::Idea;
    use domain::run::Run;

    fn make_idea(idea_id: domain::ids::IdeaId) -> Idea {
        Idea {
            id: idea_id,
            title: "P087 projection drain".to_string(),
            body: "exercise projection invalidation consumer".to_string(),
            ..crate::test_records::test_idea()
        }
    }

    fn make_run(run_id: RunId, idea_id: domain::ids::IdeaId) -> Run {
        Run {
            id: run_id,
            workflow_id: "wf-p087".to_string(),
            workflow_title: "P087".to_string(),
            workspace_root: "/tmp/p087".to_string(),
            artifact_root: "/tmp/p087/artifacts".to_string(),
            current_state: Some("state_implementation".to_string()),
            workflow_yaml_path: Some("examples/workflows/full-mvp-live.yaml".to_string()),
            agent_catalog_yaml_path: Some("examples/agents/agents.yaml".to_string()),
            ..crate::test_records::test_run(idea_id)
        }
    }

    #[tokio::test]
    async fn proposal_087_drain_oldest_pending_invalidation_rebuilds_and_marks_consumed() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let idea_id = domain::ids::IdeaId::new();
        let run_id = RunId::new();
        crate::repos::ideas::insert(&pool, &make_idea(idea_id))
            .await
            .unwrap();
        crate::repos::runs::insert(&pool, &make_run(run_id, idea_id))
            .await
            .unwrap();

        crate::repos::projection_invalidation::record_invalidation(
            &pool,
            "run_summaries",
            "runs",
            &run_id.to_string(),
            "upsert",
            None,
        )
        .await
        .unwrap();

        let drained = drain_oldest_pending_invalidation(&pool).await.unwrap();
        assert_eq!(
            drained,
            Some(("run_summaries".to_string(), "runs".to_string()))
        );

        let summary_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM run_summaries WHERE run_id = $1")
                .bind(run_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(summary_count, 1);

        let pending: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT COUNT(*) FROM projection_invalidation_log WHERE is_consumed = 0",
        );
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn proposal_087_drain_unknown_invalidation_freezes_cursor() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        crate::repos::projection_invalidation::record_invalidation(
            &pool,
            "unknown_projection",
            "unknown_source",
            "key",
            "upsert",
            None,
        )
        .await
        .unwrap();

        let drained = drain_oldest_pending_invalidation(&pool).await.unwrap();
        assert_eq!(
            drained,
            Some((
                "unknown_projection".to_string(),
                "unknown_source".to_string()
            ))
        );

        let poisoned: i64 = pg_test_support::scalar!(
            &pool,
            "SELECT is_poisoned FROM projection_cursors WHERE projection_name = 'unknown_projection' AND source_name = 'unknown_source'",
        );
        assert_eq!(poisoned, 1);
    }

    #[tokio::test]
    async fn stage_summary_artifact_lookup_has_run_stage_index() {
        let pool = crate::pg_fixture::open("").await.unwrap();
        let index_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_catalog.pg_indexes
             WHERE schemaname='public' AND indexname='idx_artifacts_run_stage_id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(
            index_exists, 1,
            "stage summary EXISTS(run_id, stage_id) must avoid a run-wide artifact scan"
        );
    }

    #[tokio::test]
    async fn p117_full_rebuild_publishes_one_run_list_readback_and_propagates_failures() {
        let pool = crate::pg_fixture::open("").await.unwrap();
        let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer.clone())
            .await
            .unwrap();
        let idea_id = domain::ids::IdeaId::new();
        let run_id = RunId::new();
        let mut run = make_run(run_id, idea_id);
        run.cancellation_settlement_log =
            Some(r#"[{"terminal_status":"cancelled","session_close_succeeded":true}]"#.into());
        crate::repos::ideas::insert(&pool, &make_idea(idea_id))
            .await
            .unwrap();
        crate::repos::runs::insert(&pool, &run).await.unwrap();
        let observed=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","UPDATE",
           "NEW.relation='control_run_summaries' AND NEW.facts->'implementation_completion_json' IS DISTINCT FROM OLD.facts->'implementation_completion_json'",
           "INSERT INTO @log@(entry) VALUES(NEW.identity)").await.unwrap();
        rebuild_all_for_run(&pool, run_id).await.unwrap();
        let applications=observed.entries().await.unwrap().iter().filter(|v| **v==run_id.to_string()).count();
        let (cancellation, completion): (String, String) = sqlx::query_as(
            "SELECT
                    cancellation_settlement_summary, implementation_completion_json
             FROM run_summaries WHERE run_id = $1",
        )
        .bind(run_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(applications, 1);
        assert_eq!(cancellation, "1/1 agents settled, 1 sessions closed");
        assert!(serde_json::from_str::<serde_json::Value>(&completion).is_ok());

        let fail_health_refresh=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","UPDATE",
        "NEW.relation='control_runtime_health_summary'","RAISE EXCEPTION 'health projection unavailable'").await.unwrap();
        assert!(rebuild_all_for_run(&pool, run_id).await.is_err());
        let poisoned: i64 = sqlx::query_scalar(
            "SELECT is_poisoned FROM projection_cursors
            WHERE projection_name='run_summaries' AND source_name='runs'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(poisoned, 1);
        fail_health_refresh.remove()
            .await
            .unwrap();
        rebuild_all_for_run(&pool, run_id).await.unwrap();
        writer.shutdown().await;
    }
}

async fn rebuild_all_for_run_on_current_thread(pool: &PgPool, run_id: RunId) -> Result<()> {
    let frontier = projection_invalidation::frontier(pool).await?;
    let writer = crate::writer::shared_writer_for(pool).await.context("projection_writer_missing")?;
    let run = run_id.to_string();
    let keys = [
        RUN_SUMMARY_KEY, STAGE_SUMMARIES_KEY, APPROVAL_INBOX_KEY,
        ARTIFACT_INDEX_KEY, ARTIFACT_NOISE_KEY,
    ].map(|part| run_projection_key(&run, part));
    let observed = Utc::now();
    // Poll each run write before flushing this group. A late submission
    // still has its ordinary timer. Leave the global health projection and
    // other runs alone. Join all outcomes before advancing the cursor.
    let (summary, stages, inbox, artifacts, noise, health, ()) = tokio::join!(
        biased;
        rebuild_run_summary_row(pool, run_id, observed),
        rebuild_stage_summaries_on_current_thread(pool, run_id),
        rebuild_approval_inbox_on_current_thread(pool, run_id),
        upsert_artifact_index_entry_on_current_thread(pool, run_id),
        rebuild_artifact_noise_summary(pool, run_id),
        rebuild_runtime_health_summary(pool),
        writer.flush_projection_keys(&keys),
    );
    summary?;
    stages?;
    inbox?;
    artifacts?;
    artifact_contracts::rebuild_projection_and_exports(pool, run_id).await?;
    noise?;
    health?;
    // The enriched fields update the existing summary row. Acknowledge its original
    // invalidation watermark only after its complete readback has been published.
    finish_run_summary_readbacks(pool, run_id, frontier).await?;

    info!(run_id = %run_id, "Full projection rebuild complete");
    Ok(())
}
