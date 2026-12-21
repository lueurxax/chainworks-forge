//! Bounded background owner for local review-data normalization.
//! Each component owns its transactional cursor and preserves mismatches.
use crate::repos::{
    review_context::{accepted_list_normalization, reviewer_assignments},
    review_source_access,
};
use sqlx::PgPool;
use std::time::Duration;
use tokio::sync::watch;

const INTER_BATCH: Duration = Duration::from_millis(100);
const ERROR_BACKOFF: Duration = Duration::from_secs(1);

async fn wait(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! {
        biased;
        changed = shutdown.changed() => changed.is_err() || *shutdown.borrow(),
        _ = tokio::time::sleep(duration) => false,
    }
}

/// Runs outside startup and the request path. It finishes after both durable
/// cursors converge; fresh writes already use normalized representations.
/// Shutdown lets the current bounded transaction finish, then stops scheduling.
pub async fn run_worker(pool: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut list_complete = false;
    let mut assignments_complete = false;
    let mut list_turn = true;
    loop {
        if *shutdown.borrow() || shutdown.has_changed().is_err() {
            return;
        }
        match review_source_access::store_quarantined(&pool).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(_) => {
                tracing::warn!(
                    operation = "local_normalization",
                    "Normalization paused because storage is unavailable"
                );
                if wait(&mut shutdown, ERROR_BACKOFF).await {
                    return;
                }
                continue;
            }
        }
        let failed = if !list_complete && (list_turn || assignments_complete) {
            list_turn = false;
            match accepted_list_normalization::step(&pool, 1).await {
                Ok(progress) => {
                    list_complete = progress.complete;
                    if progress.held > 0 {
                        tracing::warn!(
                            operation = "accepted_list",
                            held = progress.held,
                            "Normalization retained unverifiable original data"
                        );
                    }
                    false
                }
                Err(_) => {
                    tracing::warn!(
                        operation = "accepted_list",
                        "Normalization batch failed; the durable cursor will be retried"
                    );
                    true
                }
            }
        } else {
            list_turn = true;
            match reviewer_assignments::normalize_queued_assignments(&pool, 16).await {
                Ok(progress) => {
                    assignments_complete = progress.done;
                    if progress.retained > 0 {
                        tracing::warn!(
                            operation = "reviewer_assignments",
                            retained = progress.retained,
                            "Normalization retained unverifiable original data"
                        );
                    }
                    false
                }
                Err(_) => {
                    tracing::warn!(
                        operation = "reviewer_assignments",
                        "Normalization batch failed; the durable cursor will be retried"
                    );
                    true
                }
            }
        };
        if list_complete && assignments_complete {
            tracing::info!(
                operation = "local_normalization",
                "Review data normalization cursors completed"
            );
            return;
        }
        if wait(
            &mut shutdown,
            if failed { ERROR_BACKOFF } else { INTER_BATCH },
        )
        .await
        {
            return;
        }
    }
}

#[cfg(test)]
#[path = "local_normalization_tests.rs"]
mod tests;
