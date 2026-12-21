//! Operator reads use the same persistent identity as publication. An empty
//! result inside a known store is different from losing the store itself.
use super::super::command_idempotency::{CommandIdempotencyLease, OperatorLeases};
use crate::{
    review_storage::bounded,
    session_store::Store,
};
use anyhow::{ensure, Context, Result};
use serde::de::DeserializeOwned;
pub(in crate::repos) use crate::session_store::operator_owner as owner;

// A scalar subquery returns NULL for a missing key and rejects ambiguous
// results. Keeping the store check in the outer query makes a bad binding
// fail even on the first request. All arguments are bound values.
pub(in crate::repos) async fn by_key<T: DeserializeOwned>(
    store: &Store,
    relation: &str,
    identity: &str,
) -> Result<Option<T>> {
    let value: Option<String> = bounded(
        sqlx::query_scalar(
            "SELECT (SELECT facts::text FROM public.publication_guards
                   WHERE store_id=$1 AND relation=$4 AND identity=$5)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND CURRENT_SETTING('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(relation)
        .bind(identity)
        .fetch_one(&store.pg),
    )
    .await?;
    decode(value)
}

fn decode<T: DeserializeOwned>(raw: Option<String>) -> Result<Option<T>> {
    raw.as_deref()
        .map(serde_json::from_str)
        .transpose()
        .context("operator_record_invalid")
}

pub(super) async fn completed_journal(store: &Store, key: &str) -> Result<Option<String>> {
    bounded(
        sqlx::query_scalar(
            "SELECT (SELECT identity FROM public.publication_guards
                  WHERE store_id=$1 AND relation='control_command_journal'
                    AND facts->>'result_status'='completed'
                    AND facts->>'mcp_idempotency_key'=$4 AND facts->>'id'=identity)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND CURRENT_SETTING('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(key)
        .fetch_one(&store.pg),
    )
    .await
}

pub(super) async fn pending_approval(
    store: &Store,
    run: &str,
    stage: &str,
) -> Result<Option<domain::approval::Approval>> {
    let raw: Option<String> = bounded(
        sqlx::query_scalar(
            "SELECT (SELECT facts::text FROM public.publication_guards
                  WHERE store_id=$1 AND relation='control_approvals'
                    AND facts->>'run_id'=$4 AND facts->>'stage_id'=$5
                    AND facts->>'decision' IN ('requested','pending')
                    AND facts->>'id'=identity
                  ORDER BY facts->>'requested_at' DESC, identity DESC LIMIT 1)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND CURRENT_SETTING('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(run)
        .bind(stage)
        .fetch_one(&store.pg),
    )
    .await?;
    decode(raw)
}

// Read all replay alternatives from one statement snapshot. An exact lease
// wins over an alias. Failed leases have a separate terminal retry policy.
pub(in crate::repos) async fn leases(
    store: &Store,
    principal: &str,
    request: Option<&str>,
    command: Option<&str>,
    intent: Option<&str>,
) -> Result<OperatorLeases> {
    let (active, committed, failed, alias): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = bounded(
        sqlx::query_as(
            include_str!("leases.sql"),
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(principal)
        .bind(request)
        .bind(command)
        .bind(intent)
        .fetch_one(&store.pg),
    )
    .await?;
    let committed: Option<CommandIdempotencyLease> = decode(committed)?;
    if let Some(alias) = decode::<super::super::command_idempotency::CommandRequestAlias>(alias)? {
        ensure!(
            Some(alias.command.as_str()) == command && Some(alias.intent_hash.as_str()) == intent,
            "REQUEST_INTENT_MISMATCH: request_id already aliases a different command"
        );
        ensure!(
            active.is_none()
                && committed
                    .as_ref()
                    .is_some_and(|r| r.request_id == alias.canonical_request_id),
            "IDEMPOTENCY_REPLAY_CORRUPT: alias has no matching receipt"
        );
    }
    Ok(OperatorLeases {
        active: decode(active)?,
        committed,
        failed: decode(failed)?,
    })
}
