// boundary-no-op: paired API tests share database setup and exercise their original transport and authorization paths.
use std::sync::Arc;

use db::pool::create_pool;

pub(crate) async fn test_pool() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}
