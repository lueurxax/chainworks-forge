//! Bound operator views. Match each canonical row against its authority guard
//! and the enclosing run in one PostgreSQL snapshot. A missing stage summary
//! describes projection lag. A missing authority never describes an empty list.
use super::{ApprovalInboxRow, StageSummaryRow};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use sqlx::{postgres::PgRow, AssertSqlSafe, FromRow, Row};

const RUN: &str = "
    LEFT JOIN public.publication_guards r
      ON r.store_id=s.store_id AND r.relation='control_runs' AND r.identity=c.facts->>'run_id'
    LEFT JOIN public.publication_guards g
      ON g.store_id=s.store_id AND g.relation='runs' AND g.identity=r.identity
    LEFT JOIN public.publication_guards p
      ON p.store_id=s.store_id AND p.relation='control_run_snapshots' AND p.identity=r.identity
    WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $3
      AND CURRENT_SETTING('synchronous_commit')='on'
      AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                      WHERE q.store_id=$1 AND q.relation='review_source_quarantine')";

const VALID_RUN: &str = r#"
    r.facts->>'id'=r.identity AND g.facts->>'id'=r.identity AND p.facts->>'id'=r.identity
    AND g.facts->'context_valid'='1'::jsonb
    AND g.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)
    AND g.facts->'idea_id'=r.facts->'idea_id'
    AND g.facts->'status'=r.facts->'status'
    AND g.facts->'current_state'=r.facts->'current_state'
    AND g.facts->'cancellation_requested_at'=r.facts->'cancellation_requested_at'
    AND g.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
    AND g.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
    AND p.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
    AND p.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'"#;

async fn read(
    store: &Store,
    sql: &str,
    run: Option<&str>,
) -> Result<Vec<PgRow>> {
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .context("operator_projection_timeout")?;
    native::require_confirmed(store)?;
    let mut query = sqlx::query(AssertSqlSafe(sql))
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed());
    if let Some(key) = run {
        query = query.bind(key);
    }
    let rows = bounded(query.fetch_all(&store.pg)).await?;
    ensure!(!rows.is_empty(), "operator_projection_owner_unavailable");
    native::require_confirmed(store)?;
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        if row.try_get::<Option<&str>, _>("identity")?.is_some() {
            ensure!(
                row.try_get::<bool, _>("matches")?,
                "operator_projection_guard_mismatch"
            );
            result.push(row);
        }
    }
    Ok(result)
}

pub(crate) async fn stages(
    store: &Store,
    run: &str,
) -> Result<Vec<StageSummaryRow>> {
    // Select keys on both sides so a moved or missing stage guard cannot
    // silently remove the affected row from the requested run's result.
    let sql = format!(
        r#"
        SELECT i.identity,
           ({VALID_RUN} AND c.facts->>'id'=i.identity AND a.facts->>'id'=i.identity
             AND c.facts->>'run_id'=$4 AND c.facts->'run_id'=a.facts->'run_id'
             AND c.facts->'stage_id'=a.facts->'stage_id'
             AND c.facts->'stage_type'=a.facts->'stage_type'
             AND c.facts->'iteration'=a.facts->'iteration'
             AND c.facts->'attempt_number'=a.facts->'attempt_number'
             AND c.facts->'status'=a.facts->'status'
             AND c.facts->'completed_at'=a.facts->'completed_at'
             AND (u.identity IS NULL OR (u.facts->>'stage_execution_id'=i.identity
                  AND u.facts->'run_id'=c.facts->'run_id' AND u.facts->'stage_id'=c.facts->'stage_id')))
           IS TRUE AS matches,
           c.facts->>'id' AS id, c.facts->>'run_id' AS run_id,
           c.facts->>'stage_id' AS stage_id, c.facts->>'label' AS label,
           c.facts->>'status' AS status, (c.facts->>'iteration')::BIGINT AS iteration,
           (c.facts->>'attempt_number')::BIGINT AS attempt_number,
           c.facts->>'settlement_kind' AS settlement_kind,
           c.facts->>'started_at' AS started_at, c.facts->>'completed_at' AS completed_at,
           c.facts->>'terminal_reason' AS terminal_reason,
           u.identity IS NOT NULL AND (u.facts->>'has_artifacts')::BIGINT<>0 AS has_artifacts,
           u.identity IS NOT NULL AND (u.facts->>'has_pending_approval')::BIGINT<>0 AS has_pending_approval,
           u.identity IS NOT NULL AND (u.facts->>'has_validation_failure')::BIGINT<>0 AS has_validation_failure,
           u.facts->>'retry_authority_id' AS retry_authority_id,
           u.identity IS NOT NULL AND (u.facts->>'is_retry_authoritative')::BIGINT<>0 AS is_retry_authoritative,
           u.facts->>'retry_authority_state' AS retry_authority_state,
           u.identity IS NOT NULL AS projection_present,
           u.facts->>'updated_at' AS projection_updated_at,
           (u.identity IS NULL OR u.facts->'status' IS DISTINCT FROM c.facts->'status'
            OR u.facts->'attempt_number' IS DISTINCT FROM c.facts->'attempt_number'
            OR EXISTS (SELECT 1 FROM public.publication_guards l
                       WHERE l.store_id=$1 AND l.relation='projection_invalidation_log'
                         AND l.facts->>'projection_name'='stage_summaries'
                         AND l.facts->>'source_name'='stages'
                         AND l.facts->>'run_id'=$4)) AS projection_lag
        FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
        LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards
                   WHERE store_id=$1 AND facts->>'run_id'=$4 AND relation IN
                     ('control_stage_executions','stage_executions','control_stage_summaries')) i ON TRUE
        LEFT JOIN public.publication_guards c
          ON c.store_id=s.store_id AND c.relation='control_stage_executions' AND c.identity=i.identity
        LEFT JOIN public.publication_guards a
          ON a.store_id=s.store_id AND a.relation='stage_executions' AND a.identity=i.identity
        LEFT JOIN public.publication_guards u
          ON u.store_id=s.store_id AND u.relation='control_stage_summaries' AND u.identity=i.identity
        {RUN}
        ORDER BY (c.facts->>'started_at') COLLATE "C", (a.facts->>'rowid')::BIGINT"#
    );
    read(store, &sql, Some(run))
        .await?
        .iter()
        .map(|row| StageSummaryRow::from_row(row).map_err(Into::into))
        .collect()
}

pub(crate) async fn inbox(store: &Store) -> Result<Vec<ApprovalInboxRow>> {
    let sql = format!(
        r#"
        SELECT i.identity,
           ({VALID_RUN} AND c.facts->>'id'=i.identity AND a.facts->>'id'=i.identity
             AND i.facts->>'approval_id'=i.identity
             AND c.facts->'run_id'=i.facts->'run_id' AND c.facts->'stage_id'=i.facts->'stage_id'
             AND c.facts->'run_id'=a.facts->'run_id' AND c.facts->'stage_id'=a.facts->'stage_id'
             AND c.facts->'decision'=a.facts->'decision' AND c.facts->'decided_at'=a.facts->'decided_at')
           IS TRUE AS matches,
           c.facts->>'id' AS id, c.facts->>'run_id' AS run_id,
           c.facts->>'stage_id' AS stage_id, c.facts->>'decision' AS decision,
           c.facts->>'requested_at' AS requested_at, c.facts->>'decided_at' AS decided_at,
           c.facts->>'comment' AS comment, c.facts->>'expires_at' AS expires_at,
           r.facts->>'status' NOT IN ('completed','failed','cancelled') AS active
        FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
        LEFT JOIN public.publication_guards i
          ON i.store_id=s.store_id AND i.relation='control_approval_inbox'
        LEFT JOIN public.publication_guards c
          ON c.store_id=s.store_id AND c.relation='control_approvals' AND c.identity=i.identity
        LEFT JOIN public.publication_guards a
          ON a.store_id=s.store_id AND a.relation='approvals' AND a.identity=i.identity
        {RUN}
        ORDER BY (i.facts->>'requested_at') COLLATE "C", (a.facts->>'rowid')::BIGINT"#
    );
    let mut items = Vec::new();
    for row in read(store, &sql, None).await? {
        if row.try_get::<bool, _>("active")? {
            items.push(ApprovalInboxRow::from_row(&row)?);
        }
    }
    Ok(items)
}
