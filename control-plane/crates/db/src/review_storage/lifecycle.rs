//! Bounded daemon lifecycle and operator entry points. External work is always
//! outside DbWriter; persisted marks and original deadlines survive restart.
use super::{cleanup, recovery, StorageError};
use crate::writer::begin_repository_transaction;
use crate::session_store::Store;
use std::sync::Arc;
use anyhow::{ensure, Result};
use serde::Serialize;
use sqlx::PgPool;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::watch;

const MAX_CLEANUP_PER_STEP: i64 = 8;
const MAX_ARCHIVES_PER_STEP: i64 = 64;
const ARCHIVE_BATCH_BUDGET: Duration = Duration::from_secs(2);
const RETRY_DELAY_MS: i64 = 1_000;

#[derive(Debug, Default, Serialize)]
pub struct StepReport {
    pub cleanup_attempted: usize,
    pub cleanup_completed: usize,
    pub cleanup_deferred: usize,
    pub backup_outcome: Option<&'static str>,
    pub archive_completed: bool,
    pub archives_attempted: usize,
    pub archives_completed: usize,
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The daemon derives all lifecycle paths from the installed object root.
/// No MCP/GraphQL caller supplies a filesystem path or a database credential.
pub async fn owned_root(pool: &PgPool, kind: &str) -> Result<PathBuf> {
    ensure!(
        matches!(kind, "backups" | "archives"),
        "invalid_lifecycle_path"
    );
    let objects = crate::session_store::connection::objects(pool)?;
    let root = match kind {
        "archives" => objects.join("review-archives"),
        _ => objects.parent().ok_or(StorageError::Integrity)?.join(kind),
    };
    ensure!(root.is_absolute(), "invalid_lifecycle_path");
    recovery::private_directory(&root).await?;
    Ok(root)
}
async fn verify_owned_backup(pool: &PgPool, destination: &Path) -> Result<()> {
    let root = owned_root(pool, "backups").await?;
    ensure!(
        destination.parent() == Some(root.as_path()),
        "invalid_backup_destination"
    );
    let name = destination
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or(StorageError::Integrity)?;
    uuid::Uuid::parse_str(name).map_err(|_| anyhow::anyhow!("invalid_backup_destination"))?;
    recovery::private_directory(destination).await?;
    Ok(())
}
async fn require_current_store(pool: &PgPool) -> Result<()> {
    let store = recovery::archive::owner(pool).await?;
    let admitted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.session_stores s
          JOIN public.execution_frontiers f USING(store_id)
          WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
            AND NOT EXISTS(SELECT 1 FROM public.publication_guards g
                WHERE g.store_id=s.store_id AND g.relation='review_source_quarantine'))",
    ).bind(&store.id).bind(&store.digest).bind(store.execution_confirmed())
        .fetch_one(&store.pg).await?;
    ensure!(admitted,"source_access_denied");
    Ok(())
}

/// One tick visits at most eight candidate identities and 64 independent
/// archive. Failed or locked identities get a durable retry delay, so an outage
/// cannot starve the remainder. Pending backup is resumed under its saved bound.
pub async fn step(pool: &PgPool) -> Result<StepReport> {
    let mut report = StepReport::default();
    let store = recovery::archive::owner(pool).await?;
    let agenda = cleanup::postgres::due(&store, now(), MAX_CLEANUP_PER_STEP).await?;
    if let Some((id, deadline)) = &agenda.window {
        if needs_resume(pool, id, *deadline).await? {
            resume_window(pool, &mut report).await?;
        }
    }
    // Recheck the execution fence before every destructive operation.
    collect(&mut report, &store, agenda.candidates).await?;
    let events = recovery::archive::due(&store, now(), MAX_ARCHIVES_PER_STEP).await?;
    archive_jobs(&mut report, &store, events, |event| {
        archive_accepted_event(pool, event)
    })
    .await?;
    Ok(report)
}

/// Shutdown waits for the current bounded tick. Dropping an in-flight backup
/// capture would permit its asynchronous file work to outlive local ownership.
pub async fn run_worker(pool: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed=shutdown.changed()=>{if changed.is_err()||*shutdown.borrow(){break;}},
            _=interval.tick()=>{if let Err(error)=step(&pool).await{tracing::warn!(code=%error,"review storage lifecycle tick deferred");}},
        }
    }
}

/// Boundary authorization belongs to the daemon/MCP operator guard. Unknown or
/// already-terminal IDs are idempotent; cancellation cannot promote last-good.
pub async fn cancel_pending_backup(pool: &PgPool, backup_id: &str) -> Result<()> {
    uuid::Uuid::parse_str(backup_id).map_err(|_| anyhow::anyhow!("invalid_request"))?;
    recovery::cancel_backup(pool, backup_id).await
}

pub async fn archive_accepted_event(pool: &PgPool, event_id: i64) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(60),async{
        ensure!(event_id>0,"invalid_request");
        require_current_store(pool).await?;
        let root=owned_root(pool,"archives").await?;recovery::ensure_supported_disk(&root)?;
        recovery::archive_event(pool,event_id,&root).await
    }).await.map_err(|_|anyhow::anyhow!("operating_budget_exceeded"))?
}

#[path = "lifecycle_restore.rs"]
pub(crate) mod restore;
pub use restore::{restore_last_verified, restore_last_verified_expected};

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lifecycle_runtime_restore_tests.rs"]
mod runtime_restore_tests;

/// A live capture already owns the flock and enforces the original
/// deadline. Never enqueue an expiry transaction for that same live owner.
/// A dropped owner or an expired window still requires reconciliation.
async fn needs_resume(pool: &PgPool, id: &str, deadline: i64) -> Result<bool> {
    if deadline <= now() {
        return Ok(true);
    }
    uuid::Uuid::parse_str(id)?;
    match cleanup::lifecycle_lock(pool, &format!("backup-{id}")).await {
        Ok(_) => Ok(true),
        Err(error) if error.to_string() == "review_storage_lifecycle_busy" => Ok(deadline <= now()),
        Err(error) => Err(error),
    }
}

async fn resume_window(pool: &PgPool, report: &mut StepReport) -> Result<()> {
    restore::reconcile_restore(pool).await?;
    if let Some(window) = recovery::pending_backup(pool).await? {
        if verify_owned_backup(pool, &window.destination)
            .await
            .is_err()
        {
            recovery::fail_backup(pool, &window.backup_id, "invalid_backup_destination").await?;
            report.backup_outcome = Some("failed");
        } else {
            report.backup_outcome = Some(match recovery::complete_backup(pool, &window).await {
                Ok(_) => "verified",
                Err(error) if error.to_string() == "review_storage_lifecycle_busy" => "busy",
                Err(_) => "failed",
            });
        }
    }
    Ok(())
}

/// Run a bounded pass against an authenticated, recovered execution namespace.
pub(crate) async fn step_postgres(
    store: &Arc<Store>,
    session: &super::backend::BackupSession,
) -> Result<StepReport> {

    let mut report = StepReport::default();
    let agenda = cleanup::postgres::due(store, now(), MAX_CLEANUP_PER_STEP).await?;
    ensure!(agenda.window.is_none(), "review_storage_lifecycle_busy");
    collect(&mut report, store, agenda.candidates).await?;
    let events = recovery::archive::due(store, now(), MAX_ARCHIVES_PER_STEP).await?;
    if !events.is_empty() {
        let objects = store.object_root.as_ref().ok_or(StorageError::Integrity)?;
        let destination = objects.join("review-archives");
        recovery::private_directory(&destination).await?;
        archive_jobs(&mut report, store, events, |id| {
            recovery::archive_postgres(store, session, id, &destination)
        })
        .await?;
    }
    Ok(report)
}

async fn collect(report: &mut StepReport, store: &Arc<Store>, ids: Vec<String>) -> Result<()> {
    let cleanup_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    for id in ids {
        let Some(remaining) = cleanup_deadline.checked_duration_since(tokio::time::Instant::now())
        else {
            break;
        };
        report.cleanup_attempted += 1;
        let result = tokio::time::timeout(remaining, async {
            if cleanup::postgres::mark(store, &id).await? {
                cleanup::postgres::finish(store, &id).await?;
                Ok(true)
            } else {
                Ok::<bool, anyhow::Error>(false)
            }
        })
        .await;
        if matches!(result, Ok(Ok(true))) {
            report.cleanup_completed += 1;
        } else {
            report.cleanup_deferred += 1;
            let retry = now() + RETRY_DELAY_MS;
            cleanup::postgres::defer(store, &id, retry).await?;
        }
    }
    Ok(())
}

async fn archive_jobs<F: std::future::Future<Output = Result<String>>>(
    report: &mut StepReport,
    store: &Arc<Store>,
    events: Vec<i64>,
    capture: impl Fn(i64) -> F,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + ARCHIVE_BATCH_BUDGET;
    for event in events {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            break;
        };
        report.archives_attempted += 1;
        if matches!(
            tokio::time::timeout(remaining, capture(event)).await,
            Ok(Ok(_))
        ) {
            report.archive_completed = true;
            report.archives_completed += 1;
        } else {
            recovery::archive::defer(store, event, now() + RETRY_DELAY_MS).await?;
        }
    }
    Ok(())
}
