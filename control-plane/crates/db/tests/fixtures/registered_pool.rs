use std::sync::Arc;

use db::{
    writer::{register_shared_writer, DbWriter},
};

/// A fresh migrated in-memory pool with its own registered write queue.
pub(crate) async fn registered_pool() -> sqlx::PgPool {
    let pool = pg_fixture::open("")
        .await
        .expect("create in-memory test pool");
    let writer = Arc::new(DbWriter::new(pool.clone()));
    register_shared_writer(&pool, writer)
        .await
        .expect("register shared test writer");
    pool
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
