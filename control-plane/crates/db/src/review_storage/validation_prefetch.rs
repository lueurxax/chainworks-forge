//! Bounded, read-only validation prefetch. A cold transaction reports a retryable
//! miss; this worker fetches exact accepted bytes without holding DbWriter.
use super::{
    bodies::{self, BodyRef},
    body_cache, StorageError, REMOTE_DEADLINE,
};
use crate::repos::workflow_outputs;
use anyhow::Result;
use domain::ids::RunId;
use sqlx::{Row, SqlitePool};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::task::{AbortHandle, JoinSet};

const BATCH: usize = 16;
const PARALLEL: usize = 4;
const MAX_PENDING: usize = 256;
#[derive(Clone, PartialEq, Eq)]
struct Need {
    run: RunId,
    name: String,
    generation: i64,
}
static PENDING: OnceLock<Mutex<HashMap<PathBuf, VecDeque<Need>>>> = OnceLock::new();
static WORKERS: OnceLock<Mutex<HashMap<PathBuf, AbortHandle>>> = OnceLock::new();

pub fn request(root: &Path, run: RunId, name: &str, generation: i64) {
    if let Ok(mut queues) = PENDING.get_or_init(Default::default).lock() {
        let queue = queues.entry(root.to_owned()).or_default();
        let need = Need {
            run,
            name: name.to_owned(),
            generation,
        };
        if !queue.contains(&need) {
            if queue.len() == MAX_PENDING {
                queue.pop_front();
            }
            queue.push_back(need);
        }
    }
}
fn pending(root: &Path, limit: usize) -> Vec<Need> {
    PENDING
        .get_or_init(Default::default)
        .lock()
        .ok()
        .map(|mut queues| {
            let queue = queues.entry(root.to_owned()).or_default();
            let count = queue.len().min(limit);
            queue.drain(..count).collect()
        })
        .unwrap_or_default()
}
fn requeue(root: &Path, needs: &[Need]) {
    for need in needs {
        request(root, need.run, &need.name, need.generation);
    }
}

/// Replacing a database binding cancels its old worker. Closing SQLite stops a
/// worker after at most its two-second batch plus the one-second polling delay.
pub async fn start(pool: SqlitePool) -> Result<()> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let key = root.clone();
    let task = tokio::spawn(async move {
        let mut cursor = (String::new(), 0_i64, String::new());
        while !pool.is_closed() {
            let _ = tokio::time::timeout(REMOTE_DEADLINE, step(&pool, &root, &mut cursor)).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if let Ok(mut queues) = PENDING.get_or_init(Default::default).lock() {
            queues.remove(&root);
        }
    });
    if let Some(previous) = WORKERS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(key, task.abort_handle())
    {
        previous.abort();
    }
    Ok(())
}
async fn fetch(pool: SqlitePool, root: PathBuf, need: Need) -> Result<()> {
    let mut connection = pool.acquire().await?;
    if let Some(location) =
        super::candidates::location_tx(&mut connection, need.run, &need.name, need.generation)
            .await?
    {
        if body_cache::contains(&root, &location.reference) {
            return Ok(());
        }
    }
    drop(connection);
    let record = workflow_outputs::read_at(&pool, need.run, &need.name, need.generation)
        .await?
        .ok_or(StorageError::Missing)?;
    anyhow::ensure!(record.generation == need.generation, StorageError::Missing);
    Ok(())
}
struct RetryOnDrop {
    root: PathBuf,
    needs: Vec<Need>,
    armed: bool,
}
impl Drop for RetryOnDrop {
    fn drop(&mut self) {
        if self.armed {
            requeue(&self.root, &self.needs);
        }
    }
}
fn spawn_fetch(
    tasks: &mut JoinSet<(Need, Result<()>)>,
    pool: &SqlitePool,
    root: &Path,
    need: Need,
) {
    let pool = pool.clone();
    let root = root.to_owned();
    tasks.spawn(async move {
        let result = fetch(pool, root, need.clone()).await;
        (need, result)
    });
}
async fn run_batch(pool: &SqlitePool, root: &Path, needs: &[Need]) -> Result<()> {
    let mut retry = RetryOnDrop {
        root: root.to_owned(),
        needs: needs.to_vec(),
        armed: true,
    };
    let work = async {
        let mut next = needs.iter().cloned();
        let mut tasks = JoinSet::new();
        let mut first_error: Option<anyhow::Error> = None;
        for _ in 0..PARALLEL {
            if let Some(need) = next.next() {
                spawn_fetch(&mut tasks, pool, root, need);
            }
        }
        while let Some(completed) = tasks.join_next().await {
            match completed {
                Ok((need, Ok(()))) => retry.needs.retain(|pending| pending != &need),
                Ok((_, Err(error))) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Err(_) => {
                    if first_error.is_none() {
                        first_error = Some(StorageError::Unavailable.into());
                    }
                }
            }
            // Every completion releases a slot, including a failed fetch. A
            // poisoned body must not abort siblings or suppress later work.
            if let Some(need) = next.next() {
                spawn_fetch(&mut tasks, pool, root, need);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    };
    let result = match tokio::time::timeout(REMOTE_DEADLINE, work).await {
        Ok(result) => result,
        Err(_) => Err(StorageError::Unavailable.into()),
    };
    // Successes have already been removed. On failure, timeout or cancellation
    // only failed/unobserved requests remain eligible for another attempt.
    retry.armed = !retry.needs.is_empty();
    result
}

fn row_need(row: &sqlx::sqlite::SqliteRow) -> Result<(Need, BodyRef)> {
    Ok((
        Need {
            run: row.try_get::<String, _>("run_id")?.parse()?,
            name: row.try_get("name")?,
            generation: row.try_get("generation")?,
        },
        BodyRef {
            access_scope_id: row.try_get("access_scope_id")?,
            sha256: row.try_get("sha256")?,
            size_bytes: row.try_get("size_bytes")?,
            mime_type: row.try_get("mime_type")?,
        },
    ))
}
async fn step(pool: &SqlitePool, root: &Path, cursor: &mut (String, i64, String)) -> Result<()> {
    // Reserve half the batch for scan progress even when the pending queue is
    // saturated with permanent failures. Unused scan slots return to the queue.
    let mut queued = pending(root, BATCH / 2);
    let mut retry = RetryOnDrop {
        root: root.to_owned(),
        needs: queued.clone(),
        armed: true,
    };
    let scan_budget = BATCH - queued.len();
    let mut scanned = Vec::new();
    let rows=sqlx::query("SELECT l.* FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE r.backend='postgresql_v1' AND (l.run_id>?1 OR (l.run_id=?1 AND l.generation>?2) OR (l.run_id=?1 AND l.generation=?2 AND l.name>?3)) ORDER BY l.run_id,l.generation,l.name LIMIT 16")
        .bind(&cursor.0).bind(cursor.1).bind(&cursor.2).fetch_all(pool).await?;
    if rows.is_empty() {
        *cursor = (String::new(), 0, String::new());
    }
    for row in rows {
        let (need, reference) = row_need(&row)?;
        *cursor = (need.run.to_string(), need.generation, need.name.clone());
        if !body_cache::contains(root, &reference) && !queued.contains(&need) {
            scanned.push(need);
        }
        if scanned.len() == scan_budget {
            break;
        }
    }
    let remaining = BATCH - queued.len() - scanned.len();
    for need in pending(root, remaining) {
        if !queued.contains(&need) && !scanned.contains(&need) {
            queued.push(need);
        }
    }
    // Put scan work into the first parallel group as well as later groups;
    // otherwise four slow queued fetches could consume the entire deadline.
    let mut needs = Vec::with_capacity(queued.len() + scanned.len());
    let mut queued = queued.into_iter();
    let mut scanned = scanned.into_iter();
    loop {
        let scan = scanned.next();
        let pending = queued.next();
        if scan.is_none() && pending.is_none() {
            break;
        }
        needs.extend(scan);
        needs.extend(pending);
    }
    retry.armed = false;
    run_batch(pool, root, &needs).await
}

/// Normal publication gives missing history an immediate bounded opportunity to
/// warm before settlement. Remaining misses are queued for the independent
/// worker; an internal validator still fails closed until its exact body exists.
pub async fn prefetch_run(pool: &SqlitePool, run: RunId) -> Result<()> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let rows=sqlx::query("SELECT l.* FROM review_storage_locations l JOIN review_storage_routes r ON r.run_id=l.run_id WHERE l.run_id=? AND r.backend='postgresql_v1' ORDER BY l.generation DESC,l.name LIMIT 1024")
        .bind(run.to_string()).fetch_all(pool).await?;
    let mut needs = Vec::new();
    for row in rows {
        let (need, reference) = row_need(&row)?;
        if !body_cache::contains(&root, &reference) {
            if needs.len() < BATCH {
                needs.push(need);
            } else {
                request(&root, need.run, &need.name, need.generation);
            }
        }
    }
    run_batch(pool, &root, &needs).await
}
