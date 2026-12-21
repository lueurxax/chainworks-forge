//! Compare the exact policy captured for a release with its PostgreSQL
//! authority before reserving a control writer. The writer must still match
//! the complete graph and policy version before it may record the admission.
use super::{AccessError, RunId};
use crate::{
    review_storage::{bounded, StorageError},
    session_store::{self, authority},
};
use anyhow::{ensure, Result};
use sqlx::{PgConnection, PgPool};

/// Idea identity, associated run, monotonic version and original rule bytes.
pub(super) type Origin = (String, String, i64, Option<String>);

pub(super) async fn capture(conn: &mut PgConnection, run: RunId) -> Result<Origin> {
    sqlx::query_as(
        "SELECT r.idea_id,r.id,COALESCE(p.version,0),p.rules_json
         FROM runs r LEFT JOIN review_source_access_policies p ON p.run_id=r.id
         WHERE r.id=$1",
    )
    .bind(run.to_string())
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AccessError::NotFound.into())
}

pub(super) async fn verify(pool: &PgPool, origins: &[Origin]) -> Result<()> {
    let Some(store) = session_store::get(pool) else {
        ensure!(
            !session_store::bound(pool).await?,
            StorageError::Unavailable
        );
        return Ok(());
    };
    // A concurrent owner commit briefly marks its result uncertain. Wait
    // outside all read snapshots and control reservations. Drop this guard
    // on return, before any caller asks for a serialized admission.
    let _guard = authority::native::publication_read(pool)
        .await
        .ok_or(StorageError::Unavailable)?;
    authority::native::require_known(&store).map_err(|_| StorageError::Unavailable)?;
    authority::confirm(pool)
        .await
        .map_err(|_| StorageError::Unavailable)?;
    let valid: bool = bounded(
        sqlx::query_scalar(include_str!("owner.sql"))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(store.execution_confirmed())
            .bind(serde_json::to_string(origins)?)
            .fetch_one(&store.pg),
    )
    .await?;
    ensure!(valid, AccessError::StaleAuthorization);
    Ok(())
}
