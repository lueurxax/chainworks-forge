//! Pre-filesystem custody, transferred by migration 143 on durable preparation.
//! No public interface accepts these fields as a source or launch capability.
use super::{OutputError, ProcessIdentity, ScopeController};
use crate::session_store::authority::native;
use anyhow::{ensure, Result};
use domain::ids::AgentExecutionId;
use sqlx::FromRow;
use uuid::Uuid;

#[derive(FromRow)]
pub struct PendingCreation {
    pub scope_id: String,
    pub lifetime_label: String,
    pub controller_identity_json: String,
    pub runtime_root: String,
    pub custody_key: Vec<u8>,
    pub next_attempt_at: i64,
    attempts: i64,
}

impl ScopeController {
    pub async fn plan_creation(
        &self,
        scope: &str,
        label: AgentExecutionId,
        root: &std::path::Path,
        process: &ProcessIdentity,
        key: &[u8; 32],
    ) -> Result<()> {
        let root = root.to_str().ok_or(OutputError::Scope)?;
        ensure!(
            root.strip_prefix("/private/tmp/cws-")
                .is_some_and(|s| s.len() == 32
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))),
            OutputError::Scope
        );
        ensure!(
            scope.len() == 36
                && Uuid::parse_str(scope)?.get_version_num() == 4
                && process == &self.identity
                && label.0.get_version_num() == 4,
            OutputError::Scope
        );
        let mut tx=self.storage.transaction().await?;
            let n=sqlx::query("INSERT INTO public.execution_source_custody AS prior
                    (store_id,scope_id,controller_epoch,controller_identity_json,lifetime_label,runtime_root,custody_key)
                SELECT $1,$2,$3,$4,$5,$6,$7 FROM public.publication_guards
                 WHERE store_id=$1 AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$3
                   AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND
                     (relation='review_source_quarantine' OR (relation='execution_source_scopes' AND identity=$2)))
                FOR SHARE
                ON CONFLICT(store_id,scope_id) DO UPDATE SET scope_id=EXCLUDED.scope_id
                WHERE prior.controller_epoch=EXCLUDED.controller_epoch
                  AND prior.controller_identity_json=EXCLUDED.controller_identity_json
                  AND prior.lifetime_label=EXCLUDED.lifetime_label AND prior.runtime_root=EXCLUDED.runtime_root
                  AND prior.custody_key=EXCLUDED.custody_key")
                .bind(&tx.id).bind(scope).bind(self.epoch.to_string()).bind(serde_json::to_string(process)?)
                .bind(label.to_string()).bind(root).bind(key.as_slice()).execute(&mut *tx.pg).await?;
            ensure!(n.rows_affected() == 1, OutputError::Scope);
            return tx.commit(None).await;
    }

    pub async fn pending_creations(&self) -> Result<Vec<PendingCreation>> {
        pending(self.storage.transaction().await?,self.epoch).await
    }

    pub async fn finish_creation_cleanup(
        &self,
        pending: &PendingCreation,
        complete: bool,
    ) -> Result<()> {
        finish(self.storage.transaction().await?,self.epoch,pending,complete).await
    }
}

pub(super) async fn pending(mut tx: native::Tx, epoch: Uuid) -> Result<Vec<PendingCreation>> {
    let rows=sqlx::query_as("SELECT scope_id,lifetime_label,controller_identity_json,runtime_root,custody_key,next_attempt_at,attempts
                FROM public.execution_source_custody WHERE store_id=$1 AND controller_epoch<>$2
                   AND custody_key IS NOT NULL AND EXISTS (SELECT 1 FROM public.publication_guards WHERE store_id=$1
                   AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$2)
                ORDER BY next_attempt_at,scope_id LIMIT 4")
                .bind(&tx.id).bind(epoch.to_string()).fetch_all(&mut *tx.pg).await?;
    tx.pg.rollback().await?;
    return Ok(rows);
}
pub(super) async fn finish(
    mut tx: native::Tx,
    epoch: Uuid,
    pending: &PendingCreation,
    complete: bool,
) -> Result<()> {
    let statement = if complete {
        "DELETE FROM public.execution_source_custody"
    } else {
        "UPDATE public.execution_source_custody SET attempts=attempts+1,
                 next_attempt_at=FLOOR(EXTRACT(EPOCH FROM clock_timestamp()))::BIGINT+(1 << LEAST(attempts,6)::INT)"
    };
    let sql=format!("{statement} WHERE store_id=$1 AND scope_id=$2 AND controller_epoch<>$3
                AND attempts=$4 AND custody_key=$5 AND EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1
                  AND relation='execution_source_controller' AND identity='1' AND facts->>'epoch'=$3 FOR SHARE)
                AND NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine')");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&tx.id)
        .bind(&pending.scope_id)
        .bind(epoch.to_string())
        .bind(pending.attempts)
        .bind(&pending.custody_key)
        .execute(&mut *tx.pg)
        .await?;
    return tx.commit(None).await;
}
