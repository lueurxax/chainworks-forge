//! Live publication of cold recovery points. The writer is the sole lease
//! owner. A crash may leave an intent on either side of the atomic rename.
//! Both cases can be reconciled without adopting an untrusted directory tip.
use super::{Archive, Owner, RecoveryPoint, RecoveryWitness, Seal};
use crate::review_storage::{backend, recovery::archive, StorageError};
use crate::session_store::{connection, Store};
use anyhow::{ensure, Context, Result};
use sqlx::{types::Json, PgPool};
use std::path::Path;
use std::time::Duration;
use tokio::sync::watch;

type Stored = Option<Json<RecoveryPoint>>;

#[derive(Debug, thiserror::Error)]
#[error("periodic_archive_staging_stopped")]
pub(super) struct StagingStopped;

pub(super) struct Journal<'a> {
    shutdown: Option<watch::Receiver<bool>>,
    store: &'a Store,
    pub(super) previous: Option<RecoveryPoint>,
}

impl Journal<'_> {
    // Only the periodic worker may yield to shutdown. There is no public
    // request, new recovery point, journal intent or head change at this stage.
    pub(super) fn stopping(&self) -> bool {
        self.previous.is_some() && self.shutdown.as_ref().is_some_and(|stop| *stop.borrow())
    }

    async fn read(store: &Store) -> Result<(Stored, Stored)> {
        let row = sqlx::query_as(
            "SELECT current_point,pending_point FROM public.execution_archive_heads WHERE store_id=$1"
        ).bind(&store.id).fetch_optional(&store.pg).await?;
        Ok(row.unwrap_or_default())
    }

    fn point(&self, seal: &Seal, current: &RecoveryWitness) -> Result<RecoveryPoint> {
        ensure!(
            seal.position()
                == self
                    .previous
                    .as_ref()
                    .map_or(0, |p| p.seal.position())
                    .checked_add(1)
                    .context("archive_position_overflow")?,
            "archive_link_missing"
        );
        Ok(RecoveryPoint {
            owner: self.store.id.parse()?,
            seal: seal.clone(),
            current: current.clone(),
        })
    }

    // The start of capture bounds the age of the image even if the server
    // crashes after rename but before the receipt is promoted. Always use
    // PostgreSQL time, including on the restart path.
    pub(super) async fn capture_time(&self) -> Result<i64> {
        Ok(
            sqlx::query_scalar(
                "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
            )
            .fetch_one(&self.store.pg)
            .await?,
        )
    }

    pub(super) async fn refresh(
        &self,
        seal: &Seal,
        current: &RecoveryWitness,
        started: i64,
    ) -> Result<()> {
        let point = self.previous.as_ref().context("backup_not_found")?;
        ensure!(
            &point.seal == seal && &point.current == current,
            "archive_receipt_changed"
        );
        let result=sqlx::query(
            "UPDATE public.execution_archive_heads SET verified_at=to_timestamp($3::bigint / 1000.0)
             WHERE store_id=$1 AND current_point=$2 AND pending_point IS NULL
               AND to_timestamp($3::bigint / 1000.0) BETWEEN verified_at AND clock_timestamp()
               AND current_setting('synchronous_commit')='on'"
        ).bind(&self.store.id).bind(Json(point)).bind(started).execute(&self.store.pg).await?;
        ensure!(result.rows_affected() == 1, "archive_receipt_changed");
        Ok(())
    }

    pub(super) async fn prepare(
        &self,
        seal: &Seal,
        current: &RecoveryWitness,
        started: i64,
    ) -> Result<()> {
        // This is administrative metadata outside the captured image. Do not
        // reacquire the writer barrier held by the separate backup role.
        let point = self.point(seal, current)?;
        let result = sqlx::query(
            "INSERT INTO public.execution_archive_heads AS h(store_id,pending_point,pending_since)
             SELECT $1,$2::jsonb,to_timestamp($4::bigint / 1000.0)
             WHERE to_timestamp($4::bigint / 1000.0)<=clock_timestamp() AND current_setting('synchronous_commit')='on'
                AND ($3::jsonb IS NULL OR EXISTS (SELECT 1 FROM public.execution_archive_heads
                    WHERE store_id=$1 AND current_point=$3))
             ON CONFLICT(store_id) DO UPDATE SET pending_point=excluded.pending_point, pending_since=excluded.pending_since
             WHERE h.current_point IS NOT DISTINCT FROM $3 AND h.pending_point IS NULL
                AND (h.verified_at IS NULL OR h.verified_at <= excluded.pending_since)"
        ).bind(&self.store.id).bind(Json(point)).bind(self.previous.as_ref().map(Json)).bind(started)
            .execute(&self.store.pg).await?;
        ensure!(result.rows_affected() == 1, "archive_receipt_changed");
        Ok(())
    }

    pub(super) async fn promote(&self, seal: &Seal, current: &RecoveryWitness) -> Result<()> {
        self.finish(&self.point(seal, current)?, true).await
    }

    async fn finish(&self, point: &RecoveryPoint, published: bool) -> Result<()> {
        let result = sqlx::query(
            "UPDATE public.execution_archive_heads
             SET current_point=CASE WHEN $4 THEN pending_point ELSE current_point END,
                 verified_at=CASE WHEN $4 THEN pending_since ELSE verified_at END,
                 pending_point=NULL, pending_since=NULL
             WHERE store_id=$1 AND pending_point=$2 AND current_point IS NOT DISTINCT FROM $3
               AND current_setting('synchronous_commit')='on'",
        )
        .bind(&self.store.id)
        .bind(Json(point))
        .bind(self.previous.as_ref().map(Json))
        .bind(published)
        .execute(&self.store.pg)
        .await?;
        ensure!(result.rows_affected() == 1, "archive_receipt_changed");
        Ok(())
    }

    async fn resume(&mut self, stream: &Archive<'_>, pending: &RecoveryPoint) -> Result<()> {
        ensure!(
            self.point(&pending.seal, &pending.current)? == *pending,
            "archive_owner_changed"
        );
        let before = self.previous.as_ref().map(|p| &p.seal);
        // Keep the directory lease until the decision has committed. An old
        // receipt with a missing directory cannot create a fresh chain.
        if let Ok(folder) = stream.lock(false, before).await {
            folder.check()?;
            self.finish(pending, false).await?;
            drop(folder);
        } else {
            let folder = stream.lock(false, Some(&pending.seal)).await?;
            let bundle = stream.verified(&folder, &pending.seal).await?;
            ensure!(
                RecoveryWitness::from_image(&bundle.execution)? == pending.current,
                "cold_authority_reconciliation_required"
            );
            self.finish(pending, true).await?;
            self.previous = Some(pending.clone());
        }
        Ok(())
    }
}

async fn journal<'a>(store: &'a Store, stream: &Archive<'_>) -> Result<Journal<'a>> {
    let (previous, pending) = Journal::read(store).await?;
    let previous = previous.map(|p| p.0);
    ensure!(
        previous
            .as_ref()
            .is_none_or(|p| p.owner.to_string() == store.id),
        "archive_owner_changed"
    );
    let mut journal = Journal { store, previous, shutdown: None };
    if let Some(Json(pending)) = pending {
        journal.resume(stream, &pending).await?;
    }
    Ok(journal)
}

/// This output is for independent operator custody. Recovery obtains the
/// trusted receipt from the authenticated binding, never from this file tree.
pub async fn receipt(pool: &PgPool) -> Result<RecoveryPoint> {
    let store = archive::owner(pool).await?;
    let owner = Owner::fresh(store.id.parse()?)?;
    let root = connection::objects(pool)?;
    let path = destination(&root)?;
    let stream = Archive::new(&path, &owner)?;
    let point = journal(&store, &stream)
        .await?
        .previous
        .context("backup_not_found")?;
    let folder = stream.lock(false, Some(&point.seal)).await?;
    let bundle = stream.verified(&folder, &point.seal).await?;
    ensure!(
        RecoveryWitness::from_image(&bundle.execution)? == point.current,
        "cold_authority_reconciliation_required"
    );
    Ok(point)
}

/// Only an independently acknowledged, fully rehearsed archive may prove
/// that a lost accepted payload can be repaired. The live policy and claims
/// were verified from PostgreSQL. Never expose archive bytes to a reader.
pub(crate) async fn prove_repair_source(
    conn: &mut sqlx::PgConnection,
    owner: &Owner,
    objects: &Path,
    live: &crate::session_store::backup::Snapshot,
    missing: &[String],
) -> Result<()> {
    let Json(point): Json<RecoveryPoint> = sqlx::query_scalar(
        "SELECT current_point FROM public.execution_archive_heads
         WHERE store_id=$1 AND current_point IS NOT NULL AND verified_at IS NOT NULL
           AND pending_point IS NULL AND verified_at<=clock_timestamp()",
    )
    .bind(owner.id())
    .fetch_one(conn)
    .await?;
    ensure!(point.owner.to_string() == owner.id(), "archive_owner_changed");
    let path = destination(objects)?;
    let stream = Archive::new(&path, owner)?;
    let folder = stream.lock(false, Some(&point.seal)).await?;
    let bundle = stream.verified(&folder, &point.seal).await?;
    ensure!(
        RecoveryWitness::from_image(&bundle.execution)? == point.current,
        "cold_authority_reconciliation_required"
    );
    // Bundle validation has already rehashed each output and decision against
    // its manifest. Require the precise live acceptance and every link to it.
    let ids: std::collections::BTreeSet<_> = missing.iter().map(String::as_str).collect();
    ensure!(
        bundle.candidates.iter().filter(|c| ids.contains(c.candidate_id.as_str())).count() == ids.len(),
        "archive_candidate_missing"
    );
    for table in [
        "publication_candidates", "publication_acceptances", "publication_locations",
        "publication_decisions", "publication_drafts",
    ] {
        let linked = |row: &&serde_json::Value| {
            row["candidate_id"].as_str().is_some_and(|id| ids.contains(id))
        };
        ensure!(
            live.tables[table].iter().filter(linked)
                .eq(bundle.execution.tables[table].iter().filter(linked)),
            "archive_acceptance_mismatch"
        );
    }
    Ok(())
}

fn destination(objects: &Path) -> Result<std::path::PathBuf> {
    Ok(objects
        .parent()
        .context("execution_objects_required")?
        .join("execution-archive"))
}

/// A short restart can reuse the remainder of an already verified point's
/// budget. In particular a public repair of lost remote objects must still
/// be reachable. Never reset the age simply because a process restarted.
pub async fn start(pool: &PgPool) -> Result<tokio::time::Instant> {
    let store = archive::owner(pool).await?;
    let owner = Owner::fresh(store.id.parse()?)?;
    let path = destination(&connection::objects(pool)?)?;
    let stream = Archive::new(&path, &owner)?;
    if let Some(point) = journal(&store, &stream).await?.previous {
        let folder = stream.lock(false, Some(&point.seal)).await?;
        let image = stream.verified(&folder, &point.seal).await?;
        ensure!(
            RecoveryWitness::from_image(&image.execution)? == point.current,
            "cold_authority_reconciliation_required"
        );
        drop(folder);
        let start = tokio::time::Instant::now();
        let age: i64 = sqlx::query_scalar(
            "SELECT ceil(extract(epoch FROM (clock_timestamp()-verified_at))*1000)::bigint
             FROM public.execution_archive_heads WHERE store_id=$1 AND current_point=$2
               AND pending_point IS NULL",
        )
        .bind(&store.id)
        .bind(Json(point))
        .fetch_one(&store.pg)
        .await?;
        ensure!(age >= 0, "archive_clock_regression");
        if age < 25_000 {
            return Ok(start - Duration::from_millis(age as u64));
        }
    }
    let started = tokio::time::Instant::now();
    checkpoint(pool).await?;
    Ok(started)
}

pub async fn checkpoint(pool: &PgPool) -> Result<RecoveryPoint> {
    checkpoint_with_history(pool, None, None).await
}

async fn checkpoint_with_history(
    pool: &PgPool, history: Option<&mut super::archive::History>,
    shutdown: Option<watch::Receiver<bool>>,
) -> Result<RecoveryPoint> {
    let store = archive::owner(pool).await?;
    let owner = Owner::fresh(store.id.parse()?)?;
    let objects = connection::objects(pool)?;
    let path = destination(&objects)?;
    // Keep source objects pinned while ordinary control writers proceed
    // against newer PostgreSQL snapshots. The blocking publisher inherits
    // this descriptor even when the checkpoint task is cancelled.
    let pin = crate::review_storage::cleanup::archive_objects(&store.body_root).await?;
    let stream = Archive::new(&path, &owner)?.with_object_pin(pin);
    let mut journal = journal(&store, &stream).await?;
    journal.shutdown = shutdown;
    let backup = backend::load_backup_session(pool)
        .await?
        .context("backup_session_required")?;
    let (seal, current) = stream
        .append_verified(
            &backup,
            &objects,
            journal.previous.as_ref().map(|p| &p.seal),
            Some(&journal),
            history,
        )
        .await?;
    Ok(RecoveryPoint {
        owner: store.id.parse()?,
        seal,
        current,
    })
}

pub async fn run(
    pool: PgPool,
    mut stop: watch::Receiver<bool>,
    progress: watch::Sender<tokio::time::Instant>,
) -> Result<()> {
    let mut history = super::archive::History::default();
    let first = *progress.borrow();
    let mut last = first;
    let mut delay = Duration::from_secs(25);
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        tokio::select! {
            _ = stop.changed() => return Ok(()),
            _ = tokio::time::sleep_until(last+delay) => {}
        }
        let started = tokio::time::Instant::now();
        match checkpoint_with_history(&pool, Some(&mut history), Some(stop.clone())).await {
            Ok(point) => {
                if last.elapsed() > Duration::from_secs(60) {
                    tracing::error!("execution archive exceeded its recovery point objective");
                }
                last = started;
                progress.send_replace(started);
                delay = Duration::from_secs(25);
                tracing::info!(
                    position = point.seal.position(),
                    "execution archive verified"
                );
            }
            Err(error) if error.is::<StagingStopped>() => {
                ensure!(last.elapsed() < Duration::from_secs(60), StorageError::Unavailable);
                tracing::info!("Periodic archive staging stopped before publication");
                return Ok(());
            }
            Err(_) => {
                tracing::warn!("execution archive checkpoint deferred");
                if last.elapsed() >= Duration::from_secs(60) {
                    return Err(StorageError::Unavailable.into());
                }
                delay = last.elapsed() + Duration::from_secs(2);
            }
        }
    }
}
