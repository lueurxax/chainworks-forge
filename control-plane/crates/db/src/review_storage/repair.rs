//! Durable, bounded legacy normalization. No body fetch or parsing occurs while
//! holding the shared writer. The prepared basis is checked again by apply.
use super::{StorageError, REMOTE_DEADLINE};
use crate::{
    repos::artifact_contracts,
    write_class::WriteLane,
    writer::{begin_registered_immediate_transaction, class_a_operation},
};
use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const BATCH: i64 = 4;
const DISCOVERY_BATCH: i64 = 16;
const RETRY_MS: i64 = 1_000;

#[derive(Debug, Default)]
pub struct StepReport {
    pub attempted: usize,
    pub repaired: u64,
    pub deferred: usize,
}

#[derive(sqlx::FromRow)]
struct Work {
    run_id: String,
    cursor_generation_id: String,
    revision: i64,
}

/// Enqueuing a pending run preserves its saved position. A fresh explicit
/// request reopens a completed scan so newly discovered legacy rows are seen.
pub async fn enqueue_run(pool: &PgPool, run: RunId) -> Result<()> {
    let op = class_a_operation(
        "review_storage.repair_enqueue",
        WriteLane::ProjectionInvalidation,
        run.to_string(),
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "review_storage.repair_enqueue").await?;
    enqueue_run_conn(&mut tx, run).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn enqueue_run_conn(conn: &mut PgConnection, run: RunId) -> Result<()> {
    sqlx::query("WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::bigint AS next_attempt_ms
), changed AS (
    UPDATE review_storage_deferred_repairs SET cursor_generation_id=CASE WHEN review_storage_deferred_repairs.state='complete' THEN '' ELSE review_storage_deferred_repairs.cursor_generation_id END, revision=review_storage_deferred_repairs.revision+1, state='pending', next_attempt_ms=least(review_storage_deferred_repairs.next_attempt_ms,excluded.next_attempt_ms)
    FROM proposed excluded WHERE (review_storage_deferred_repairs.run_id=excluded.run_id) RETURNING 1
), added AS (
    INSERT INTO review_storage_deferred_repairs (run_id,next_attempt_ms)
    SELECT excluded.run_id,excluded.next_attempt_ms FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM review_storage_deferred_repairs WHERE (review_storage_deferred_repairs.run_id=excluded.run_id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added")
        .bind(run.to_string()).bind(Utc::now().timestamp_millis()).execute(conn).await?;
    Ok(())
}

/// One run consumes at most one legacy generation per call. This compatibility
/// entry point also persists failures instead of losing repair at startup.
pub async fn step_run(pool: &PgPool, run: RunId) -> Result<StepReport> {
    let work = sqlx::query_as::<_, Work>("SELECT run_id,cursor_generation_id,revision FROM review_storage_deferred_repairs WHERE run_id=$1 AND state='pending'")
        .bind(run.to_string()).fetch_optional(pool).await?;
    let mut report = StepReport::default();
    if let Some(work) = work {
        process(pool, work, &mut report).await?;
    }
    Ok(report)
}

/// Four independently bounded attempts; failures move to the back of the due
/// queue so a poisoned run cannot prevent repair of another run.
pub async fn step(pool: &PgPool) -> Result<StepReport> {
    step_until_stopped(pool, &CancellationToken::new()).await
}

async fn step_until_stopped(pool: &PgPool, stop: &CancellationToken) -> Result<StepReport> {
    let work = sqlx::query_as::<_, Work>("SELECT run_id,cursor_generation_id,revision FROM review_storage_deferred_repairs WHERE state='pending' AND next_attempt_ms<=$1 ORDER BY next_attempt_ms,last_attempt_ms,run_id LIMIT $2")
        .bind(Utc::now().timestamp_millis()).bind(BATCH).fetch_all(pool).await?;
    let mut report = StepReport::default();
    for item in work {
        if stop.is_cancelled() {
            break;
        }
        process(pool, item, &mut report).await?;
    }
    Ok(report)
}

async fn process(pool: &PgPool, work: Work, report: &mut StepReport) -> Result<()> {
    report.attempted += 1;
    let run: RunId = work.run_id.parse()?;
    let prepared = tokio::time::timeout(
        REMOTE_DEADLINE,
        artifact_contracts::prepare_normalization_repair(pool, run, &work.cursor_generation_id),
    )
    .await;
    let prepared = match prepared {
        Ok(result) => result,
        Err(_) => Err(StorageError::Unavailable.into()),
    };
    let op = class_a_operation(
        "review_storage.repair_finish",
        WriteLane::ProjectionInvalidation,
        format!(
            "{}/{}/{}",
            work.run_id, work.revision, work.cursor_generation_id
        ),
    );
    let mut tx =
        begin_registered_immediate_transaction(pool, op, "review_storage.repair_finish").await?;
    let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_deferred_repairs WHERE run_id=$1 AND revision=$2 AND cursor_generation_id=$3 AND state='pending')")
        .bind(&work.run_id).bind(work.revision).bind(&work.cursor_generation_id).fetch_one(&mut **tx).await?;
    if !current {
        tx.rollback().await?;
        return Ok(());
    }
    let now = Utc::now().timestamp_millis();
    let (cursor, complete, diagnostic) = match prepared {
        Ok(Some(prepared)) => {
            let next_cursor = prepared.generation_id().to_owned();
            sqlx::query("SAVEPOINT normalization_repair_apply")
                .execute(&mut **tx)
                .await?;
            let applied =
                artifact_contracts::apply_normalization_repair_tx(&mut tx, &prepared).await;
            if applied.is_err() {
                sqlx::query("ROLLBACK TO normalization_repair_apply")
                    .execute(&mut **tx)
                    .await?;
            }
            sqlx::query("RELEASE normalization_repair_apply")
                .execute(&mut **tx)
                .await?;
            match applied {
                Ok(Some(repaired)) => {
                    report.repaired += repaired;
                    (next_cursor, false, None)
                }
                Ok(None) => (
                    work.cursor_generation_id.clone(),
                    false,
                    Some("review_storage_repair_basis_changed"),
                ),
                Err(_) => (
                    work.cursor_generation_id.clone(),
                    false,
                    Some("review_storage_repair_apply_failed"),
                ),
            }
        }
        Ok(None) => (work.cursor_generation_id.clone(), true, None),
        Err(error) => {
            let code = error
                .downcast_ref::<StorageError>()
                .map(StorageError::code)
                .unwrap_or("review_storage_repair_source_unavailable");
            (work.cursor_generation_id.clone(), false, Some(code))
        }
    };
    if diagnostic.is_some() {
        report.deferred += 1;
    }
    // Diagnosis stores a fixed vocabulary, never error text containing paths,
    // SQL, credentials, or source bodies. Cursor/revision update is atomic with
    // the normalized contract and its projection.
    sqlx::query("UPDATE review_storage_deferred_repairs SET cursor_generation_id=$1,revision=revision+1,state=$2,next_attempt_ms=$3,last_attempt_ms=$4,attempts=attempts+1,last_error=$5 WHERE run_id=$6 AND revision=$7")
        .bind(cursor).bind(if complete {"complete"} else {"pending"})
        .bind(if diagnostic.is_some() {now+RETRY_MS} else {now}).bind(now).bind(diagnostic)
        .bind(&work.run_id).bind(work.revision).execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(())
}

pub struct RepairWorker {
    cancellation: CancellationToken,
    task: JoinHandle<()>,
}
impl RepairWorker {
    pub async fn shutdown(self) {
        if let Err(error) = self.shutdown_checked().await {
            tracing::warn!(%error, "Review storage repair worker did not join");
        }
    }

    pub async fn shutdown_checked(mut self) -> Result<()> {
        self.cancellation.cancel();
        (&mut self.task).await?;
        Ok(())
    }
}
impl Drop for RepairWorker {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// Discovery is paged and detached from daemon readiness. Existing persistent
/// work is resumed unchanged; completed work is reopened once per startup.
pub async fn start(pool: PgPool) -> Result<RepairWorker> {
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let task = tokio::spawn(async move {
        let mut discovery_cursor = Some(String::new());
        loop {
            if pool.is_closed() || stop.is_cancelled() {
                break;
            }
            let work = async {
                if let Some(cursor) = &discovery_cursor {
                    let runs = sqlx::query_scalar::<_, String>("SELECT DISTINCT run_id FROM artifact_contract_generations WHERE valid=0 AND run_id>$1 ORDER BY run_id LIMIT $2")
                        .bind(cursor).bind(DISCOVERY_BATCH).fetch_all(&pool).await?;
                    for run in &runs {
                        if stop.is_cancelled() {
                            return Ok(());
                        }
                        enqueue_run(&pool, run.parse()?).await?;
                    }
                    discovery_cursor = if runs.len() < DISCOVERY_BATCH as usize {
                        None
                    } else {
                        runs.last().cloned()
                    };
                }
                if !stop.is_cancelled() {
                    step_until_stopped(&pool, &stop).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            // Dropping work from select! could abandon a registered write
            // after admission. Drain that one item, observing cancellation
            // between items. The daemon still owns the hard drain deadline.
            if let Err(error) = work.await {
                tracing::warn!(reason=error.downcast_ref::<StorageError>().map(StorageError::code).unwrap_or("review_storage_repair_failed"), "Deferred contract repair will retry");
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    });
    Ok(RepairWorker { cancellation, task })
}

#[cfg(test)]
#[path = "repair_tests.rs"]
mod repair_tests;
