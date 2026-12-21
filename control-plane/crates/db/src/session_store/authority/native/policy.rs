//! A release keeps its read permit through handoff. A policy writer waits
//! for every such release before opening the PostgreSQL transaction. The
//! durable receipt advances both policy forms and the execution frontier.
use super::{require_confirmed, require_known, Store};
use crate::repos::review_source_access::{policy_postgres, PolicyRule};
use crate::review_storage::search::admission as rollout;
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use sqlx::PgPool;

pub(crate) async fn configure(
    pool: &PgPool,
    store: &Store,
    run: RunId,
    expected: i64,
    rules: &[PolicyRule],
) -> Result<i64> {
    apply(Some(pool), store, expected, Mutation::Sources(run, rules))
        .await?
        .context("missing_policy_commit")
}

pub(crate) async fn admission(
    pool: Option<&PgPool>,
    store: &Store,
    expected: i64,
    change: rollout::Change<'_>,
) -> Result<bool> {
    Ok(apply(pool, store, expected, Mutation::Admission(change))
        .await?
        .is_some())
}

enum Mutation<'a> {
    Sources(RunId, &'a [PolicyRule]),
    Admission(rollout::Change<'a>),
}

async fn apply(
    pool: Option<&PgPool>,
    store: &Store,
    expected: i64,
    mutation: Mutation<'_>,
) -> Result<Option<i64>> {
    if let Some(pool) = pool {
        let installed = super::get(pool).context("execution_owner_required")?;
        ensure!(
            std::ptr::eq(installed.as_ref(), store),
            "execution_binding_changed"
        );
    }
    let _admission = store.authority.write().await;
    require_known(store)?;
    if let Some(pool) = pool {
        super::super::confirm(pool).await?;
    }
    require_confirmed(store)?;
    let mut tx = store.pg.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    store.lock_pg(&mut tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1,1))")
        .bind(&store.id)
        .execute(&mut *tx)
        .await?;
    let change = match mutation {
        Mutation::Sources(run, rules) => {
            policy_postgres::replace(&mut tx, store, run, expected, rules).await?
        }
        Mutation::Admission(update) => {
            let Some(changed) = rollout::replace(&mut tx, store, expected, update).await? else {
                tx.rollback().await?;
                return Ok(None);
            };
            changed
        }
    };
    if !change.changed {
        tx.rollback().await?;
        return Ok(Some(change.version));
    }
    store.authority.set_uncertain(true);
    tx.commit().await.context("policy_commit_outcome_unknown")?;
    store.authority.install_frontier(change.high, change.token);
    store.authority.observe(change.high);
    store.authority.set_uncertain(false);
    Ok(Some(change.version))
}
