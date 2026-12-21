//! Bounded, read-only validation prefetch. A cold transaction reports a retryable
//! miss; this worker fetches exact accepted bytes without holding DbWriter.
use super::{
    bodies::{self},
    body_cache, StorageError, REMOTE_DEADLINE,
};
use crate::repos::workflow_outputs;
use anyhow::Result;
use domain::ids::RunId;
use sqlx::{Row, PgPool};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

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
struct Worker {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Worker {
    async fn shutdown(self) -> Result<()> {
        let _ = self.stop.send(());
        self.task.await?;
        Ok(())
    }
}

static WORKERS: OnceLock<Mutex<HashMap<PathBuf, Worker>>> = OnceLock::new();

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

/// Replacing a database binding drains its old worker. Closing SQLite stops a
/// worker after at most its two-second batch plus the one-second polling delay.
pub async fn start(pool: PgPool) -> Result<()> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let key = root.clone();
    let (stop, mut stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut cursor = (String::new(), String::new(), 0_i64);
        while !pool.is_closed() {
            let _ = tokio::time::timeout(REMOTE_DEADLINE, step(&pool, &root, &mut cursor)).await;
            tokio::select! {
                _ = &mut stopped => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
        if let Ok(mut queues) = PENDING.get_or_init(Default::default).lock() {
            queues.remove(&root);
        }
    });
    let previous = WORKERS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StorageError::Unavailable)?
        .insert(key, Worker { stop, task });
    if let Some(previous) = previous {
        previous.shutdown().await?;
    }
    Ok(())
}
/// The daemon joins the initializer before removing the final installed binding.
pub async fn shutdown(pool: &PgPool) -> Result<()> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let worker = WORKERS.get_or_init(Default::default).lock()
        .map_err(|_| StorageError::Unavailable)?.remove(&root);
    if let Some(worker) = worker {
        worker.shutdown().await?;
    }
    Ok(())
}

async fn cached(pool: &PgPool, need: &Need) -> Result<bool> {
    let mut conn = pool.acquire().await?;
    let Some(record) =
        workflow_outputs::read_at_metadata_conn(&mut conn, need.run, &need.name, need.generation)
            .await?
    else {
        return Ok(false);
    };
    anyhow::ensure!(record.generation == need.generation, StorageError::Missing);
    let route = super::routes::route_conn(&mut conn, need.run).await?;
    if route.backend == super::POSTGRES_BACKEND && super::is_review_output(&need.name) {
        let reference =
            super::candidates::location_tx(&mut conn, need.run, &need.name, need.generation)
                .await?
                .ok_or(StorageError::Missing)?
                .reference;
        let root = bodies::root_for_conn(&mut conn).await?;
        return Ok(body_cache::contains(&root, &reference));
    }
    let (size, inline): (i64, bool) = sqlx::query_as(
        "SELECT size_bytes,inline_body IS NOT NULL FROM workflow_output_objects WHERE sha256=$1",
    )
    .bind(&record.sha256)
    .fetch_one(&mut *conn)
    .await?;
    if inline {
        return Ok(true);
    }
    let root = crate::session_store::connection::objects(pool)?;
    Ok(body_cache::contains(
        &root,
        &body_cache::local_reference(&record.sha256, size),
    ))
}
async fn fetch(pool: PgPool, _root: PathBuf, need: Need) -> Result<()> {
    if cached(&pool, &need).await? {
        return Ok(());
    }
    let record = workflow_outputs::read_at(&pool, need.run, &need.name, need.generation)
        .await?
        .ok_or(StorageError::Missing)?;
    anyhow::ensure!(record.generation == need.generation, StorageError::Missing);
    anyhow::ensure!(cached(&pool, &need).await?, StorageError::Unavailable);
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
    pool: &PgPool,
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
async fn run_batch(pool: &PgPool, root: &Path, needs: &[Need]) -> Result<()> {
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

fn row_need(row: &sqlx::postgres::PgRow) -> Result<Need> {
    Ok(Need {
        run: row.try_get::<String, _>("run_id")?.parse()?,
        name: row.try_get("name")?,
        generation: row.try_get("generation")?,
    })
}
async fn step(pool: &PgPool, root: &Path, cursor: &mut (String, String, i64)) -> Result<()> {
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
    // Use the canonical version PK order; local, non-review and remote bodies
    // all get scan progress, including after a cold SQLite-only restart.
    let rows=sqlx::query("SELECT v.run_id,v.name,v.generation FROM workflow_output_versions v JOIN workflow_output_objects o USING(sha256) WHERE o.inline_body IS NULL AND (v.run_id>$1 OR (v.run_id=$1 AND v.name>$2) OR (v.run_id=$1 AND v.name=$2 AND v.generation>$3)) ORDER BY v.run_id,v.name,v.generation LIMIT 16")
        .bind(&cursor.0).bind(&cursor.1).bind(cursor.2).fetch_all(pool).await?;
    if rows.is_empty() {
        *cursor = (String::new(), String::new(), 0);
    }
    for row in rows {
        let need = row_need(&row)?;
        *cursor = (need.run.to_string(), need.name.clone(), need.generation);
        if !cached(pool, &need).await.unwrap_or(false) && !queued.contains(&need) {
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
pub async fn prefetch_run(pool: &PgPool, run: RunId) -> Result<()> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let rows=sqlx::query("SELECT run_id,name,generation FROM workflow_output_versions WHERE run_id=$1 ORDER BY generation DESC,name LIMIT 1024")
        .bind(run.to_string()).fetch_all(pool).await?;
    let mut needs = Vec::new();
    for row in rows {
        let need = row_need(&row)?;
        if !cached(pool, &need).await.unwrap_or(false) {
            if needs.len() < BATCH {
                needs.push(need);
            } else {
                request(&root, need.run, &need.name, need.generation);
            }
        }
    }
    run_batch(pool, &root, &needs).await
}
