use anyhow::{Context, Result};

use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::ids::{RoutingReceiptId, RunId};
use domain::routing::{RoutingReceipt, RoutingReceiptStatus};

pub async fn insert_tx(tx: &mut Transaction<'_, Sqlite>, receipt: &RoutingReceipt) -> Result<()> {
    insert_routing_receipt_query(receipt)
        .execute(&mut **tx)
        .await
        .context("insert routing_receipt")?;
    Ok(())
}

pub async fn insert(pool: &SqlitePool, receipt: &RoutingReceipt) -> Result<()> {
    let mut tx = crate::writer::begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "routing_receipts.insert",
            crate::write_class::WriteLane::CriticalBarrier,
            "routing_receipts.insert",
        ),
        "routing_receipts.insert",
    )
    .await?;
    insert_tx(&mut tx, receipt).await?;
    tx.commit().await.context("commit insert routing_receipt")?;
    Ok(())
}

pub async fn find_by_id(
    pool: &SqlitePool,
    receipt_id: RoutingReceiptId,
) -> Result<Option<RoutingReceipt>> {
    let row = sqlx::query(
        "SELECT receipt_id, run_id, stage_id, attempt_id, system_execution_id, status, \
         failure_kind, plan_hash, input_snapshot_hashes_json, operator_actions_json, created_at \
         FROM routing_receipts WHERE receipt_id = ?1",
    )
    .bind(receipt_id.to_string())
    .fetch_optional(pool)
    .await
    .context("find routing_receipt by id")?;

    row.map(|r| parse_row(&r)).transpose()
}

pub async fn list_by_run(pool: &SqlitePool, run_id: RunId) -> Result<Vec<RoutingReceipt>> {
    let rows = sqlx::query(
        "SELECT receipt_id, run_id, stage_id, attempt_id, system_execution_id, status, \
         failure_kind, plan_hash, input_snapshot_hashes_json, operator_actions_json, created_at \
         FROM routing_receipts WHERE run_id = ?1 ORDER BY created_at",
    )
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await
    .context("list routing_receipts by run")?;

    rows.iter().map(parse_row).collect()
}

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/routing_receipts.rs"
));
