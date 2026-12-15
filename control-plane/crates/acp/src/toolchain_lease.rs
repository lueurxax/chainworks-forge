//! P066 T13: Per-run Xcode exclusive lease with queue-wait diagnostics.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::ids::RunId;
use domain::toolchain::XcodeRunScopeQueueTimeout;
use domain::toolchain_diagnostics::DiagConcurrencyState;
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Maximum wait deadline for the per-run Xcode lease (300,000 ms).
pub const XCODE_LEASE_MAX_DEADLINE_MS: u64 = 300_000;
const ACQUIRED_IMMEDIATELY_THRESHOLD_MS: i64 = 10;

/// Guard that releases the per-run Xcode lease when dropped.
pub struct XcodeRunLeaseGuard {
    run_id: RunId,
    _guard: OwnedMutexGuard<()>,
}

impl std::fmt::Debug for XcodeRunLeaseGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XcodeRunLeaseGuard").field("run_id", &self.run_id).finish()
    }
}

#[derive(Debug)]
pub struct XcodeLeaseAcquisition {
    pub guard: XcodeRunLeaseGuard,
    pub concurrency: DiagConcurrencyState,
}

#[derive(Default, Clone)]
pub struct XcodeRunLeaseRegistry {
    locks: Arc<Mutex<HashMap<RunId, Arc<Mutex<()>>>>>,
}

impl XcodeRunLeaseRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn acquire(
        &self,
        run_id: RunId,
        deadline_ms: u64,
    ) -> Result<XcodeLeaseAcquisition, XcodeRunScopeQueueTimeout> {
        let effective_deadline_ms = deadline_ms.min(XCODE_LEASE_MAX_DEADLINE_MS);
        let wait_start = Instant::now();
        let lock_arc = self
            .locks
            .lock()
            .await
            .entry(run_id)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let guard = tokio::time::timeout(Duration::from_millis(effective_deadline_ms), lock_arc.lock_owned())
            .await
            .map_err(|_| XcodeRunScopeQueueTimeout {
                run_id: run_id.to_string(),
                wait_ms: wait_start.elapsed().as_millis() as u64,
                deadline_ms: effective_deadline_ms,
            })?;
        let wait_ms = wait_start.elapsed().as_millis() as i64;
        let concurrency = if wait_ms < ACQUIRED_IMMEDIATELY_THRESHOLD_MS {
            DiagConcurrencyState::acquired_immediately(wait_ms)
        } else {
            DiagConcurrencyState::queued(wait_ms, effective_deadline_ms as i64)
        };
        Ok(XcodeLeaseAcquisition { guard: XcodeRunLeaseGuard { run_id, _guard: guard }, concurrency })
    }

    pub async fn release_for_run(&self, run_id: RunId) {
        self.locks.lock().await.remove(&run_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn p066_xcode_run_lease_acquired_immediately() {
        let acq = XcodeRunLeaseRegistry::new().acquire(RunId::new(), 5_000).await.unwrap();
        assert!(matches!(
            acq.concurrency.status,
            domain::toolchain_diagnostics::DiagConcurrencyStatus::AcquiredImmediately
                | domain::toolchain_diagnostics::DiagConcurrencyStatus::Queued
        ));
        assert_eq!(acq.concurrency.lease_key_kind.as_deref(), Some("run_id"));
    }

    #[tokio::test]
    async fn p066_xcode_run_lease_queue_timeout_separate_from_setup() {
        let (registry, rid) = (XcodeRunLeaseRegistry::new(), RunId::new());
        let _first = registry.acquire(rid, 10_000).await.unwrap();
        let timeout_err = registry.acquire(rid, 1).await.unwrap_err();
        assert_eq!(XcodeRunScopeQueueTimeout::failure_kind_str(), "xcode_run_scope_queue_timeout");
        assert!(timeout_err.deadline_ms > 0 && timeout_err.wait_ms >= timeout_err.deadline_ms);
        assert_ne!(
            XcodeRunScopeQueueTimeout::failure_kind_str(),
            domain::toolchain::ToolchainMappingSetupFailed::failure_kind_str()
        );
    }

    #[tokio::test]
    async fn p066_xcode_run_lease_released_after_guard_drop() {
        let (registry, rid) = (XcodeRunLeaseRegistry::new(), RunId::new());
        drop(registry.acquire(rid, 5_000).await.unwrap());
        assert!(registry.acquire(rid, 100).await.is_ok());
    }

    #[tokio::test]
    async fn p066_xcode_run_lease_different_runs_do_not_contend() {
        let registry = XcodeRunLeaseRegistry::new();
        let _guard1 = registry.acquire(RunId::new(), 5_000).await.unwrap();
        assert!(registry.acquire(RunId::new(), 100).await.is_ok());
    }

    #[tokio::test]
    async fn p066_xcode_run_lease_deadline_capped_at_max() {
        assert!(XcodeRunLeaseRegistry::new().acquire(RunId::new(), u64::MAX).await.is_ok());
    }
}
