//! Execution pools are admitted against a verified PostgreSQL namespace.
pub(crate) mod authority;
pub use authority::advance_lifecycle::AdvanceAction;
pub use authority::guards::{provider_result_guard, publication_review_context_v1, ProviderResultGuard};
pub use authority::native::publication_read;
pub use authority::native::pin::pin_workflow_inputs;
pub use authority::native::transition;
pub(crate) mod backup;
mod catalog;
pub(crate) mod relational;
pub mod connection;

pub fn execution_schema_sql() -> String {
    relational::migration_sql()
}
pub mod lease;
pub mod clock;
mod execution;
pub use execution::{Execution, AdvanceBatch};
pub(crate) mod completion;
pub(crate) mod direct;
pub(crate) mod progress;
pub(crate) mod reader;
pub mod transition_inputs;
pub use progress::ProgressPublicationPending;

use crate::review_storage::REMOTE_DEADLINE;
use anyhow::{ensure, Context, Result};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock, Weak,
};

pub(crate) type Slot = OnceLock<Arc<Store>>;
type Slots = HashMap<usize, Weak<Slot>>;
fn slots() -> &'static Mutex<Slots> {
    static ALL: OnceLock<Mutex<Slots>> = OnceLock::new();
    ALL.get_or_init(Default::default)
}
fn key(pool: &PgPool) -> usize {
    Arc::as_ptr(&pool.connect_options()) as usize
}
pub(crate) fn register(pool: &PgPool, slot: &Arc<Slot>) {
    let mut map = slots().lock().expect("session slots");
    map.retain(|_, s| s.strong_count() > 0);
    map.insert(key(pool), Arc::downgrade(slot));
}
/// Independent physical connections to the original admitted process, with
/// identical namespace, lease checks and publication ordering.
#[cfg(test)]
pub(crate) async fn peer(pool: &PgPool, limit:u32) -> Result<PgPool> {
    let slot = slots().lock().expect("session slots").get(&key(pool))
        .and_then(Weak::upgrade).context("execution_owner_required")?;
    let peer = pool.options().clone().max_connections(limit)
        .connect_with((*pool.connect_options()).clone()).await?;
    register(&peer,&slot);
    Ok(peer)
}

pub(crate) async fn operator_owner(pool: &PgPool) -> Result<Option<Arc<Store>>> {
    if let Some(store) = get(pool) {
        return Ok(Some(store));
    }
    ensure!(
        !bound(pool).await?,
        "operator_store_required"
    );
    Ok(None)
}

/// Identity of the execution store behind this pool. It survives a restart and
/// a changed port, so a client can bind an unfinished request to one store.
pub fn store_id(pool: &PgPool) -> Option<String> {
    get(pool).map(|store| store.id.clone())
}

pub(crate) fn get(pool: &PgPool) -> Option<Arc<Store>> {
    // A retired repository must not extend its authority by borrowing
    // the still-live snapshot connections after shutdown.
    if pool.is_closed() {
        return None;
    }
    slots()
        .lock()
        .expect("session slots")
        .get(&key(pool))
        .and_then(Weak::upgrade)
        .and_then(|slot| slot.get().cloned())
}
/// Every repository pool has an admitted owner. Loss of the binding is an
/// error, including for a caller that used to permit an unbound local store.
pub async fn bound(pool: &PgPool) -> Result<bool> {
    let store = get(pool).context("execution_owner_required")?;
    authority::native::require_confirmed(&store)?;
    Ok(true)
}

pub(crate) struct Store {
    pub(crate) writer: Mutex<Weak<crate::writer::DbWriter>>,
    // Independent operator commands can prepare a second run while the
    // first transaction commits. Other scheduler writers take both slots
    // before acquiring a publication guard or choosing their snapshot.
    pub(crate) scheduler: Arc<tokio::sync::RwLock<()>>,
    operator_commit: Arc<tokio::sync::Mutex<()>>,
    progress: progress::Runtime,
    pub(crate) id: String,
    authority: authority::Runtime,
    pub(crate) digest: String,
    pub(crate) review_identity: String,
    pub(crate) body_root: std::path::PathBuf,
    pub(crate) object_root: Option<std::path::PathBuf>,
    pub(crate) pg: PgPool,
    failed: AtomicBool,
    stripes: Vec<tokio::sync::Mutex<()>>,
}

impl Drop for Store {
    fn drop(&mut self) {
        crate::review_storage::backend::unregister(&self.review_identity);
    }
}

impl Store {
    fn new(
        pg: PgPool,
        id: String,
        digest: String,
        review_identity: String,
        body_root: std::path::PathBuf,
        object_root: Option<std::path::PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Store {
            writer: Default::default(),
            review_identity, body_root, object_root,
            scheduler: Arc::new(tokio::sync::RwLock::with_max_readers((), 2)),
            operator_commit: Default::default(),
            progress: Default::default(),
            authority: Default::default(),
            id,
            digest,
            pg,
            failed: AtomicBool::new(false),
            stripes: (0..256).map(|_| tokio::sync::Mutex::new(())).collect(),
        })
    }

    pub(crate) async fn publication_read(&self) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.authority.read().await
    }

    /// The latest frontier acknowledged by this process for the bound owner.
    pub(crate) fn execution_token(&self) -> String {
        self.authority.token()
    }

    pub(crate) fn execution_confirmed(&self) -> i64 {
        self.authority.confirmed.load(Ordering::Acquire)
    }
    pub(crate) async fn lock_pg(&self, conn: &mut sqlx::PgConnection) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended(store_id,0))
              FROM public.session_stores WHERE store_id=$1 AND import_sha256=$2 AND current_setting('synchronous_commit')='on'")
            .bind(&self.id).bind(&self.digest).fetch_one(conn).await.context("session_store_unavailable")?;
        Ok(())
    }
}

/// Work completions are written by the same transaction that finishes
/// the claim. An uncertain commit prevents any subsequent handoff.
pub async fn flush_completions(pool: &PgPool) -> Result<()> {
    authority::confirm(pool).await
}

pub async fn flush_execution(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("execution_owner_required")?;
    progress::flush(pool, &store).await?;
    flush(pool).await
}

pub async fn flush(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("execution_owner_required")?;
    ensure!(!store.failed.load(Ordering::Acquire), "session_store_restart_required");
    authority::native::wait_confirmed(&store).await
}

/// Synchronous startup reconciliation for an offline, restored owner.
/// A live owner must call start_progress before admitting workers or readers.
pub async fn reconcile_progress(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("execution_owner_required")?;
    progress::reconcile(pool, &store).await
}

pub async fn start_progress(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("execution_owner_required")?;
    progress::start(pool, &store).await
}

pub async fn before_dispatch(pool: &PgPool) -> Result<()> {
    if let Some(store) = get(pool) {
        flush(pool).await?;
        authority::confirm(pool).await?;
        tokio::time::timeout(
            REMOTE_DEADLINE,
            sqlx::query(
                "SELECT 1 FROM public.session_stores WHERE store_id=$1 AND import_sha256=$2",
            )
            .bind(&store.id)
            .bind(&store.digest)
            .fetch_one(&store.pg),
        )
        .await
        .context("session_store_timeout")?
        .context("session_store_unavailable")?;
    } else {
        ensure!(!bound(pool).await?, "session_store_not_initialized");
    }
    Ok(())
}

/// An operating system process. A later process can have the same number, but
/// not the same start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub id: i64,
    pub start: String,
}

/// Records the exact provider before ACP can receive a prompt. Reuse is
/// permitted only by the existing generation in the original run.
pub async fn prepare_prompt(
    pool: &PgPool,
    run: &str,
    generation: Option<&str>,
    provider_id: &str,
    execution: Option<&str>,
    provider: &str,
    process: Option<&ProcessIdentity>,
) -> Result<()> {
    if get(pool).is_none() {
        return before_dispatch(pool).await;
    }
    let mut mutations = Vec::new();
    if let Some(id) = generation {
        mutations.push(direct::update("session_generations",
            serde_json::json!({"id":id,"provider_session_id":provider_id,"last_activity_at":chrono::Utc::now().to_rfc3339(),"run_id":run,"runtime_provider":provider}),
            "provider_session_id=n.provider_session_id,last_activity_at=n.last_activity_at",
            "AND t.status='active' AND (t.provider_session_id IS NULL OR t.provider_session_id=n.provider_session_id)
             AND EXISTS (SELECT 1 FROM public.session_lineages l WHERE l.store_id=t.store_id AND l.id=t.lineage_id
                AND l.active_generation_id=t.id AND l.run_id=($2::jsonb->>'run_id') AND t.runtime_provider=n.runtime_provider)"));
    }
    mutations.push(direct::register_provider(
        provider_id,
        run,
        execution,
        provider,
        process,
        true,
        true,
    ));
    ensure!(
        direct::write(pool, mutations).await?,
        "session_dispatch_binding_conflict"
    );
    Ok(())
}

pub fn installed(pool: &PgPool) -> bool {
    get(pool).is_some()
}

/// Atomically end a transient generation, detach it only if still current
/// and emit its unique event. Concurrent closes have one winner.
pub async fn finish_generation(
    pool: &PgPool,
    event: &domain::session::SessionEvent,
    status: domain::session::SessionGenerationStatus,
    reason: &str,
) -> Result<bool> {
    direct::write(pool, close_generation(event,status,reason)).await
}

fn close_generation(
    event: &domain::session::SessionEvent,
    status: domain::session::SessionGenerationStatus,
    reason: &str,
) -> Vec<direct::Mutation> {
    let id = &event.generation_id;
    vec![
        direct::update("session_generations",serde_json::json!({"id":id,"lineage_id":event.lineage_id,
            "status":status,"ended_at":event.recorded_at.to_rfc3339(),"end_reason":reason}),
            "status=n.status,end_reason=n.end_reason,ended_at=n.ended_at","AND t.status='active' AND t.lineage_id=n.lineage_id"),
        direct::update("session_lineages",serde_json::json!({"id":event.lineage_id,"active_generation_id":id}),
            "active_generation_id=CASE WHEN t.active_generation_id=n.active_generation_id THEN NULL ELSE t.active_generation_id END",""),
        direct::insert("session_events",serde_json::json!(event))
    ]
}
