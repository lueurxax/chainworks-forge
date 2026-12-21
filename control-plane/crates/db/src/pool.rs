use anyhow::Result;
use sqlx::{Postgres, PgPool, Transaction};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, info};

const WRITE_LOCK_METRIC_LIMIT: usize = 1024;
const BUSY_RETRY_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub struct WriteLockMetricsSnapshot {
    pub wait_p50_ms: Option<u64>,
    pub wait_p95_ms: Option<u64>,
    pub busy_retry_rate_per_minute: f64,
    pub busy_retry_exhausted_total: u64,
}

#[derive(Debug)]
struct WriteLockMetricSample {
    wait_ms: u64,
    busy_retries: usize,
    observed_at: Instant,
}

#[derive(Debug, Default)]
struct WriteLockMetrics {
    samples: VecDeque<WriteLockMetricSample>,
    busy_retry_exhausted_total: u64,
}

static WRITE_LOCK_METRICS: OnceLock<Mutex<WriteLockMetrics>> = OnceLock::new();

fn write_lock_metrics() -> &'static Mutex<WriteLockMetrics> {
    WRITE_LOCK_METRICS.get_or_init(|| Mutex::new(WriteLockMetrics::default()))
}

fn record_write_lock_metrics(wait_ms: u64, busy_retries: usize, exhausted: bool) {
    let mut metrics = write_lock_metrics().lock().unwrap();
    if metrics.samples.len() >= WRITE_LOCK_METRIC_LIMIT {
        metrics.samples.pop_front();
    }
    metrics.samples.push_back(WriteLockMetricSample {
        wait_ms,
        busy_retries,
        observed_at: Instant::now(),
    });
    if exhausted {
        metrics.busy_retry_exhausted_total += 1;
    }
}

pub fn write_lock_metrics_snapshot() -> WriteLockMetricsSnapshot {
    let metrics = write_lock_metrics().lock().unwrap();
    let waits = metrics
        .samples
        .iter()
        .map(|sample| sample.wait_ms)
        .collect::<Vec<_>>();
    let now = Instant::now();
    let retries_in_window = metrics
        .samples
        .iter()
        .filter(|sample| now.duration_since(sample.observed_at) <= BUSY_RETRY_WINDOW)
        .map(|sample| sample.busy_retries as u64)
        .sum::<u64>();
    WriteLockMetricsSnapshot {
        wait_p50_ms: percentile(waits.clone(), 50),
        wait_p95_ms: percentile(waits, 95),
        busy_retry_rate_per_minute: retries_in_window as f64,
        busy_retry_exhausted_total: metrics.busy_retry_exhausted_total,
    }
}

fn percentile(mut values: Vec<u64>, percentile: usize) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) * percentile).div_ceil(100);
    values.get(idx).copied()
}

/// Keep the same per-operation accounting as the command queue. The
/// hardware wait now covers PostgreSQL checkout and the admission locks.
pub(crate) struct WriteAdmission<'a> {
    operation: &'a str,
    started: Instant,
    retries: usize,
    attempts: usize,
}

impl<'a> WriteAdmission<'a> {
    pub(crate) fn new(operation: &'a str) -> Self {
        Self { operation, started: Instant::now(), retries: 0, attempts: 0 }
    }

    pub(crate) fn acquired(self) {
        let wait_ms = self.started.elapsed().as_millis() as u64;
        if self.retries > 0 || wait_ms >= 10 {
            info!(
                db_operation = self.operation,
                write_lock_wait_ms = wait_ms,
                busy_retries = self.retries,
                physical_attempts = self.attempts,
                "PostgreSQL write lock acquired"
            );
        } else {
            debug!(
                db_operation = self.operation,
                write_lock_wait_ms = wait_ms,
                busy_retries = self.retries,
                physical_attempts = self.attempts,
                "PostgreSQL write lock acquired"
            );
        }
    }
}

pub async fn begin_immediate_with_retry(
    pool: &PgPool,
    operation: &str,
) -> Result<Transaction<'static, Postgres>> {
    let admission = WriteAdmission::new(operation);
    let tx = pool.begin().await?;
    admit_checked_out(pool, admission, tx).await
}

/// No statement may precede the authority barrier on this transaction.
/// Reserving a command connection must not fence independent publishers.
pub(crate) async fn admit_checked_out(
    pool: &PgPool,
    mut admission: WriteAdmission<'_>,
    mut tx: Transaction<'static, Postgres>,
) -> Result<Transaction<'static, Postgres>> {
    let operation = admission.operation;
    admission.attempts += 1;
    let store = crate::session_store::get(pool)
        .ok_or_else(|| anyhow::anyhow!("execution_owner_required"))?;
    crate::session_store::authority::native::require_confirmed(&store)?;
    // The archive uses the exclusive form of key zero. Order all controls
    // before native dispatch and take the frontier lock on the same connection
    // as every subsequent authorization check, command and receipt.
    store.lock_pg(&mut tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1,1)),
        pg_advisory_xact_lock(hashtextextended($1,3)),
        set_config('lock_timeout','3s',true),set_config('statement_timeout','5s',true)")
        .bind(&store.id).execute(&mut *tx).await?;
    sqlx::query("SELECT 1 FROM public.execution_frontiers f
        WHERE store_id=$1 AND applied_seq=$2 AND token=$3 AND NOT EXISTS (
          SELECT 1 FROM public.publication_guards q
          WHERE q.store_id=f.store_id AND q.relation='review_source_quarantine')
        FOR UPDATE OF f")
        .bind(&store.id).bind(store.execution_confirmed()).bind(store.execution_token())
        .fetch_one(&mut *tx).await?;
    let wait_ms = admission.started.elapsed().as_millis() as u64;
    record_write_lock_metrics(wait_ms, 0, false);
    debug!(db_operation=operation, physical_wait_ms=wait_ms, busy_retries=0,
        "PostgreSQL command lock acquired");
    admission.acquired();
    Ok(tx)
}

pub fn log_write_transaction(operation: &str, transaction_started: Instant) {
    let elapsed_ms = transaction_started.elapsed().as_millis() as u64;
    if operation.ends_with(".empty") && elapsed_ms < 10 {
        debug!(
            db_operation = operation,
            write_transaction_ms = elapsed_ms,
            "PostgreSQL write transaction committed"
        );
    } else {
        info!(
            db_operation = operation,
            write_transaction_ms = elapsed_ms,
            "PostgreSQL write transaction committed"
        );
    }
}
