// boundary-no-op: paired API tests share database setup and exercise their original transport and authorization paths.
use std::sync::Arc;

mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

pub(crate) async fn test_pool() -> sqlx::PgPool {
    let pool = pg_fixture::open("")
        .await
        .expect("isolated PostgreSQL owner");
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .expect("register shared DbWriter for test pool");
    pool
}
