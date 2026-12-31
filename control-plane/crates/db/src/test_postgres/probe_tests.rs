//! Tests share one server and its tables. A test may hold a table in an open
//! transaction and use the same table through a second connection. A probe
//! that queues for the whole table between the two stops both of them.
use super::{change_shared_table, registered, server, WriteProbe};
use crate::review_storage::REMOTE_DEADLINE;
use anyhow::{Context, Result};
use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// A table of this test alone, so that it cannot disturb its neighbours.
async fn table(server: &PgPool) -> Result<&'static str> {
    let name = format!("shared_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE TABLE public.{name}(store_id text)")))
        .execute(server)
        .await?;
    Ok(name.leak())
}

async fn triggers(server: &PgPool, table: &str) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM pg_trigger WHERE tgrelid=$1::regclass")
        .bind(format!("public.{table}"))
        .fetch_one(server)
        .await?)
}

/// Return once a change of the table waits for this open transaction.
async fn queued(server: &PgPool, holder: &mut Transaction<'_, Postgres>) -> Result<()> {
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut **holder).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE NOT granted AND $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(server)
        .await?
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the probe never waited for the table")?
}

#[tokio::test]
async fn a_probe_that_waits_to_be_removed_does_not_stop_a_neighbour() -> Result<()> {
    let (pool, server) = (registered("").await?, server().await?);
    let table = table(&server).await?;
    let probe = WriteProbe::install(&pool, table, "INSERT", "true", "NULL").await?;
    let read = format!("SELECT count(*) FROM public.{table}");
    let mut open = server.begin().await?;
    sqlx::query(AssertSqlSafe(read.clone())).execute(&mut *open).await?;

    let removal = tokio::spawn(probe.remove());
    queued(&server, &mut open).await?;
    let second = tokio::time::timeout(
        REMOTE_DEADLINE,
        sqlx::query(AssertSqlSafe(read)).execute(&server),
    )
    .await;
    assert_eq!(triggers(&server, table).await?, 1, "removed under an open transaction");
    open.rollback().await?;
    removal.await??;

    second.context("the neighbour waited behind the probe")??;
    assert_eq!(triggers(&server, table).await?, 0);
    sqlx::raw_sql(AssertSqlSafe(format!("DROP TABLE public.{table}"))).execute(&server).await?;
    Ok(())
}

#[tokio::test]
async fn a_probe_that_waits_to_be_installed_does_not_stop_a_neighbour() -> Result<()> {
    let (pool, server) = (registered("").await?, server().await?);
    let table = table(&server).await?;
    let write = format!("INSERT INTO public.{table} VALUES ('neighbour')");
    let mut open = server.begin().await?;
    sqlx::query(AssertSqlSafe(write.clone())).execute(&mut *open).await?;

    let installing = tokio::spawn(async move {
        WriteProbe::install(&pool, table, "INSERT", "true", "NULL").await
    });
    queued(&server, &mut open).await?;
    let second = tokio::time::timeout(
        REMOTE_DEADLINE,
        sqlx::query(AssertSqlSafe(write)).execute(&server),
    )
    .await;
    assert_eq!(triggers(&server, table).await?, 0, "installed under an open transaction");
    open.commit().await?;
    let probe = installing.await??;

    second.context("the neighbour waited behind the probe")??;
    assert_eq!(triggers(&server, table).await?, 1);
    probe.remove().await?;
    sqlx::raw_sql(AssertSqlSafe(format!("DROP TABLE public.{table}"))).execute(&server).await?;
    Ok(())
}

#[tokio::test]
async fn a_change_that_cannot_succeed_is_reported_and_not_repeated() -> Result<()> {
    let server = server().await?;
    let change = change_shared_table(&server, "DROP TABLE public.no_such_table");
    let error = tokio::time::timeout(Duration::from_secs(5), change)
        .await
        .context("a wrong statement was repeated")?
        .unwrap_err();
    assert!(error.to_string().contains("no_such_table"), "{error}");
    Ok(())
}
