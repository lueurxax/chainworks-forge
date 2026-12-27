//! Direct concurrent PostgreSQL write gateway for the Rust control plane.
//!
//! Replaces the SQLite-era 6-lane MPSC actor, Class B coalescing buffer, and
//! starvation watchdog with concurrent spawned PostgreSQL executions while
//! preserving owner lifetime tracking, shutdown admission checks, deadline
//! accounting, queue diagnostics, and `DbWriterHeartbeat` observability.

use std::collections::VecDeque;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use sha2::Digest;
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

pub mod owner;

tokio::task_local! {
    /// P087: Propagate hot-read cancellation tokens through the task hierarchy.
    pub static CANCELLATION_TOKEN: CancellationToken;
}

use crate::write_class::{ReplayPolicy, WriteClass, WriteLane, WriteOperation, WriteResult};

pub const DB_WRITER_LANES: [WriteLane; 6] = [
    WriteLane::CriticalBarrier,
    WriteLane::OperatorCommand,
    WriteLane::ProjectionInvalidation,
    WriteLane::CoalescedProjection,
    WriteLane::EvidenceMetadata,
    WriteLane::TelemetryRollup,
];
const TX_DURATION_SAMPLE_LIMIT: usize = 1024;
const SHUTDOWN_DRAIN_BUDGET_MS: u64 = 5_000;

/// WAL checkpoint thresholds referenced by `storage_health`.
pub const WARN_WAL_SIZE_BYTES: u64 = 134_217_728; // 128 MiB
pub const CRITICAL_WAL_SIZE_BYTES: u64 = 536_870_912; // 512 MiB

/// Class A operations admitted after `shutdown()` begins.
pub const SHUTDOWN_ADMITTED_OPERATIONS: &[&str] = &[
    "run_complete",
    "run_failed",
    "run_cancelled",
    "stage_complete",
    "stage_failed",
    "canonical_stage_transition",
    "agent_complete",
    "agent_failed",
    "approval_decision",
    "operator_command_complete",
    "projection_invalidation_terminal",
    "xcode_effect.complete",
    "xcode_effect.cancel",
];

/// Class D telemetry rollup limits referenced by `storage_health` and `daemon`.
pub const TELEMETRY_MEMORY_CAP_BYTES: usize = 1_048_576; // 1 MiB
pub const TELEMETRY_MAX_SAMPLES: usize = 10_000;
pub const TELEMETRY_FLUSH_CADENCE_MS: u64 = 5_000;
pub const TELEMETRY_SNAPSHOT_TTL_HOURS: u64 = 24;
pub const TELEMETRY_SNAPSHOT_RETAIN_LATEST: i64 = 288;

/// Return a 16-character hex fingerprint of the idempotency key for log correlation.
pub(crate) fn hash_idempotency_key(key: &str) -> String {
    let hash = sha2::Sha256::digest(key.as_bytes());
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

pub type WriteWork = Box<
    dyn FnOnce(
            PgPool,
            CancellationToken,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<u32>> + Send + 'static>>
        + Send,
>;

pub type TransactionWork<T> = Box<
    dyn for<'tx> FnOnce(
            &'tx mut Transaction<'_, Postgres>,
        )
            -> Pin<Box<dyn Future<Output = anyhow::Result<(T, u32)>> + Send + 'tx>>
        + Send
        + 'static,
>;

pub fn make_work<W, Fut>(f: W) -> WriteWork
where
    W: FnOnce(PgPool) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<u32>> + Send + 'static,
{
    Box::new(|pool, _| Box::pin(f(pool)))
}

pub fn make_cancellable_work<W, Fut>(f: W) -> WriteWork
where
    W: FnOnce(PgPool, CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<u32>> + Send + 'static,
{
    Box::new(|pool, cancel| Box::pin(f(pool, cancel)))
}

#[derive(Debug, thiserror::Error)]
pub enum QueuedTransactionDeadline {
    #[error("DbWriter queued transaction {context} timed out during admission")]
    Admission { context: &'static str },
    #[error("DbWriter queued transaction {context} timed out before begin")]
    BeforeBegin { context: &'static str },
}

/// The lane gave this unit transaction no result within its deadline.
/// Only a caller whose write can be replayed may act on it.
#[derive(Debug, thiserror::Error)]
#[error("DbWriter transaction {context} did not commit: write_timeout")]
pub struct UnitTransactionTimeout {
    context: &'static str,
}

pub fn class_a_operation(
    operation_name: &'static str,
    lane: WriteLane,
    idempotency_key: impl Into<String>,
) -> WriteOperation {
    WriteOperation {
        class: WriteClass::A,
        lane,
        operation_name,
        expected_rows: 1,
        batchable: false,
        barrier: true,
        deadline: WriteClass::A.default_deadline(),
        deadline_reason: None,
        idempotency_key: idempotency_key.into(),
        replay_policy: ReplayPolicy::CallerGuarded,
        observed_at: None,
    }
}

tokio::task_local! {
    /// Only the background invalidation consumer can leave a rebuild pending
    /// at admission. An explicit rebuild must still report its real outcome.
    pub(crate) static PROJECTION_DRAIN: ();
}

#[derive(Debug, thiserror::Error)]
#[error("projection_snapshot_busy")]
pub(crate) struct ProjectionSnapshotBusy;

pub fn repository_transaction_operation(operation_name: &'static str) -> WriteOperation {
    if operation_name.starts_with("projections.") {
        return WriteOperation {
            class: WriteClass::B,
            lane: WriteLane::CoalescedProjection,
            operation_name,
            expected_rows: 1,
            batchable: true,
            barrier: false,
            deadline: WriteClass::B.default_deadline(),
            deadline_reason: None,
            idempotency_key: operation_name.to_string(),
            replay_policy: ReplayPolicy::LastWriterWins,
            observed_at: None,
        };
    }
    if matches!(
        operation_name,
        "projection.invalidation.upsert"
            | "projection.invalidation.delete"
            | "projection.invalidation.generic"
            | "projection.invalidation.mark_consumed"
            | "projection.invalidation.freeze_cursor"
            | "projection.invalidation.reap"
            | "maintenance.reaper"
            | "maintenance.reaper.record"
            | "storage_health.insert_write_pressure_snapshot"
            | "scheduler.record_db_writer_wait_observation"
    ) {
        return WriteOperation {
            class: WriteClass::D,
            lane: WriteLane::TelemetryRollup,
            operation_name,
            expected_rows: 1,
            batchable: true,
            barrier: false,
            deadline: WriteClass::D.default_deadline(),
            deadline_reason: None,
            idempotency_key: operation_name.to_string(),
            replay_policy: ReplayPolicy::TelemetryMerge,
            observed_at: None,
        };
    }
    let lane = if matches!(
        operation_name,
        "maintenance.repair_slot"
            | "maintenance.acquire_slot"
            | "maintenance.release_slot"
            | "maintenance.repair_slot_poisoned"
    ) {
        WriteLane::OperatorCommand
    } else {
        WriteLane::CriticalBarrier
    };
    class_a_operation(operation_name, lane, operation_name)
}

/// Scope the writer to this admission. A recovered namespace may retain
/// its UUID on another server and must never inherit the old command pool.
pub async fn register_shared_writer(pool: &PgPool, writer: Arc<DbWriter>) -> anyhow::Result<()> {
    let store = crate::session_store::get(pool)
        .ok_or_else(|| anyhow::anyhow!("execution_owner_required"))?;
    anyhow::ensure!(
        !pool.is_closed()
            && !writer.pool.is_closed()
            && crate::session_store::get(&writer.pool).is_some_and(|s| Arc::ptr_eq(&s, &store)),
        "writer_owner_mismatch"
    );
    let mut slot = store.writer.lock().expect("writer slot poisoned");
    if let Some(prior) = slot.upgrade() {
        if Arc::ptr_eq(&prior, &writer) {
            return Ok(());
        }
        anyhow::ensure!(prior.pool.is_closed(), "writer_already_registered");
    }
    *slot = Arc::downgrade(&writer);
    tokio::spawn(async move {
        writer.pool.close_event().await;
        drop(writer);
    });
    Ok(())
}

pub async fn shared_writer_for(pool: &PgPool) -> Option<Arc<DbWriter>> {
    if pool.is_closed() {
        return None;
    }
    let store = crate::session_store::get(pool)?;
    let writer = store.writer.lock().expect("writer slot poisoned").upgrade()?;
    (!writer.pool.is_closed()).then_some(writer)
}

async fn registered(pool: &PgPool, context: &'static str) -> anyhow::Result<Arc<DbWriter>> {
    shared_writer_for(pool)
        .await
        .ok_or_else(|| anyhow::anyhow!("P075 shared DbWriter is not registered for {context}"))
}

pub(crate) async fn require_dispatch(pool: &PgPool) -> anyhow::Result<()> {
    let writer = registered(pool, "work_items.claim_next").await?;
    anyhow::ensure!(
        !writer.shutdown_in_progress.load(Ordering::Acquire),
        "shutdown_admission_denied"
    );
    Ok(())
}

pub async fn begin_registered_immediate_transaction<'pool>(
    pool: &'pool PgPool,
    op: WriteOperation,
    context: &'static str,
) -> anyhow::Result<QueuedTransaction> {
    begin_registered_immediate_transaction_cancellable(pool, op, context, owner::cancellation())
        .await
}

pub async fn begin_registered_immediate_transaction_cancellable<'pool>(
    pool: &'pool PgPool,
    op: WriteOperation,
    context: &'static str,
    cancel: CancellationToken,
) -> anyhow::Result<QueuedTransaction> {
    if let Err(rejected) = op.validate() {
        anyhow::bail!(
            "DbWriter rejected {context} before transaction start: {}",
            rejected.as_str()
        );
    }
    registered(pool, context)
        .await?
        .begin_immediate_transaction_cancellable(op, context, cancel)
        .await
}

pub async fn begin_repository_transaction<'pool>(
    pool: &'pool PgPool,
    operation_name: &'static str,
) -> anyhow::Result<QueuedTransaction> {
    begin_registered_immediate_transaction(
        pool,
        repository_transaction_operation(operation_name),
        operation_name,
    )
    .await
}

pub async fn begin_repository_transaction_cancellable<'pool>(
    pool: &'pool PgPool,
    operation_name: &'static str,
    cancel: CancellationToken,
) -> anyhow::Result<QueuedTransaction> {
    begin_registered_immediate_transaction_cancellable(
        pool,
        repository_transaction_operation(operation_name),
        operation_name,
        cancel,
    )
    .await
}

pub async fn execute_repository_unit_operation(
    pool: &PgPool,
    op: WriteOperation,
    context: &'static str,
    work: WriteWork,
) -> anyhow::Result<()> {
    if let Err(rejected) = op.validate() {
        anyhow::bail!(
            "DbWriter rejected {context} before submit: {}",
            rejected.as_str()
        );
    }
    let result = registered(pool, context).await?.submit_work(op, work).await;
    match result {
        WriteResult::Committed | WriteResult::Coalesced | WriteResult::DroppedTelemetry => Ok(()),
        WriteResult::WriteRejected { reason, .. } => {
            anyhow::bail!("DbWriter rejected {context}: {reason}")
        }
        other => anyhow::bail!("DbWriter {context} did not commit: {}", other.as_str()),
    }
}

pub async fn execute_repository_unit_write(
    pool: &PgPool,
    operation_name: &'static str,
    work: WriteWork,
) -> anyhow::Result<()> {
    execute_repository_unit_operation(
        pool,
        repository_transaction_operation(operation_name),
        operation_name,
        work,
    )
    .await
}

pub async fn execute_repository_transaction_operation(
    pool: &PgPool,
    op: WriteOperation,
    context: &'static str,
    work: TransactionWork<()>,
) -> anyhow::Result<()> {
    if let Err(rejected) = op.validate() {
        anyhow::bail!(
            "DbWriter rejected {context} before transaction submit: {}",
            rejected.as_str()
        );
    }
    registered(pool, context)
        .await?
        .submit_unit_transaction(op, context, work)
        .await
}

#[macro_export]
macro_rules! execute_repository_write {
    ($pool:expr, $operation_name:expr, $query:expr) => {{
        let mut __p075_tx =
            $crate::writer::begin_repository_transaction($pool, $operation_name).await?;
        let __p075_result = $query.execute(&mut **__p075_tx).await;
        match __p075_result {
            Ok(value) => {
                __p075_tx.commit().await?;
                Ok::<_, anyhow::Error>(value)
            }
            Err(error) => Err(anyhow::Error::new(error)),
        }
    }};
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static PAUSE_SCOPED_SUBMIT_ACK: std::sync::Arc<tokio::sync::Notify>;
    pub(crate) static PAUSE_PREPARE_ACK: std::sync::Arc<tokio::sync::Notify>;
}

/// Synchronous notification owned by the worker once it receives Commit.
pub(crate) type CommitNotice = Box<dyn FnOnce() + Send + 'static>;

enum QueuedTransactionFinish {
    Commit(
        Transaction<'static, Postgres>,
        Option<CommitNotice>,
        Vec<crate::session_store::AdvanceAction>,
        Option<String>,
    ),
    Rollback(Transaction<'static, Postgres>),
}

pub struct QueuedTransaction {
    scheduler_store: Option<Arc<crate::session_store::Store>>,
    scheduler_report: Option<String>,
    advance_actions: Option<Vec<crate::session_store::AdvanceAction>>,
    tx: Option<Transaction<'static, Postgres>>,
    finish_tx: Option<oneshot::Sender<QueuedTransactionFinish>>,
    result_rx: Option<oneshot::Receiver<WriteResult>>,
    context: &'static str,
    _cancel_guard: tokio_util::sync::DropGuard,
}

impl QueuedTransaction {
    pub(crate) fn scheduler_store(&self) -> Option<Arc<crate::session_store::Store>> {
        self.scheduler_store.clone()
    }

    pub(crate) fn stage_scheduler(&mut self, report: String) -> anyhow::Result<()> {
        anyhow::ensure!(self.scheduler_store.is_some(), "scheduler_store_required");
        anyhow::ensure!(
            self.scheduler_report.is_none(),
            "scheduler_report_already_staged"
        );
        self.scheduler_report = Some(report);
        Ok(())
    }

    pub fn stage_advance_action(&mut self, action: crate::session_store::AdvanceAction) -> bool {
        if let Some(batch) = &mut self.advance_actions {
            batch.push(action);
            return true;
        }
        false
    }

    pub async fn commit(self) -> anyhow::Result<()> {
        self.commit_with_notice(None).await
    }

    fn take_parts(
        &mut self,
    ) -> anyhow::Result<(
        Transaction<'static, Postgres>,
        oneshot::Sender<QueuedTransactionFinish>,
    )> {
        let tx = self
            .tx
            .take()
            .ok_or_else(|| anyhow::anyhow!("queued transaction already finished"))?;
        let finish_tx = self
            .finish_tx
            .take()
            .ok_or_else(|| anyhow::anyhow!("queued transaction finish channel missing"))?;
        Ok((tx, finish_tx))
    }

    pub(crate) async fn commit_with_notice(
        mut self,
        notice: Option<CommitNotice>,
    ) -> anyhow::Result<()> {
        let (tx, finish_tx) = self.take_parts()?;
        finish_tx
            .send(QueuedTransactionFinish::Commit(
                tx,
                notice,
                self.advance_actions.take().unwrap_or_default(),
                self.scheduler_report.take(),
            ))
            .map_err(|_| anyhow::anyhow!("queued transaction worker dropped before commit"))?;
        #[cfg(test)]
        if self.context == "execution_source_scopes.prepare" {
            if let Ok(reached) = PAUSE_PREPARE_ACK.try_with(Arc::clone) {
                reached.notify_one();
                std::future::pending::<()>().await;
            }
        }
        #[cfg(test)]
        if self.context == "workflow_outputs.submit" {
            if let Ok(reached) = PAUSE_SCOPED_SUBMIT_ACK.try_with(Arc::clone) {
                reached.notify_one();
                std::future::pending::<()>().await;
            }
        }
        self.await_result().await
    }

    pub(crate) async fn commit_and_log(self, started: Instant) -> anyhow::Result<()> {
        let operation = self.context;
        self.commit().await?;
        crate::pool::log_write_transaction(operation, started);
        Ok(())
    }

    pub async fn rollback(mut self) -> anyhow::Result<()> {
        let (tx, finish_tx) = self.take_parts()?;
        finish_tx
            .send(QueuedTransactionFinish::Rollback(tx))
            .map_err(|_| anyhow::anyhow!("queued transaction worker dropped before rollback"))?;
        self.await_result().await
    }

    async fn await_result(mut self) -> anyhow::Result<()> {
        let result_rx = self
            .result_rx
            .take()
            .ok_or_else(|| anyhow::anyhow!("queued transaction result channel missing"))?;
        match result_rx.await {
            Ok(WriteResult::Committed) => Ok(()),
            Ok(WriteResult::WriteRejected { reason, .. }) => {
                anyhow::bail!("DbWriter rejected {}: {reason}", self.context)
            }
            Ok(other) => anyhow::bail!(
                "DbWriter queued transaction {} did not commit: {}",
                self.context,
                other.as_str()
            ),
            Err(_) => anyhow::bail!("DbWriter queued transaction worker dropped result"),
        }
    }
}

impl Deref for QueuedTransaction {
    type Target = Transaction<'static, Postgres>;

    fn deref(&self) -> &Self::Target {
        self.tx
            .as_ref()
            .expect("queued transaction used after finish")
    }
}

impl DerefMut for QueuedTransaction {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.tx
            .as_mut()
            .expect("queued transaction used after finish")
    }
}

// ---------------------------------------------------------------------------
// Shared heartbeat / health state
// ---------------------------------------------------------------------------

pub struct DbWriterHeartbeat {
    diagnostic_actor_seq: u64,
    diagnostic_store_hash: Option<String>,
    pub alive: AtomicBool,
    last_beat_ns: AtomicU64,
    last_beat_wall_ms: AtomicI64,
    last_drain_ns: [AtomicU64; 6],
    last_drain_wall_ms: [AtomicI64; 6],
    pub starvation_total: AtomicU64,
    pub lane_oldest_enqueued_ns: [AtomicU64; 6],
    pub lane_pending_count: [AtomicI64; 6],
    pub coalesced_rejected_total: AtomicU64,
    pub coalesced_merged_total: AtomicU64,
    pub telemetry_dropped_total: AtomicU64,
    transaction_duration_ms: Mutex<VecDeque<u64>>,
    origin: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbWriterLaneSnapshot {
    pub lane: WriteLane,
    pub capacity: usize,
    pub queued_depth: i64,
    pub oldest_queued_age_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbWriterHealthSnapshot {
    pub alive: bool,
    pub last_heartbeat_at: Option<String>,
    pub last_heartbeat_age_ms: Option<u64>,
    pub last_drain_at: Option<String>,
    pub last_drain_age_ms: Option<u64>,
    pub transaction_duration_p50_ms: Option<u64>,
    pub transaction_duration_p95_ms: Option<u64>,
    pub transaction_duration_sample_count: usize,
    pub total_queued: i64,
    pub lanes: Vec<DbWriterLaneSnapshot>,
    pub coalesced_rejected_total: u64,
    pub coalesced_merged_total: u64,
    pub telemetry_dropped_total: u64,
    pub starvation_total: u64,
}

impl DbWriterHeartbeat {
    fn for_diagnostic_actor(store_hash: Option<String>) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        const ZERO_U64: AtomicU64 = AtomicU64::new(0);
        const ZERO_I64: AtomicI64 = AtomicI64::new(0);
        Self {
            diagnostic_actor_seq: SEQUENCE.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
            diagnostic_store_hash: store_hash,
            alive: AtomicBool::new(false),
            last_beat_ns: AtomicU64::new(0),
            last_beat_wall_ms: AtomicI64::new(0),
            last_drain_ns: [ZERO_U64; 6],
            last_drain_wall_ms: [ZERO_I64; 6],
            starvation_total: AtomicU64::new(0),
            lane_oldest_enqueued_ns: [ZERO_U64; 6],
            lane_pending_count: [ZERO_I64; 6],
            coalesced_rejected_total: AtomicU64::new(0),
            coalesced_merged_total: AtomicU64::new(0),
            telemetry_dropped_total: AtomicU64::new(0),
            transaction_duration_ms: Mutex::new(VecDeque::new()),
            origin: Instant::now(),
        }
    }

    fn now_ns(&self) -> u64 {
        self.origin.elapsed().as_nanos() as u64
    }

    fn beat(&self) {
        self.alive.store(true, Ordering::Relaxed);
        self.last_beat_ns.store(self.now_ns(), Ordering::Relaxed);
        self.last_beat_wall_ms
            .store(Utc::now().timestamp_millis(), Ordering::Relaxed);
    }

    fn record_drain(&self, lane: WriteLane) {
        let idx = lane.drain_order_index();
        self.last_drain_ns[idx].store(self.now_ns(), Ordering::Relaxed);
        self.last_drain_wall_ms[idx].store(Utc::now().timestamp_millis(), Ordering::Relaxed);
    }

    fn record_transaction_duration(&self, duration_ms: u64) {
        let mut samples = self.transaction_duration_ms.lock().unwrap();
        if samples.len() >= TX_DURATION_SAMPLE_LIMIT {
            samples.pop_front();
        }
        samples.push_back(duration_ms);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> DbWriterHealthSnapshot {
        let now = self.now_ns();
        let last_heartbeat_at = unix_ms_to_rfc3339(self.last_beat_wall_ms.load(Ordering::Relaxed));
        let last_heartbeat_age_ms = age_ms(now, self.last_beat_ns.load(Ordering::Relaxed));
        let last_drain_wall_ms = DB_WRITER_LANES
            .iter()
            .filter_map(|lane| {
                let value =
                    self.last_drain_wall_ms[lane.drain_order_index()].load(Ordering::Relaxed);
                (value > 0).then_some(value)
            })
            .max()
            .unwrap_or(0);
        let last_drain_age_ms = DB_WRITER_LANES
            .iter()
            .filter_map(|lane| {
                age_ms(
                    now,
                    self.last_drain_ns[lane.drain_order_index()].load(Ordering::Relaxed),
                )
            })
            .min();
        let lanes = DB_WRITER_LANES
            .iter()
            .copied()
            .map(|lane| {
                let idx = lane.drain_order_index();
                DbWriterLaneSnapshot {
                    lane,
                    capacity: lane.capacity(),
                    queued_depth: self.lane_pending_count[idx].load(Ordering::Relaxed).max(0),
                    oldest_queued_age_ms: age_ms(
                        now,
                        self.lane_oldest_enqueued_ns[idx].load(Ordering::Relaxed),
                    ),
                }
            })
            .collect::<Vec<_>>();
        let total_queued = lanes.iter().map(|lane| lane.queued_depth).sum();
        let samples = self
            .transaction_duration_ms
            .lock()
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>();
        let transaction_duration_sample_count = samples.len();
        let transaction_duration_p50_ms = percentile(samples.clone(), 50);
        let transaction_duration_p95_ms = percentile(samples, 95);
        DbWriterHealthSnapshot {
            alive: self.is_alive(),
            last_heartbeat_at,
            last_heartbeat_age_ms,
            last_drain_at: unix_ms_to_rfc3339(last_drain_wall_ms),
            last_drain_age_ms,
            transaction_duration_p50_ms,
            transaction_duration_p95_ms,
            transaction_duration_sample_count,
            total_queued,
            lanes,
            coalesced_rejected_total: self.coalesced_rejected_total.load(Ordering::Relaxed),
            coalesced_merged_total: self.coalesced_merged_total.load(Ordering::Relaxed),
            telemetry_dropped_total: self.telemetry_dropped_total.load(Ordering::Relaxed),
            starvation_total: self.starvation_total.load(Ordering::Relaxed),
        }
    }
}

fn age_ms(now_ns: u64, stored_ns: u64) -> Option<u64> {
    (stored_ns != 0).then(|| now_ns.saturating_sub(stored_ns) / 1_000_000)
}

fn unix_ms_to_rfc3339(value: i64) -> Option<String> {
    (value > 0)
        .then(|| Utc.timestamp_millis_opt(value).single())
        .flatten()
        .map(|ts| ts.to_rfc3339())
}

fn percentile(mut values: Vec<u64>, percentile: usize) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) * percentile).div_ceil(100);
    values.get(idx).copied()
}

struct InFlightGuard {
    in_flight_tx: watch::Sender<usize>,
    heartbeat: Arc<DbWriterHeartbeat>,
    lane_idx: usize,
    dequeued: bool,
}

impl InFlightGuard {
    fn enter(
        in_flight_tx: &watch::Sender<usize>,
        heartbeat: &Arc<DbWriterHeartbeat>,
        lane_idx: usize,
    ) -> Self {
        in_flight_tx.send_modify(|n| *n += 1);
        let prev = heartbeat.lane_pending_count[lane_idx].fetch_add(1, Ordering::SeqCst);
        if prev == 0 {
            heartbeat.lane_oldest_enqueued_ns[lane_idx]
                .store(heartbeat.now_ns(), Ordering::Relaxed);
        }
        Self {
            in_flight_tx: in_flight_tx.clone(),
            heartbeat: heartbeat.clone(),
            lane_idx,
            dequeued: false,
        }
    }

    fn dequeue_lane(&mut self) {
        if !self.dequeued {
            self.dequeued = true;
            let prev = self.heartbeat.lane_pending_count[self.lane_idx]
                .fetch_sub(1, Ordering::SeqCst);
            if prev == 1 {
                self.heartbeat.lane_oldest_enqueued_ns[self.lane_idx]
                    .store(0, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.dequeue_lane();
        self.in_flight_tx.send_modify(|n| *n = n.saturating_sub(1));
    }
}

// ---------------------------------------------------------------------------
// DbWriter
// ---------------------------------------------------------------------------

pub struct DbWriter {
    pool: PgPool,
    shutdown_in_progress: Arc<AtomicBool>,
    pub heartbeat: Arc<DbWriterHeartbeat>,
    in_flight_tx: watch::Sender<usize>,
    in_flight_rx: watch::Receiver<usize>,
}

impl DbWriter {
    pub fn new(pool: PgPool) -> Self {
        let heartbeat = Arc::new(DbWriterHeartbeat::for_diagnostic_actor(
            owner::diagnostic_store_hash(&pool),
        ));
        heartbeat.beat();
        let (in_flight_tx, in_flight_rx) = watch::channel(0usize);
        Self {
            pool,
            shutdown_in_progress: Arc::new(AtomicBool::new(false)),
            heartbeat,
            in_flight_tx,
            in_flight_rx,
        }
    }

    pub async fn submit<W, Fut>(&self, op: WriteOperation, work: W) -> WriteResult
    where
        W: FnOnce(PgPool) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<u32>> + Send + 'static,
    {
        let cancel = owner::cancellation();
        let _guard = cancel.clone().drop_guard();
        self.submit_work_cancellable(op, make_work(work), cancel)
            .await
    }

    pub async fn submit_cancellable<W, Fut>(
        &self,
        op: WriteOperation,
        work: W,
        cancel: CancellationToken,
    ) -> WriteResult
    where
        W: FnOnce(PgPool, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<u32>> + Send + 'static,
    {
        let _guard = cancel.clone().drop_guard();
        self.submit_work_cancellable(op, make_cancellable_work(work), cancel)
            .await
    }

    pub async fn submit_work(&self, op: WriteOperation, work: WriteWork) -> WriteResult {
        let cancel = owner::cancellation();
        let _guard = cancel.clone().drop_guard();
        self.submit_work_cancellable(op, work, cancel).await
    }

    pub async fn submit_work_cancellable(
        &self,
        op: WriteOperation,
        work: WriteWork,
        cancel: CancellationToken,
    ) -> WriteResult {
        self.enqueue_work(
            op,
            make_cancellable_work(move |pool, cancel| async move {
                let _admission = crate::session_store::authority::native::writer(&pool).await?;
                work(pool, cancel).await
            }),
            cancel,
        )
        .await
    }

    async fn enqueue_work(
        &self,
        op: WriteOperation,
        work: WriteWork,
        cancel: CancellationToken,
    ) -> WriteResult {
        let diagnostic_owner = owner::diagnostic_current();
        let submitted_mono_us = owner::trace_mono_us();
        let diagnostic_turn = owner::diagnostic_queue_turn();
        trace_writer_diagnostic(
            &self.heartbeat,
            "writer_submit",
            &op,
            diagnostic_turn.as_ref(),
            diagnostic_owner.as_ref(),
            submitted_mono_us,
            "none",
        );
        let work = owner::track_work(work);
        if let Err(rejected) = op.validate() {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_terminal",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "rejected",
            );
            return rejected;
        }
        if !self.is_admitted_during_shutdown(&op) {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_terminal",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "rejected",
            );
            return WriteResult::WriteRejected {
                lane: op.lane.as_str(),
                capacity: op.lane.capacity(),
                queued_depth: 0,
                oldest_queued_ms: None,
                operation_name: op.operation_name,
                reason: "shutdown_admission_denied",
            };
        }

        let deadline = op.deadline;
        let submit_start = Instant::now();
        let (result_tx, result_rx) = oneshot::channel();
        let guard = InFlightGuard::enter(
            &self.in_flight_tx,
            &self.heartbeat,
            op.lane.drain_order_index(),
        );
        tokio::spawn(execute_write(
            self.pool.clone(),
            op.clone(),
            work,
            cancel,
            result_tx,
            submit_start,
            self.heartbeat.clone(),
            diagnostic_owner.clone(),
            diagnostic_turn.clone(),
            submitted_mono_us,
            guard,
        ));

        let remaining = remaining_deadline(deadline, submit_start);
        if remaining == Duration::ZERO {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_caller_return",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "deadline",
            );
            return WriteResult::WriteTimeout;
        }
        match tokio::time::timeout(remaining, result_rx).await {
            Err(_) => {
                trace_writer_diagnostic(
                    &self.heartbeat,
                    "writer_caller_return",
                    &op,
                    diagnostic_turn.as_ref(),
                    diagnostic_owner.as_ref(),
                    submitted_mono_us,
                    "deadline",
                );
                WriteResult::WriteTimeout
            }
            Ok(Err(_)) => {
                trace_writer_diagnostic(
                    &self.heartbeat,
                    "writer_caller_return",
                    &op,
                    diagnostic_turn.as_ref(),
                    diagnostic_owner.as_ref(),
                    submitted_mono_us,
                    "error",
                );
                WriteResult::WriteFailed
            }
            Ok(Ok(result)) => result,
        }
    }

    pub async fn begin_immediate_transaction(
        &self,
        op: WriteOperation,
        context: &'static str,
    ) -> anyhow::Result<QueuedTransaction> {
        self.begin_immediate_transaction_cancellable(op, context, owner::cancellation())
            .await
    }

    pub async fn begin_immediate_transaction_cancellable(
        &self,
        op: WriteOperation,
        context: &'static str,
        cancel: CancellationToken,
    ) -> anyhow::Result<QueuedTransaction> {
        self.begin_ordered_transaction(op, context, cancel, None)
            .await
    }

    fn is_admitted_during_shutdown(&self, op: &WriteOperation) -> bool {
        !self.shutdown_in_progress.load(Ordering::Acquire)
            || (op.class == WriteClass::A
                && SHUTDOWN_ADMITTED_OPERATIONS.contains(&op.operation_name))
    }

    async fn require_open_store(
        &self,
        error_msg: &'static str,
    ) -> anyhow::Result<Option<Arc<crate::session_store::Store>>> {
        let Some(store) = crate::session_store::get(&self.pool) else {
            anyhow::ensure!(
                !crate::session_store::bound(&self.pool).await?,
                "{error_msg}"
            );
            return Ok(None);
        };
        anyhow::ensure!(
            !self.shutdown_in_progress.load(Ordering::Acquire),
            "shutdown_admission_denied"
        );
        Ok(Some(store))
    }

    pub async fn record_network_migration(
        &self,
        epoch: &crate::repos::scheduler::HostInterruptionEpoch,
        capacity: &domain::provider::InvokeAgentCapacityConfig,
    ) -> anyhow::Result<Option<crate::repos::scheduler::RefreshQueueSummariesResult>> {
        let Some(store) = self.require_open_store("scheduler_owner_required").await? else {
            return Ok(None);
        };
        let cancel = owner::cancellation();
        let write =
            crate::session_store::authority::native::network::record(&store, epoch, Some(capacity));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("network_event_cancelled_or_commit_unknown"),
            result = write => Ok(Some(result?.ok_or_else(|| anyhow::anyhow!("missing_scheduler_report"))?)),
        }
    }

    pub async fn start_run(
        &self,
        command: &crate::repos::runs::Start<'_>,
    ) -> anyhow::Result<crate::repos::scheduler::RefreshQueueSummariesResult> {
        anyhow::ensure!(
            !self.shutdown_in_progress.load(Ordering::Acquire),
            "shutdown_admission_denied"
        );
        let store = crate::session_store::get(&self.pool)
            .ok_or_else(|| anyhow::anyhow!("operator_store_required"))?;
        let cancel = owner::cancellation();
        let write = crate::session_store::authority::native::start::execute(&store, command);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("start_run_cancelled_or_commit_unknown"),
            result = write => result,
        }
    }

    pub async fn create_idea(
        &self,
        cmd: &crate::repos::ideas::Creation<'_>,
    ) -> anyhow::Result<bool> {
        let Some(store) = self.require_open_store("operator_store_required").await? else {
            return Ok(false);
        };
        let cancel = owner::cancellation();
        let write = crate::session_store::authority::native::idea::create(&store, cmd);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("idea_cancelled_or_commit_unknown"),
            result = write => { result?; Ok(true) },
        }
    }

    pub async fn grant_manual(
        &self,
        grant: &crate::repos::command_journal::ApprovalGrant<'_>,
    ) -> anyhow::Result<Option<crate::repos::command_journal::Granted>> {
        let Some(store) = self.require_open_store("operator_store_required").await? else {
            return Ok(None);
        };
        let cancel = owner::cancellation();
        let write = crate::session_store::authority::native::grant::try_execute(&store, grant, false);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("approval_cancelled_or_commit_unknown"),
            result = tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, write) =>
                result.map_err(|_| anyhow::anyhow!("approval_commit_unknown"))?
        }
    }

    pub async fn retry_manual(
        &self,
        retry: &crate::repos::command_journal::ManualRetry<'_>,
    ) -> anyhow::Result<Option<crate::repos::command_journal::Retried>> {
        let Some(store) = self.require_open_store("operator_store_required").await? else {
            return Ok(None);
        };
        let cancel = owner::cancellation();
        let write =
            crate::session_store::authority::native::manual_retry::execute(&store, retry, false);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("retry_cancelled_or_commit_unknown"),
            result = tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, write) =>
                Ok(Some(result.map_err(|_| anyhow::anyhow!("retry_commit_unknown"))??))
        }
    }

    pub async fn begin_run_command(
        &self,
        op: WriteOperation,
        context: &'static str,
        run: domain::ids::RunId,
    ) -> anyhow::Result<QueuedTransaction> {
        self.begin_ordered_transaction(op, context, owner::cancellation(), Some(run))
            .await
    }

    async fn begin_ordered_transaction(
        &self,
        op: WriteOperation,
        context: &'static str,
        cancel: CancellationToken,
        run: Option<domain::ids::RunId>,
    ) -> anyhow::Result<QueuedTransaction> {
        let diagnostic_owner = owner::diagnostic_current();
        let submitted_mono_us = owner::trace_mono_us();
        let diagnostic_turn = owner::diagnostic_queue_turn();
        trace_writer_diagnostic(
            &self.heartbeat,
            "writer_submit",
            &op,
            diagnostic_turn.as_ref(),
            diagnostic_owner.as_ref(),
            submitted_mono_us,
            "none",
        );
        if let Err(rejected) = op.validate() {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_terminal",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "rejected",
            );
            anyhow::bail!(
                "DbWriter rejected {context} before transaction start: {}",
                rejected.as_str()
            );
        }
        if !self.is_admitted_during_shutdown(&op) {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_terminal",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "rejected",
            );
            anyhow::bail!("DbWriter rejected {context}: shutdown_admission_denied");
        }

        let store = if owner::needs_store_identity() {
            owner::pool_store_identity(&self.pool)
        } else {
            None
        };
        let deadline = op.deadline;
        let submit_start = Instant::now();
        let progress = if let Some((run, bound)) =
            run.and_then(|id| crate::session_store::get(&self.pool).map(|bound| (id, bound)))
        {
            match tokio::time::timeout(
                deadline,
                crate::session_store::progress::command_permit(&bound, run),
            )
            .await
            {
                Ok(Ok(guard)) => Some(guard),
                Ok(Err(error)) => {
                    trace_writer_diagnostic(
                        &self.heartbeat,
                        "writer_terminal",
                        &op,
                        diagnostic_turn.as_ref(),
                        diagnostic_owner.as_ref(),
                        submitted_mono_us,
                        "error",
                    );
                    return Err(error);
                }
                Err(_) => {
                    trace_writer_diagnostic(
                        &self.heartbeat,
                        "writer_terminal",
                        &op,
                        diagnostic_turn.as_ref(),
                        diagnostic_owner.as_ref(),
                        submitted_mono_us,
                        "deadline",
                    );
                    return Err(QueuedTransactionDeadline::Admission { context }.into());
                }
            }
        } else {
            None
        };

        let (result_tx, result_rx) = oneshot::channel();
        let (tx_ready_tx, tx_ready_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let transaction_cancel = cancel.child_token();
        let cancel_guard = transaction_cancel.clone().drop_guard();
        let work = owner::track_work(make_cancellable_work(move |pool, _cancel| async move {
            let _progress = progress;
            let (mut tx, _admission) =
                crate::session_store::authority::native::begin_control(&pool, context).await?;
            if let Some(store) = store {
                owner::stamp_store(&mut tx, &store).await?;
            }
            tx_ready_tx
                .send(tx)
                .map_err(|_| anyhow::anyhow!("queued transaction receiver dropped"))?;
            match finish_rx.await {
                Ok(QueuedTransactionFinish::Commit(tx, notice, actions, report)) => {
                    crate::session_store::authority::control::commit_with_advances(
                        &pool,
                        tx,
                        actions,
                        report.as_deref(),
                    )
                    .await?;
                    if let Some(notice) = notice {
                        notice();
                    }
                    Ok(1)
                }
                Ok(QueuedTransactionFinish::Rollback(tx)) => {
                    tx.rollback().await?;
                    Ok(0)
                }
                Err(_) => anyhow::bail!("queued transaction dropped before commit or rollback"),
            }
        }));
        let guard = InFlightGuard::enter(
            &self.in_flight_tx,
            &self.heartbeat,
            op.lane.drain_order_index(),
        );
        tokio::spawn(execute_write(
            self.pool.clone(),
            op.clone(),
            work,
            transaction_cancel,
            result_tx,
            submit_start,
            self.heartbeat.clone(),
            diagnostic_owner.clone(),
            diagnostic_turn.clone(),
            submitted_mono_us,
            guard,
        ));

        let remaining = remaining_deadline(deadline, submit_start);
        if remaining == Duration::ZERO {
            trace_writer_diagnostic(
                &self.heartbeat,
                "writer_caller_return",
                &op,
                diagnostic_turn.as_ref(),
                diagnostic_owner.as_ref(),
                submitted_mono_us,
                "deadline",
            );
            return Err(QueuedTransactionDeadline::BeforeBegin { context }.into());
        }
        let tx = tokio::time::timeout(remaining, tx_ready_rx)
            .await
            .map_err(|_| {
                trace_writer_diagnostic(
                    &self.heartbeat,
                    "writer_caller_return",
                    &op,
                    diagnostic_turn.as_ref(),
                    diagnostic_owner.as_ref(),
                    submitted_mono_us,
                    "deadline",
                );
                QueuedTransactionDeadline::BeforeBegin { context }
            })?
            .map_err(|_| {
                trace_writer_diagnostic(
                    &self.heartbeat,
                    "writer_caller_return",
                    &op,
                    diagnostic_turn.as_ref(),
                    diagnostic_owner.as_ref(),
                    submitted_mono_us,
                    "error",
                );
                anyhow::anyhow!("DbWriter queued transaction {context} worker dropped before begin")
            })?;
        Ok(QueuedTransaction {
            scheduler_store: crate::session_store::get(&self.pool),
            scheduler_report: None,
            advance_actions: crate::session_store::installed(&self.pool).then(Vec::new),
            tx: Some(tx),
            finish_tx: Some(finish_tx),
            result_rx: Some(result_rx),
            context,
            _cancel_guard: cancel_guard,
        })
    }

    pub async fn submit_transaction<T>(
        &self,
        op: WriteOperation,
        context: &'static str,
        work: TransactionWork<T>,
    ) -> anyhow::Result<T>
    where
        T: Send + 'static,
    {
        let (value_tx, value_rx) = oneshot::channel();
        let cancel = owner::cancellation();
        let _guard = cancel.clone().drop_guard();
        let store = if owner::needs_store_identity() {
            owner::pool_store_identity(&self.pool)
        } else {
            None
        };
        let result = self
            .enqueue_work(
                op,
                make_cancellable_work(move |pool, cancel| async move {
                    let (mut tx, _admission) =
                        crate::session_store::authority::native::begin_control(&pool, context)
                            .await?;
                    if let Some(store) = store {
                        owner::stamp_store(&mut tx, &store).await?;
                    }
                    let (value, rows) = tokio::select! {
                        _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                        res = work(&mut tx) => res?,
                    };
                    crate::session_store::authority::control::commit(&pool, tx).await?;
                    value_tx.send(value).map_err(|_| {
                        anyhow::anyhow!("DbWriter transaction result receiver dropped")
                    })?;
                    Ok(rows)
                }),
                cancel,
            )
            .await;
        match result {
            WriteResult::Committed => value_rx
                .await
                .map_err(|_| anyhow::anyhow!("DbWriter transaction committed without result")),
            WriteResult::WriteRejected { reason, .. } => {
                anyhow::bail!("DbWriter rejected {context}: {reason}")
            }
            other => anyhow::bail!(
                "DbWriter transaction {context} did not commit: {}",
                other.as_str()
            ),
        }
    }

    pub async fn submit_unit_transaction(
        &self,
        op: WriteOperation,
        context: &'static str,
        work: TransactionWork<()>,
    ) -> anyhow::Result<()> {
        let draining =
            op.lane == WriteLane::CoalescedProjection && PROJECTION_DRAIN.try_with(|_| ()).is_ok();
        let cancel = owner::cancellation();
        let _guard = cancel.clone().drop_guard();
        let store = if owner::needs_store_identity() {
            owner::pool_store_identity(&self.pool)
        } else {
            None
        };
        let result = self
            .enqueue_work(
                op,
                make_cancellable_work(move |pool, cancel| async move {
                    use crate::session_store::authority::native;
                    let (mut tx, _admission) = if draining {
                        native::begin_projection_drain(&pool, context).await?
                    } else {
                        native::begin_control(&pool, context).await?
                    };
                    if let Some(store) = store {
                        owner::stamp_store(&mut tx, &store).await?;
                    }
                    let ((), rows) = tokio::select! {
                        _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                        res = work(&mut tx) => res?,
                    };
                    crate::session_store::authority::control::commit(&pool, tx).await?;
                    Ok(rows)
                }),
                cancel,
            )
            .await;
        match result {
            WriteResult::Committed | WriteResult::Coalesced | WriteResult::DroppedTelemetry => {
                Ok(())
            }
            WriteResult::WriteRejected {
                reason: "projection_snapshot_busy",
                ..
            } if draining => Err(ProjectionSnapshotBusy.into()),
            WriteResult::WriteTimeout => Err(UnitTransactionTimeout { context }.into()),
            WriteResult::WriteRejected { reason, .. } => {
                anyhow::bail!("DbWriter rejected {context}: {reason}")
            }
            other => anyhow::bail!(
                "DbWriter transaction {context} did not commit: {}",
                other.as_str()
            ),
        }
    }

    pub async fn shutdown(&self) {
        self.shutdown_in_progress.store(true, Ordering::Release);
        let mut rx = self.in_flight_rx.clone();
        if tokio::time::timeout(
            Duration::from_millis(SHUTDOWN_DRAIN_BUDGET_MS),
            rx.wait_for(|&n| n == 0),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                in_flight = *rx.borrow(),
                "DbWriter shutdown timed out with active writes"
            );
        }
    }

    pub fn is_alive(&self) -> bool {
        self.heartbeat.is_alive()
    }

    #[cfg(test)]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

fn remaining_deadline(deadline: Duration, submit_start: Instant) -> Duration {
    deadline
        .checked_sub(submit_start.elapsed())
        .unwrap_or(Duration::ZERO)
}

fn trace_writer_diagnostic(
    heartbeat: &DbWriterHeartbeat,
    event: &'static str,
    op: &WriteOperation,
    turn: Option<&owner::DiagnosticQueueTurn>,
    diagnostic_owner: Option<&owner::DiagnosticOwnerTrace>,
    submitted_mono_us: u64,
    outcome: &'static str,
) {
    tracing::trace!(
        target: "chainworks_queue_diagnostic",
        diagnostic_event = event,
        event_version = 1,
        actor_seq = heartbeat.diagnostic_actor_seq,
        store_hash = heartbeat.diagnostic_store_hash.as_deref().unwrap_or("unknown"),
        worker_seq = turn.map(|t| t.worker_seq),
        turn_seq = turn.map(|t| t.turn_seq),
        queue_family_seq = turn.map(|t| t.queue_family_seq),
        operation_name = op.operation_name,
        lane = op.lane.as_str(),
        class = op.class.as_str(),
        write_id_hash = %hash_idempotency_key(&op.idempotency_key),
        expected_rows = op.expected_rows,
        work_item_id_hash = diagnostic_owner.map(|o| o.item_id_hash.as_str()),
        work_item_attempt = diagnostic_owner.map(|o| o.attempt),
        submitted_mono_us,
        event_mono_us = owner::trace_mono_us(),
        outcome,
        "Queue turn diagnostic"
    );
}

#[allow(clippy::too_many_arguments)]
async fn execute_write(
    pool: PgPool,
    op: WriteOperation,
    work: WriteWork,
    cancel: CancellationToken,
    result_tx: oneshot::Sender<WriteResult>,
    enqueued_at: Instant,
    heartbeat: Arc<DbWriterHeartbeat>,
    diagnostic_owner: Option<owner::DiagnosticOwnerTrace>,
    diagnostic_turn: Option<owner::DiagnosticQueueTurn>,
    submitted_mono_us: u64,
    mut guard: InFlightGuard,
) {
    let lane = op.lane;
    let lane_idx = lane.drain_order_index();
    let queue_wait_ms = enqueued_at.elapsed().as_millis() as u64;
    let write_id_hash = hash_idempotency_key(&op.idempotency_key);
    let item_id_hash = diagnostic_owner.as_ref().map(|t| t.item_id_hash.as_str());
    let attempt = diagnostic_owner.as_ref().map(|t| t.attempt);
    let store_hash = heartbeat
        .diagnostic_store_hash
        .as_deref()
        .unwrap_or("unknown");
    let worker_seq = diagnostic_turn.as_ref().map(|t| t.worker_seq);
    let turn_seq = diagnostic_turn.as_ref().map(|t| t.turn_seq);
    let queue_family_seq = diagnostic_turn.as_ref().map(|t| t.queue_family_seq);

    if enqueued_at.elapsed() >= op.deadline {
        trace_writer_diagnostic(
            &heartbeat,
            "writer_terminal",
            &op,
            diagnostic_turn.as_ref(),
            diagnostic_owner.as_ref(),
            submitted_mono_us,
            "deadline",
        );
        let _ = result_tx.send(WriteResult::WriteTimeout);
        guard.dequeue_lane();
        return;
    }

    tracing::debug!(
        operation_name = op.operation_name,
        lane = lane.as_str(),
        write_id_hash = %write_id_hash,
        queue_wait_ms,
        expected_rows = op.expected_rows,
        work_item_id_hash = item_id_hash,
        work_item_attempt = attempt,
        submitted_mono_us,
        event_mono_us = owner::trace_mono_us(),
        actor_seq = heartbeat.diagnostic_actor_seq,
        store_hash,
        worker_seq,
        turn_seq,
        queue_family_seq,
        "DbWriter: executing write"
    );
    let tx_start = Instant::now();
    trace_writer_diagnostic(
        &heartbeat,
        "writer_execute",
        &op,
        diagnostic_turn.as_ref(),
        diagnostic_owner.as_ref(),
        submitted_mono_us,
        "none",
    );

    let frontier = crate::session_store::authority::announced(&pool);
    let work_result = work(pool.clone(), cancel).await;
    let tx_duration_ms = tx_start.elapsed().as_millis() as u64;

    let mut write_result = match work_result {
        Err(e) if lane == WriteLane::CoalescedProjection && e.is::<ProjectionSnapshotBusy>() => {
            let status = &heartbeat.snapshot().lanes[lane_idx];
            WriteResult::WriteRejected {
                lane: lane.as_str(),
                capacity: status.capacity,
                queued_depth: status.queued_depth.saturating_sub(1).max(0) as usize,
                oldest_queued_ms: status.oldest_queued_age_ms,
                operation_name: op.operation_name,
                reason: "projection_snapshot_busy",
            }
        }
        Err(ref e) if is_busy_error(e) => {
            tracing::warn!(
                operation_name = op.operation_name,
                lane = lane.as_str(),
                write_id_hash = %write_id_hash,
                queue_wait_ms,
                tx_duration_ms,
                expected_rows = op.expected_rows,
                error_kind = "database_busy",
                work_item_id_hash = item_id_hash,
                work_item_attempt = attempt,
                submitted_mono_us,
                event_mono_us = owner::trace_mono_us(),
                actor_seq = heartbeat.diagnostic_actor_seq,
                store_hash,
                worker_seq,
                turn_seq,
                queue_family_seq,
                "DbWriter: PostgreSQL lock wait exhausted"
            );
            WriteResult::WriteBusyExhausted
        }
        Err(e) => {
            tracing::error!(
                operation_name = op.operation_name,
                lane = lane.as_str(),
                write_id_hash = %write_id_hash,
                queue_wait_ms,
                tx_duration_ms,
                expected_rows = op.expected_rows,
                error_kind = %classify_write_error(&e),
                work_item_id_hash = item_id_hash,
                work_item_attempt = attempt,
                submitted_mono_us,
                event_mono_us = owner::trace_mono_us(),
                actor_seq = heartbeat.diagnostic_actor_seq,
                store_hash,
                worker_seq,
                turn_seq,
                queue_family_seq,
                "DbWriter: write failed"
            );
            WriteResult::WriteFailed
        }
        Ok(rows) => {
            tracing::debug!(
                operation_name = op.operation_name,
                lane = lane.as_str(),
                write_id_hash = %write_id_hash,
                queue_wait_ms,
                tx_duration_ms,
                expected_rows = op.expected_rows,
                actual_rows = rows,
                work_item_id_hash = item_id_hash,
                work_item_attempt = attempt,
                submitted_mono_us,
                event_mono_us = owner::trace_mono_us(),
                actor_seq = heartbeat.diagnostic_actor_seq,
                store_hash,
                worker_seq,
                turn_seq,
                queue_family_seq,
                "DbWriter: committed"
            );
            WriteResult::Committed
        }
    };

    trace_writer_diagnostic(
        &heartbeat,
        "writer_terminal",
        &op,
        diagnostic_turn.as_ref(),
        diagnostic_owner.as_ref(),
        submitted_mono_us,
        match &write_result {
            WriteResult::Committed => "committed",
            WriteResult::WriteBusyExhausted => "busy",
            _ => "error",
        },
    );
    heartbeat.record_drain(lane);
    heartbeat.record_transaction_duration(tx_duration_ms);
    heartbeat.beat();
    guard.dequeue_lane();

    if matches!(write_result, WriteResult::Committed)
        && crate::session_store::authority::announced(&pool) != frontier
    {
        if let Err(error) = crate::session_store::authority::confirm(&pool).await {
            tracing::warn!(%error, operation = op.operation_name, "Execution commit pending");
            write_result = WriteResult::WriteFailed;
        }
    }

    if result_tx.send(write_result).is_err() {
        tracing::debug!(
            operation_name = op.operation_name,
            lane = lane.as_str(),
            work_item_id_hash = item_id_hash,
            work_item_attempt = attempt,
            submitted_mono_us,
            event_mono_us = owner::trace_mono_us(),
            actor_seq = heartbeat.diagnostic_actor_seq,
            store_hash,
            worker_seq,
            turn_seq,
            queue_family_seq,
            "DbWriter: caller dropped receiver before result; result logged above (LIFT-REL-10)"
        );
    }
}

fn classify_write_error(err: &anyhow::Error) -> &'static str {
    if is_busy_error(err) {
        return "database_busy";
    }
    if let Some(sqlx_err) = err.downcast_ref::<sqlx::Error>() {
        return match sqlx_err {
            sqlx::Error::Database(_) => "sqlx_database",
            sqlx::Error::RowNotFound => "sqlx_row_not_found",
            sqlx::Error::TypeNotFound { .. } => "sqlx_type_not_found",
            sqlx::Error::Io(_) => "sqlx_io",
            _ => "sqlx_other",
        };
    }
    "other"
}

fn is_busy_error(err: &anyhow::Error) -> bool {
    crate::p046_retry::is_contention(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::begin_immediate_with_retry;

    fn make_op(class: WriteClass, name: &'static str, key: impl Into<String>) -> WriteOperation {
        let (lane, replay_policy) = match class {
            WriteClass::A => (WriteLane::CriticalBarrier, ReplayPolicy::NaturalKey),
            WriteClass::B => (WriteLane::CoalescedProjection, ReplayPolicy::LastWriterWins),
            WriteClass::C => (WriteLane::EvidenceMetadata, ReplayPolicy::ChecksumIdempotent),
            WriteClass::D => (WriteLane::TelemetryRollup, ReplayPolicy::TelemetryMerge),
        };
        WriteOperation {
            class,
            lane,
            operation_name: name,
            expected_rows: 1,
            batchable: class == WriteClass::B,
            barrier: class == WriteClass::A,
            deadline: class.default_deadline(),
            deadline_reason: None,
            idempotency_key: key.into(),
            replay_policy,
            observed_at: None,
        }
    }

    async fn open_pool() -> PgPool {
        crate::pg_fixture::open("").await.unwrap()
    }

    async fn open_registered_writer(pool: &PgPool) -> Arc<DbWriter> {
        let writer = Arc::new(DbWriter::new(pool.clone()));
        register_shared_writer(pool, writer.clone()).await.unwrap();
        writer
    }

    #[tokio::test]
    async fn shared_writer_required_and_clone_lookup() {
        let dir = tempfile::TempDir::new().unwrap();
        let pool = crate::pg_fixture::open(&format!("{}", dir.path().join("p075.pg").display()))
            .await
            .unwrap();
        let missing = begin_registered_immediate_transaction(
            &pool,
            make_op(WriteClass::A, "test_barrier", "run-1/barrier-1"),
            "p075_shared_writer_required",
        )
        .await
        .err()
        .unwrap();
        assert!(missing.to_string().contains("P075 shared DbWriter is not registered"));

        let writer = open_registered_writer(&pool).await;
        assert!(writer.is_alive());
        let tx = begin_registered_immediate_transaction(
            &pool.clone(),
            make_op(WriteClass::A, "test_barrier", "run-1/barrier-2"),
            "p075_shared_writer_clone_lookup",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn submit_outcomes_and_registered_repository_transaction() {
        let pool = open_pool().await;
        let writer = open_registered_writer(&pool).await;
        let op = make_op(WriteClass::A, "test_barrier", "run-1/ok");
        assert!(matches!(
            writer
                .submit(op, |pool| async move {
                    let mut tx = begin_immediate_with_retry(&pool, "test_barrier").await?;
                    let _: (i64,) = sqlx::query_as("SELECT 1").fetch_one(&mut *tx).await?;
                    tx.commit().await?;
                    Ok(1)
                })
                .await,
            WriteResult::Committed
        ));
        let slow = WriteOperation {
            deadline: Duration::from_millis(50),
            ..make_op(WriteClass::A, "test_slow", "run-1/slow")
        };
        assert!(matches!(
            writer
                .submit(slow, |_| async {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    Ok(1)
                })
                .await,
            WriteResult::WriteTimeout
        ));
        assert!(matches!(
            writer
                .submit(make_op(WriteClass::A, "test_busy", "run-1/busy"), |_| async {
                    Err(anyhow::Error::new(sqlx::Error::Database(Box::new(MockBusyError))))
                })
                .await,
            WriteResult::WriteBusyExhausted
        ));
        assert!(matches!(
            writer
                .submit(make_op(WriteClass::A, "test_err", "run-1/err"), |_| async {
                    Err(anyhow::anyhow!("constraint violation"))
                })
                .await,
            WriteResult::WriteFailed
        ));
        let mut tx = begin_repository_transaction(&pool, "test_registered_tx")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE p075_registered_tx_probe (id INTEGER PRIMARY KEY)")
            .execute(&mut **tx)
            .await
            .unwrap();
        pg_test_support::execute!(&mut **tx, "INSERT INTO p075_registered_tx_probe (id) VALUES (1)");
        tx.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM p075_registered_tx_probe")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        writer.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_rejects_unlisted_and_admits_xcode_settlement() {
        let pool = open_pool().await;
        let writer = DbWriter::new(pool.clone());
        sqlx::query("CREATE TABLE fixture_drain_commits (operation TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        writer.shutdown().await;
        assert!(matches!(
            writer
                .submit(make_op(WriteClass::B, "test_b", "k"), |_| async { Ok(0) })
                .await,
            WriteResult::WriteRejected { reason: "shutdown_admission_denied", .. }
        ));
        for name in ["xcode_effect.prepare", "xcode_effect.dispatch"] {
            let err = writer
                .begin_immediate_transaction(class_a_operation(name, WriteLane::CriticalBarrier, name), name)
                .await
                .err()
                .unwrap();
            assert!(err.to_string().contains("shutdown_admission_denied"));
        }
        for name in ["xcode_effect.complete", "xcode_effect.cancel"] {
            let mut tx = writer
                .begin_immediate_transaction(class_a_operation(name, WriteLane::CriticalBarrier, name), name)
                .await
                .unwrap();
            sqlx::query("INSERT INTO fixture_drain_commits (operation) VALUES ($1)")
                .bind(name)
                .execute(&mut **tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT operation FROM fixture_drain_commits ORDER BY operation")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows, vec!["xcode_effect.cancel", "xcode_effect.complete"]);
    }

    #[test]
    fn idempotency_key_hash_is_bounded_and_deterministic() {
        let raw = "run-secret-project/stage-confidential/agent-private";
        let hashed = hash_idempotency_key(raw);
        assert_eq!(hashed, hash_idempotency_key(raw));
        assert_ne!(hashed, hash_idempotency_key("run-other/stage-1"));
        assert_eq!(hashed.len(), 16);
        assert!(hashed.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!hashed.contains("secret") && !hashed.contains("private"));
    }

    #[derive(Debug)]
    struct MockBusyError;
    impl std::fmt::Display for MockBusyError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "database is busy")
        }
    }
    impl sqlx::error::DatabaseError for MockBusyError {
        fn message(&self) -> &str { "database is busy" }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> { Some(std::borrow::Cow::Borrowed("40001")) }
        fn kind(&self) -> sqlx::error::ErrorKind { sqlx::error::ErrorKind::Other }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) { self }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) { self }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> { self }
    }
    impl std::error::Error for MockBusyError {}
}
