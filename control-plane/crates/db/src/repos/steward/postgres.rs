//! Steward trigger state is local to one PostgreSQL execution store.
//! Mutations share the snapshot fence with session backup and restore.
use super::PendingConfigChange;
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{self, Store},
};
use anyhow::{ensure, Context, Result};
use sqlx::{Postgres, PgPool, Transaction};
use std::sync::Arc;
use tokio::time::timeout;

#[cfg(test)]
mod tests;

pub(super) async fn owner(pool: &PgPool) -> Result<Option<Arc<Store>>> {
    if let Some(store) = session_store::get(pool) {
        return Ok(Some(store));
    }
    ensure!(!session_store::bound(pool).await?, "steward_owner_required");
    Ok(None)
}

async fn read(
    store: &Store,
    first: &str,
    second: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    bounded(
        sqlx::query_as(
            "SELECT a.state_value,b.state_value FROM public.session_stores s
             LEFT JOIN public.steward_runtime_state a ON a.store_id=s.store_id AND a.state_key=$3
             LEFT JOIN public.steward_runtime_state b ON b.store_id=s.store_id AND b.state_key=$4
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND current_setting('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(first)
        .bind(second)
        .fetch_one(&store.pg),
    )
    .await
}

pub(super) async fn get(store: &Store, key: &str) -> Result<Option<String>> {
    Ok(read(store, key, None).await?.0)
}

pub(super) async fn trigger_config(store: &Store) -> Result<(Option<String>, Option<String>)> {
    read(
        store,
        "post_run_hook_enabled",
        Some("post_run_hook_run_interval"),
    )
    .await
}

async fn begin(store: &Store) -> Result<Transaction<'static, Postgres>> {
    let mut tx = store.pg.begin().await?;
    store.lock_pg(&mut tx).await?;
    Ok(tx)
}

pub(super) async fn set(store: &Store, fields: &[(&str, &str)]) -> Result<()> {
    timeout(REMOTE_DEADLINE, async {
        let mut tx = begin(store).await?;
        let now = chrono::Utc::now().to_rfc3339();
        for (key, value) in fields {
            // Bootstrap reasserts the same settings on restart. Preserve their
            // timestamps so an unchanged live store still matches its backup.
            sqlx::query(
                "INSERT INTO public.steward_runtime_state AS s(store_id,state_key,state_value,updated_at)
                 VALUES($1,$2,$3,$4) ON CONFLICT(store_id,state_key) DO UPDATE
                 SET state_value=EXCLUDED.state_value,updated_at=EXCLUDED.updated_at
                 WHERE s.state_value IS DISTINCT FROM EXCLUDED.state_value",
            )
            .bind(&store.id).bind(*key).bind(*value).bind(&now)
            .execute(&mut *tx).await?;
        }
        tx.commit().await.context("steward_set_outcome_unknown")
    })
    .await
    .context("steward_set_timeout")?
}

pub(super) async fn mark(store: &Store, config: Option<&str>, catalog: Option<&str>) -> Result<()> {
    // All producers and consumers lock the marker before editing either hash.
    let mut fields = vec![("config_change_pending", "1")];
    if let Some(value) = config {
        fields.push(("pending_config_hash", value));
    }
    if let Some(value) = catalog {
        fields.push(("pending_catalog_hash", value));
    }
    set(store, &fields).await
}

pub(super) async fn take(store: &Store) -> Result<Option<PendingConfigChange>> {
    // Completed runs normally have no change. Avoid a write transaction then.
    if get(store, "config_change_pending").await?.as_deref() != Some("1") {
        return Ok(None);
    }
    timeout(REMOTE_DEADLINE, async {
        let mut tx = begin(store).await?;
        let changed = sqlx::query(
            "UPDATE public.steward_runtime_state SET state_value='0',updated_at=$2
             WHERE store_id=$1 AND state_key='config_change_pending' AND state_value='1'",
        )
        .bind(&store.id)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        // A separate statement sees both hashes of a producer that committed
        // while this transaction was waiting on the marker.
        let rows: Vec<(String, String)> = sqlx::query_as(
            "DELETE FROM public.steward_runtime_state
             WHERE store_id=$1 AND state_key IN ('pending_config_hash','pending_catalog_hash')
             RETURNING state_key,state_value",
        )
        .bind(&store.id)
        .fetch_all(&mut *tx)
        .await?;
        let mut pending = PendingConfigChange {
            config_hash: None,
            catalog_hash: None,
        };
        for (key, value) in rows {
            if key == "pending_config_hash" {
                pending.config_hash = Some(value);
            } else {
                pending.catalog_hash = Some(value);
            }
        }
        tx.commit().await.context("steward_take_outcome_unknown")?;
        Ok::<_, anyhow::Error>(Some(pending))
    })
    .await
    .context("steward_take_timeout")?
}

pub(super) async fn increment(store: &Store) -> Result<usize> {
    timeout(REMOTE_DEADLINE, async {
        let mut tx = begin(store).await?;
        let next: String = sqlx::query_scalar(
            "INSERT INTO public.steward_runtime_state AS s(store_id,state_key,state_value,updated_at)
             VALUES ($1,'completed_runs_since_steward_analysis','1',$2)
             ON CONFLICT(store_id,state_key) DO UPDATE
             SET state_value=(s.state_value::numeric+1)::text,updated_at=EXCLUDED.updated_at
             RETURNING state_value",
        ).bind(&store.id).bind(chrono::Utc::now().to_rfc3339()).fetch_one(&mut *tx).await?;
        let count = next.parse::<usize>().context("steward_counter_out_of_range")?;
        tx.commit().await.context("steward_increment_outcome_unknown")?;
        Ok::<_, anyhow::Error>(count)
    }).await.context("steward_increment_timeout")?
}
