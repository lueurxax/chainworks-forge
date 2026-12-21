//! Durable cleanup obligations. Loading an entry never reconstitutes a live scope.
use super::ScopeController;
use crate::session_store::authority::native;
use anyhow::Result;
use sqlx::FromRow;

#[derive(FromRow)]
pub struct PendingCleanup {
    scope_id: String,
    attempts: i64,
    pub next_attempt_at: i64,
    // Invalid/oversized rows stay pending without copying unbounded data to the daemon.
    pub manifest_json: Option<String>,
}

impl ScopeController {
    /// An epoch only processes already revoked rows of previous controllers.
    /// The stable due-time / scope-ID index acts as a work queue: settled rows
    /// leave the index; failed rows move behind the due batch.
    pub async fn pending_cleanup(&self) -> Result<Vec<PendingCleanup>> {
        pending(self.storage.transaction().await?,self.epoch).await
    }

    /// The caller has attempted the native check outside the writer. Fence by
    /// controller and attempt so a stale callback cannot acknowledge work.
    pub async fn finish_cleanup(&self, pending: &PendingCleanup, complete: bool) -> Result<()> {
        finish(self.storage.transaction().await?,self.epoch,pending,complete).await
    }
}

pub(super) async fn pending(mut tx: native::Tx, epoch: uuid::Uuid) -> Result<Vec<PendingCleanup>> {
    let rows=sqlx::query_as("SELECT q.scope_id,q.attempts,q.next_attempt_at,
        CASE WHEN octet_length(q.runtime_layout_json) BETWEEN 1 AND 16384
               AND q.runtime_layout_json::jsonb->>'scope_id'=q.scope_id
               AND q.runtime_layout_json::jsonb->'controller'=q.controller_identity_json::jsonb
               AND q.runtime_layout_json::jsonb->>'lifetime_label'=q.lifetime_label
               AND q.runtime_layout_json::jsonb->>'runtime_root'=q.runtime_root
             THEN q.runtime_layout_json END AS manifest_json
        FROM public.execution_source_custody q
        WHERE q.store_id=$1 AND q.controller_epoch<>$2 AND q.completed_at IS NULL AND q.prepared_at IS NOT NULL
          AND EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
            AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$2)
          AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
            AND relation='execution_source_scopes' AND identity=q.scope_id)
        ORDER BY q.next_attempt_at,q.scope_id LIMIT 4")
        .bind(&tx.id).bind(epoch.to_string()).fetch_all(&mut *tx.pg).await?;
    tx.pg.rollback().await?;
    Ok(rows)
}

pub(super) async fn finish(
    mut tx: native::Tx,
    epoch: uuid::Uuid,
    pending: &PendingCleanup,
    complete: bool,
) -> Result<()> {
    sqlx::query("UPDATE public.execution_source_custody SET attempts=attempts+1,
        completed_at=CASE WHEN $5 THEN FLOOR(EXTRACT(EPOCH FROM clock_timestamp()))::BIGINT END,
        next_attempt_at=CASE WHEN $5 THEN 0 ELSE FLOOR(EXTRACT(EPOCH FROM clock_timestamp()))::BIGINT
                         +(1 << LEAST(attempts,6)::INT) END
        WHERE store_id=$1 AND controller_epoch<>$2 AND scope_id=$3 AND attempts=$4
          AND completed_at IS NULL AND prepared_at IS NOT NULL
          AND EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
             AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$2 FOR SHARE)
          AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND
            (relation='review_source_quarantine' OR (relation='execution_source_scopes' AND identity=$3)))")
        .bind(&tx.id).bind(epoch.to_string()).bind(&pending.scope_id).bind(pending.attempts)
        .bind(complete).execute(&mut *tx.pg).await?;
    tx.commit(None).await
}
