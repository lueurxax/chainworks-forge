//! Scope observations to one adapter invocation, including nested live-session
//! prompts. Transport and engine do not share a global "current" execution.
use crate::UsageSnapshot;
use async_trait::async_trait;
use std::{future::Future, sync::Arc};

#[derive(Clone, Copy)]
pub enum SendEvidence {
    /// The complete provider request was written and flushed.
    Flushed,
    /// An adapter that owns execution supplied prompt timing, tokens, cost or a send receipt.
    AdapterResult,
}

#[async_trait]
pub trait PromptObserver: Send + Sync {
    fn sending(&self);
    async fn sent(&self, evidence: SendEvidence);
    async fn received_usage(&self, cumulative: &UsageSnapshot) -> anyhow::Result<()>;
    fn finished(&self);
}

tokio::task_local! { static OBSERVER: Arc<dyn PromptObserver>; }

pub async fn with_observer<F: Future>(
    observer: Arc<dyn PromptObserver>,
    operation: F,
) -> F::Output {
    OBSERVER.scope(observer, operation).await
}

pub(crate) fn sending() {
    let _ = OBSERVER.try_with(|o| o.sending());
}
pub(crate) async fn sent(evidence: SendEvidence) {
    if let Ok(observer) = OBSERVER.try_with(Arc::clone) {
        observer.sent(evidence).await;
    }
}
pub(crate) async fn received_usage(snapshot: &UsageSnapshot) -> anyhow::Result<()> {
    if let Ok(observer) = OBSERVER.try_with(Arc::clone) {
        observer.received_usage(snapshot).await?;
    }
    Ok(())
}
pub(crate) fn finished() {
    let _ = OBSERVER.try_with(|o| o.finished());
}
