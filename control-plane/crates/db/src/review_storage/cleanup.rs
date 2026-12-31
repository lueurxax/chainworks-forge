//! Durable deletion marks protect against reuse while external work runs.
pub(crate) mod postgres;
use super::recovery::archive;
use crate::{lock_file::LockFile, writer::begin_repository_transaction};
use anyhow::{ensure, Result};
use sqlx::PgPool;
use std::{
    os::unix::fs::OpenOptionsExt,
    sync::{Arc, OnceLock},
};
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Never unlink these lock files: pathname/inode reuse would admit an old
/// finisher after a replacement lock was created. Ownership ends when the last
/// owner drops the lock, and the kernel releases it on process termination.
pub(crate) async fn lifecycle_lock(pool: &PgPool, name: &str) -> Result<LockFile> {
    let root = archive::owner(pool).await?.body_root.clone();
    lock_at(&root, name, libc::LOCK_EX).await
}

const ARCHIVE_OBJECTS: &str = "continuous-archive-objects";

pub(crate) async fn archive_objects(root: &std::path::Path) -> Result<LockFile> {
    lock_at(root, ARCHIVE_OBJECTS, libc::LOCK_EX).await
}

// Both archives may run together, as may independent cleanup jobs. A
// deletion needs a shared permit from *each* archive, through unlink/fsync.
// A cancelled window may disappear from the DB before its copy job exits.
const OPERATOR_OBJECTS: &str = "operator-archive-objects";
pub(crate) async fn operator_objects(root: &std::path::Path) -> Result<LockFile> {
    lock_at(root, OPERATOR_OBJECTS, libc::LOCK_EX).await
}

pub(crate) async fn deletion_permit(root: &std::path::Path) -> Result<[LockFile; 2]> {
    Ok([
        lock_at(root, ARCHIVE_OBJECTS, libc::LOCK_SH).await?,
        lock_at(root, OPERATOR_OBJECTS, libc::LOCK_SH).await?,
    ])
}

pub(crate) async fn producer_lock(
    root: &std::path::Path,
    candidate: &str,
) -> Result<Arc<LockFile>> {
    #[cfg(test)]
    if let Some(pause) =
        super::publication::physical_pause::take(&format!("before-file:{}", root.display()))
    {
        pause.suspend().await;
    }
    uuid::Uuid::parse_str(candidate)?;
    Ok(Arc::new(
        lock_at(root, &format!("cleanup-{candidate}"), libc::LOCK_SH).await?,
    ))
}

pub(super) async fn lock_at(
    root: &std::path::Path,
    name: &str,
    mode: libc::c_int,
) -> Result<LockFile> {
    ensure!(
        name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "invalid_lifecycle_lock"
    );
    let directory = root.join(".lifecycle-locks");
    crate::evidence_spool::create_spool_parent_safe(
        root.parent().ok_or(super::StorageError::Integrity)?,
        &directory,
    )
    .await?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(format!("{name}.lock")))?;
    ensure!(file.metadata()?.is_file(), "invalid_lifecycle_lock");
    // Never block a Tokio thread or hold a database writer while waiting.
    LockFile::try_lock(file, mode).map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            anyhow::anyhow!("review_storage_lifecycle_busy")
        } else {
            error.into()
        }
    })
}

/// Acceptance keeps the candidate's existing lease. Backup and transfer expire
/// only private preparations. A short read can share that protection up to a
/// fixed deadline; older accepted history needs a separate reader pin.
pub(super) async fn candidate_read_deadline(
    pool: &PgPool,
    candidate: &str,
) -> Result<Option<tokio::time::Instant>> {
    let lease: i64 = sqlx::query_scalar(
        "SELECT c.lease_until_ms FROM review_storage_candidates c
         JOIN review_storage_acceptances a USING(candidate_id)
         WHERE c.candidate_id=$1 AND c.state='accepted'
           AND NOT EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=c.candidate_id)",
    )
    .bind(candidate)
    .fetch_optional(pool)
    .await?
    .ok_or(super::StorageError::Missing)?;
    let start = tokio::time::Instant::now();
    let remaining_ms = lease.saturating_sub(now());
    Ok((remaining_ms > super::REMOTE_DEADLINE.as_millis() as i64)
        .then_some(start + super::REMOTE_DEADLINE))
}

/// Only reap leases that can no longer be renewed, under the same writer
/// used for renewal. This also records the deletion in the owner commit.
pub(crate) async fn expire_readers(conn: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::query("DELETE FROM review_storage_reader_pins WHERE expires_at_ms<=$1")
        .bind(now())
        .execute(conn)
        .await?;
    Ok(())
}

/// Pin an accepted candidate before handing bytes to an asynchronous reader.
pub async fn pin_reader(pool: &PgPool, candidate: &str) -> Result<String> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    let restoring: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM review_storage_backup_windows
         WHERE state IN ('backup_freezing','capturing','verifying') AND error_code=$1)",
    )
    .bind(super::lifecycle::restore::RESTORE_MARKER)
    .fetch_one(&mut **tx)
    .await?;
    ensure!(!restoring, super::StorageError::Unavailable);
    let available:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_candidates c WHERE c.candidate_id=$1 AND c.state='accepted' AND NOT EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=c.candidate_id))").bind(candidate).fetch_one(&mut **tx).await?;
    ensure!(available, "accepted_data_missing");
    let pin = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO review_storage_reader_pins VALUES($1,$2,$3)")
        .bind(&pin)
        .bind(candidate)
        .bind(now() + 60_000)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(pin)
}
pub async fn renew_reader(pool: &PgPool, pin: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    let changed = sqlx::query(
        "UPDATE review_storage_reader_pins SET expires_at_ms=$1 WHERE pin_id=$2 AND expires_at_ms>$3",
    )
    .bind(now() + 60_000)
    .bind(pin)
    .bind(now())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    ensure!(changed == 1, "review_storage_reader_expired");
    tx.commit().await?;
    Ok(())
}
pub async fn release_reader(pool: &PgPool, pin: &str) -> Result<()> {
    let mut tx = begin_repository_transaction(pool, "review_storage.reader_pin").await?;
    sqlx::query("DELETE FROM review_storage_reader_pins WHERE pin_id=$1")
        .bind(pin)
        .execute(&mut **tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
/// Accepted history is retained indefinitely until an explicit archive policy
/// exists. Only expired, unaccepted preparations can enter the deletion set.
pub async fn mark_candidate(pool: &PgPool, candidate: &str) -> Result<bool> {
    postgres::mark(&archive::owner(pool).await?, candidate).await
}

/// Validate ownership again after idempotent physical deletion.
pub async fn finish_candidate(pool: &PgPool, candidate: &str) -> Result<()> {
    postgres::finish(&archive::owner(pool).await?, candidate).await
}

fn physical_permit() -> Result<tokio::sync::OwnedSemaphorePermit> {
    static PHYSICAL_JOBS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    PHYSICAL_JOBS
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(8)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| anyhow::anyhow!("review_storage_lifecycle_busy"))
}

async fn remove_files(
    paths: Vec<std::path::PathBuf>,
    ownership: (LockFile, [LockFile; 2]),
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<((LockFile, [LockFile; 2]), tokio::sync::OwnedSemaphorePermit)> {
    // A Tokio fs operation may continue after its waiting future is cancelled.
    // Keep ownership inside the blocking job so cancellation cannot release the
    // pathname fence ahead of the actual unlink/fsync operations.
    tokio::task::spawn_blocking(
        move || -> Result<((LockFile, [LockFile; 2]), tokio::sync::OwnedSemaphorePermit)> {
            for path in paths {
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        if let Some(parent) = path.parent() {
                            std::fs::File::open(parent)?.sync_all()?;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok((ownership, permit))
        },
    )
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn released_lifecycle_lock_is_free_while_a_forked_child_still_shares_it() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?.join("review-bodies");
        for mode in [libc::LOCK_EX, libc::LOCK_SH] {
            let lock = lock_at(&root, "management", mode).await?;
            // Until it execs, a child forked by another thread shares the open
            // file description of the lock, exactly like this duplicate.
            let inherited = lock.try_clone()?;
            assert_eq!(
                lock_at(&root, "management", libc::LOCK_EX)
                    .await
                    .unwrap_err()
                    .to_string(),
                "review_storage_lifecycle_busy"
            );
            drop(lock);
            drop(lock_at(&root, "management", libc::LOCK_EX).await?);
            drop(inherited);
        }
        Ok(())
    }
}
