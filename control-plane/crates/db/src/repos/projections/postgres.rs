//! Bound run lists and detail each read one PostgreSQL snapshot. The list
//! prefers projected metadata while detail always shows canonical run fields.
use super::{parse_projection_json, RunProjectionRow};
use crate::{
    review_storage::{bounded, REMOTE_DEADLINE},
    session_store::{authority::native, Store},
};
use anyhow::{ensure, Context, Result};
use sqlx::{postgres::PgRow, AssertSqlSafe, Row};

pub(super) use crate::repos::command_journal::postgres::owner;

pub(crate) enum Selection<'a> {
    All,
    Active,
    Idea(&'a str),
    Run(&'a str),
}

pub(crate) async fn read(
    store: &Store,
    selection: Selection<'_>,
) -> Result<Vec<RunProjectionRow>> {
    read_timed(store, selection, &mut 0).await
}

pub(super) async fn read_timed(
    store: &Store,
    selection: Selection<'_>,
    wait_us: &mut u64,
) -> Result<Vec<RunProjectionRow>> {
    use crate::writer::owner::trace_mono_us;
    // Select keys on both sides of the run guard. If the two disagree, a
    // filter on only one side could turn an integrity error into an empty list.
    let detail = matches!(selection, Selection::Run(_));
    let (keys, parameter) = match selection {
        Selection::All => ("relation IN ('runs','control_runs','control_run_snapshots')", None),
        Selection::Active => (
            "relation IN ('runs','control_runs') AND facts->>'status' NOT IN ('completed','failed','cancelled')",
            None,
        ),
        Selection::Idea(idea) => (
            "relation IN ('runs','control_runs') AND facts->>'idea_id'=$5",
            Some(idea),
        ),
        Selection::Run(id) => (
            "relation IN ('runs','control_runs','control_run_snapshots') AND identity=$5",
            Some(id),
        ),
    };
    // Drive the join from the owner so an empty result has a sentinel row.
    // The approval and outstanding invalidation probes use run-scoped indexes.
    let sql = format!(
        r#"SELECT k.identity,
           (r.facts->>'id'=k.identity AND g.facts->>'id'=k.identity
             AND p.facts->>'id'=k.identity
             AND g.facts->'context_valid'='1'::jsonb
             AND g.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)
             AND g.facts->'idea_id'=r.facts->'idea_id'
             AND g.facts->'status'=r.facts->'status'
             AND g.facts->'current_state'=r.facts->'current_state'
             AND g.facts->'cancellation_requested_at'=r.facts->'cancellation_requested_at'
             AND g.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
             AND g.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
             AND p.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
             AND p.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
             AND (rs.identity IS NULL OR (rs.facts->>'run_id'=k.identity
                  AND rs.facts->'idea_id'=r.facts->'idea_id'))) IS TRUE AS matches,
           r.facts->>'idea_id' AS idea_id, r.facts->>'status' AS status,
           r.facts->>'started_at' AS started_at,
           COALESCE(l.data->>'workflow_id',r.facts->>'workflow_id') AS workflow_id,
           COALESCE(l.data->>'workflow_title',r.facts->>'workflow_title') AS workflow_title,
           COALESCE(l.data->>'workspace_root',r.facts->>'workspace_root') AS workspace_root,
           COALESCE(l.data->>'artifact_root',r.facts->>'artifact_root') AS artifact_root,
           COALESCE(l.data->>'completed_at',r.facts->>'completed_at') AS completed_at,
           COALESCE(l.data->>'cancellation_requested_at',r.facts->>'cancellation_requested_at') AS cancellation_requested_at,
           COALESCE(l.data->>'cancellation_settled_at',r.facts->>'cancellation_settled_at') AS cancellation_settled_at,
           COALESCE(l.data->>'chainworks_meta_root',r.facts->>'chainworks_meta_root') AS chainworks_meta_root,
           rs.facts->>'cancellation_settlement_summary' AS cancellation_settlement_summary,
           rs.facts->>'implementation_completion_json' AS implementation_completion_json,
           rs.facts->>'closeout_readiness_summary_json' AS closeout_readiness_summary_json,
           COALESCE((rs.facts->>'total_stages')::bigint,0) AS total_stages,
           COALESCE((rs.facts->>'completed_stages')::bigint,0) AS completed_stages,
           COALESCE((rs.facts->>'failed_stages')::bigint,0) AS failed_stages,
           rs.identity IS NOT NULL AS projection_present,
           rs.facts->>'updated_at' AS projection_updated_at,
           rs.facts->>'status' AS projected_status,
           (rs.facts->>'pending_approvals')::bigint AS projected_pending,
           CASE WHEN r.facts->>'status' IN ('completed','failed','cancelled') THEN 0
                ELSE (SELECT COUNT(*) FROM public.publication_guards a
                      WHERE a.store_id=s.store_id AND a.relation='control_approvals'
                        AND a.facts->>'run_id'=k.identity
                        AND a.facts->>'decision' IN ('pending','requested')) END AS pending_approvals,
           (EXISTS (SELECT 1 FROM public.run_progress rp
                    WHERE rp.store_id=s.store_id AND rp.run_id=k.identity
                      AND rp.applied_revision < rp.revision)
            OR EXISTS (SELECT 1 FROM public.publication_guards i
                       WHERE i.store_id=s.store_id AND i.relation='projection_invalidation_log'
                         AND i.facts->>'projection_name'='run_summaries' AND i.facts->>'source_name'='runs'
                         AND i.facts->>'run_id'=k.identity)) AS invalidated
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN (SELECT DISTINCT identity FROM public.publication_guards
                    WHERE store_id=$1 AND {keys}) k ON TRUE
         LEFT JOIN public.publication_guards r
           ON r.store_id=s.store_id AND r.relation='control_runs' AND r.identity=k.identity
         LEFT JOIN public.publication_guards g
           ON g.store_id=s.store_id AND g.relation='runs' AND g.identity=k.identity
         LEFT JOIN public.publication_guards p
           ON p.store_id=s.store_id AND p.relation='control_run_snapshots' AND p.identity=k.identity
         LEFT JOIN public.publication_guards rs
           ON rs.store_id=s.store_id AND rs.relation='control_run_summaries' AND rs.identity=k.identity
         CROSS JOIN LATERAL (SELECT CASE WHEN $4 THEN NULL ELSE rs.facts END AS data) l
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $3
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                           WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
         ORDER BY (r.facts->>'started_at') COLLATE "C" DESC NULLS LAST, k.identity COLLATE "C""#
    );
    let rows = {
        let start = trace_mono_us();
        let _admission =
            tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
                .await
                .context("run_projection_timeout")?;
        native::require_known(store)?;
        let mut query = sqlx::query(AssertSqlSafe(sql.as_str()))
            .bind(&store.id)
            .bind(&store.digest)
            .bind(store.execution_confirmed())
            .bind(detail);
        if let Some(key) = parameter {
            query = query.bind(key);
        }
        *wait_us = trace_mono_us().saturating_sub(start);
        bounded(async {
            let start = trace_mono_us();
            let mut connection = store.pg.acquire().await?;
            *wait_us += trace_mono_us().saturating_sub(start);
            query.fetch_all(&mut *connection).await
        })
            .await
            .context("read_postgresql_run_projections")?
    };
    ensure!(!rows.is_empty(), "run_projection_owner_unavailable");
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(id) = row.try_get("identity")? {
            result.push(decode(id, row)?);
        }
    }
    Ok(result)
}

fn decode(id: String, row: PgRow) -> Result<RunProjectionRow> {
    ensure!(
        row.try_get::<bool, _>("matches")?,
        "run_projection_guard_mismatch"
    );
    let status: String = row.try_get("status")?;
    let pending_approvals = row.try_get("pending_approvals")?;
    let projection_present: bool = row.try_get("projection_present")?;
    let projection_lag = !projection_present
        || row.try_get::<bool, _>("invalidated")?
        || row.try_get::<Option<&str>, _>("projected_status")? != Some(status.as_str())
        || row.try_get::<Option<i64>, _>("projected_pending")? != Some(pending_approvals);
    let closeout = parse_projection_json(row.try_get("closeout_readiness_summary_json")?)?;
    Ok(RunProjectionRow {
        id,
        idea_id: row.try_get("idea_id")?,
        workflow_id: row.try_get("workflow_id")?,
        workflow_title: row.try_get("workflow_title")?,
        status,
        workspace_root: row.try_get("workspace_root")?,
        artifact_root: row.try_get("artifact_root")?,
        started_at: row.try_get("started_at")?,
        completed_at: row.try_get("completed_at")?,
        cancellation_requested_at: row.try_get("cancellation_requested_at")?,
        cancellation_settled_at: row.try_get("cancellation_settled_at")?,
        cancellation_settlement_summary: row.try_get("cancellation_settlement_summary")?,
        total_stages: row.try_get("total_stages")?,
        completed_stages: row.try_get("completed_stages")?,
        failed_stages: row.try_get("failed_stages")?,
        pending_approvals,
        chainworks_meta_root: row.try_get("chainworks_meta_root")?,
        projection_present,
        projection_updated_at: row.try_get("projection_updated_at")?,
        projection_lag,
        implementation_completion: parse_projection_json(
            row.try_get("implementation_completion_json")?,
        )?,
        closeout_readiness_summary: closeout.clone(),
        implementation_closeout_readiness_summary: closeout,
    })
}
