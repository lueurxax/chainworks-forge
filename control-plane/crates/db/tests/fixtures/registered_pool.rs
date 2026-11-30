use std::sync::Arc;

use db::{
    pool::create_pool,
    writer::{register_shared_writer, DbWriter},
};

/// A fresh migrated in-memory pool with its own registered write queue.
pub(crate) async fn registered_pool() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:")
        .await
        .expect("create in-memory test pool");
    let writer = Arc::new(DbWriter::new(pool.clone()));
    register_shared_writer(&pool, writer)
        .await
        .expect("register shared test writer");
    pool
}
