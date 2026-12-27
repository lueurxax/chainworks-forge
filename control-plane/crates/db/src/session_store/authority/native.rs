//! Concurrent PostgreSQL publications share a barrier with control mutations.
//! Native publishers can run concurrently. A control-plane mutation sees the
//! entire preceding prefix, including commits whose client disconnected.
use super::{get, Store};
use crate::{review_storage::REMOTE_DEADLINE, writer::CommitNotice};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

pub(crate) mod claim;
pub(crate) mod discovery;
pub(crate) mod enqueue;
pub(crate) mod grant;
pub(crate) mod idea;
pub(crate) mod manual_retry;
pub(crate) mod network;
pub(crate) mod observations;
pub(crate) mod operator;
pub mod pin;
pub(crate) mod policy;
pub(crate) mod retry;
pub(crate) mod start;
#[cfg(test)]
mod tests;
pub mod transition;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) access: Arc<RwLock<()>>,
    passive_monitor: Arc<tokio::sync::Mutex<()>>,
    pub(super) uncertain: AtomicBool,
}

pub async fn publication_read(pool: &PgPool) -> Option<OwnedRwLockReadGuard<()>> {
    Some(get(pool)?.publication_read().await)
}

/// A normal control commit marks its result uncertain until the owner
/// replies. Join the barrier on that slow path, before checking out a
/// connection. A genuinely unknown outcome still requires reconciliation.
pub(crate) async fn wait_confirmed(store: &Store) -> Result<()> {
    if require_confirmed(store).is_err() {
        let _admission =
            tokio::time::timeout(REMOTE_DEADLINE, store.authority.native.access.read())
                .await
                .context("execution_read_admission_timeout")?;
        require_confirmed(store)?;
    }
    Ok(())
}

/// Never queue behind a control writer while retaining a PostgreSQL connection.
/// A pending writer has priority over readers carrying optimistic snapshots.
pub(crate) fn try_publication_read(store: &Store) -> Option<OwnedRwLockReadGuard<()>> {
    store.authority.native.access.clone().try_read_owned().ok()
}

pub(crate) struct Tx {
    pub(crate) pg: Transaction<'static, Postgres>,
    pub(crate) id: String,
    pending: Vec<Pending>,
    store: Arc<Store>,
    _guard: OwnedRwLockReadGuard<()>,
    passive: Option<tokio::sync::OwnedMutexGuard<()>>,
}

/// A place behind every writer that queued earlier. It holds no connection, so
/// a caller may give up the wait for it without any effect on the store.
pub(crate) struct Turn {
    store: Arc<Store>,
    guard: OwnedRwLockReadGuard<()>,
}

pub(crate) async fn turn(pool: &PgPool) -> Result<Option<Turn>> {
    let Some(store) = get(pool) else {
        ensure!(
            !crate::session_store::bound(pool).await?,
            "publication_owner_required"
        );
        return Ok(None);
    };
    let guard = store.authority.native.access.clone().read_owned().await;
    Ok(Some(Turn { store, guard }))
}

impl Turn {
    pub(crate) async fn begin(self, pool: &PgPool) -> Result<Tx> {
        require_known(&self.store)?;
        super::confirm(pool).await?;
        open(self.store, self.guard).await
    }
}

pub(crate) async fn begin(pool: &PgPool) -> Result<Option<Tx>> {
    match turn(pool).await? {
        Some(turn) => Ok(Some(turn.begin(pool).await?)),
        None => Ok(None),
    }
}

pub(crate) async fn standalone(store: &Arc<Store>) -> Result<Tx> {
    let guard = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await.map_err(|_| crate::review_storage::StorageError::Unavailable)?;
    require_confirmed(store)?;
    open(store.clone(), guard).await
}

async fn open(store: Arc<Store>, guard: OwnedRwLockReadGuard<()>) -> Result<Tx> {
    open_with_access(store, guard, Access::Publication).await
}

// Cleanup must see all prior reservations, including another candidate
// acquiring the same scoped bytes. Take the exclusive key directly, never
// upgrade a shared lock while another collector is waiting to upgrade.
pub(crate) async fn maintenance(store: &Arc<Store>) -> Result<Tx> {
    let guard = store.publication_read().await;
    require_confirmed(store)?;
    open_with_access(store.clone(), guard, Access::Collection).await
}

enum Access {
    Publication,
    Collection,
}

async fn open_with_access(
    store: Arc<Store>,
    guard: OwnedRwLockReadGuard<()>,
    access: Access,
) -> Result<Tx> {
    let pg = tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut pg = store.pg.begin().await?;
        if matches!(access, Access::Collection) {
            store.lock_pg(&mut pg).await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,1))")
                .bind(&store.id)
                .execute(&mut *pg)
                .await?;
        }
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended(store_id,0)),
                  pg_advisory_xact_lock_shared(hashtextextended(store_id,1)),
                  set_config('lock_timeout','3s',TRUE),set_config('statement_timeout','5s',TRUE)
              FROM public.session_stores JOIN public.execution_frontiers USING(store_id)
              WHERE store_id=$1 AND import_sha256=$2 AND execution_frontiers.applied_seq=$3 AND token=$4
              AND current_setting('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(store.execution_token())
        .fetch_one(&mut *pg)
        .await?;
        Ok::<_, anyhow::Error>(pg)
    })
    .await
    .context("publication_owner_timeout")??;
    Ok(Tx {
        pg,
        id: store.id.clone(),
        pending: Vec::new(),
        store,
        _guard: guard,
        passive: None,
    })
}

pub(crate) fn require_confirmed(store: &Store) -> Result<()> {
    require_known(store)?;
    ensure!(!store.authority.pending(), "execution_commit_unconfirmed");
    Ok(())
}

pub(crate) fn require_known(store: &Store) -> Result<()> {
    if store.pg.is_closed() {
        return Err(anyhow::Error::from(sqlx::Error::PoolClosed).context("session_store_unavailable"));
    }
    ensure!(
        !store.authority.native.uncertain.load(Ordering::Acquire),
        "publication_outcome_unknown"
    );
    Ok(())
}

enum Pending {
    Revoke { scope_id: String, epoch: uuid::Uuid },
    Retire(String),
    Displace { candidate: String, facts: Value },
}

impl Tx {
    pub(crate) fn owner_store(&self) -> Arc<Store> {
        self.store.clone()
    }
    pub(crate) async fn rollback(self) -> Result<()> {
        self.pg.rollback().await?;
        Ok(())
    }
    pub(crate) fn revoke(&mut self, scope_id: &str, epoch: uuid::Uuid) {
        self.pending.push(Pending::Revoke {
            scope_id: scope_id.to_owned(),
            epoch,
        });
    }
    pub(crate) fn retire_cleanup(&mut self, candidate: &str) {
        self.pending.push(Pending::Retire(candidate.to_owned()));
    }
    pub(crate) fn displace(&mut self, candidate: &str, manifest: &str) {
        self.pending.push(Pending::Displace{
            candidate:candidate.to_owned(),
            facts:json!({"candidate_id":candidate,"marked_at_ms":chrono::Utc::now().timestamp_millis(),
                "displaced_manifest_json":manifest,"local_successor_id":null}),
        });
    }
    pub(crate) async fn commit(self, notice: Option<CommitNotice>) -> Result<()> {
        self.commit_guarded(notice, None).await
    }
    pub(crate) async fn commit_guarded(
        self,
        notice: Option<CommitNotice>,
        scope: Option<OwnedRwLockReadGuard<bool>>,
    ) -> Result<()> {
        self.commit_traced(notice, scope, None).await
    }

    async fn commit_traced(
        mut self,
        notice: Option<CommitNotice>,
        scope: Option<OwnedRwLockReadGuard<bool>>,
        operator_hash: Option<String>,
    ) -> Result<()> {
        // Detach only after every caller-side check. Both admission guards
        // travel with the COMMIT even when its waiter is cancelled.
        tokio::spawn(async move {
            let _scope = scope;
            let _passive = self.passive;
            for entry in &self.pending {
                match entry {
                    Pending::Revoke{scope_id,epoch}=>{
                        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2,4))")
                            .bind(&self.id).bind(scope_id)
                            .execute(&mut *self.pg).await?;
                        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
                         AND relation='execution_source_scopes' AND identity=$2 AND facts->>'controller_epoch'=$3")
                         .bind(&self.id).bind(scope_id).bind(epoch.to_string())
                         .execute(&mut *self.pg).await?;
                    },
                    Pending::Retire(candidate)=>{
                        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
                         AND relation='review_storage_cleanup' AND identity=$2 AND facts->>'state'='deleted'")
                         .bind(&self.id).bind(candidate).execute(&mut *self.pg).await?;
                    },
                    Pending::Displace{candidate,facts}=>{
                        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                            VALUES($1,'review_storage_cleanup',$2,
                              ($3::text::jsonb - 'op') || JSONB_BUILD_OBJECT('state','deleting','retry_after_ms',0))
                            ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=EXCLUDED.facts
                            WHERE publication_guards.facts->>'state'='deleted'")
                            .bind(&self.id).bind(candidate)
                            .bind(serde_json::to_string(facts)?).execute(&mut *self.pg).await?;
                    },
                }
            }
            let runtime = &self.store.authority.native;
            let commit_start_us = operator_hash.as_ref().map(|_| crate::writer::owner::trace_mono_us());
            let response = tokio::time::timeout(REMOTE_DEADLINE, self.pg.commit()).await;
            let commit_end_us = operator_hash.as_ref().map(|_| crate::writer::owner::trace_mono_us());
            if !matches!(response, Ok(Ok(()))) {
                runtime.uncertain.store(true, Ordering::Release);
                response.context("publication_commit_unknown")??;
            }
            if let Some(notice) = notice {
                notice();
            }
            if let Some(tag) = operator_hash {
                tracing::debug!(target:"db::pool", write_id_hash=%tag, commit_start_us, commit_end_us,
                    "operator PostgreSQL COMMIT");
            }
            drop(self._guard);
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }
}

/// No projection consumer is required for command admission. All readers
/// share the committed PostgreSQL relations. Retain the publication barrier
/// through the outcome of command writes, including cancelled callers.
pub(crate) struct Admission {
    _exclusive: OwnedRwLockWriteGuard<()>,
}

pub(crate) async fn writer(pool: &PgPool) -> Result<Option<Admission>> {
    let store = get(pool).context("control_owner_required")?;
    let guard = store.authority.write().await;
    require_confirmed(&store)?;
    Ok(Some(Admission { _exclusive: guard }))
}

/// Avoid occupying the command writer behind the exclusive backup pin.
/// The try-lock and all subsequent owner checks use the same transaction.
/// A busy pin leaves the original invalidation and watermark untouched.
pub(crate) async fn begin_projection_drain(
    pool: &PgPool,
    context: &str,
) -> Result<(Transaction<'static, Postgres>, Option<Admission>)> {
    let wait = crate::pool::WriteAdmission::new(context);
    let mut tx = pool.begin().await?;
    let admission = writer(pool).await?;
    let store = get(pool).context("control_owner_required")?;
    let admitted: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock_shared(hashtextextended(store_id,0))
         FROM public.session_stores WHERE store_id=$1 AND import_sha256=$2
           AND current_setting('synchronous_commit')='on'",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .fetch_one(&mut *tx)
    .await?;
    if !admitted {
        tx.rollback().await?;
        return Err(crate::writer::ProjectionSnapshotBusy.into());
    }
    let mut tx = crate::pool::admit_checked_out(pool, wait, tx).await?;
    // The exclusive pin is released once the snapshot has been acquired.
    // Verification and operator repair keep a durable fence until their
    // final CAS. Check it under the same frontier lock as backup_begin so
    // even work queued before the window cannot acknowledge an invalidation
    // between snapshot acquisition and verification.
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.publication_guards
         WHERE store_id=$1 AND relation='review_storage_backup_windows'
           AND facts->>'state' IN ('backup_freezing','capturing','verifying'))",
    )
    .bind(&store.id)
    .fetch_one(&mut *tx)
    .await?;
    if busy {
        tx.rollback().await?;
        return Err(crate::writer::ProjectionSnapshotBusy.into());
    }
    Ok((tx, admission))
}

pub(crate) async fn begin_control(
    pool: &PgPool,
    context: &str,
) -> Result<(Transaction<'static, sqlx::Postgres>, Option<Admission>)> {
    // Reserve the command's turn before yielding to the pool. A publisher
    // arriving later must observe the command even when checkout is busy.
    // Background projection delivery has no command to order. It may queue
    // for an idle connection without fencing the authoritative transitions.
    let wait = crate::pool::WriteAdmission::new(context);
    let (admission, tx) = if context == "run_progress.publish" {
        let tx = pool.begin().await?;
        (writer(pool).await?, tx)
    } else {
        let admission = writer(pool).await?;
        (admission, pool.begin().await?)
    };
    let tx = crate::pool::admit_checked_out(pool, wait, tx).await?;
    Ok((tx, admission))
}

pub(crate) async fn visible(pool: &PgPool) -> Result<()> {
    let store = get(pool).context("control_owner_required")?;
    wait_confirmed(&store).await
}
