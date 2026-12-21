use super::{StorageError,POSTGRES_BACKEND};
use anyhow::Result;
use domain::ids::RunId;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, sqlx::FromRow)]
pub struct Route {
    pub run_id: String,
    pub backend: String,
    pub epoch: i64,
    pub state: String,
}
pub async fn route(pool: &PgPool, run: RunId) -> Result<Route> {
    route_conn(&mut *pool.acquire().await?, run).await
}
pub async fn route_conn(conn: &mut PgConnection, run: RunId) -> Result<Route> {
    sqlx::query_as("SELECT run_id,backend,epoch,state FROM forge.review_storage_routes WHERE run_id=$1 AND backend=$2")
        .bind(run.to_string()).bind(POSTGRES_BACKEND)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| StorageError::Missing.into())
}
