// boundary-no-op: paired API tests share database setup and exercise their original transport and authorization paths.
pub(crate) async fn test_pool() -> sqlx::PgPool {
    db::test_postgres::registered_pool().await
}
