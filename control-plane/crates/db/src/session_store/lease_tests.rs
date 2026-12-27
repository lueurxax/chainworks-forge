use super::settled;
use anyhow::Result;
use sqlx::{postgres::PgPoolOptions, PgPool, Row, Transaction};
use std::future::{poll_fn, Future};
use std::task::Poll;

async fn one_session() -> Result<PgPool> {
    crate::pg_fixture::server_with(settled(PgPoolOptions::new()).max_connections(1)).await
}

/// Drop BEGIN after it was sent and before SQLx has read the reply.
async fn abandon_begin(pool: &PgPool) -> Result<()> {
    let mut begin = Transaction::begin(pool.acquire().await?, None);
    let sent = poll_fn(|cx| Poll::Ready(begin.as_mut().poll(cx).is_pending())).await;
    anyhow::ensure!(sent, "BEGIN finished before it could be abandoned");
    Ok(())
}

async fn in_transaction(pool: &PgPool) -> Result<bool> {
    Ok(sqlx::raw_sql("SELECT transaction_timestamp()<>statement_timestamp()")
        .fetch_one(pool)
        .await?
        .try_get(0)?)
}

#[tokio::test]
async fn an_abandoned_begin_never_reaches_the_next_borrower() -> Result<()> {
    let pool = one_session().await?;
    for _ in 0..8 {
        abandon_begin(&pool).await?;
        anyhow::ensure!(!in_transaction(&pool).await?, "borrowed an open transaction");
    }
    Ok(())
}

#[tokio::test]
async fn an_ordinary_release_keeps_the_same_session() -> Result<()> {
    let pool = one_session().await?;
    let pid = || async { sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&pool).await };
    let first = pid().await?;
    // Both explicit ends and an implicit rollback leave a reusable session.
    pool.begin().await?.commit().await?;
    pool.begin().await?.rollback().await?;
    drop(pool.begin().await?);
    anyhow::ensure!(first == pid().await?, "a settled session was discarded");
    Ok(())
}
