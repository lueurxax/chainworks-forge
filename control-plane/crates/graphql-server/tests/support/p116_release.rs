//! Source policies for the P116 approval tests of GraphQL, HTTP and MCP.
#![allow(dead_code)]
use super::fixture::{wait_for_blocked, RUN};
use anyhow::Result;
use db::repos::review_source_access::{configure, PolicyRule, Recipient};
use sqlx::PgPool;
use std::future::Future;

fn denied() -> Result<[PolicyRule; 1]> {
    let recipient = Recipient::Principal { run_id: RUN.parse()?, principal_id: "test-operator".into() };
    Ok([PolicyRule { recipient, source_name: "score_lift_backlog".into(), allowed: false }])
}

/// Take one source of the saved material away from the operator.
pub async fn deny(pool: &PgPool) -> Result<()> {
    configure(pool, RUN.parse()?, 0, &denied()?).await?;
    Ok(())
}

/// A stored policy that denies nothing, for `revoke_before_admission`.
pub async fn allow(pool: &PgPool) -> Result<()> {
    configure(pool, RUN.parse()?, 0, &[]).await?;
    Ok(())
}

/// Deny the source while `read` waits for its final admission. The policy row
/// is locked before the read starts, so no delay decides which one wins.
pub async fn revoke_before_admission<T>(pool: &PgPool, read: impl Future<Output = T>) -> Result<T> {
    let mut policy = pool.begin().await?;
    let owner: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *policy).await?;
    let changed = sqlx::query("UPDATE review_source_access_policies SET version=2,rules_json=$2 WHERE run_id=$1 AND version=1")
        .bind(RUN)
        .bind(serde_json::to_string(&denied()?)?)
        .execute(&mut *policy)
        .await?;
    anyhow::ensure!(changed.rows_affected() == 1, "store a policy with `allow` first");
    tokio::pin!(read);
    tokio::select! {
        _ = &mut read => anyhow::bail!("the read finished without waiting for its admission"),
        waiting = wait_for_blocked(pool, owner) => waiting?,
    }
    policy.commit().await?;
    Ok(read.await)
}
