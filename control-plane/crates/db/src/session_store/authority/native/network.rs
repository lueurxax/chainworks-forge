//! Network path events are observations only. A real sleep or execution
//! interruption must still be able to invalidate an in-progress restore.
//! Never change the exact destination comparison to accept a new epoch.
use super::{standalone, Store};
use crate::{
    repos::scheduler::{self, HostInterruptionEpoch, RefreshQueueSummariesResult},
    write_class::WriteLane,
    writer,
};
use anyhow::{ensure, Context, Result};
use domain::provider::InvokeAgentCapacityConfig;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

pub(crate) async fn serialize(store: &Store) -> OwnedMutexGuard<()> {
    store
        .authority
        .native
        .passive_monitor
        .clone()
        .lock_owned()
        .await
}

pub(crate) async fn record(
    store: &Arc<Store>,
    epoch: &HostInterruptionEpoch,
    capacity: Option<&InvokeAgentCapacityConfig>,
) -> Result<Option<RefreshQueueSummariesResult>> {
    use super::super::recovery::observations::{self, OP};
    ensure!(
        epoch.kind == "network_migration",
        "disruptive_interruption_requires_recovery"
    );
    let operation = writer::class_a_operation(
        OP,
        WriteLane::CriticalBarrier,
        format!("{OP}:{}", epoch.started_at),
    );
    operation
        .validate()
        .map_err(|why| anyhow::anyhow!("invalid_epoch: {}", why.as_str()))?;
    // The operator owns the unchanged 120 s restore deadline. Do not spend
    // scheduler capacity or acquire a database connection while it owns the cut.
    let passive = serialize(store).await;
    tokio::time::timeout(operation.deadline, async {
        let queued = std::time::Instant::now();
        let _turn = store.scheduler.write().await;
        let mut tx = standalone(store).await?;
        tx.passive = Some(passive);
        let wait = queued.elapsed().as_millis() as i64;
        let mut row = serde_json::to_value(epoch)?;
        row["started_at"] = json!(epoch.started_at.to_rfc3339());
        row["ended_at"] = json!(epoch.ended_at.map(|t| t.to_rfc3339()));
        row["created_at"] = json!(epoch.created_at.to_rfc3339());
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
              VALUES($1,'control_host_interruption_epochs',$2,$3::text::jsonb)",
        )
        .bind(&tx.id)
        .bind(&epoch.id)
        .bind(row.to_string())
        .execute(&mut *tx.pg)
        .await?;
        let refresh = match capacity {
            Some(config) => Some(
                scheduler::owner::refresh_in(
                    &mut tx.pg,
                    store,
                    config,
                    chrono::Utc::now(),
                    OP,
                    wait,
                    None,
                    None,
                )
                .await?,
            ),
            None => None,
        };
        if refresh.is_some() {
            observations::stamp(&mut tx.pg, &tx.id, &row, store.execution_confirmed()).await?;
        }
        tx.commit(None).await?;
        anyhow::Ok(refresh)
    })
    .await
    .context("network_epoch_commit_unknown")?
}
