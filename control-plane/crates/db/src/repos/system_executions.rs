use anyhow::{Context, Result};

use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::routing::SystemExecution;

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

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/system_executions.rs"
));
