use anyhow::{Context, Result};

use sqlx::{Sqlite, SqlitePool, Transaction};

use domain::routing::RoutingReceipt;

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

include!(concat!(
    env!("OUT_DIR"),
    "/record-adapters/routing_receipts.rs"
));
