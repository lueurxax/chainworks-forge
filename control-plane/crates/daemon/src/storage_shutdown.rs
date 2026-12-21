//! Own the review-storage workers from startup through both daemon shutdown paths.
use super::{DaemonWiring, EX_TEMPFAIL, SHUTDOWN_DRAIN_DEADLINE};
use anyhow::{ensure, Context, Result};
use daemon::review_storage::ExecutionStorage;
use db::review_storage::{
    lifecycle, recovery::cold::continuous, repair, search, validation_prefetch,
};
use sqlx::PgPool;
use std::sync::{Arc, OnceLock};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

#[derive(Clone)]
pub(super) struct StorageStop {
    signal: watch::Sender<bool>,
    deadline: Arc<OnceLock<Instant>>,
}

impl StorageStop {
    pub(super) fn subscribe(&self) -> watch::Receiver<bool> {
        self.signal.subscribe()
    }

    pub(super) fn request(&self) -> Instant {
        *self.deadline.get_or_init(|| {
            let deadline = Instant::now() + SHUTDOWN_DRAIN_DEADLINE;
            self.signal.send_replace(true);
            tracing::info!("Draining review storage workers");
            deadline
        })
    }
}

pub(super) struct StorageWorkers {
    pub(super) stop: StorageStop,
    owners: JoinHandle<Result<Instant>>,
}

impl StorageWorkers {
    pub(super) async fn start(
        pool: &PgPool,
        storage: ExecutionStorage,
        wiring: &DaemonWiring,
    ) -> Result<Self> {
        let (signal, mut stopped) = watch::channel(false);
        let stop = StorageStop {
            signal,
            deadline: Arc::default(),
        };
        storage.install(pool).await?;
        // Never start the archive, a dispatcher or a public listener before
        // the recovered checkpoint has a durable downstream owner.
        db::session_store::start_progress(pool).await?;
        db::repos::human_files::recover_historical_questions(pool).await?;
        let first =
            tokio::time::timeout(std::time::Duration::from_secs(60), continuous::start(pool))
                .await
                .context("backup_window_expired")??;
        let (progress, mut verified) = watch::channel(first);
        let archive = tokio::spawn(continuous::run(pool.clone(), stopped.clone(), progress));
        let archive_stop = stop.clone();
        let mut shutdown = stopped.clone();
        // Keep the watchdog independent of the worker. A stalled I/O or a
        // panicking task must not leave the API serving outside the RPO.
        let watchdog = tokio::spawn(async move {
            loop {
                let deadline = *verified.borrow_and_update() + std::time::Duration::from_secs(60);
                tokio::select! {
                    _=shutdown.wait_for(|done|*done)=>return Ok(()),
                    changed=verified.changed()=>if changed.is_ok() { continue; },
                    _=tokio::time::sleep_until(deadline)=>{}
                }
                if *shutdown.borrow() {
                    return Ok(());
                }
                tracing::error!("execution archive expired, draining the daemon");
                archive_stop.request();
                anyhow::bail!("execution_archive_expired");
            }
        });
        let projector = tokio::spawn(search::run_projector(pool.clone(), stopped.clone()));
        let normalizer = wiring.start_normalization(pool, stopped.clone()).await;
        #[cfg(test)]
        if matches!(wiring, DaemonWiring::StalledBackup) {
            super::storage_shutdown_tests::delay_backup_checkout(pool).await?;
        }
        let lifecycle_pool = pool.clone();
        let lifecycle = tokio::spawn(lifecycle::run_worker(lifecycle_pool, stopped.clone()));
        let repair = repair::start(pool.clone()).await?;
        let pool = pool.clone();
        let owners = tokio::spawn(async move {
            let _ = stopped.wait_for(|done| *done).await;
            let (backend, projection, normalization, lifecycle, repairs, archive, watchdog) = tokio::join!(
                async {
                    let prefetch = validation_prefetch::shutdown(&pool).await;
                    prefetch.context("review storage validation prefetch")
                },
                projector,
                normalizer,
                lifecycle,
                repair.shutdown_checked(),
                archive,
                watchdog,
            );
            backend?;
            projection.context("review storage projector")?;
            normalization.context("review storage normalizer")?;
            lifecycle.context("review storage lifecycle")?;
            repairs.context("review storage repair")?;
            db::session_store::flush(&pool)
                .await
                .context("session intent drain")?;
            db::session_store::flush_execution(&pool)
                .await
                .context("execution receipt drain")?;
            archive.context("execution archive worker")??;
            watchdog.context("execution archive watchdog")??;
            Ok(Instant::now())
        });
        Ok(Self { stop, owners })
    }

    async fn drain(&mut self) -> Result<()> {
        let deadline = self.stop.request();
        // Keep ownership even when the wait expires. Only the supervisor's
        // explicit temporary-failure exit may interrupt the physical worker.
        let completed = tokio::time::timeout_at(deadline, &mut self.owners)
            .await
            .context("review storage workers still active at shutdown deadline")?
            .context("review storage shutdown owner failed")??;
        ensure!(
            completed <= deadline,
            "review storage workers exceeded shutdown deadline"
        );
        Ok(())
    }

    pub(super) async fn drain_or_exit(&mut self) {
        if let Err(error) = self.drain().await {
            tracing::error!(%error, code="review_storage_shutdown_incomplete", exit_code=EX_TEMPFAIL, "Review storage shutdown incomplete");
            std::process::exit(EX_TEMPFAIL);
        }
    }
}
