//! Keep the physical lifetime of an execution-scoped body read on its operation lease.
use std::{future::Future, sync::Arc};
use tokio::sync::OwnedSemaphorePermit;

tokio::task_local! { static OWNER: Arc<OwnedSemaphorePermit>; }

pub async fn with_owner<F: Future>(owner: Arc<OwnedSemaphorePermit>, work: F) -> F::Output {
    OWNER.scope(owner, work).await
}
pub(super) fn owner() -> Option<Arc<OwnedSemaphorePermit>> {
    OWNER.try_with(Arc::clone).ok()
}
