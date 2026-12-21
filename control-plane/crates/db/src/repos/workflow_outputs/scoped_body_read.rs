//! Keep the physical lifetime of an execution-scoped body read on its operation lease.
use anyhow::Result;
use std::{future::Future, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

tokio::task_local! { static OWNER: Arc<OwnedSemaphorePermit>; }
static NATIVE_FILE_SLOTS: Semaphore = Semaphore::const_new(4);

pub async fn with_owner<F: Future>(owner: Arc<OwnedSemaphorePermit>, work: F) -> F::Output {
    OWNER.scope(owner, work).await
}
pub(super) fn owner() -> Option<Arc<OwnedSemaphorePermit>> {
    OWNER.try_with(Arc::clone).ok()
}
/// Ordinary native readers retain their original synchronous execution. With a
/// scoped owner only the physical call moves off scheduler. Both budgets follow
/// the syscall even when the requesting future has reached its deadline.
pub async fn native_file<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let Some(owner) = owner() else { return work() };
    let budget = NATIVE_FILE_SLOTS
        .try_acquire()
        .map_err(|_| anyhow::anyhow!("source_file_budget"))?;
    tokio::task::spawn_blocking(move || {
        let _leases = (budget, owner);
        work()
    })
    .await?
}
