/// A fresh migrated in-memory pool with its own registered write queue.
pub(crate) async fn registered_pool() -> sqlx::PgPool {
    pg_fixture::registered("")
        .await
        .expect("create registered in-memory test pool")
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
