use std::{path::PathBuf,time::Duration};
use auth::{LivePrincipalSource,PrincipalTable};
use graphql_server::types::session::P046LivePrincipalHandle;

pub(super) fn reload_principals(
    path: PathBuf,
    mcp: LivePrincipalSource,
    subscriptions: Option<P046LivePrincipalHandle>,
) -> tokio::task::JoinHandle<()> {
    let interval = std::env::var("CHAINWORKS_PRINCIPALS_RELOAD_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            match PrincipalTable::load_or_bootstrap(&path) {
                Ok(table) => {
                    mcp.update(table.clone());
                    if let Some(handle) = &subscriptions {
                        handle.update(table).await;
                    }
                }
                Err(error) => {
                    mcp.mark_unavailable();
                    if let Some(handle) = &subscriptions {
                        handle.mark_unavailable().await;
                    }
                    tracing::warn!(%error, "principal reload failed; live authorization unavailable");
                }
            }
        }
    })
}
