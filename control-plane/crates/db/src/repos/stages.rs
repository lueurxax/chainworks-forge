use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::ids::{RunId, StageExecutionId};
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};

pub async fn insert(pool: &SqlitePool, stage: &StageExecution) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "stages.insert").await?;
    insert_tx(&mut tx, stage).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, stage: &StageExecution) -> Result<()> {
    insert_stage_execution_query(stage)
        .execute(&mut **tx)
        .await
        .context("insert stage execution")?;
    Ok(())
}

const SELECT_COLS: &str = r#"id, run_id, stage_id, label, status, iteration, attempt_number,
             settlement_kind, started_at, completed_at,
             owner_agent, provider, model, stage_type,
             validation_failure_json, evidence_packet_json, recovery_snapshot_json, retry_reason"#;

pub async fn find_by_id(pool: &SqlitePool, id: StageExecutionId) -> Result<Option<StageExecution>> {
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM stage_executions WHERE id = ?1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(pool)
        .await
        .context("find stage execution by id")?;

    row.map(|r| parse_stage_row(&r)).transpose()
}

pub async fn find_by_id_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: StageExecutionId,
) -> Result<Option<StageExecution>> {
    let id_str = id.to_string();
    let query = format!("SELECT {SELECT_COLS} FROM stage_executions WHERE id = ?1");
    let row = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(id_str)
        .fetch_optional(&mut **tx)
        .await
        .context("find stage execution by id")?;

    row.map(|r| parse_stage_row(&r)).transpose()
}

pub async fn list_by_run(pool: &SqlitePool, run_id: RunId) -> Result<Vec<StageExecution>> {
    let run_id_str = run_id.to_string();
    let query = format!(
        "SELECT {SELECT_COLS} FROM stage_executions WHERE run_id = ?1 ORDER BY started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id_str)
        .fetch_all(pool)
        .await
        .context("list stage executions by run")?;

    rows.iter().map(|r| parse_stage_row(r)).collect()
}

pub async fn list_by_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: RunId,
) -> Result<Vec<StageExecution>> {
    let run_id_str = run_id.to_string();
    let query = format!(
        "SELECT {SELECT_COLS} FROM stage_executions WHERE run_id = ?1 ORDER BY started_at ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
        .bind(run_id_str)
        .fetch_all(&mut **tx)
        .await
        .context("list stage executions by run")?;

    rows.iter().map(|r| parse_stage_row(r)).collect()
}

pub async fn update_status(
    pool: &SqlitePool,
    id: StageExecutionId,
    status: StageStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    crate::execute_repository_write!(
        pool,
        "stages.update_status",
        sqlx::query(r#"UPDATE stage_executions SET status = ?1 WHERE id = ?2"#)
            .bind(status_str)
            .bind(id_str)
    )
    .context("update stage execution status")?;
    Ok(())
}

pub async fn update_status_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: StageExecutionId,
    status: StageStatus,
) -> Result<()> {
    let id_str = id.to_string();
    let status_str = status.to_string();
    sqlx::query(r#"UPDATE stage_executions SET status = ?1 WHERE id = ?2"#)
        .bind(status_str)
        .bind(id_str)
        .execute(&mut **tx)
        .await
        .context("update stage execution status")?;
    Ok(())
}

pub async fn settle(
    pool: &SqlitePool,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
) -> Result<()> {
    let mut tx = crate::writer::begin_repository_transaction(pool, "stages.settle").await?;
    settle_tx(&mut tx, id, kind, at).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn settle_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
) -> Result<()> {
    let id_str = id.to_string();
    let kind_str = kind.to_string();
    let at_str = at.to_rfc3339();
    let status = match kind {
        StageSettlementKind::Completed => StageStatus::Completed.to_string(),
        StageSettlementKind::Skipped => StageStatus::Skipped.to_string(),
        StageSettlementKind::Failed => StageStatus::Failed.to_string(),
    };

    sqlx::query(
        r#"UPDATE stage_executions SET status = ?1, settlement_kind = ?2, completed_at = ?3 WHERE id = ?4"#,
    )
    .bind(status)
    .bind(kind_str)
    .bind(at_str)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("settle stage execution")?;
    Ok(())
}

pub async fn settle_with_terminal_reason_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: StageExecutionId,
    kind: StageSettlementKind,
    at: DateTime<Utc>,
    terminal_reason: &str,
) -> Result<()> {
    let id_str = id.to_string();
    let kind_str = kind.to_string();
    let at_str = at.to_rfc3339();
    let status = match kind {
        StageSettlementKind::Completed => StageStatus::Completed.to_string(),
        StageSettlementKind::Skipped => StageStatus::Skipped.to_string(),
        StageSettlementKind::Failed => StageStatus::Failed.to_string(),
    };

    sqlx::query(
        r#"UPDATE stage_executions
           SET status = ?1, settlement_kind = ?2, completed_at = ?3, terminal_reason = ?4
           WHERE id = ?5"#,
    )
    .bind(status)
    .bind(kind_str)
    .bind(at_str)
    .bind(terminal_reason)
    .bind(id_str)
    .execute(&mut **tx)
    .await
    .context("settle stage execution with terminal reason")?;
    Ok(())
}

pub async fn update_validation_failure_json(
    pool: &SqlitePool,
    id: StageExecutionId,
    validation_failure_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "stages.update_validation_failure_json",
        sqlx::query(r#"UPDATE stage_executions SET validation_failure_json = ?1 WHERE id = ?2"#)
            .bind(validation_failure_json)
            .bind(id.to_string())
    )
    .context("update stage validation failure json")?;
    Ok(())
}

pub async fn update_validation_failure_json_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: StageExecutionId,
    validation_failure_json: &str,
) -> Result<()> {
    sqlx::query(r#"UPDATE stage_executions SET validation_failure_json = ?1 WHERE id = ?2"#)
        .bind(validation_failure_json)
        .bind(id.to_string())
        .execute(&mut **tx)
        .await
        .context("update stage validation failure json (tx)")?;
    Ok(())
}

pub async fn update_recovery_snapshot_json(
    pool: &SqlitePool,
    id: StageExecutionId,
    recovery_snapshot_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "stages.update_recovery_snapshot_json",
        sqlx::query(r#"UPDATE stage_executions SET recovery_snapshot_json = ?1 WHERE id = ?2"#)
            .bind(recovery_snapshot_json)
            .bind(id.to_string())
    )
    .context("update stage recovery snapshot json")?;
    Ok(())
}

pub async fn update_evidence_packet_json(
    pool: &SqlitePool,
    id: StageExecutionId,
    evidence_packet_json: &str,
) -> Result<()> {
    crate::execute_repository_write!(
        pool,
        "stages.update_evidence_packet_json",
        sqlx::query(r#"UPDATE stage_executions SET evidence_packet_json = ?1 WHERE id = ?2"#)
            .bind(evidence_packet_json)
            .bind(id.to_string())
    )
    .context("update stage evidence packet json")?;
    Ok(())
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/stages.rs"));
