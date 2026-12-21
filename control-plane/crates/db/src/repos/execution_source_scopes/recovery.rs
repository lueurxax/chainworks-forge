//! Cold cleanup can retire old runtime directories. This handle never
//! reconstructs an execution or a provider permit from a receipt.
use super::*;
use crate::session_store::{authority::native, Store};
use creation::PendingCreation;

pub struct SourceRecovery {
    store: Arc<Store>,
    epoch: Uuid,
}

impl SourceRecovery {
    pub(crate) async fn start(store: Arc<Store>, identity: ProcessIdentity) -> Result<Self> {
        identity.validate()?;
        let epoch = Uuid::new_v4();
        let mut tx = native::standalone(&store).await?;
        rotate(&mut tx, epoch, &identity).await?;
        tx.commit(None).await?;
        Ok(Self { store, epoch })
    }

    pub async fn pending_cleanup(&self) -> Result<Vec<cleanup::PendingCleanup>> {
        cleanup::pending(native::standalone(&self.store).await?, self.epoch).await
    }
    pub async fn finish_cleanup(
        &self,
        pending: &cleanup::PendingCleanup,
        complete: bool,
    ) -> Result<()> {
        cleanup::finish(
            native::standalone(&self.store).await?,
            self.epoch,
            pending,
            complete,
        )
        .await
    }

    pub async fn pending_creations(&self) -> Result<Vec<PendingCreation>> {
        creation::pending(native::standalone(&self.store).await?, self.epoch).await
    }
    pub async fn finish_creation_cleanup(
        &self,
        pending: &PendingCreation,
        complete: bool,
    ) -> Result<()> {
        creation::finish(
            native::standalone(&self.store).await?,
            self.epoch,
            pending,
            complete,
        )
        .await
    }
}

pub(super) async fn rotate(
    tx: &mut native::Tx,
    epoch: Uuid,
    identity: &ProcessIdentity,
) -> Result<()> {
    // Serialize even the first two controllers of a freshly created owner.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,5))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    let rotated=sqlx::query("INSERT INTO public.execution_source_epochs AS e
        (store_id,rotation,prior_epoch,epoch,identity_json)
        SELECT $1,1,NULL,$2,$3
          WHERE NOT EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='execution_source_controller')
             OR EXISTS(SELECT 1 FROM public.execution_source_epochs WHERE store_id=$1)
        ON CONFLICT(store_id) DO UPDATE SET rotation=e.rotation+1,prior_epoch=e.epoch,
            epoch=EXCLUDED.epoch,identity_json=EXCLUDED.identity_json
        WHERE EXISTS(SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='execution_source_controller'
            AND identity='1' AND facts->>'epoch'=e.epoch)")
        .bind(&tx.id).bind(epoch.to_string()).bind(serde_json::to_string(identity)?)
        .execute(&mut *tx.pg).await?;
    ensure!(rotated.rows_affected() == 1, "source_epoch_mismatch");
    let rows=sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          SELECT $1,'execution_source_controller','1',jsonb_build_object('epoch',$2::text)
          WHERE NOT EXISTS (SELECT 1 FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine')
          ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts")
        .bind(&tx.id).bind(epoch.to_string()).execute(&mut *tx.pg).await?;
    ensure!(rows.rows_affected() == 1, OutputError::Scope);
    sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='execution_source_scopes'")
        .bind(&tx.id).execute(&mut *tx.pg).await?;
    Ok(())
}
