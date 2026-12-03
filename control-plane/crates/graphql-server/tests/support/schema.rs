use engine::{
    command_handler::CommandHandler, event_bus, lifecycle_reporter::LifecycleReporter,
    work_queue::WorkQueue,
};
use graphql_server::schema::{build_schema, AppSchema};
use std::sync::Arc;

pub(crate) fn make_schema(pool: sqlx::SqlitePool) -> AppSchema {
    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    build_schema(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events),
    )
}
