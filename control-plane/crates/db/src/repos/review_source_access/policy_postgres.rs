//! P113 policy replacement shares the execution frontier with page and
//! principal release. Enforce the historical workspace exposure constraint
//! before advancing either representation of the policy.
use super::{search_postgres, AccessError, PolicyRule, RunId};
use crate::session_store::Store;
use anyhow::{ensure, Result};
use serde_json::json;
use sqlx::PgConnection;

pub(crate) struct Replacement {
    pub version: i64,
    pub high: i64,
    pub token: String,
    pub changed: bool,
}

pub(crate) async fn replace(
    conn: &mut PgConnection,
    store: &Store,
    run: RunId,
    expected: i64,
    rules: &[PolicyRule],
) -> Result<Replacement> {
    let run = run.to_string();
    let (seq, token): (i64, String) = sqlx::query_as(
        "SELECT f.applied_seq, f.token FROM public.execution_frontiers f
         JOIN public.session_stores s USING(store_id)
         WHERE f.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3 FOR UPDATE OF f",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(store.execution_confirmed())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(AccessError::StaleAuthorization)?;
    ensure!(token == store.execution_token(), AccessError::StaleAuthorization);
    let (_, version, before) = search_postgres::bound_policy(conn, store, seq, &run).await?;
    let prior: Vec<PolicyRule> = serde_json::from_str(before.as_deref().unwrap_or("[]"))?;
    if version > 0 && expected.checked_add(1) == Some(version) && prior == rules {
        return Ok(Replacement {
            version,
            high: seq,
            token,
            changed: false,
        });
    }
    ensure!(version == expected, AccessError::PolicyConflict);
    let next = version.checked_add(1).ok_or(AccessError::InvalidPolicy)?;
    let serialized = serde_json::to_string(rules)?;
    let exposed: bool = sqlx::query_scalar(include_str!("policy_exposure.sql"))
        .bind(&store.id)
        .bind(&run)
        .bind(&serialized)
        .fetch_one(&mut *conn)
        .await?;
    ensure!(!exposed, AccessError::UnconfinedProviderConflict);

    let previous: Option<String> = sqlx::query_scalar(
        "SELECT (to_jsonb(g)-'store_id')::text FROM public.publication_guards g
         WHERE store_id=$1 AND identity=$2 AND relation='control_review_source_access_policies'",
    )
    .bind(&store.id)
    .bind(&run)
    .fetch_optional(&mut *conn)
    .await?;
    let previous = previous
        .as_deref()
        .map(serde_json::from_str::<serde_json::Value>)
        .transpose()?;
    ensure!(
        previous.is_some() == (version > 0),
        AccessError::StaleAuthorization
    );
    let policy = |version: i64, rules: Option<&str>| {
        json!({"relation":"review_source_access_policies", "identity":run,
            "facts":{"run_id":run, "version":version, "rules_json":rules}})
    };
    let guard = policy(next, Some(&serialized));
    let mut control = guard.clone();
    control["relation"] = "control_review_source_access_policies".into();
    control["facts"]["updated_at"] = chrono::Utc::now().to_rfc3339().into();
    let high = seq.checked_add(2).ok_or(AccessError::InvalidPolicy)?;
    let row_token = || uuid::Uuid::new_v4().simple().to_string();
    let after = row_token();
    let edits = json!([
        [
            seq + 1,
            row_token(),
            "publication_guards",
            policy(version, before.as_deref()),
            guard
        ],
        [high, after, "publication_guards", previous, control],
    ]);
    let applied: i64 = sqlx::query_scalar("SELECT public.commit_execution($1,$2,$3,$4,$5::jsonb)")
        .bind(&store.id)
        .bind(&store.digest)
        .bind(seq)
        .bind(token)
        .bind(edits.to_string())
        .fetch_one(conn)
        .await?;
    ensure!(applied == high, AccessError::StaleAuthorization);
    Ok(Replacement {
        version: next,
        high,
        token: after,
        changed: true,
    })
}
