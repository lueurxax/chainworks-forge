//! Daemon-private persistence for execution-scoped source access. A live native
//! proof and current Agent source authorization are separate engine requirements.
//! There is deliberately no constructor that resolves a scope ID or receipt back
//! to an operation handle.
mod active;
mod input;
pub use input::{InputReleaseDenied, ScopedInput};
pub mod cleanup;
pub mod creation;
pub(crate) mod postgres;
mod receipts;
mod recovery;
pub use recovery::SourceRecovery;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::cold_broker_submission;

pub(in crate::repos) use active::{active_row, TaskPayload};
pub use active::{ActiveWorkflowExecution, ExecutionFacts};
pub use receipts::{DirectoryIdentity, ObservationReceipt, ProcessIdentity, RuntimeLayout};

use crate::repos::{
    review_source_access::require_source_production, workflow_outputs::OutputError,
};
use crate::write_class::{ReplayPolicy, WriteLane};
use crate::writer::{begin_registered_immediate_transaction, class_a_operation, QueuedTransaction};
use anyhow::{ensure, Result};
use chrono::Utc;
use sqlx::{PgConnection, PgPool};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex},
};
use tokio::sync::{OnceCell, OwnedRwLockReadGuard, RwLock};
use uuid::Uuid;
type PreparationSlot = tokio::sync::Mutex<Option<String>>;

/// Select the owner once, before issuing an epoch. A PostgreSQL scope
/// and its cleanup tasks cannot borrow a projection or follow a rebind.
#[derive(Clone)]
pub(in crate::repos) struct ScopeStorage(pub(in crate::repos) Arc<crate::session_store::Store>);
impl ScopeStorage{
    pub(in crate::repos) async fn transaction(&self)->Result<crate::session_store::authority::native::Tx>{
        crate::session_store::authority::native::standalone(&self.0).await
    }
}
struct PreparationOwner {
    storage: ScopeStorage,
    epoch: Uuid,
    slot: Option<tokio::sync::OwnedMutexGuard<Option<String>>>,
}
impl Drop for PreparationOwner {
    fn drop(&mut self) {
        let Some(mut slot) = self.slot.take() else {
            return;
        };
        if slot.is_none() {
            return;
        }
        let storage = self.storage.clone();
        let epoch = self.epoch;
        // A subsequent preparation for this execution waits for this owner. An
        // unavailable writer leaves the original key on the slot for that retry.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            if let Some(key) = slot.as_deref() {
                match revoke_row(&storage, epoch, key).await {
                    Ok(()) => *slot = None,
                    Err(error) => {
                        tracing::error!(scope_id=key,%error,"source_prepare_revoke_pending")
                    }
                }
            }
        });
    }
}

pub struct ScopeController {
    pub(in crate::repos) storage: ScopeStorage,
    epoch: Uuid,
    identity: ProcessIdentity,
    preparations: Mutex<HashMap<String, Arc<PreparationSlot>>>,
}

impl ScopeController {
    pub async fn requires_cleanup(pool: &PgPool) -> Result<bool> {
        if let Some(mut tx) = crate::session_store::authority::native::begin(pool).await? {
            let needed = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.execution_source_custody
               WHERE store_id=$1 AND completed_at IS NULL) OR EXISTS(SELECT 1 FROM public.publication_guards
               WHERE store_id=$1 AND relation='execution_source_scopes')")
                .bind(&tx.id).fetch_one(&mut *tx.pg).await?;
            tx.pg.rollback().await?;
            return Ok(needed);
        }
        Err(OutputError::Scope.into())
    }

    /// Called once by the daemon owning this database. Once replaced, a
    /// previous controller cannot prepare or activate even a new scope.
    pub async fn start(pool: &PgPool, identity: ProcessIdentity) -> Result<Self> {
        let storage=ScopeStorage(crate::session_store::operator_owner(pool).await?.ok_or(OutputError::Scope)?);
        Self::issue(storage, identity).await
    }

    pub(crate) async fn for_owner(
        store: Arc<crate::session_store::Store>,
        identity: ProcessIdentity,
    ) -> Result<Self> {
        Self::issue(ScopeStorage(store), identity).await
    }

    async fn issue(storage: ScopeStorage, identity: ProcessIdentity) -> Result<Self> {
        identity.validate()?;
        let epoch = Uuid::new_v4();
        let mut tx=storage.transaction().await?;
            recovery::rotate(&mut tx, epoch, &identity).await?;
            tx.commit(None).await?;
        Ok(Self {
            storage,
            epoch,
            identity,
            preparations: Mutex::default(),
        })
    }

    async fn own_preparation(&self, execution: &str) -> Result<PreparationOwner> {
        let slot = {
            let mut slots = self
                .preparations
                .lock()
                .map_err(|_| anyhow::anyhow!("source_prepare_unavailable"))?;
            slots.retain(|_, entry| {
                Arc::strong_count(entry) > 1 || entry.try_lock().map_or(true, |key| key.is_some())
            });
            slots.entry(execution.to_owned()).or_default().clone()
        };
        let mut slot = slot.lock_owned().await;
        if let Some(key) = slot.as_deref() {
            revoke_row(&self.storage, self.epoch, key).await?;
            *slot = None;
        }
        Ok(PreparationOwner {
            storage: self.storage.clone(),
            epoch: self.epoch,
            slot: Some(slot),
        })
    }

    pub async fn active_for_dispatch(
        &self,
        run: domain::ids::RunId,
        stage: &str,
        agent: &str,
        item: &str,
        generation: i64,
    ) -> Result<ActiveWorkflowExecution> {
        let mut tx=self.storage.transaction().await?;
            let active = ActiveWorkflowExecution::from_owner(
                &mut tx, run, stage, agent, item, generation,
            ).await?;
            tx.rollback().await?;
            return Ok(active);
    }

    pub fn epoch(&self) -> Uuid {
        self.epoch
    }
}

pub struct ScopeRecord {
    pub(in crate::repos) storage: ScopeStorage,
    epoch: Uuid,
    active: ActiveWorkflowExecution,
    layout: RuntimeLayout,
    closing: AtomicBool,
    closed: Arc<RwLock<bool>>,
    retired: OnceCell<()>,
    // Only the live handle that completed observation may authorize a frame.
    observed_digest: std::sync::OnceLock<String>,
    /// Only the first successful protected prompt admission can bind the
    /// observed scope. Its durable graph and recipient stay in the owner.
    pub(in crate::repos) admission: std::sync::OnceLock<(String, String)>,
}

impl ScopeRecord {
    pub async fn prepare(
        controller: &ScopeController,
        active: ActiveWorkflowExecution,
        layout: RuntimeLayout,
    ) -> Result<Self> {
        layout.validate(&controller.identity)?;
        let facts = active.facts();
        let mut owner = controller
            .own_preparation(&facts.agent_execution_id)
            .await?;
        let mut tx = controller.storage.transaction().await?;
        postgres::prepare(&mut tx, controller, &active, &layout).await?;
        **owner.slot.as_mut().expect("preparation slot") = Some(layout.scope_id.clone());
        tx.commit(None).await?;
        #[cfg(test)]
        if let Ok(reached) = crate::writer::PAUSE_PREPARE_ACK.try_with(std::sync::Arc::clone) {
            reached.notify_one();
            std::future::pending::<()>().await;
        }
        **owner.slot.as_mut().expect("preparation slot") = None;
        Ok(Self {
            storage: controller.storage.clone(),
            epoch: controller.epoch,
            active,
            layout,
            closing: AtomicBool::new(false),
            closed: Arc::new(RwLock::new(false)),
            retired: OnceCell::new(),
            observed_digest: std::sync::OnceLock::new(),
            admission: std::sync::OnceLock::new(),
        })
    }

    pub fn active(&self) -> &ActiveWorkflowExecution {
        &self.active
    }
    pub fn scope_id(&self) -> &str {
        &self.layout.scope_id
    }

    fn require_open(&self) -> Result<()> {
        ensure!(!self.closing.load(Ordering::Acquire), OutputError::Scope);
        Ok(())
    }

    /// Native submissions hold this permit through the commit decision.
    /// The observed row, claim and source policy must still be checked.
    pub(in crate::repos) async fn operation(&self) -> Result<OwnedRwLockReadGuard<bool>> {
        self.require_open()?;
        let permit = self.closed.clone().read_owned().await;
        ensure!(!*permit, OutputError::Scope);
        self.require_open()?;
        Ok(permit)
    }

    /// Store the safe projection made by an internal observer. This operation
    /// never proves native enforcement or reconstructs a live broker handle.
    pub async fn record_observation(&self, receipt: &ObservationReceipt) -> Result<()> {
        self.require_open()?;
        receipt.validate(&self.active, &self.layout)?;
        let mut tx=self.storage.transaction().await?;
            let permit = self.operation().await?;
            postgres::observe(&mut tx, self, receipt).await?;
            self.require_open()?;
            let digest = crate::evidence_spool::sha256_hex(&serde_json::to_vec(receipt)?);
            tx.commit_guarded(None, Some(permit)).await?;
            self.observed_digest.set(digest).map_err(|_| OutputError::Scope)?;
            return Ok(());
    }

    /// Preflight after authenticating the socket peer. Mutations and data
    /// releases still require their own checks inside the committing transaction.
    pub async fn require_observed(&self) -> Result<()> {
        self.require_open()?;
        let mut tx=self.storage.transaction().await?;
        let _admission = self.operation().await?;
        self.active.require_owner(&mut tx).await?;
        self.require_custody(&mut tx).await?;
        tx.pg.rollback().await?;
        self.require_open()
    }

    /// Final DB check for a broker operation. For mutation or policy admission,
    /// call under the same immediate writer as the guarded operation.
    pub async fn require_observed_tx(&self, conn: &mut PgConnection) -> Result<()> {
        self.require_open()?;
        let id=crate::session_store::connection::identity(conn).await?;
        ensure!(id==self.storage.0.id,OutputError::Scope);
        self.custody_on(conn,&id).await?;
        require_source_production(conn).await?;
        self.active.require_current(conn).await?;
        self.require_open()
    }

    /// Repeated revocations are harmless, including cleanup after epoch rotation.
    pub async fn revoke(&self) -> Result<()> {
        // Stop new operations even if the caller is cancelled or PostgreSQL
        // is offline. Never wait for the publication lock while holding the
        // exclusive permit: an admitted submit takes the locks in reverse.
        self.closing.store(true, Ordering::Release);
        self.retired
            .get_or_try_init(|| async {
                *self.closed.write().await = true;
                revoke_row(&self.storage, self.epoch, self.scope_id()).await
            })
            .await?;
        Ok(())
    }
}
async fn revoke_row(storage: &ScopeStorage, epoch: Uuid, scope_id: &str) -> Result<()> {
    let mut tx=storage.transaction().await?;
    tx.revoke(scope_id,epoch);
    tx.commit(None).await
}
