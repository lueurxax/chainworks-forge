//! PostgreSQL owns the durable publication and the last downstream handoff.
//! The notification is only a wakeup. An interrupted handoff is reconstructed
//! from the unapplied revisions, including after an ambiguous commit.
use super::{get, Store};
use crate::{
    repos::{projection_invalidation, projections},
    review_storage::REMOTE_DEADLINE,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use domain::ids::RunId;
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc, Weak,
    },
    time::Duration,
};
use tokio::sync::{Mutex, Notify, RwLock};

// Keep a writer operation below 200 invalidations (six per run plus one
// global). A short burst normally publishes several times for the same run.
const BATCH: i64 = 32;
const COALESCE: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(1);
const CHECKPOINTS: [&str; 5] = [
    "completed",
    "cancelled",
    "failed",
    "waiting_approval",
    "blocked",
];

pub(crate) struct Checkpoint<'a> {
    pub(crate) status: &'a str,
    pub(crate) state: Option<&'a str>,
    pub(crate) completed_at: Option<&'a str>,
}

/// Open only between a PG scan and that batch's writer admission. The worker
/// owns the only open batch. Cancellation discards hints, never durable work.
struct Batch {
    capacity: usize,
    ordinary: BTreeMap<String, i64>,
}

struct Joining<'a>(&'a std::sync::Mutex<Option<Batch>>);

impl Drop for Joining<'_> {
    fn drop(&mut self) {
        self.0.lock().expect("progress handoff").take();
    }
}

/// Connection loss, ambiguous delivery or a full handoff can defer an owned advance.
/// A policy rejection, a missing binding and application errors stay fatal.
#[derive(Debug, thiserror::Error)]
#[error("progress_publication_pending")]
pub struct ProgressPublicationPending;

pub(super) fn unavailable(error: &anyhow::Error) -> bool {
    error.is::<tokio::time::error::Elapsed>()
        || match error.downcast_ref::<sqlx::Error>() {
            Some(sqlx::Error::PoolClosed | sqlx::Error::PoolTimedOut | sqlx::Error::Io(_)) => true,
            Some(sqlx::Error::Database(failure)) => failure.code().is_some_and(|code| {
                code.starts_with("08")
                    || matches!(code.as_ref(), "57P01" | "57P02" | "57P03" | "53300")
            }),
            _ => false,
        }
}

fn delivery_failure(error: anyhow::Error) -> anyhow::Error {
    if unavailable(&error) {
        error.context(ProgressPublicationPending)
    } else {
        error
    }
}

#[derive(Default)]
pub(super) struct Runtime {
    // Keep an entry only for live or waiting publishers. A checkpoint that
    // stalls on a database row must not serialize unrelated coordinators.
    runs: std::sync::Mutex<HashMap<RunId, Weak<Mutex<()>>>>,
    admission: Arc<RwLock<()>>,
    // Only replay workers serialize here. Publishers fence their own run.
    delivery: Mutex<()>,
    joining: std::sync::Mutex<Option<Batch>>,
    pressured: AtomicBool,
    // Only classify a lost response as resumable for an owner-observed run.
    // Membership never authorizes a publication or supplies a read result.
    observed: std::sync::Mutex<HashSet<RunId>>,
    invalidations: AtomicI64,
    wake: Notify,
}

impl Runtime {
    /// Called only after PostgreSQL confirmed the revision, with the run's
    /// permit held. A checkpoint owns its own synchronous delivery and cannot
    /// be acknowledged by a coalesced ordinary handoff.
    fn offer(&self, key: &str, revision: i64, synchronous: bool) {
        let mut joining = self.joining.lock().expect("progress handoff");
        let Some(batch) = joining.as_mut() else {
            return;
        };
        if synchronous {
            batch.ordinary.remove(key);
        } else if batch.ordinary.len() < batch.capacity || batch.ordinary.contains_key(key) {
            let replaced = batch.ordinary.insert(key.to_owned(), revision).is_some();
            drop(joining);
            tracing::debug!(
                event = "run_progress_handoff_joined",
                run_id_hash = %crate::writer::owner::trace_item_id(key),
                revision,
                replaced,
                "Confirmed progress joined a queued invalidation batch"
            );
        }
    }

    // Count even rolled-back inserts. This is a conservative upper bound
    // until the next exact sample at an exclusive writer boundary.
    pub(super) fn observe_invalidation(&self) {
        self.invalidations.fetch_add(1, Ordering::Relaxed);
    }
    fn near_capacity(&self) -> bool {
        self.invalidations.load(Ordering::Acquire)
            >= projection_invalidation::MAX_INVALIDATION_ROWS - BATCH
    }
    fn publication_lock(&self, run: RunId) -> Arc<Mutex<()>> {
        let mut runs = self.runs.lock().expect("progress publication locks");
        if let Some(lock) = runs.get(&run).and_then(Weak::upgrade) {
            return lock;
        }
        runs.retain(|_, entry| entry.strong_count() > 0);
        let lock = Arc::new(Mutex::new(()));
        runs.insert(run, Arc::downgrade(&lock));
        lock
    }
}

// The downstream writer enforces the final row and byte caps in its own
// transaction. Sampling here only decides when to require synchronous delivery.
// No local checkout is needed to publish an ordinary, running revision.
pub(crate) async fn sample_backlog(
    pool: &PgPool,
    conn: &mut sqlx::PgConnection,
) -> Result<()> {
    if let Some(store) = get(pool) {
        if store.progress.near_capacity() {
            let maximum: i64=sqlx::query_scalar(
                "SELECT COALESCE(MAX(n),0) FROM (SELECT COUNT(*) AS n FROM projection_invalidation_log
                 WHERE is_consumed=0 GROUP BY projection_name,source_name)"
            ).fetch_one(conn).await?;
            store
                .progress
                .invalidations
                .store(maximum, Ordering::Release);
        }
    }
    Ok(())
}

pub(crate) fn observe_run(store: &Store, run: RunId) {
    store
        .progress
        .observed
        .lock()
        .expect("observed runs")
        .insert(run);
}

struct WakeOnDrop<'a>(Option<&'a Notify>);

impl Drop for WakeOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(notify) = self.0 {
            notify.notify_one();
        }
    }
}

fn checkpoint(status: &str) -> bool {
    CHECKPOINTS.contains(&status)
}

/// Lock before taking publication admission or a database connection. Keep
/// both guards through the commit callback, even when the caller disconnects.
pub(crate) struct TransitionPermit {
    _run: tokio::sync::OwnedMutexGuard<()>,
    _admission: tokio::sync::OwnedRwLockReadGuard<()>,
}

/// Serialize with transitions before taking publication admission or a pool
/// connection. This guard confers no authority to mutate or release data.
pub(crate) async fn source_permit(store: &Store, run: RunId) -> Result<TransitionPermit> {
    let runtime = &store.progress;
    let admission = runtime.admission.clone().read_owned().await;
    let guard = runtime.publication_lock(run).lock_owned().await;
    ensure!(
        !store.failed.load(Ordering::Acquire),
        "session_store_restart_required"
    );
    Ok(TransitionPermit {
        _run: guard,
        _admission: admission,
    })
}

fn require_capacity(runtime: &Runtime) -> Result<()> {
    // An atomic transition cannot wait for synchronous downstream delivery
    // inside its transaction. Retry the same attempt before committing it.
    if runtime.near_capacity() || runtime.pressured.load(Ordering::Acquire) {
        return Err(ProgressPublicationPending.into());
    }
    Ok(())
}

pub(crate) async fn transition_permit(store: &Store, run: RunId) -> Result<TransitionPermit> {
    let guard = source_permit(store, run).await?;
    require_capacity(&store.progress)?;
    Ok(guard)
}

/// A command can replace the source of a mandatory export. Wait outside
/// the writer lane, then check durable state too: the previous publisher
/// might have gone away after committing its revision but before delivery.
pub(crate) async fn command_permit(store: &Store, run: RunId) -> Result<TransitionPermit> {
    let guard = source_permit(store, run).await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.run_progress p
              WHERE p.store_id=s.store_id AND p.run_id=$3
                AND p.applied_revision<p.revision AND p.run_status=ANY($4::TEXT[]))
         FROM public.session_stores s WHERE s.store_id=$1 AND s.import_sha256=$2
              AND current_setting('synchronous_commit')='on'",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(run.to_string())
    .bind(CHECKPOINTS.as_slice())
    .fetch_one(&store.pg)
    .await?;
    if pending {
        store.progress.wake.notify_one();
        return Err(ProgressPublicationPending.into());
    }
    Ok(guard)
}

pub(super) async fn record_revision(
    conn: &mut sqlx::PgConnection,
    store: &Store,
    key: &str,
    confirmed: i64,
    transition_state: Option<&str>,
) -> Result<(i64, String, Option<String>, Option<String>)> {
    // Use the same statement snapshot for the control record, P113
    // guard, execution frontier and the revision. No read/insert gap.
    // Keep the source row through commit. A replacing control transaction
    // checks the progress row after obtaining the conflicting row lock.
    // An interrupted mandatory export must not be overwritten by the
    // next ordinary publication, including during startup reconciliation.
    let result: Option<(i64,String,Option<String>,Option<String>)> = sqlx::query_as(
        "INSERT INTO public.run_progress AS p
            (store_id,run_id,revision,run_status,current_state,completed_at,published_at)
         SELECT r.store_id,r.identity,1,r.facts->>'status',r.facts->>'current_state',
            r.facts->>'completed_at',$3
         FROM public.publication_guards r
         JOIN public.publication_guards g USING(store_id,identity)
         JOIN public.execution_frontiers f USING(store_id)
         WHERE r.store_id=$1 AND r.identity=$2 AND f.applied_seq>=$4
           AND r.relation='control_runs' AND g.relation='runs'
           AND r.facts->>'id'=r.identity AND g.facts->>'id'=r.identity
           AND r.facts->'status'=g.facts->'status'
           AND r.facts->'idea_id'=g.facts->'idea_id'
           AND r.facts->'current_state'=g.facts->'current_state'
           AND r.facts ? 'completed_at'
           AND ($6::TEXT IS NULL OR (
               r.facts->>'status'='running' AND r.facts->>'current_state'=$6
               AND r.facts->'completed_at'='null'::JSONB
               AND r.facts->'cancellation_requested_at'='null'::JSONB
               AND g.facts->'cancellation_requested_at'='null'::JSONB
               AND g.facts->'context_valid'='1'::JSONB AND g.facts ? 'context_version'
               AND g.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
               AND g.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
               AND EXISTS (SELECT 1 FROM public.session_stores s
                   WHERE s.store_id=$1 AND s.import_sha256=$7 AND current_setting('synchronous_commit')='on')
           ))
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
               WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
         FOR SHARE OF r
         ON CONFLICT(store_id,run_id) DO UPDATE SET
           revision=CASE WHEN p.applied_revision<p.revision AND p.run_status=ANY($5::TEXT[])
                         THEN p.revision ELSE p.revision+1 END,
           run_status=EXCLUDED.run_status,current_state=EXCLUDED.current_state,
           completed_at=EXCLUDED.completed_at,
           published_at=CASE WHEN p.applied_revision<p.revision AND p.run_status=ANY($5::TEXT[])
                             THEN p.published_at ELSE EXCLUDED.published_at END
         WHERE p.applied_revision=p.revision OR NOT (p.run_status=ANY($5::TEXT[]))
            OR (p.run_status,p.current_state,p.completed_at) IS NOT DISTINCT FROM
               (EXCLUDED.run_status,EXCLUDED.current_state,EXCLUDED.completed_at)
         RETURNING revision,run_status,current_state,completed_at"
    )
    .bind(&store.id)
    .bind(key)
    .bind(Utc::now().to_rfc3339())
    .bind(confirmed)
    .bind(CHECKPOINTS.as_slice())
    .bind(transition_state)
    .bind(&store.digest)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(result) = result else {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.run_progress p WHERE p.store_id=$1
             AND p.run_id=$2 AND p.applied_revision<p.revision AND p.run_status=ANY($3::TEXT[]))",
        )
        .bind(&store.id)
        .bind(key)
        .bind(CHECKPOINTS.as_slice())
        .fetch_one(conn)
        .await?;
        ensure!(!pending, "progress_checkpoint_source_changed");
        anyhow::bail!("progress_source_unavailable");
    };
    Ok(result)
}

/// The caller owns a fenced transaction and has already updated both run
/// records. On any failure roll back the transition and its continuation.
pub(crate) async fn record_transition(
    conn: &mut sqlx::PgConnection,
    store: &Store,
    run: RunId,
    expected_state: &str,
) -> Result<i64> {
    ensure!(
        !expected_state.is_empty(),
        "progress_transition_state_missing"
    );
    super::authority::native::require_confirmed(store)?;
    require_capacity(&store.progress)?;
    let (revision, ..) = record_revision(
        conn,
        store,
        &run.to_string(),
        store.execution_confirmed(),
        Some(expected_state),
    )
    .await?;
    // The row lock can have waited behind an earlier acknowledgement.
    require_capacity(&store.progress)?;
    Ok(revision)
}

/// Called only after a confirmed commit with the publication permit held.
/// A lost response leaves the original revision for the recovery scanner.
pub(crate) fn transition_committed(store: &Store, run: RunId, revision: i64) {
    observe_run(store, run);
    store.progress.offer(&run.to_string(), revision, false);
    store.progress.wake.notify_one();
}

/// Return false only for a database that has never been bound to PostgreSQL.
pub(crate) async fn publish(pool: &PgPool, run: RunId) -> Result<bool> {
    let Some(store) = get(pool) else {
        ensure!(
            !super::bound(pool).await?,
            "session_store_not_initialized"
        );
        return Ok(false);
    };
    let runtime = &store.progress;
    let _permit = source_permit(&store, run).await?;
    let key = run.to_string();

    let mut wake = WakeOnDrop(Some(&runtime.wake));
    let attempt = tokio::time::timeout(REMOTE_DEADLINE, async {
        // Observe the confirmed prefix between control commits. Drop the
        // admission before taking a potentially contended progress row lock.
        let confirmed = {
            let _guard = super::publication_read(pool)
                .await
                .context("progress_store_missing")?;
            super::authority::native::require_known(&store)?;
            super::authority::confirm(pool).await?;
            store.execution_confirmed()
        };
        let mut tx = store.pg.begin().await?;
        store.lock_pg(&mut tx).await?;
        let result = record_revision(&mut tx, &store, &key, confirmed, None).await?;
        observe_run(&store, run);
        tx.commit().await?;
        Ok::<_, anyhow::Error>(result)
    })
    .await
    .map_err(anyhow::Error::from)
    .and_then(|r| r);
    let (revision, status, state, completed_at) = attempt.map_err(|error| {
        if runtime
            .observed
            .lock()
            .expect("observed runs")
            .contains(&run)
        {
            delivery_failure(error)
        } else {
            error
        }
    })?;
    let sync =
        checkpoint(&status) || runtime.near_capacity() || runtime.pressured.load(Ordering::Acquire);
    runtime.offer(&key, revision, sync);
    if sync {
        if checkpoint(&status) && require_capacity(runtime).is_ok() {
            let expected = Checkpoint {
                status: &status,
                state: state.as_deref(),
                completed_at: completed_at.as_deref(),
            };
            if Box::pin(deliver_checkpoint(&store, &key, revision, &expected))
                .await.map_err(delivery_failure)? {
                wake.0 = None;
                return Ok(true);
            }
        }
        Box::pin(projections::materialize_run_progress(
            pool,
            run,
            checkpoint(&status).then_some(Checkpoint {
                status: &status,
                state: state.as_deref(),
                completed_at: completed_at.as_deref(),
            }),
        ))
        .await
        .map_err(delivery_failure)?;
        acknowledge(&store, &[(key, revision)])
            .await
            .map_err(delivery_failure)?;
        wake.0 = None;
    }
    Ok(true)
}

/// The stage writer holds the per-run permit until the exact committed
/// request is exported. A disconnect leaves a durable revision to replay.
pub(super) async fn export_gate(
    pool: &PgPool,
    store: &Store,
    run: &domain::run::Run,
    revision: i64,
) -> Result<()> {
    let mut wake = WakeOnDrop(Some(&store.progress.wake));
    let key = run.id.to_string();
    observe_run(store, run.id);
    store.progress.offer(&key, revision, true);
    let checkpoint = Checkpoint {
        status: "waiting_approval",
        state: run.current_state.as_deref(),
        completed_at: None,
    };
    Box::pin(projections::materialize_run_progress(
        pool,
        run.id,
        Some(checkpoint),
    ))
    .await
    .map_err(delivery_failure)?;
    acknowledge(store, &[(key, revision)])
        .await
        .map_err(delivery_failure)?;
    wake.0 = None;
    Ok(())
}

async fn deliver_checkpoint(
    store:&Arc<Store>, key:&str, revision:i64, expected:&Checkpoint<'_>,
) -> Result<bool> {
    use super::authority::native;
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let tx=native::standalone(store).await?;
        native::transition::readback::redeliver(tx,key,revision,expected,true).await
    }).await.context("progress_checkpoint_delivery_timeout")?
}

type Revision = (String, i64);

/// A later revision published while a batch was materializing must remain
/// pending. An earlier handoff can only advance the confirmed prefix.
async fn acknowledge(store: &Store, revisions: &[Revision]) -> Result<()> {
    let (ids, versions): (Vec<_>, Vec<_>) = revisions.iter().cloned().unzip();
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut tx = store.pg.begin().await?;
        store.lock_pg(&mut tx).await?;
        let result = sqlx::query(
            "UPDATE public.run_progress p SET applied_revision=GREATEST(p.applied_revision,r.revision)
             FROM unnest($2::text[],$3::bigint[]) AS r(run_id,revision)
             WHERE p.store_id=$1 AND p.run_id=r.run_id AND p.revision>=r.revision"
        )
        .bind(&store.id)
        .bind(ids)
        .bind(versions)
        .execute(&mut *tx)
        .await?;
        ensure!(
            result.rows_affected() == revisions.len() as u64,
            "progress_acknowledgement_mismatch"
        );
        tx.commit().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("progress_acknowledgement_timeout")?
}

/// A pending PostgreSQL revision survives any failed downstream commit.
/// Checkpoints also require successful synchronous file export.
async fn deliver_batch(pool: &PgPool, store: &Store) -> Result<usize> {
    let _delivery = store.progress.delivery.lock().await;
    #[derive(sqlx::FromRow)]
    struct Pending {
        run_id: String,
        revision: i64,
        run_status: String,
        status: Option<String>,
        state: Option<String>,
        completed_at: Option<String>,
        exact: bool,
        versioned: bool,
    }
    // Never queue a writer behind a blocked publisher. The candidate scan
    // can race a newer publisher, so re-read the revisions after obtaining
    // the same per-run permits. Only checkpoints keep them through delivery.
    let mut permits = Vec::new();
    let pending: Vec<Pending> = tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut tx = store.pg.begin().await?;
        store.lock_pg(&mut tx).await?;
        let candidates: Vec<String> = sqlx::query_scalar(
            "SELECT run_id FROM public.run_progress
                 WHERE store_id=$1 AND applied_revision<revision
                 ORDER BY published_at,run_id LIMIT $2",
        )
        .bind(&store.id)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let mut selected = Vec::with_capacity(candidates.len());
        for key in candidates {
            let run = key.parse().context("progress_run_id_invalid")?;
            if let Ok(permit) = store.progress.publication_lock(run).try_lock_owned() {
                permits.push((key.clone(), permit));
                selected.push(key);
            }
        }
        if selected.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as(
            "SELECT p.run_id,p.revision,p.run_status,r.facts->>'status' AS status,
                    r.facts->>'current_state' AS state, r.facts->>'completed_at' AS completed_at,
                    (p.run_status,p.current_state,p.completed_at) IS NOT DISTINCT FROM
                    (r.facts->>'status',r.facts->>'current_state',r.facts->>'completed_at') AS exact,
                    EXISTS (SELECT 1 FROM public.publication_guards b
                       WHERE b.store_id=p.store_id AND b.relation='control_run_snapshots'
                         AND b.identity=p.run_id AND b.facts->>'versioned_api'='1') AS versioned
             FROM public.run_progress p
             LEFT JOIN public.publication_guards r ON r.store_id=p.store_id
               AND r.relation='control_runs' AND r.identity=p.run_id AND r.facts->>'id'=p.run_id
               AND EXISTS (SELECT 1 FROM public.publication_guards g
                  WHERE g.store_id=p.store_id AND g.relation='runs' AND g.identity=p.run_id
                    AND g.facts->>'id'=p.run_id AND g.facts->'status'=r.facts->'status'
                    AND g.facts->'current_state'=r.facts->'current_state')
               AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                   WHERE q.store_id=p.store_id AND q.relation='review_source_quarantine')
             WHERE p.store_id=$1 AND p.applied_revision<p.revision
               AND p.run_id=ANY($2::text[])
             ORDER BY p.published_at,p.run_id",
        )
        .bind(&store.id)
        .bind(selected)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(rows)
    })
    .await
    .context("progress_read_timeout")??;
    if pending.is_empty() {
        return Ok(0);
    }
    ensure!(
        pending.iter().all(|row| row.status.is_some()),
        "progress_source_unavailable"
    );
    ensure!(
        pending
            .iter()
            .all(|row| !checkpoint(&row.run_status) || row.exact),
        "progress_checkpoint_source_changed"
    );
    let mut revisions = Vec::with_capacity(pending.len());
    let (mandatory, mut ordinary): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .partition(|p| checkpoint(&p.run_status) || p.status.as_deref().is_some_and(checkpoint));
    // When the complete readback can be written from the frozen source,
    // acknowledge the exact revision in that transaction. A file export,
    // poison or a full backlog retains the previous delivery obligation.
    let mut delivered = 0;
    if require_capacity(&store.progress).is_ok() {
        let candidates: Vec<_> = ordinary.iter()
            .filter(|r| r.exact && r.versioned && r.run_status == "running")
            .map(|r| (r.run_id.clone(), r.revision)).collect();
        if !candidates.is_empty() {
            use super::authority::native;
            let tx = native::begin(pool).await?.context("progress_store_missing")?;
            let saved = native::transition::readback::ordinary(tx, candidates, true).await?;
            delivered = saved.len();
            ordinary.retain(|r| !saved.contains(&r.run_id));
            permits.retain(|(key, _)| !saved.contains(key));
        }
    }
    let joining = if ordinary.is_empty() {
        None
    } else {
        let batch = Batch {
            capacity: BATCH as usize - mandatory.len() - delivered,
            ordinary: ordinary
                .into_iter()
                .map(|row| (row.run_id, row.revision))
                .collect(),
        };
        *store.progress.joining.lock().expect("progress handoff") = Some(batch);
        permits.retain(|(key, _)| mandatory.iter().any(|row| &row.run_id == key));
        Some(Joining(&store.progress.joining))
    };
    for row in mandatory {
        let run = row
            .run_id
            .parse::<RunId>()
            .context("progress_run_id_invalid")?;
        let expected = Checkpoint {
            status: row
                .status
                .as_deref()
                .context("progress_source_unavailable")?,
            state: row.state.as_deref(),
            completed_at: row.completed_at.as_deref(),
        };
        if row.versioned && row.exact && require_capacity(&store.progress).is_ok() {
            use super::authority::native;
            let tx = native::begin(pool).await?.context("progress_store_missing")?;
            if Box::pin(native::transition::readback::redeliver(
                tx, &row.run_id, row.revision, &expected,true,
            )).await? {
                delivered += 1;
                continue;
            }
        }
        Box::pin(projections::materialize_run_progress(
            pool,
            run,
            Some(expected),
        ))
        .await?;
        revisions.push((row.run_id, row.revision));
    }
    if let Some(joining) = joining {
        // Freeze offers only after writer admission. The database transaction
        // does not wait for another publisher or perform a network round trip.
        let tx = crate::writer::begin_repository_transaction(pool, "run_progress.publish").await?;
        let batch = joining
            .0
            .lock()
            .expect("progress handoff")
            .take()
            .context("progress_batch_missing")?;
        let keys = batch.ordinary.keys().cloned().collect::<Vec<_>>();
        projection_invalidation::record_progress_batch_tx(tx, &keys).await?;
        revisions.extend(batch.ordinary);
    }
    if !revisions.is_empty() {
        acknowledge(store, &revisions).await?;
    }
    Ok(revisions.len() + delivered)
}

async fn drain(pool: &PgPool, store: &Store) -> Result<()> {
    loop {
        match deliver_batch(pool, store).await {
            Ok(count) if count == BATCH as usize => continue,
            Ok(_) => {
                store.progress.pressured.store(false, Ordering::Release);
                return Ok(());
            }
            Err(error) => {
                store.progress.pressured.store(true, Ordering::Release);
                return Err(error);
            }
        }
    }
}

/// Before worker admission and at shutdown, close publication admission until
/// every already committed revision has a durable downstream owner.
pub(super) async fn flush(pool: &PgPool, store: &Arc<Store>) -> Result<()> {
    let _exclusive = store.progress.admission.write().await;
    drain(pool, store).await
}

/// A transition may commit immediately before an outage prevents its
/// publication. Compare both PostgreSQL records before worker admission.
/// An identical revision keeps its original number and pending bit.
async fn reconcile_transitions(pool: &PgPool, store: &Store) -> Result<()> {
    let rows: Vec<(String, bool)> = tokio::time::timeout(
        REMOTE_DEADLINE,
        sqlx::query_as(
            "SELECT r.identity, p.run_id IS NULL OR
                (r.facts->>'status',r.facts->>'current_state',r.facts->>'completed_at')
                IS DISTINCT FROM (p.run_status,p.current_state,p.completed_at)
             FROM public.publication_guards r LEFT JOIN public.run_progress p
                ON p.store_id=r.store_id AND p.run_id=r.identity
             WHERE r.store_id=$1 AND r.relation='control_runs'
               AND NOT EXISTS (SELECT 1 FROM public.work_items owed
                   WHERE owed.store_id=$1 AND owed.run_id=r.identity
                     AND owed.kind='advance_run' AND starts_with(owed.id,'transition-export:')
                     AND owed.status IN ('pending','running','failed'))
             ORDER BY r.identity",
        )
        .bind(&store.id)
        .fetch_all(&store.pg),
    )
    .await??;
    for (key, changed) in rows {
        let run = key.parse::<RunId>().context("progress_run_id_invalid")?;
        observe_run(store, run);
        if changed {
            ensure!(
                Box::pin(publish(pool, run)).await?,
                "progress_store_missing"
            );
        }
    }
    Ok(())
}

pub(super) async fn reconcile(pool: &PgPool, store: &Arc<Store>) -> Result<()> {
    // Seed the downstream backpressure bound before admitting any worker.
    store.progress.invalidations.store(
        projection_invalidation::MAX_INVALIDATION_ROWS,
        Ordering::Release,
    );
    sample_backlog(pool, &mut *pool.acquire().await?).await?;
    reconcile_transitions(pool, store).await?;
    Box::pin(flush(pool, store)).await
}

pub(super) async fn start(pool: &PgPool, store: &Arc<Store>) -> Result<()> {
    reconcile(pool, store).await?;
    let pool = pool.clone();
    let store = store.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=pool.close_event()=>break,
                _=store.progress.wake.notified()=>tokio::time::sleep(COALESCE).await,
                // A cancelled client may have sent COMMIT before its wakeup
                // but the server may not yet have made the row visible.
                _=tokio::time::sleep(Duration::from_secs(10))=>{}
            }
            if pool.is_closed() {
                break;
            }
            if let Err(error) = Box::pin(drain(&pool, &store)).await {
                tracing::warn!(%error,"Run progress handoff failed; keeping PostgreSQL revision pending");
                tokio::time::sleep(RETRY).await;
                store.progress.wake.notify_one();
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod transition_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use projection_invalidation::{
        record_progress_batch, ProjectionInvalidationThrottle, MAX_INVALIDATION_ROWS,
    };

    #[tokio::test]
    async fn repeated_progress_preserves_other_runs_and_replaces_the_global_key_once() -> Result<()>
    {
        let pool = crate::pg_fixture::registered("").await?;
        let a = RunId::new().to_string();
        let b = RunId::new().to_string();
        record_progress_batch(&pool, &[a.clone(), a.clone(), b.clone()]).await?;
        let frontier: i64 = sqlx::query_scalar("SELECT MAX(id) FROM projection_invalidation_log")
            .fetch_one(&pool)
            .await?;
        record_progress_batch(&pool, std::slice::from_ref(&a)).await?;
        let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
            "SELECT projection_name,source_name,primary_key,id>$1
             FROM projection_invalidation_log WHERE is_consumed=0
             ORDER BY projection_name,primary_key",
        )
        .bind(frontier)
        .fetch_all(&pool)
        .await?;
        let mut expected = vec![(
            "runtime_health_summary".into(),
            "runtime".into(),
            "global".into(),
            true,
        )];
        for (projection, source) in [
            ("run_summaries", "runs"),
            ("stage_summaries", "stages"),
            ("run_state_projections", "runs"),
            ("artifact_index", "artifacts"),
            ("approval_inbox", "approvals"),
            ("artifact_noise_summary", "artifacts"),
        ] {
            expected.push((projection.to_owned(), source.to_owned(), a.clone(), true));
            expected.push((projection.to_owned(), source.to_owned(), b.clone(), false));
        }
        expected.sort();
        assert_eq!(
            rows, expected,
            "an older acknowledgement must leave the replacement visible"
        );
        Ok(())
    }

    #[tokio::test]
    async fn batch_overflow_poisons_only_the_full_source_without_partial_replacements() -> Result<()>
    {
        let pool = crate::pg_fixture::registered("").await?;
        let run = RunId::new().to_string();
        record_progress_batch(&pool, std::slice::from_ref(&run)).await?;
        // Each insert advances the same transactional ordinal. Bound the
        // number of versions of that row per setup transaction. Exercise
        // the complete production view, triggers and original limit.
        let now = Utc::now().timestamp_millis();
        for start in (1..MAX_INVALIDATION_ROWS).step_by(250) {
            let end = (start + 249).min(MAX_INVALIDATION_ROWS - 1);
            let inserted = sqlx::query(
                "INSERT INTO projection_invalidation_log
                (projection_name,source_name,primary_key,invalidation_kind,size_bytes,created_at_ms,is_consumed)
                SELECT 'stage_summaries','stages','stage-run-'||n,'upsert',0,$3,0
                FROM generate_series($1::bigint,$2::bigint) AS items(n)")
                .bind(start).bind(end).bind(now).execute(&pool).await?;
            assert_eq!(inserted.rows_affected(), (end - start + 1) as u64);
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM projection_invalidation_log WHERE projection_name='stage_summaries'
               AND source_name='stages' AND is_consumed=0",
        ).fetch_one(&pool).await?;
        assert_eq!(count, MAX_INVALIDATION_ROWS);
        let previous: i64 = sqlx::query_scalar("SELECT MAX(id) FROM projection_invalidation_log")
            .fetch_one(&pool)
            .await?;
        let rejected = record_progress_batch(&pool, &[run, RunId::new().to_string()])
            .await
            .unwrap_err();
        assert!(
            rejected.is::<ProjectionInvalidationThrottle>(),
            "wrong rejection: {rejected}"
        );
        let after: i64 = sqlx::query_scalar("SELECT MAX(id) FROM projection_invalidation_log")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            after, previous,
            "partial invalidations escaped a rejected batch"
        );
        let poison: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT projection_name,source_name,last_error FROM projection_cursors WHERE is_poisoned=1"
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            poison,
            vec![(
                "stage_summaries".to_owned(),
                "stages".to_owned(),
                ProjectionInvalidationThrottle::CODE.to_owned()
            )],
            "wrong cursor poisoned"
        );
        Ok(())
    }
}
