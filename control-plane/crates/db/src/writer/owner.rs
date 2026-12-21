//! Optional runtime ownership for asynchronous AdvanceRun work. The queue's
//! running row remains the restart fence; these permits retain its live owner
//! through cancelled callers, queued writes and dedicated projection workers.
use super::WriteWork;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
#[cfg(not(target_os = "macos"))]
use std::time::Instant;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ClaimKey {
    pub store: String,
    pub item_id: String,
    pub attempt: i64,
}
struct State {
    key: ClaimKey,
    runs: Vec<String>,
    active: AtomicUsize,
    transition_export: OnceLock<String>,
    changed: Notify,
    cancel: CancellationToken,
}
#[derive(Clone)]
pub struct WriteOwner(Arc<State>);
pub struct OwnerPermit(WriteOwner);
impl Drop for OwnerPermit {
    fn drop(&mut self) {
        self.0 .0.active.fetch_sub(1, Ordering::AcqRel);
        self.0 .0.changed.notify_waiters();
        self.0 .0.changed.notify_one();
    }
}
static LIVE: OnceLock<Mutex<HashMap<ClaimKey, Weak<State>>>> = OnceLock::new();
tokio::task_local! { static CURRENT: WriteOwner; static CLAIMS: AdvanceClaims; }

/// A diagnostic clock only. It never supplies an operation's
/// deadline, ownership expiry, queue order or persisted timestamp.
/// On Darwin use the host uptime timebase shared by mach_absolute_time
/// and the native collector's time.monotonic. Zero invalidates a sample.
#[cfg(target_os = "macos")]
pub fn trace_mono_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the OS writes one timespec to this live stack value.
    if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) } != 0 {
        return 0;
    }
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
}

#[cfg(not(target_os = "macos"))]
pub fn trace_mono_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .min(u64::MAX as u128) as u64
}

/// Match the existing DbWriter correlation fingerprint without exposing an ID.
pub fn trace_item_id(item_id: &str) -> String {
    super::hash_idempotency_key(item_id)
}

/// Detached log metadata: no WriteOwner, OwnerContext, permit, store or run data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DiagnosticOwnerTrace {
    pub(super) item_id_hash: String,
    pub(super) attempt: i64,
}

pub(super) fn diagnostic_current() -> Option<DiagnosticOwnerTrace> {
    CURRENT
        .try_with(|owner| DiagnosticOwnerTrace {
            item_id_hash: trace_item_id(&owner.key().item_id),
            attempt: owner.key().attempt,
        })
        .ok()
}

/// Plain process-local trace metadata only; never an authority or owner token.
#[derive(Clone, Debug)]
pub struct DiagnosticQueueTurn {
    pub worker_seq: u64,
    pub turn_seq: u64,
    pub queue_family_seq: u64,
    pub store_hash: Option<String>,
}
tokio::task_local! {
    static DIAGNOSTIC_TURN: std::cell::RefCell<Option<DiagnosticQueueTurn>>;
}

pub fn next_diagnostic_worker_seq() -> u64 {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQUENCE.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

/// A cached lookup only. Never register/canonicalize a store or issue SQL for
/// observability; missing registry data remains explicitly unknown.
pub fn diagnostic_store_hash(pool: &sqlx::PgPool) -> Option<String> {
    pool_store_identity(pool).map(|store| trace_item_id(&store))
}

pub async fn diagnostic_worker_scope<F: Future>(future: F) -> F::Output {
    diagnostic_queue_scope(None, future).await
}

pub async fn diagnostic_queue_scope<F: Future>(trace: Option<DiagnosticQueueTurn>, future: F) -> F::Output {
    DIAGNOSTIC_TURN.scope(std::cell::RefCell::new(trace), future).await
}

pub fn diagnostic_queue_turn() -> Option<DiagnosticQueueTurn> {
    DIAGNOSTIC_TURN.try_with(|cell| cell.borrow().clone()).ok().flatten()
}

pub fn trace_queue_event(event: &'static str, reason: &'static str, outcome: &'static str) {
    let turn = diagnostic_queue_turn();
    tracing::trace!(target: "chainworks_queue_diagnostic",
        diagnostic_event = event, event_version = 1,
        worker_seq = turn.as_ref().map(|t| t.worker_seq),
        turn_seq = turn.as_ref().map(|t| t.turn_seq),
        queue_family_seq = turn.as_ref().map(|t| t.queue_family_seq),
        store_hash = turn.as_ref().and_then(|t| t.store_hash.as_deref()).unwrap_or("unknown"),
        event_mono_us = trace_mono_us(), reason, outcome,
        "Queue turn diagnostic");
}

/// This guard carries plain trace values across awaits. It never owns a permit,
/// cancellation token, span-enter guard or any asynchronous runtime owner.
pub struct DiagnosticTurnGuard {
    trace: DiagnosticQueueTurn,
    finished: bool,
}
impl DiagnosticTurnGuard {
    pub fn enter(trace: DiagnosticQueueTurn) -> Self {
        let _ = DIAGNOSTIC_TURN.try_with(|cell| *cell.borrow_mut() = Some(trace.clone()));
        trace_queue_event("turn_enter", "none", "none");
        Self { trace, finished: false }
    }
    pub fn finish(&mut self, outcome: &'static str) {
        trace_queue_event("turn_result", "none", outcome);
        self.finished = true;
    }
}
impl Drop for DiagnosticTurnGuard {
    fn drop(&mut self) {
        if !self.finished {
            // This is a cancelled/incomplete turn, never a successful exit or
            // a claim that physical SQL/owner work has drained.
            tracing::trace!(target: "chainworks_queue_diagnostic",
                diagnostic_event = "turn_aborted", event_version = 1,
                worker_seq = self.trace.worker_seq, turn_seq = self.trace.turn_seq,
                queue_family_seq = self.trace.queue_family_seq,
                store_hash = self.trace.store_hash.as_deref().unwrap_or("unknown"),
                event_mono_us = trace_mono_us(), outcome = "aborted",
                "Queue turn diagnostic");
        }
        let _ = DIAGNOSTIC_TURN.try_with(|cell| {
            let mut current = cell.borrow_mut();
            if current.as_ref().is_some_and(|turn| turn.worker_seq == self.trace.worker_seq
                && turn.turn_seq == self.trace.turn_seq) { *current = None; }
        });
    }
}

impl WriteOwner {
    pub(crate) fn confirm_transition_export(&self, receipt: String) -> anyhow::Result<()> {
        anyhow::ensure!(self.0.transition_export.get_or_init(|| receipt.clone()) == &receipt,
                       "transition_export_identity_changed");
        Ok(())
    }

    fn new(key: ClaimKey, runs: Vec<String>) -> Self {
        let owner = Self(Arc::new(State {
            key: key.clone(),
            runs,
            active: AtomicUsize::new(0),
            transition_export: OnceLock::new(),
            changed: Notify::new(),
            cancel: CancellationToken::new(),
        }));
        LIVE.get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(key, Arc::downgrade(&owner.0));
        owner
    }
    pub fn key(&self) -> &ClaimKey {
        &self.0.key
    }
    pub fn permit(&self) -> OwnerPermit {
        self.0.active.fetch_add(1, Ordering::AcqRel);
        OwnerPermit(self.clone())
    }
    pub fn cancel(&self) {
        self.0.cancel.cancel();
    }
    pub fn cancelled(&self) -> bool {
        self.0.cancel.is_cancelled()
    }
    pub fn drained(&self) -> bool {
        self.0.active.load(Ordering::Acquire) == 0
    }
    pub async fn wait_drained(&self) {
        self.wait_at_most(0).await;
    }
    pub async fn wait_children(&self) {
        self.wait_at_most(1).await;
    }
    async fn wait_at_most(&self, n: usize) {
        loop {
            let changed = self.0.changed.notified();
            if self.0.active.load(Ordering::Acquire) <= n {
                return;
            }
            changed.await;
        }
    }
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        CURRENT.scope(self.clone(), future).await
    }
}

/// The permit is moved into the actual child worker, never into its awaiting
/// caller. Aborting that caller therefore cannot falsely report the child gone.
pub struct OwnerContext {
    owner: WriteOwner,
    _permit: OwnerPermit,
}
pub fn capture_current() -> Option<OwnerContext> {
    CURRENT
        .try_with(|owner| OwnerContext {
            owner: owner.clone(),
            _permit: owner.permit(),
        })
        .ok()
}
/// Retain the exact task owner through detached PostgreSQL commit work.
/// A claim from a different store cannot authorize a transition.
pub(crate) fn active_advance(pool: &sqlx::PgPool) -> anyhow::Result<Option<WriteOwner>> {
    let Ok(owner) = CURRENT.try_with(Clone::clone) else { return Ok(None) };
    anyhow::ensure!(
        pool_store_identity(pool).as_ref() == Some(&owner.key().store)
            && !owner.cancelled() && !owner.drained(),
        "inactive_advance_owner"
    );
    Ok(Some(owner))
}
pub async fn with_context<F: Future>(context: Option<OwnerContext>, future: F) -> F::Output {
    match context {
        Some(context) => context.owner.scope(future).await,
        None => future.await,
    }
}
pub(super) fn cancellation() -> CancellationToken {
    CURRENT
        .try_with(|owner| owner.0.cancel.child_token())
        .unwrap_or_else(|_| {
            super::CANCELLATION_TOKEN
                .try_with(Clone::clone)
                .unwrap_or_default()
        })
}
pub(super) fn track_work(work: WriteWork) -> WriteWork {
    let Some(context) = capture_current() else {
        return work;
    };
    Box::new(move |pool, cancel| {
        Box::pin(async move {
            if context.owner.cancelled() {
                anyhow::bail!("advance_owner_cancelled");
            }
            with_context(Some(context), work(pool, cancel)).await
        })
    })
}

pub struct AdvanceClaim {
    pub owner: WriteOwner,
    pub claimed_at: DateTime<Utc>,
    root: Mutex<Option<OwnerPermit>>,
}
impl AdvanceClaim {
    pub fn take_root(&self) -> OwnerPermit {
        self.root
            .lock()
            .unwrap()
            .take()
            .expect("advance claim adopted twice")
    }
}
#[derive(Clone, Default)]
pub struct AdvanceClaims(Arc<Mutex<HashMap<ClaimKey, Arc<AdvanceClaim>>>>);
impl AdvanceClaims {
    pub async fn capture<F: Future>(&self, future: F) -> F::Output {
        CLAIMS.scope(self.clone(), future).await
    }
    pub fn find(&self, item_id: &str, attempt: i64) -> Option<Arc<AdvanceClaim>> {
        self.0
            .lock()
            .unwrap()
            .values()
            .find(|claim| {
                claim.owner.key().item_id == item_id && claim.owner.key().attempt == attempt
            })
            .cloned()
    }
    pub fn all(&self) -> Vec<Arc<AdvanceClaim>> {
        self.0.lock().unwrap().values().cloned().collect()
    }
    pub fn remove(&self, key: &ClaimKey) {
        self.0.lock().unwrap().remove(key);
    }
    /// Remove only this exact reservation, never a later owner of the same key.
    pub fn remove_if_same(&self, key: &ClaimKey, expected: &Arc<AdvanceClaim>) -> bool {
        let mut claims = self.0.lock().unwrap();
        if claims.get(key).is_some_and(|actual| Arc::ptr_eq(actual, expected)) {
            claims.remove(key);
            true
        } else {
            false
        }
    }
}
pub struct ClaimReservation {
    claims: AdvanceClaims,
    key: ClaimKey,
    claim: Weak<AdvanceClaim>,
    committed: bool,
}
impl ClaimReservation {
    pub fn commit(mut self) {
        self.committed = true;
    }
    pub(crate) fn owns_claim(&self, claim: &Arc<AdvanceClaim>) -> bool {
        self.claim.ptr_eq(&Arc::downgrade(claim))
    }
}
impl Drop for ClaimReservation {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(claim) = self.claim.upgrade() {
                self.claims.remove_if_same(&self.key, &claim);
            }
        }
    }
}
/// Called inside the claim transaction before COMMIT, closing the gap between a
/// durable running row and registration of the future that owns it.
pub fn capturing_claims() -> bool {
    CLAIMS.try_with(|_| true).unwrap_or(false)
}
pub fn reserve_claim(
    store: &str,
    item_id: &str,
    attempt: i64,
    runs: Vec<String>,
) -> Option<ClaimReservation> {
    CLAIMS
        .try_with(|claims| {
            let key = ClaimKey {
                store: store.into(),
                item_id: item_id.into(),
                attempt,
            };
            let owner = WriteOwner::new(key.clone(), runs);
            let root = owner.permit();
            let claim = Arc::new(AdvanceClaim {
                owner,
                claimed_at: Utc::now(),
                root: Mutex::new(Some(root)),
            });
            claims.0.lock().unwrap().insert(key.clone(), claim.clone());
            ClaimReservation {
                claims: claims.clone(),
                key,
                claim: Arc::downgrade(&claim),
                committed: false,
            }
        })
        .ok()
}
/// A live owner survives status changes until every producer and physical write
/// has stopped. Admission uses this in addition to the persisted running rows.
pub fn live_snapshot(store: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut ids = HashSet::new();
    let mut runs = HashSet::new();
    LIVE.get_or_init(Default::default)
        .lock()
        .unwrap()
        .retain(|_, weak| {
            let Some(state) = weak.upgrade() else {
                return false;
            };
            if Some(state.key.store.as_str()) == store && state.active.load(Ordering::Acquire) > 0 {
                ids.insert(state.key.item_id.clone());
                runs.extend(state.runs.iter().cloned());
            }
            true
        });
    (ids.into_iter().collect(), runs.into_iter().collect())
}
/// Recovery and unfenced callers may not rewrite a live owner. The owner itself
/// must match the exact durable attempt, including after any external requeue.
// Only the producer that actually confirmed the export can record it
// alongside a subsequent domain failure. A watchdog has no such proof.
pub(crate) fn transition_export(store: Option<&str>, item_id: &str, attempt: i64) -> Option<String> {
    CURRENT.try_with(|owner| {
        let key = owner.key();
        if key.item_id != item_id || key.attempt != attempt || Some(key.store.as_str()) != store {
            return None;
        }
        owner.0.transition_export.get().cloned()
    }).ok().flatten()
}

pub fn may_mutate(store: Option<&str>, item_id: &str, attempt: i64) -> bool {
    if let Ok(key) = CURRENT.try_with(|owner| owner.key().clone()) {
        if key.item_id == item_id && Some(key.store.as_str()) == store {
            return key.attempt == attempt;
        }
    }
    !LIVE
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .iter()
        .any(|(key, state)| {
            key.item_id == item_id
                && store.is_none_or(|store| key.store == store)
                && state
                    .upgrade()
                    .is_some_and(|s| s.active.load(Ordering::Acquire) > 0)
        })
}

pub(super) fn needs_store_identity() -> bool {
    CURRENT.try_with(|_| true).unwrap_or(false)
        || CLAIMS.try_with(|_| true).unwrap_or(false)
        || LIVE
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .values()
            .any(|owner| {
                owner
                    .upgrade()
                    .is_some_and(|state| state.active.load(Ordering::Acquire) > 0)
            })
}
pub(crate) fn pool_store_identity(pool: &sqlx::PgPool) -> Option<String> {
    crate::session_store::get(pool).map(|store| store.id.clone())
}

pub(super) async fn stamp_store(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, expected: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!(crate::session_store::connection::identity(tx).await? == expected,
        "execution_owner_changed");
    Ok(())
}

pub async fn connection_store(conn: &mut sqlx::PgConnection) -> anyhow::Result<Option<String>> {
    Ok(Some(crate::session_store::connection::identity(conn).await?))
}

/// A dedicated projection producer may be detached from its aborted caller.
/// Cancel its async waits as well, while the separate writer permits continue
/// to retain any operation that had already started in the writer.
pub async fn with_cancellable_context<F, T>(
    context: Option<OwnerContext>,
    future: F,
) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>>,
{
    let Some(context) = context else {
        return future.await;
    };
    let owner = context.owner.clone();
    let cancel = owner.0.cancel.clone();
    owner
        .scope(async move {
            let _producer = context;
            tokio::select! {
                biased;
                _=cancel.cancelled()=>anyhow::bail!("advance_owner_cancelled"),
                result=future=>result,
            }
        })
        .await
}

#[cfg(test)]
#[path = "owner_trace_tests.rs"]
mod diagnostic_tests;
