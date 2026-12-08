use anyhow::{Context, Result};

use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::ids::{RunId, SystemExecutionId};
use domain::routing::{SystemExecution, SystemExecutionStatus};

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, exec: &SystemExecution) -> Result<()> {
    insert_system_execution_query(exec)
        .execute(&mut **tx)
        .await
        .context("insert system_execution")?;
    Ok(())
}

pub async fn insert(pool: &SqlitePool, exec: &SystemExecution) -> Result<()> {
    let mut tx = crate::writer::begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "system_executions.insert",
            crate::write_class::WriteLane::CriticalBarrier,
            "system_executions.insert",
        ),
        "system_executions.insert",
    )
    .await?;
    insert_tx(&mut tx, exec).await?;
    tx.commit()
        .await
        .context("commit insert system_execution")?;
    Ok(())
}

pub async fn find_by_id(
    pool: &SqlitePool,
    id: SystemExecutionId,
) -> Result<Option<SystemExecution>> {
    let row = sqlx::query(
        "SELECT id, run_id, stage_id, attempt_id, task_id, task_type, status, started_at, \
         completed_at, receipt_id, plan_hash, failure_kind FROM system_executions WHERE id = ?1",
    )
    .bind(id.to_string())
    .fetch_optional(pool)
    .await
    .context("find system_execution by id")?;

    row.map(|r| parse_row(&r)).transpose()
}

pub async fn list_by_run(pool: &SqlitePool, run_id: RunId) -> Result<Vec<SystemExecution>> {
    let rows = sqlx::query(
        "SELECT id, run_id, stage_id, attempt_id, task_id, task_type, status, started_at, \
         completed_at, receipt_id, plan_hash, failure_kind FROM system_executions \
         WHERE run_id = ?1 ORDER BY started_at",
    )
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await
    .context("list system_executions by run")?;

    rows.iter().map(parse_row).collect()
}

pub async fn list_by_stage(
    pool: &SqlitePool,
    run_id: RunId,
    stage_id: &str,
    attempt_id: i64,
) -> Result<Vec<SystemExecution>> {
    let rows = sqlx::query(
        "SELECT id, run_id, stage_id, attempt_id, task_id, task_type, status, started_at, \
         completed_at, receipt_id, plan_hash, failure_kind FROM system_executions \
         WHERE run_id = ?1 AND stage_id = ?2 AND attempt_id = ?3 ORDER BY started_at",
    )
    .bind(run_id.to_string())
    .bind(stage_id)
    .bind(attempt_id)
    .fetch_all(pool)
    .await
    .context("list system_executions by stage")?;

    rows.iter().map(parse_row).collect()
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/system_executions.rs"
));
