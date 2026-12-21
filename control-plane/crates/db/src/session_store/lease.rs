//! A PostgreSQL advisory lock protects one execution namespace. Acquire it
//! exclusively at admission, then keep a share on every physical connection.
//! A new pool connection must observe the original session's private marker.
//! Neither reconnecting after a server restart nor a later owner with the same
//! store UUID can give a surviving worker access to a new incarnation.
use anyhow::{ensure, Result};
use sqlx::{postgres::PgPoolOptions, PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Lease {
    owner: Uuid,
    marker: Uuid,
}

impl Lease {
    pub async fn claim(pool: &PgPool, owner: Uuid) -> Result<Option<(Self, PgConnection)>> {
        let mut conn = pool.acquire().await?.detach();
        let claimed: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_lock(hashtextextended($1,115))
               WHERE current_setting('chainworks.store_id')=$1
                 AND current_setting('synchronous_commit')='on' AND NOT pg_is_in_recovery()",
        ).bind(owner.to_string()).fetch_one(&mut conn).await?;
        if !claimed { return Ok(None); }
        let lease = Self { owner, marker: Uuid::new_v4() };
        // Do not release exclusive ownership until both locks are held. If
        // admission is cancelled, dropping the detached socket releases all.
        let marked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_lock(hashtextextended($1,116)) AND
                    pg_try_advisory_lock_shared(hashtextextended($2,115))",
        ).bind(lease.marker.to_string()).bind(owner.to_string()).fetch_one(&mut conn).await?;
        ensure!(marked, "execution_marker_unavailable");
        let released: bool = sqlx::query_scalar(
            "SELECT pg_advisory_unlock(hashtextextended($1,115))",
        ).bind(owner.to_string()).fetch_one(&mut conn).await?;
        ensure!(released, "execution_claim_lost");
        Ok(Some((lease, conn)))
    }

    pub fn pool(self, limit: u32) -> PgPoolOptions {
        PgPoolOptions::new().max_connections(limit)
            .acquire_timeout(crate::review_storage::REMOTE_DEADLINE)
            .after_connect(move |conn, _| Box::pin(async move { self.join(conn).await }))
    }

    pub(super) async fn join(self, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
        // Acquire the namespace share *before* probing the marker. A successful
        // shared probe means that the issuing session is gone. SQLx then
        // discards this physical connection, including all its session locks.
        let live: bool = sqlx::query_scalar(
            "SELECT CASE WHEN pg_try_advisory_lock_shared(hashtextextended($1,115))
                         THEN NOT pg_try_advisory_lock_shared(hashtextextended($2,116))
                         ELSE false END
               WHERE current_setting('chainworks.store_id')=$1
                 AND current_setting('synchronous_commit')='on' AND NOT pg_is_in_recovery()",
        ).bind(self.owner.to_string()).bind(self.marker.to_string()).fetch_one(conn).await?;
        if !live { return Err(sqlx::Error::Protocol("execution_claim_lost".into())); }
        Ok(())
    }
}
