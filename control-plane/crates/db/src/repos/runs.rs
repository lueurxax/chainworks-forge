use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::ids::{IdeaId, RunId};
use domain::run::{Run, RunStatus};

use crate::writer::begin_registered_immediate_transaction;

pub async fn insert(pool: &SqlitePool, run: &Run) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "runs.insert",
            crate::write_class::WriteLane::CriticalBarrier,
            "runs.insert",
        ),
        "runs.insert",
    )
    .await?;
    insert_tx(&mut tx, run).await?;
    tx.commit().await.context("commit insert run")?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, run: &Run) -> Result<()> {
    insert_run_query(run)
        .execute(&mut **tx)
        .await
        .context("insert run")?;
    Ok(())
}

pub async fn find_by_id(pool: &SqlitePool, id: RunId) -> Result<Option<Run>> {
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM runs WHERE id = ?1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(pool)
        .await
        .context("find run by id")?;

    row.map(|r| parse_run_row(&r)).transpose()
}

pub async fn find_by_id_tx(tx: &mut Transaction<'_, Sqlite>, id: RunId) -> Result<Option<Run>> {
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM runs WHERE id = ?1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(&mut **tx)
        .await
        .context("find run by id")?;

    row.map(|r| parse_run_row(&r)).transpose()
}

pub async fn list_by_idea(pool: &SqlitePool, idea_id: IdeaId) -> Result<Vec<Run>> {
    let idea_id_str = idea_id.to_string();
    let query =
        format!("SELECT {SELECT_COLS} FROM runs WHERE idea_id = ?1 ORDER BY started_at DESC");
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(idea_id_str)
        .fetch_all(pool)
        .await
        .context("list runs by idea")?;

    rows.iter().map(|r| parse_run_row(r)).collect()
}

/// Reject known continuation reservations before StartRun probes caller paths.
/// The insert trigger remains the authority for a reservation racing this read.
pub async fn check_continuation_start_guard(pool: &SqlitePool, idea_id: IdeaId) -> Result<()> {
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM run_continuations WHERE idea_id=? AND phase IN ('preparing','prepared','needs_reconciliation','aborting'))",
    )
    .bind(idea_id.to_string())
    .fetch_one(pool)
    .await?;
    if reserved {
        crate::metrics::record_continuation_guard_denied();
        anyhow::bail!("continuation_in_progress");
    }
    Ok(())
}

pub async fn list_active(pool: &SqlitePool) -> Result<Vec<Run>> {
    let query = format!(
        "SELECT {SELECT_COLS} FROM runs WHERE status NOT IN ('completed', 'failed', 'cancelled') ORDER BY started_at DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .fetch_all(pool)
        .await
        .context("list active runs")?;

    rows.iter().map(|r| parse_run_row(r)).collect()
}

/// Recovery selects execution owners, not all operator-visible blocked history.
pub async fn list_recoverable(pool: &SqlitePool) -> Result<Vec<Run>> {
    let query = format!(
        "SELECT {SELECT_COLS} FROM runs WHERE status NOT IN ('completed','failed','cancelled') AND NOT EXISTS (SELECT 1 FROM run_execution_fences f WHERE f.source_run_id=runs.id) ORDER BY started_at DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .fetch_all(pool)
        .await
        .context("list recoverable runs")?;
    rows.iter().map(parse_run_row).collect()
}

pub async fn list_completed(pool: &SqlitePool, limit: i64) -> Result<Vec<Run>> {
    let limit = limit.clamp(1, 1000);
    let query = format!(
        "SELECT {SELECT_COLS} FROM runs WHERE status = 'completed' ORDER BY completed_at DESC, started_at DESC LIMIT ?1"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(limit)
        .fetch_all(pool)
        .await
        .context("list completed runs")?;

    rows.iter().map(|r| parse_run_row(r)).collect()
}

pub async fn update_status(pool: &SqlitePool, id: RunId, status: RunStatus) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.update_status").await?;
    update_status_tx(&mut tx, id, status).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn update_status_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: RunId,
    status: RunStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    sqlx::query(r#"UPDATE runs SET status = ?1 WHERE id = ?2"#)
        .bind(status_str)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("update run status")?;

    if status.is_terminal() {
        // P087: Trigger projection invalidation for terminal transition
        crate::repos::projections::invalidate_projections_terminal(tx, id).await?;
    }
    Ok(())
}

/// Update the current_state for a workflow-driven run.
pub async fn update_current_state(pool: &SqlitePool, id: RunId, state: &str) -> Result<()> {
    let id_str = id.to_string();
    crate::execute_repository_write!(
        pool,
        "runs.update_current_state",
        sqlx::query(r#"UPDATE runs SET current_state = ?1 WHERE id = ?2"#)
            .bind(state)
            .bind(id_str)
    )
    .context("update run current_state")?;
    Ok(())
}

pub async fn update_drift_detection(
    pool: &SqlitePool,
    id: RunId,
    detected_at: DateTime<Utc>,
    details_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "runs.update_drift_detection",
        sqlx::query(
            r#"UPDATE runs SET drift_detected_at = ?1, drift_details_json = ?2 WHERE id = ?3"#
        )
        .bind(detected_at.to_rfc3339())
        .bind(details_json)
        .bind(id.to_string())
    )
    .context("update run drift detection")?;
    Ok(())
}

/// Transition a run into the Cancelling state with a cancellation timestamp.
pub async fn mark_cancelling(
    pool: &SqlitePool,
    id: RunId,
    requested_at: DateTime<Utc>,
) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "runs.mark_cancelling",
            crate::write_class::WriteLane::CriticalBarrier,
            "runs.mark_cancelling",
        ),
        "runs.mark_cancelling",
    )
    .await?;
    mark_cancelling_tx(&mut tx, id, requested_at).await?;
    tx.commit().await.context("commit mark run cancelling")?;
    Ok(())
}

pub async fn mark_cancelling_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: RunId,
    requested_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let status = RunStatus::Cancelling.to_string();
    sqlx::query(r#"UPDATE runs SET status = ?1, cancellation_requested_at = ?2 WHERE id = ?3"#)
        .bind(status)
        .bind(requested_at.to_rfc3339())
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("mark run cancelling")?;
    Ok(())
}

pub async fn mark_cancelled(pool: &SqlitePool, id: RunId, settled_at: DateTime<Utc>) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.mark_cancelled").await?;
    mark_cancelled_tx(&mut tx, id, settled_at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn mark_cancelled_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: RunId,
    settled_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let settled_at_str = settled_at.to_rfc3339();
    let status = RunStatus::Cancelled.to_string();
    sqlx::query(r#"UPDATE runs SET status = ?1, cancellation_settled_at = ?2 WHERE id = ?3"#)
        .bind(status)
        .bind(settled_at_str)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("mark run cancelled")?;

    // P087: Trigger projection invalidation for terminal transition
    crate::repos::projections::invalidate_projections_terminal(tx, id).await?;

    Ok(())
}

pub async fn update_cancellation_settlement_log(
    pool: &SqlitePool,
    id: RunId,
    settlement_log: &str,
) -> Result<()> {
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "runs.update_cancellation_settlement_log",
            crate::write_class::WriteLane::CriticalBarrier,
            "runs.update_cancellation_settlement_log",
        ),
        "runs.update_cancellation_settlement_log",
    )
    .await?;
    update_cancellation_settlement_log_tx(&mut tx, id, settlement_log).await?;
    tx.commit()
        .await
        .context("commit update cancellation settlement log")?;
    Ok(())
}

pub async fn update_cancellation_settlement_log_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: RunId,
    settlement_log: &str,
) -> Result<()> {
    sqlx::query(r#"UPDATE runs SET cancellation_settlement_log = ?1 WHERE id = ?2"#)
        .bind(settlement_log)
        .bind(id.to_string())
        .execute(&mut **tx)
        .await
        .context("update cancellation settlement log")?;
    Ok(())
}

pub async fn finalize_cancellation(
    pool: &SqlitePool,
    id: RunId,
    settled_at: DateTime<Utc>,
    settlement_log: &str,
) -> Result<()> {
    let status = RunStatus::Cancelled.to_string();
    crate::execute_repository_write!(
        pool,
        "runs.finalize_cancellation",
        sqlx::query(
            r#"UPDATE runs
           SET status = ?1, cancellation_settled_at = ?2, cancellation_settlement_log = ?3
           WHERE id = ?4"#,
        )
        .bind(status)
        .bind(settled_at.to_rfc3339())
        .bind(settlement_log)
        .bind(id.to_string())
    )
    .context("finalize run cancellation")?;
    Ok(())
}

pub async fn mark_completed(
    pool: &SqlitePool,
    id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.mark_completed").await?;
    mark_completed_tx(&mut tx, id, completed_at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn mark_completed_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let completed_at_str = completed_at.to_rfc3339();
    let status = RunStatus::Completed.to_string();
    sqlx::query(r#"UPDATE runs SET status = ?1, completed_at = ?2 WHERE id = ?3"#)
        .bind(status)
        .bind(completed_at_str)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("mark run completed")?;

    // P087: Trigger projection invalidation for terminal transition
    crate::repos::projections::invalidate_projections_terminal(tx, id).await?;

    Ok(())
}

/// Update worktree fields after provisioning (Proposal 007).
pub async fn update_worktree_fields(
    pool: &SqlitePool,
    id: RunId,
    worktree_root: &str,
    base_branch: &str,
    base_revision: &str,
    target_branch: &str,
) -> Result<()> {
    let id_str = id.to_string();
    crate::execute_repository_write!(pool, "runs.update_worktree_fields", sqlx::query(
        r#"UPDATE runs SET worktree_root = ?1, base_branch = ?2, base_revision = ?3, target_branch = ?4 WHERE id = ?5"#,
    )
    .bind(worktree_root)
    .bind(base_branch)
    .bind(base_revision)
    .bind(target_branch)
    .bind(id_str))
    .context("update run worktree fields")?;
    Ok(())
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/runs.rs"));
