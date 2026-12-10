use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::approval::{Approval, ApprovalDecision};
use domain::ids::{ApprovalId, RunId};

pub async fn insert(pool: &SqlitePool, approval: &Approval) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "approvals.insert").await?;
    insert_tx(&mut tx, approval).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, approval: &Approval) -> Result<()> {
    let id = approval.id.to_string();
    let run_id = approval.run_id.to_string();
    let decision = approval.decision.to_string();
    let requested_at = approval.requested_at.to_rfc3339();
    let decided_at = approval.decided_at.map(|t| t.to_rfc3339());
    let expires_at = approval.expires_at.map(|t| t.to_rfc3339());

    sqlx::query(
        r#"
        INSERT INTO approvals (id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        "#,
    )
    .bind(id)
    .bind(run_id)
    .bind(&approval.stage_id)
    .bind(decision)
    .bind(requested_at)
    .bind(decided_at)
    .bind(&approval.comment)
    .bind(expires_at)
    .execute(&mut **tx)
    .await
    .context("insert approval")?;
    Ok(())
}

pub async fn find_by_id(pool: &SqlitePool, id: ApprovalId) -> Result<Option<Approval>> {
    let id_str = id.to_string();
    let row = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals WHERE id = ?1"#,
    )
    .bind(id_str)
    .fetch_optional(pool)
    .await
    .context("find approval by id")?;

    row.map(parse_approval_row).transpose()
}

/// P072: Transaction-scoped lookup by approval_id for ResolveApproval.
pub async fn find_by_id_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: ApprovalId,
) -> Result<Option<Approval>> {
    let id_str = id.to_string();
    let row = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals WHERE id = ?1"#,
    )
    .bind(id_str)
    .fetch_optional(&mut **tx)
    .await
    .context("find approval by id (tx)")?;

    row.map(parse_approval_row).transpose()
}

/// Find the pending approval for a given run_id and stage_id.
/// Returns the most recently requested pending approval if multiple exist.
pub async fn find_pending_by_run_stage(
    pool: &SqlitePool,
    run_id: RunId,
    stage_id: &str,
) -> Result<Option<Approval>> {
    let run_id_str = run_id.to_string();
    let row = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals
           WHERE run_id = ?1 AND stage_id = ?2 AND (decision = 'pending' OR decision = 'requested')
           ORDER BY requested_at DESC
           LIMIT 1"#,
    )
    .bind(run_id_str)
    .bind(stage_id)
    .fetch_optional(pool)
    .await
    .context("find pending approval by run and stage")?;

    row.map(parse_approval_row).transpose()
}

pub async fn list_pending(pool: &SqlitePool) -> Result<Vec<Approval>> {
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals
           WHERE (decision = 'pending' OR decision = 'requested')
             AND EXISTS (
                   SELECT 1 FROM runs r
                    WHERE r.id = approvals.run_id
                      AND r.status NOT IN ('completed', 'failed', 'cancelled')
                 )
           ORDER BY requested_at ASC"#,
    )
    .fetch_all(pool)
    .await
    .context("list pending approvals")?;

    rows.into_iter().map(parse_approval_row).collect()
}

pub async fn list_by_run(pool: &SqlitePool, run_id: RunId) -> Result<Vec<Approval>> {
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals WHERE run_id = ?1 ORDER BY requested_at ASC"#,
    )
    .bind(run_id_str)
    .fetch_all(pool)
    .await
    .context("list approvals by run")?;

    rows.into_iter().map(parse_approval_row).collect()
}

pub async fn list_by_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: RunId,
) -> Result<Vec<Approval>> {
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT id, run_id, stage_id, decision, requested_at, decided_at, comment, expires_at
           FROM approvals WHERE run_id = ?1 ORDER BY requested_at ASC"#,
    )
    .bind(run_id_str)
    .fetch_all(&mut **tx)
    .await
    .context("list approvals by run")?;

    rows.into_iter().map(parse_approval_row).collect()
}

pub async fn resolve(
    pool: &SqlitePool,
    id: ApprovalId,
    decision: ApprovalDecision,
    decided_at: DateTime<Utc>,
    comment: Option<String>,
) -> Result<()> {
    let id_str = id.to_string();
    let decision_str = decision.to_string();
    let decided_at_str = decided_at.to_rfc3339();

    crate::execute_repository_write!(pool, "approvals.resolve", sqlx::query(
        r#"UPDATE approvals SET decision = ?1, decided_at = ?2, comment = COALESCE(?3, comment) WHERE id = ?4"#,
    )
    .bind(decision_str)
    .bind(decided_at_str)
    .bind(comment)
    .bind(id_str))
    .context("resolve approval")?;
    Ok(())
}

pub async fn resolve_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: ApprovalId,
    decision: ApprovalDecision,
    decided_at: DateTime<Utc>,
    comment: Option<String>,
) -> Result<()> {
    let id_str = id.to_string();
    let decision_str = decision.to_string();
    let decided_at_str = decided_at.to_rfc3339();

    sqlx::query(
        r#"UPDATE approvals SET decision = ?1, decided_at = ?2, comment = COALESCE(?3, comment) WHERE id = ?4"#,
    )
    .bind(decision_str)
    .bind(decided_at_str)
    .bind(comment)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("resolve approval")?;
    Ok(())
}

pub async fn expire_pending_by_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: RunId,
    decided_at: DateTime<Utc>,
    comment: Option<String>,
) -> Result<u64> {
    let run_id_str = run_id.to_string();
    let decided_at_str = decided_at.to_rfc3339();
    let result = sqlx::query(
        r#"UPDATE approvals
              SET decision = 'expired',
                  decided_at = ?1,
                  comment = COALESCE(?2, comment)
            WHERE run_id = ?3
              AND decision IN ('pending', 'requested')"#,
    )
    .bind(decided_at_str)
    .bind(comment)
    .bind(run_id_str)
    .execute(&mut **tx)
    .await
    .context("expire pending approvals by run")?;
    Ok(result.rows_affected())
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/approvals.rs"));
