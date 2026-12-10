use super::{StorageError, POSTGRES_BACKEND, SQLITE_BACKEND};
use crate::{
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};
use anyhow::Result;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct Route {
    pub run_id: String,
    pub backend: String,
    pub epoch: i64,
    pub state: String,
}
pub async fn route(pool: &SqlitePool, run: RunId) -> Result<Route> {
    route_conn(&mut *pool.acquire().await?, run).await
}
pub async fn route_conn(conn: &mut SqliteConnection, run: RunId) -> Result<Route> {
    sqlx::query_as("SELECT run_id,backend,epoch,state FROM review_storage_routes WHERE run_id=?")
        .bind(run.to_string())
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| StorageError::Missing.into())
}

/// Direct placement is permitted only before a run has published history.
/// Existing history must use the verified, fenced transfer protocol.
pub async fn set_route(
    pool: &SqlitePool,
    run: RunId,
    expected_epoch: i64,
    backend: &str,
) -> Result<Route> {
    anyhow::ensure!(
        [SQLITE_BACKEND, POSTGRES_BACKEND].contains(&backend),
        "invalid review storage backend"
    );
    let op = class_a_operation(
        "review_storage.route",
        WriteLane::CriticalBarrier,
        format!("{run}/{expected_epoch}"),
    );
    let mut tx = begin_registered_immediate_transaction(pool, op, "review_storage.route").await?;
    let changed = sqlx::query(
        "UPDATE review_storage_routes SET backend=?,epoch=epoch+1,state='active'
         WHERE run_id=? AND epoch=? AND NOT EXISTS
         (SELECT 1 FROM workflow_output_generations WHERE run_id=?)",
    )
    .bind(backend)
    .bind(run.to_string())
    .bind(expected_epoch)
    .bind(run.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    anyhow::ensure!(changed == 1, StorageError::RouteChanged);
    let result = route_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(result)
}
pub async fn freeze_route(pool: &SqlitePool, run: RunId, expected_epoch: i64) -> Result<Route> {
    let op = class_a_operation(
        "review_storage.freeze",
        WriteLane::CriticalBarrier,
        format!("{run}/{expected_epoch}"),
    );
    let mut tx = begin_registered_immediate_transaction(pool, op, "review_storage.freeze").await?;
    let changed = sqlx::query(
        "UPDATE review_storage_routes SET state='freezing',epoch=epoch+1
         WHERE run_id=? AND epoch=? AND state='active'",
    )
    .bind(run.to_string())
    .bind(expected_epoch)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    anyhow::ensure!(changed == 1, StorageError::RouteChanged);
    let result = route_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(result)
}
