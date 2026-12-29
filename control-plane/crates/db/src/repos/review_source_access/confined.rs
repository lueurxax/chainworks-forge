//! Agent policy and mission provenance for the observed private broker. The
//! engine owns the separate native proof; these operations have no wire route.
use super::*;
use crate::repos::execution_source_scopes::{
    ActiveWorkflowExecution, ScopeController, ScopeRecord, ScopeStorage,
};

pub(in crate::repos) mod graph;
pub(crate) mod postgres;

const CONFINED: ReleaseEnvironment = ReleaseEnvironment::Provider { worktree: false };

/// No policy or source has been read before the owner transaction is open, so
/// a failure to open it can never be a denial.
fn unopened(_: anyhow::Error) -> crate::review_storage::StorageError {
    crate::review_storage::StorageError::Unavailable
}

fn recipient(active: &ActiveWorkflowExecution) -> Recipient {
    let facts = active.facts();
    Recipient::Agent {
        run_id: facts.run_id,
        stage_execution_id: facts.stage_execution_id.clone(),
        role_id: facts.agent_id.clone(),
        agent_execution_id: facts.agent_execution_id.clone(),
    }
}

pub(in crate::repos) async fn authorize_confined_sources_tx(
    conn: &mut PgConnection,
    active: &ActiveWorkflowExecution,
    sources: &[SourceReference],
) -> Result<(AuthorizationReceipt, Vec<SourceProvenance>)> {
    let direct: Vec<_> = sources.iter().cloned().map(Into::into).collect();
    let graph = release_graph(
        conn,
        &recipient(active),
        ReleaseSources::Declared(&direct),
        CONFINED,
    )
    .await?;
    Ok((graph.receipt, graph.delivered.into_owned()))
}

/// Validate early without publishing, reserving an unconfined workspace, or recording a release.
pub async fn preauthorize_confined_sources(
    pool: &PgPool,
    active: &ActiveWorkflowExecution,
    sources: &[SourceReference],
) -> Result<()> {
    if let Some(tx) = crate::session_store::authority::native::begin(pool).await.map_err(unopened)? {
        let store = crate::session_store::get(pool).ok_or(AccessError::NotFound)?;
        return postgres::preflight(tx, &store, active, sources).await;
    }
    let mut tx = pool.begin().await?;
    require_source_production(&mut tx).await?;
    authorize_confined_sources_tx(&mut tx, active, sources).await?;
    tx.commit().await?;
    Ok(())
}


/// A short synchronous handoff under the publication and revocation guards.
/// A policy or claim change must precede the check or follow the nonblocking send.
/// Socket readiness waits, encoding and the rest of the response are caller-owned.
pub async fn with_confined_source_handoff<T>(
    pool: &PgPool,
    scope: &ScopeRecord,
    sources: &[SourceReference],
    handoff: impl FnOnce() -> Result<T>,
) -> Result<T> {
    scope.storage.require_pool(pool)?;
    scope.with_handoff(sources, handoff).await
}

pub async fn admit_confined_release(
    pool: &PgPool,
    scope: &ScopeRecord,
    sources: &[SourceReference],
) -> Result<()> {
    scope.storage.require_pool(pool)?;
    scope.admit_sources(sources).await
}

impl ScopeStorage {
    fn require_pool(&self, pool: &PgPool) -> Result<()> {
        let matches=crate::session_store::get(pool).is_some_and(|s|std::sync::Arc::ptr_eq(&s,&self.0));
        anyhow::ensure!(matches, AccessError::NotFound);
        Ok(())
    }

    async fn preauthorize(
        &self,
        active: &ActiveWorkflowExecution,
        sources: &[SourceReference],
    ) -> Result<()> {
        let tx=self.transaction().await.map_err(unopened)?;
            let store = tx.owner_store();
            return postgres::preflight(tx, &store, active, sources).await;
    }
}

impl ScopeController {
    pub fn require_source_owner(&self, pool: &PgPool) -> Result<()> {
        self.storage.require_pool(pool)
    }

    pub async fn preauthorize(
        &self,
        active: &ActiveWorkflowExecution,
        sources: &[SourceReference],
    ) -> Result<()> {
        self.storage.preauthorize(active, sources).await
    }
}

impl ScopeRecord {
    pub async fn preauthorize_sources(&self, sources: &[SourceReference]) -> Result<()> {
        self.storage.preauthorize(self.active(), sources).await
    }

    pub async fn with_handoff<T>(
        &self,
        sources: &[SourceReference],
        handoff: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mut tx=self.storage.transaction().await.map_err(unopened)?;
            let _operation = self.operation().await?;
            self.authorize_handoff(&mut tx, sources).await?;
            let result = handoff();
            tx.pg.rollback().await?;
            return result;
    }

    pub async fn admit_sources(&self, sources: &[SourceReference]) -> Result<()> {
        let tx=self.storage.transaction().await.map_err(unopened)?;
            let store = tx.owner_store();
            return postgres::admit(tx, &store, self, sources).await;
    }
}
