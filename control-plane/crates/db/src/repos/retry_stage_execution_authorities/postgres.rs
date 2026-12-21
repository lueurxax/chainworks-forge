//! Resolve P091 ownership before the authority's historical projection is visible.
use super::{RetryAuthorityState, RetryStageExecutionAuthority};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

pub(crate) enum Filter<'a> {
    Id(&'a str),
    Target(String),
    Run(String),
}

/// The compact admission record exists exactly while the full record is active.
/// Select keys from either side so mismatches cannot disappear behind a filter.
pub(crate) async fn read(
    store: &Store,
    filter: Filter<'_>,
) -> Result<Vec<RetryStageExecutionAuthority>> {
    let (id, target, run) = match &filter {
        Filter::Id(id) => (Some(*id), None, None),
        Filter::Target(id) => (None, Some(id.as_str()), None),
        Filter::Run(id) => (None, None, Some(id.as_str())),
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .context("retry_authority_read_timeout")?;
    native::require_known(store)?;
    let rows: Vec<(Option<String>, Option<String>, Option<String>)> = bounded(
        sqlx::query_as(
            "SELECT k.identity, a.facts::text, g.facts::text
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards
             WHERE store_id=$1 AND relation IN
                  ('control_retry_stage_execution_authorities','retry_stage_execution_authorities')
               AND (identity=$4 OR facts->>'target_stage_execution_id'=$5 OR facts->>'run_id'=$6)
         ) k ON TRUE
         LEFT JOIN public.publication_guards a ON a.store_id=s.store_id AND a.identity=k.identity
           AND a.relation='control_retry_stage_execution_authorities'
         LEFT JOIN public.publication_guards g ON g.store_id=s.store_id AND g.identity=k.identity
           AND g.relation='retry_stage_execution_authorities'
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                           WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
         ORDER BY (a.facts->>'created_at') COLLATE \"C\",k.identity COLLATE \"C\"",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .bind(id)
        .bind(target)
        .bind(run)
        .fetch_all(&store.pg),
    )
    .await?;
    ensure!(!rows.is_empty(), "retry_authority_owner_unavailable");
    let mut result = Vec::new();
    for (identity, facts, guard) in rows {
        let Some(identity) = identity else { continue };
        let row: RetryStageExecutionAuthority =
            serde_json::from_str(&facts.context("retry_authority_missing")?)?;
        let actual: Option<Value> = guard.as_deref().map(serde_json::from_str).transpose()?;
        let expected = (row.authority_state == RetryAuthorityState::Active).then(|| {
            json!({
                "run_id": row.run_id,
                "target_stage_execution_id": row.target_stage_execution_id,
                "authority_state": "active",
            })
        });
        ensure!(
            row.id == identity && expected == actual,
            "retry_authority_guard_mismatch"
        );
        result.push(row);
    }
    Ok(result)
}

pub(crate) fn one(
    mut rows: Vec<RetryStageExecutionAuthority>,
) -> Result<Option<RetryStageExecutionAuthority>> {
    ensure!(rows.len() <= 1, "retry_authority_conflict");
    Ok(rows.pop())
}
