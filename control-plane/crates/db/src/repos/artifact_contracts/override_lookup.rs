//! A transition without overrides and without a file export can advance
//! directly from its confirmed owner state. Active overrides still require
//! the expiry journal and rebuilding the affected contract projections.
use crate::{
    review_storage::bounded,
    session_store::{self, authority::native},
};
use anyhow::{Result, ensure};
use domain::ids::RunId;
use sqlx::PgPool;

pub(super) async fn for_stage(
    pool: &PgPool,
    run: RunId,
    stage: &str,
) -> Result<(Vec<String>, bool)> {
    let Some(store) = session_store::get(pool) else {
        ensure!(
            !session_store::bound(pool).await?,
            "override_owner_required"
        );
        let ids = sqlx::query_scalar(
            "SELECT override_id FROM artifact_contract_overrides
            WHERE run_id=$1 AND expires_at_stage=$2 AND active=1 ORDER BY created_at ASC",
        )
        .bind(run.to_string())
        .bind(stage)
        .fetch_all(pool)
        .await?;
        let export = if ids.is_empty() {
            sqlx::query_scalar("SELECT chainworks_meta_root IS NOT NULL AND COALESCE(
                forge.field(CASE WHEN forge.valid_json(workflow_snapshot_json) THEN workflow_snapshot_json END,'$.workflow.execution.artifact_transport'), '') != 'versioned_api'
                FROM runs WHERE id=$1")
            .bind(run.to_string()).fetch_one(pool).await?
        } else {
            false
        };
        return Ok((ids, export));
    };
    let _admission = session_store::publication_read(pool)
        .await
        .ok_or(crate::review_storage::StorageError::Unavailable)?;
    native::require_confirmed(&store)?;
    let frontier = store.execution_confirmed();
    let result=bounded(sqlx::query_as(
        r#"SELECT ARRAY(SELECT o.identity FROM public.publication_guards o
                  WHERE o.store_id=s.store_id AND o.relation='control_artifact_contract_overrides'
                    AND o.facts->>'run_id'=$3 AND o.facts->>'expires_at_stage'=$4 AND o.facts->>'active'='1'
                  ORDER BY (o.facts->>'created_at') COLLATE "C",o.identity),
                 r.facts->>'chainworks_meta_root' IS NOT NULL AND p.facts->>'versioned_api'='0'
           FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
           JOIN public.publication_guards r ON r.store_id=s.store_id AND r.relation='control_runs'
             AND r.identity=$3 AND r.facts->>'id'=r.identity
           JOIN public.publication_guards p ON p.store_id=s.store_id AND p.relation='control_run_snapshots'
             AND p.identity=r.identity AND p.facts->>'id'=r.identity AND p.facts->>'versioned_api' IN ('0','1')
             AND p.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
           WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$5
             AND CURRENT_SETTING('synchronous_commit')='on'
             AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                 WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')"#)
        .bind(&store.id).bind(&store.digest).bind(run.to_string()).bind(stage)
        .bind(frontier).fetch_one(&store.pg)).await?;
    native::require_confirmed(&store)?;
    ensure!(
        store.execution_confirmed() == frontier,
        "override_frontier_changed"
    );
    Ok(result)
}
