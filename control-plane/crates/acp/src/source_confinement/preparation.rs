//! Keep process inventory, package inspection and hashing off the Tokio scheduler.
use anyhow::{Context, Result};
use tokio::sync::Semaphore;

static PREPARATIONS: Semaphore = Semaphore::const_new(4);

pub(super) async fn run<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    run_with_budget(&PREPARATIONS, operation).await
}

async fn run_with_budget<T: Send + 'static>(
    budget: &'static Semaphore,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = budget
        .acquire()
        .await
        .context("source_preparation_shutdown")?;
    tokio::task::spawn_blocking(move || {
        // Cancellation drops the waiter, but the job retains its permit until
        // inspection exits. The caller alone owns the continuation that spawns.
        let _permit = permit;
        operation()
    })
    .await
    .context("source_preparation_interrupted")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_bounds_inflight_work_and_drops_spawn_continuation() {
        static BUDGET: Semaphore = Semaphore::const_new(1);
        let continued = Arc::new(AtomicBool::new(false));
        let flag = continued.clone();
        let caller = std::thread::current().id();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (leave, wait) = std::sync::mpsc::channel();
        let job = tokio::spawn(async move {
            run_with_budget(&BUDGET, move || {
                assert_ne!(std::thread::current().id(), caller);
                entered.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5))?;
                Ok(())
            })
            .await
            .unwrap();
            flag.store(true, Ordering::SeqCst);
        });
        started.await.unwrap();
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert_eq!(BUDGET.available_permits(), 0);
        let queued = tokio::spawn(run_with_budget(&BUDGET, || -> Result<()> {
            panic!("cancelled queued preparation ran")
        }));
        tokio::task::yield_now().await;
        queued.abort();
        assert!(queued.await.unwrap_err().is_cancelled());
        leave.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), run_with_budget(&BUDGET, || Ok(())))
            .await
            .unwrap()
            .unwrap();
        assert!(!continued.load(Ordering::SeqCst));
    }
}
