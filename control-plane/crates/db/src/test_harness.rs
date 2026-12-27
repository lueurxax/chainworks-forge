#![allow(dead_code)]

use crate::{
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use domain::ids::RunId;
use serde_json::Value;
use sqlx::{pool::PoolConnection, PgPool, Postgres};

pub(crate) async fn stop_shared_writer(pool: &PgPool) {
    if let Some(writer) = writer::shared_writer_for(pool).await {
        writer.shutdown().await;
    }
    pool.close().await;
}

pub(crate) async fn clear_store_tables(pg: &PgPool, store_id: &str, tables: &[&str]) -> Result<()> {
    let mut tx = pg.begin().await?;
    for table in tables {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM public.{table} WHERE store_id=$1"
        )))
        .bind(store_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn hold_connections(
    pool: &PgPool,
    start: u32,
) -> Result<Vec<PoolConnection<Postgres>>> {
    let mut held = Vec::new();
    for _ in start..pool.options().get_max_connections() {
        held.push(pool.acquire().await?);
    }
    Ok(held)
}

pub(crate) fn pending_work_item(
    id: impl Into<String>,
    kind: WorkItemKind,
    run_id: Option<RunId>,
    payload_json: impl Into<String>,
    due: DateTime<Utc>,
) -> WorkItem {
    WorkItem {
        id: id.into(),
        kind,
        payload_json: payload_json.into(),
        status: WorkItemStatus::Pending,
        run_id,
        stage_id: None,
        created_at: due,
        scheduled_at: due,
        attempt_count: 0,
        last_error: None,
    }
}

pub(crate) async fn insert_publication_guards(
    pg: &PgPool,
    store_id: &str,
    rows: &[(&str, &str, Value)],
) -> Result<()> {
    for (relation, identity, facts) in rows {
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
             VALUES($1,$2,$3,$4::jsonb)",
        )
        .bind(store_id)
        .bind(*relation)
        .bind(*identity)
        .bind(facts.to_string())
        .execute(pg)
        .await?;
    }
    Ok(())
}
