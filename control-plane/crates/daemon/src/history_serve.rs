//! Serve retained, source-authorized history while migration 128 holds all
//! production work. Only the shared writer for guarded access audits and page
//! captures is registered. Recovery, provider execution and projections stay idle.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use auth::{boundary::BoundaryPolicy, LivePrincipalSource, PrincipalTable};
use daemon::packaging::{self, DaemonMode, ModePaths};
use db::repos::review_source_access::UNCONFINED_PROVIDER_SOURCE_CONFLICT;
use domain::lifecycle::{DaemonLifecycleState, DegradedKind};
use engine::command_handler::CommandHandler;
use engine::event_bus::EventSender;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::types::session::P046LivePrincipalHandle;
use mcp_server::server::McpServer;
use sqlx::SqlitePool;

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

pub(super) async fn serve(
    pool: SqlitePool,
    paths: &ModePaths,
    principals: PrincipalTable,
    boundary: Arc<BoundaryPolicy>,
    reporter: LifecycleReporter,
    events: EventSender,
    build_sha: &str,
) -> Result<()> {
    let commands = Arc::new(
        CommandHandler::new(pool.clone(), events.clone(), WorkQueue::new(pool.clone()))
            .with_boundary_policy(boundary.clone()),
    );
    let writer = commands.db_writer();
    db::writer::register_shared_writer(&pool, writer.clone()).await?;
    let reader = daemon::review_storage::spawn_history_reader(pool.clone(), paths.mode);
    let mcp = Arc::new(McpServer::new_with_storage_writer_and_boundary_policy(
        pool.clone(),
        commands.clone(),
        principals.clone(),
        writer.heartbeat.clone(),
        boundary.clone(),
    ));
    let live_principals = mcp.live_principal_source();
    reporter.raise_degraded(
        DegradedKind::BackgroundExecutorStalled,
        UNCONFINED_PROVIDER_SOURCE_CONFLICT,
    );
    reporter.set_state(DaemonLifecycleState::Degraded);
    tracing::warn!(
        reason = UNCONFINED_PROVIDER_SOURCE_CONFLICT,
        "serving retained history; execution is held"
    );

    let result = if paths.mode == DaemonMode::Mcp {
        let reload = reload_principals(paths.principals_path.clone(), live_principals, None);
        let result = mcp.run_stdio().await;
        reload.abort();
        result
    } else {
        let (schema, subscription_principals) =
            graphql_server::schema::build_schema_with_storage_writer_boundary_policy_and_handle(
                pool,
                commands,
                events,
                principals.clone(),
                reporter.clone(),
                writer.heartbeat.clone(),
                boundary,
            );
        let reload = reload_principals(
            paths.principals_path.clone(),
            live_principals.clone(),
            Some(subscription_principals),
        );
        let (listener, port) = packaging::bind_with_fallback(paths).await?;
        packaging::write_daemon_endpoint_snapshot(paths, std::process::id(), port, build_sha)?;
        let result = graphql_server::server::serve_with_listener_until_with_live_principal_source(
            schema,
            listener,
            mcp_server::http::routes(mcp),
            principals,
            live_principals,
            reporter,
            super::wait_for_shutdown_signal(),
        )
        .await
        .map_err(anyhow::Error::from);
        reload.abort();
        result
    };
    reader.abort();
    writer.shutdown().await;
    result
}
