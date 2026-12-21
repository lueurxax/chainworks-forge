use anyhow::Result;
use db::repos::execution_source_scopes::ScopeController;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// Acknowledges only a native cleanup success. Shutdown waits for the bounded
/// in-flight operation; interruption leaves the durable obligation pending.
pub async fn run_source_cleanup(
    controller: Arc<ScopeController>,
    mut shutdown: watch::Receiver<bool>,
) {
    while !*shutdown.borrow() && shutdown.has_changed().is_ok() {
        let delay = match cleanup_batch(&controller, &shutdown).await {
            Ok(None) => return,
            Ok(Some(delay)) => delay,
            Err(_) => {
                tracing::warn!(
                    operation = "execution_source_cleanup",
                    "Source cleanup retry deferred"
                );
                Duration::from_secs(30)
            }
        };
        tokio::select! {
            _ = shutdown.changed() => { if *shutdown.borrow() || shutdown.has_changed().is_err() { return; } }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

async fn cleanup_batch(
    controller: &ScopeController,
    shutdown: &watch::Receiver<bool>,
) -> Result<Option<Duration>> {
    let mut next = None;
    for row in controller.pending_creations().await? {
        if *shutdown.borrow() {
            return Ok(None);
        }
        let wait = row
            .next_attempt_at
            .saturating_sub(chrono::Utc::now().timestamp());
        if wait > 0 {
            next.get_or_insert(Duration::from_secs(wait.min(64) as u64));
            break;
        }
        let complete = match (
            row.lifetime_label.parse(),
            row.custody_key.as_slice().try_into(),
        ) {
            (Ok(label), Ok(key)) => acp::source_confinement::reconcile_source_creation(
                &row.scope_id,
                label,
                &row.runtime_root,
                &row.controller_identity_json,
                key,
            )
            .await
            .is_ok(),
            _ => false,
        };
        controller.finish_creation_cleanup(&row, complete).await?;
        next = Some(Duration::from_millis(100));
    }
    let rows = controller.pending_cleanup().await?;
    if rows.is_empty() {
        return Ok(next);
    }
    for row in rows {
        if *shutdown.borrow() {
            return Ok(None);
        }
        let wait = row
            .next_attempt_at
            .saturating_sub(chrono::Utc::now().timestamp());
        if wait > 0 {
            let delay = Duration::from_secs(wait.min(64) as u64);
            return Ok(Some(next.map_or(delay, |d| d.min(delay))));
        }
        let complete = match &row.manifest_json {
            Some(manifest) => {
                acp::source_confinement::reconcile_source_cleanup(manifest.as_bytes())
                    .await
                    .is_ok()
            }
            None => false,
        };
        controller.finish_cleanup(&row, complete).await?;
    }
    Ok(Some(Duration::from_millis(100)))
}
