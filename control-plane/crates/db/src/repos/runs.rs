use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Postgres, PgPool, Transaction};

pub use crate::session_store::authority::native::start::Start;
use domain::ids::{IdeaId, RunId};
use domain::run::{Run, RunStatus};

use crate::writer::begin_registered_immediate_transaction;

pub(crate) mod postgres;

pub use crate::session_store::reader::diagnostics::Metadata;

/// Read the presence of optional records together. Rows with records still
/// use their existing readers, including the side-effect authorization check.
pub async fn operator_metadata(pool: &PgPool, ids: &[&str], operator: bool) -> Result<Vec<Metadata>> {
    use domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID;
    if let Some(reader) = crate::session_store::reader::Reader::operator(pool).await? {
        return reader.run_metadata(ids, operator).await;
    }
    Ok(sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM artifact_contract_summaries WHERE run_id=ids.value
                       AND contract_id=$2 AND is_active=1) AS assessment,
                CASE WHEN $3 THEN
                    EXISTS(SELECT 1 FROM p114_run_admissions WHERE run_id=ids.value)
                    OR EXISTS(SELECT 1 FROM rollout_contract_checks WHERE run_id=ids.value
                              AND lifecycle_state='terminal') ELSE false END AS rollout,
                CASE WHEN $3 THEN EXISTS(SELECT 1 FROM code_writer_completion_receipt_links
                                         WHERE run_id=ids.value) ELSE false END AS receipts,
                CASE WHEN $3 THEN EXISTS(SELECT 1 FROM side_effects WHERE run_id=ids.value)
                     ELSE false END AS effects
         FROM forge.entries($1) ids ORDER BY ids.key::bigint",
    )
    .bind(serde_json::to_string(ids)?)
    .bind(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID)
    .bind(operator)
    .fetch_all(pool)
    .await?)
}

/// The declared transport and both generation numbers belong to one read snapshot.
#[derive(sqlx::FromRow)]
pub struct TransportSnapshot {
    pub workflow_snapshot_json: Option<String>,
    pub generation: Option<i64>,
    pub base_generation: Option<i64>,
}

pub async fn transport_snapshot(pool: &PgPool, id: RunId) -> Result<TransportSnapshot> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::transport_snapshot(&owner, id).await;
    }
    sqlx::query_as(
        "SELECT r.workflow_snapshot_json,g.generation,g.base_generation FROM runs r
         LEFT JOIN workflow_output_generations g ON g.run_id=r.id
         WHERE r.id=$1 ORDER BY g.generation DESC LIMIT 1",
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await?
    .context("rollout readback run not found")
}



pub async fn insert(pool: &PgPool, run: &Run) -> Result<()> {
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

pub async fn insert_tx(tx: &mut Transaction<'_, Postgres>, run: &Run) -> Result<()> {
    insert_run_query(run)
        .execute(&mut **tx)
        .await
        .context("insert run")?;
    Ok(())
}

pub async fn find_by_id(pool: &PgPool, id: RunId) -> Result<Option<Run>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::find_by_id(&owner, id).await;
    }
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM runs WHERE id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(pool)
        .await
        .context("find run by id")?;

    row.map(|r| parse_run_row(&r)).transpose()
}

pub async fn find_by_id_tx(tx: &mut Transaction<'_, Postgres>, id: RunId) -> Result<Option<Run>> {
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM runs WHERE id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(&mut **tx)
        .await
        .context("find run by id")?;

    row.map(|r| parse_run_row(&r)).transpose()
}

pub async fn list_by_idea(pool: &PgPool, idea_id: IdeaId) -> Result<Vec<Run>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::list_by_idea(&owner, idea_id).await;
    }
    let idea_id_str = idea_id.to_string();
    let query =
        format!("SELECT {SELECT_COLS} FROM runs WHERE idea_id = $1 ORDER BY started_at DESC");
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(idea_id_str)
        .fetch_all(pool)
        .await
        .context("list runs by idea")?;

    rows.iter().map(|r| parse_run_row(r)).collect()
}

/// Reject known continuation reservations before StartRun probes caller paths.
/// The insert trigger remains the authority for a reservation racing this read.
pub async fn check_continuation_start_guard(pool: &PgPool, idea_id: IdeaId) -> Result<()> {
    let mut tx = crate::session_store::reader::Reader::continuation_snapshot(pool).await?;
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM run_continuations WHERE idea_id=$1 AND phase IN ('preparing','prepared','needs_reconciliation','aborting'))",
    )
    .bind(idea_id.to_string())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    if reserved {
        crate::metrics::record_continuation_guard_denied();
        anyhow::bail!("continuation_in_progress");
    }
    Ok(())
}

pub async fn list_active(pool: &PgPool) -> Result<Vec<Run>> {
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::list_active(&owner).await;
    }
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
pub async fn list_recoverable(pool: &PgPool) -> Result<Vec<Run>> {
    let query = format!(
        "SELECT {SELECT_COLS} FROM runs WHERE status NOT IN ('completed','failed','cancelled') AND NOT EXISTS (SELECT 1 FROM run_execution_fences f WHERE f.source_run_id=runs.id) ORDER BY started_at DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .fetch_all(pool)
        .await
        .context("list recoverable runs")?;
    rows.iter().map(parse_run_row).collect()
}

pub async fn list_completed(pool: &PgPool, limit: i64) -> Result<Vec<Run>> {
    let limit = limit.clamp(1, 1000);
    if let Some(owner) = postgres::owner(pool).await? {
        return postgres::list_completed(&owner, limit).await;
    }
    let query = format!(
        "SELECT {SELECT_COLS} FROM runs WHERE status = 'completed' ORDER BY completed_at DESC, started_at DESC LIMIT $1"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(limit)
        .fetch_all(pool)
        .await
        .context("list completed runs")?;

    rows.iter().map(|r| parse_run_row(r)).collect()
}

/// Only a settled grant of the current attempt can end a manual wait. The
/// control commit publishes this change with the decision and its AdvanceRun.
/// Keep the wait for post-approval tasks, cancellation and competing gates.
pub async fn resume_granted_gate_tx(
    tx: &mut Transaction<'_, Postgres>,
    run: RunId,
    stage: domain::ids::StageExecutionId,
    approval: domain::ids::ApprovalId,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE runs SET status='running'
         WHERE id=$1 AND status='waiting_approval' AND completed_at IS NULL
           AND cancellation_requested_at IS NULL AND cancellation_settled_at IS NULL
           AND EXISTS (
             SELECT 1 FROM stage_executions s
             JOIN approvals a ON a.run_id=s.run_id AND a.stage_id=s.stage_id
             LEFT JOIN workflow_gate_approval_attempts l ON l.approval_id=a.id
             WHERE s.run_id=runs.id AND s.stage_id=runs.current_state AND s.id=$2
               AND s.stage_type='manual_gate' AND s.status='completed'
               AND s.settlement_kind='completed' AND s.completed_at IS NOT NULL
               AND a.id=$3 AND a.decision='granted' AND a.decided_at IS NOT NULL
               AND (l.approval_id IS NULL OR l.stage_execution_id=s.id)
               AND s.id=(SELECT n.id FROM stage_executions n
                         WHERE n.run_id=s.run_id AND n.stage_id=s.stage_id
                         ORDER BY n.iteration DESC,n.attempt_number DESC,n.started_at DESC,n.rowid DESC LIMIT 1))
           AND NOT EXISTS (SELECT 1 FROM stage_executions t WHERE t.run_id=runs.id
                           AND t.status='waiting_approval')
           AND NOT EXISTS (SELECT 1 FROM approvals p WHERE p.run_id=runs.id
                           AND p.decision IN ('pending','requested'))",
    )
    .bind(run.to_string())
    .bind(stage.to_string())
    .bind(approval.to_string())
    .execute(&mut **tx)
    .await
    .context("resume granted manual gate")?;
    Ok(result.rows_affected() == 1)
}

/// A gate with run_after_approval keeps the wait until its AdvanceRun.
/// Claiming InvokeAgent requires a running run as well as a running stage.
/// Recheck the grant and all competing waits in the same writer transaction.
pub async fn resume_post_approval_tasks(
    pool: &PgPool,
    run: RunId,
    state: &str,
    stage: domain::ids::StageExecutionId,
    legacy_files: bool,
) -> Result<bool> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.resume_post_approval_tasks").await?;
    let granted = super::approvals::decision_for_attempt(
        &mut tx, run, state, Some(stage), legacy_files,
    ).await?;
    if granted.as_deref() != Some("granted") {
        tx.rollback().await?;
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE runs SET status='running'
         WHERE id=$1 AND current_state=$2 AND status='waiting_approval'
           AND completed_at IS NULL AND cancellation_requested_at IS NULL
           AND cancellation_settled_at IS NULL
           AND EXISTS (
             SELECT 1 FROM stage_executions s
             WHERE s.run_id=runs.id AND s.stage_id=runs.current_state AND s.id=$3
               AND s.stage_type='manual_gate' AND s.status='running'
               AND s.completed_at IS NULL AND s.settlement_kind IS NULL
               AND s.id=(SELECT n.id FROM stage_executions n
                         WHERE n.run_id=s.run_id AND n.stage_id=s.stage_id
                         ORDER BY n.iteration DESC,n.attempt_number DESC,n.started_at DESC,n.rowid DESC LIMIT 1))
           AND NOT EXISTS (SELECT 1 FROM stage_executions t WHERE t.run_id=runs.id
                           AND t.status='waiting_approval')
           AND NOT EXISTS (SELECT 1 FROM approvals p WHERE p.run_id=runs.id
                           AND p.decision IN ('pending','requested'))",
    )
    .bind(run.to_string())
    .bind(state)
    .bind(stage.to_string())
    .execute(&mut **tx)
    .await
    .context("resume post-approval tasks")?
    .rows_affected() == 1;
    tx.commit().await?;
    Ok(changed)
}

pub async fn update_status(pool: &PgPool, id: RunId, status: RunStatus) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.update_status").await?;
    update_status_tx(&mut tx, id, status).await?;
    tx.commit().await?;
    Ok(())
}

/// Whether the run still matches the image an advance was planned from. A
/// cancel or another transition committed since then must win over that plan.
pub async fn unchanged_tx(tx: &mut Transaction<'_, Postgres>, seen: &Run) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE id=$1 AND status=$2
           AND current_state IS NOT DISTINCT FROM $3 AND completed_at IS NULL
           AND cancellation_requested_at IS NULL AND cancellation_settled_at IS NULL)",
    )
    .bind(seen.id.to_string())
    .bind(seen.status.to_string())
    .bind(&seen.current_state)
    .fetch_one(&mut **tx)
    .await
    .context("recheck planned run")
}

pub async fn update_status_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    status: RunStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    sqlx::query(r#"UPDATE runs SET status = $1 WHERE id = $2"#)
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
pub async fn update_current_state(pool: &PgPool, id: RunId, state: &str) -> Result<()> {
    let mut tx =
        crate::writer::begin_repository_transaction(pool, "runs.update_current_state").await?;
    update_current_state_tx(&mut tx, id, state).await?;
    tx.commit().await?;
    Ok(())
}

/// Update workflow state in the caller's existing transaction.
pub async fn update_current_state_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    state: &str,
) -> Result<()> {
    let id_str = id.to_string();
    sqlx::query(r#"UPDATE runs SET current_state = $1 WHERE id = $2"#)
        .bind(state)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("update run current_state")?;
    Ok(())
}

pub async fn update_drift_detection(
    pool: &PgPool,
    id: RunId,
    detected_at: DateTime<Utc>,
    details_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "runs.update_drift_detection",
        sqlx::query(
            r#"UPDATE runs SET drift_detected_at = $1, drift_details_json = $2 WHERE id = $3"#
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
    pool: &PgPool,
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
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    requested_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let status = RunStatus::Cancelling.to_string();
    sqlx::query(r#"UPDATE runs SET status = $1, cancellation_requested_at = $2 WHERE id = $3"#)
        .bind(status)
        .bind(requested_at.to_rfc3339())
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("mark run cancelling")?;
    Ok(())
}

pub async fn mark_cancelled(pool: &PgPool, id: RunId, settled_at: DateTime<Utc>) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.mark_cancelled").await?;
    mark_cancelled_tx(&mut tx, id, settled_at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn mark_cancelled_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    settled_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let settled_at_str = settled_at.to_rfc3339();
    let status = RunStatus::Cancelled.to_string();
    sqlx::query(r#"UPDATE runs SET status = $1, cancellation_settled_at = $2 WHERE id = $3"#)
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
    pool: &PgPool,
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
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    settlement_log: &str,
) -> Result<()> {
    sqlx::query(r#"UPDATE runs SET cancellation_settlement_log = $1 WHERE id = $2"#)
        .bind(settlement_log)
        .bind(id.to_string())
        .execute(&mut **tx)
        .await
        .context("update cancellation settlement log")?;
    Ok(())
}

pub async fn finalize_cancellation(
    pool: &PgPool,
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
           SET status = $1, cancellation_settled_at = $2, cancellation_settlement_log = $3
           WHERE id = $4"#,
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
    pool: &PgPool,
    id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "runs.mark_completed").await?;
    mark_completed_tx(&mut tx, id, completed_at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn mark_completed_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let completed_at_str = completed_at.to_rfc3339();
    let status = RunStatus::Completed.to_string();
    sqlx::query(r#"UPDATE runs SET status = $1, completed_at = $2 WHERE id = $3"#)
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
    pool: &PgPool,
    id: RunId,
    worktree_root: &str,
    base_branch: &str,
    base_revision: &str,
    target_branch: &str,
) -> Result<()> {
    let id_str = id.to_string();
    crate::execute_repository_write!(pool, "runs.update_worktree_fields", sqlx::query(
        r#"UPDATE runs SET worktree_root = $1, base_branch = $2, base_revision = $3, target_branch = $4 WHERE id = $5"#,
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
