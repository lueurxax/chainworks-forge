//! Use the same committed approval and attempt guard for lookup, run history,
//! and the pending list. Never return an empty result for a broken binding.
use super::{Approval, ApprovalId, RunId};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use sqlx::Row;

enum Selection<'a> {
    Id(ApprovalId),
    Run(RunId),
    Pending,
    Stage(RunId, &'a str),
}

async fn read(store: &Store, selection: Selection<'_>) -> Result<Vec<Approval>> {
    let (run, id, stage, pending) = match selection {
        Selection::Id(id) => (None, Some(id.to_string()), None, false),
        Selection::Run(run) => (Some(run.to_string()), None, None, false),
        Selection::Stage(run, stage) => (Some(run.to_string()), None, Some(stage), true),
        Selection::Pending => (None, None, None, true),
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .context("approval_owner_timeout")?;
    native::require_confirmed(store)?;
    let rows = bounded(sqlx::query(r#"
        SELECT k.identity, c.facts::text AS body,
            (c.facts->>'id'=k.identity AND a.facts->>'id'=k.identity
              AND a.facts->'run_id'=c.facts->'run_id'
              AND a.facts->'stage_id'=c.facts->'stage_id'
              AND a.facts->'decision'=c.facts->'decision'
              AND a.facts->'decided_at'=c.facts->'decided_at'
              AND r.facts->>'id'=c.facts->>'run_id' AND g.facts->>'id'=r.identity
              AND r.facts->'status'=g.facts->'status'
              AND r.facts->'idea_id'=g.facts->'idea_id') IS TRUE AS matches,
            r.facts->>'status' NOT IN ('completed','failed','cancelled') AS active
        FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
        LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards WHERE store_id=$1
            AND relation IN ('control_approvals','approvals')
            AND ($4::text IS NULL OR facts->>'run_id'=$4)
            AND ($5::text IS NULL OR identity=$5)
            AND ($6::text IS NULL OR facts->>'stage_id'=$6)
            AND (NOT $7 OR facts->>'decision' IN ('requested','pending'))) k ON TRUE
        LEFT JOIN public.publication_guards c ON c.store_id=s.store_id AND c.identity=k.identity AND c.relation='control_approvals'
        LEFT JOIN public.publication_guards a ON a.store_id=s.store_id AND a.identity=k.identity AND a.relation='approvals'
        LEFT JOIN public.publication_guards r ON r.store_id=s.store_id AND r.identity=c.facts->>'run_id' AND r.relation='control_runs'
        LEFT JOIN public.publication_guards g ON g.store_id=s.store_id AND g.identity=r.identity AND g.relation='runs'
        WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $3
          AND CURRENT_SETTING('synchronous_commit')='on'
          AND NOT EXISTS(SELECT 1 FROM public.publication_guards q WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
        ORDER BY (c.facts->>'requested_at') COLLATE "C", (a.facts->>'rowid')::BIGINT
    "#).bind(&store.id).bind(&store.digest).bind(store.execution_confirmed())
        .bind(run).bind(id).bind(stage).bind(pending).fetch_all(&store.pg)).await?;
    ensure!(!rows.is_empty(), "approval_owner_unavailable");
    native::require_confirmed(store)?;
    let mut result = vec![];
    for row in rows {
        if row.try_get::<Option<String>, _>("identity")?.is_none() {
            continue;
        }
        ensure!(
            row.try_get::<bool, _>("matches")?,
            "approval_guard_mismatch"
        );
        if !matches!(selection, Selection::Pending) || row.try_get::<bool, _>("active")? {
            result.push(serde_json::from_str::<Approval>(row.try_get("body")?)?);
        }
    }
    Ok(result)
}

pub(crate) async fn by_run(store: &Store, run: RunId) -> Result<Vec<Approval>> {
    read(store, Selection::Run(run)).await
}
pub(super) async fn pending(store: &Store) -> Result<Vec<Approval>> {
    read(store, Selection::Pending).await
}
pub(super) async fn find(store: &Store, id: ApprovalId) -> Result<Option<Approval>> {
    Ok(read(store, Selection::Id(id)).await?.pop())
}
pub(super) async fn latest(store: &Store, run: RunId, stage: &str) -> Result<Option<Approval>> {
    Ok(read(store, Selection::Stage(run, stage)).await?.pop())
}
