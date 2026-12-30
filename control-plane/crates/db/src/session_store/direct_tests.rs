use super::{register_provider, update, write, Mutation};
use crate::{pg_fixture, review_storage::REMOTE_DEADLINE, session_store};
use anyhow::{Context, Result};
use serde_json::json;
use sqlx::PgPool;

const ID: &str = "provider";

async fn registered_provider() -> Result<PgPool> {
    let db = pg_fixture::registered("").await?;
    let run = domain::ids::RunId::new().to_string();
    let added = register_provider(ID, &run, None, "claude", None, true, false);
    anyhow::ensure!(write(&db, vec![added]).await?, "provider was not registered");
    Ok(db)
}

fn exited() -> Mutation {
    update(
        "provider_sessions",
        json!({"provider_session_id":ID,"lifecycle_state":"self_exit_observed"}),
        "lifecycle_state=n.lifecycle_state",
        "",
    )
}

async fn state(db: &PgPool) -> Result<String> {
    let store = session_store::get(db).context("bound owner")?;
    Ok(sqlx::query_scalar(
        "SELECT lifecycle_state FROM public.provider_sessions WHERE store_id=$1 AND provider_session_id=$2",
    )
    .bind(&store.id)
    .bind(ID)
    .fetch_one(&store.pg)
    .await?)
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn p117_pg_gate_deadline_before_commit_is_retryable() -> Result<()> {
    let db = registered_provider().await?;
    let store = session_store::get(&db).context("bound owner")?;
    // Another session delays the row for longer than the whole deadline.
    let mut busy = store.pg.begin().await?;
    sqlx::query("SELECT 1 FROM public.provider_sessions WHERE store_id=$1 FOR UPDATE")
        .bind(&store.id)
        .execute(&mut *busy)
        .await?;
    let error = write(&db, vec![exited()]).await.unwrap_err();
    assert!(format!("{error:#}").contains("session_write_timeout"), "{error:#}");
    busy.rollback().await?;

    assert_eq!(state(&db).await?, "live", "an unsent COMMIT changed the row");
    assert!(write(&db, vec![exited()]).await?, "one slow write stopped the owner");
    assert_eq!(state(&db).await?, "self_exit_observed");
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn p117_pg_gate_unanswered_commit_fences_the_owner() -> Result<()> {
    let db = registered_provider().await?;
    // The deferred trigger runs inside COMMIT itself.
    let slow = pg_fixture::WriteProbe::at_commit(
        &db, "provider_sessions", "UPDATE", "TRUE", "PERFORM pg_sleep(4)", true,
    )
    .await?;
    let started = std::time::Instant::now();
    let error = write(&db, vec![exited()]).await.unwrap_err();
    assert!(started.elapsed() >= REMOTE_DEADLINE);
    assert!(
        format!("{error:#}").contains("session_commit_unknown_restart_required"),
        "{error:#}"
    );
    let next = write(&db, vec![exited()]).await.unwrap_err();
    assert!(format!("{next:#}").contains("session_store_restart_required"), "{next:#}");
    slow.remove().await?;
    Ok(())
}
