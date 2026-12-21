//! Pin the workflow head and the decision used by a transition in a single
//! owner snapshot. The claim holder checks the same inputs before publication.
use super::{authority::native, bound, get, publication_read, Store};
use crate::review_storage::{bounded, REMOTE_DEADLINE};
use anyhow::{ensure, Context, Result};
use domain::ids::RunId;
use sqlx::{Executor, PgConnection, Postgres, PgPool};

#[cfg(test)]
mod tests;

/// Only an unbound historical fixture can delegate the read to its caller.
pub async fn read(
    pool: &PgPool,
    run: RunId,
    state: &str,
    uses_approval: bool,
) -> Result<Option<(i64, Option<String>)>> {
    let Some(store) = get(pool) else {
        ensure!(!bound(pool).await?, "transition_store_required");
        return Ok(None);
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, publication_read(pool))
        .await
        .context("transition_inputs_timeout")?
        .context("transition_store_lost")?;
    Ok(Some(
        snapshot(&store.pg, &store, run, state, uses_approval, None, false).await?,
    ))
}

/// Called inside the native transition transaction under its publication
/// barrier and run locks. Some(None) pins absence. None skips approval entirely.
pub(crate) async fn check(
    conn: &mut PgConnection,
    store: &Store,
    run: RunId,
    state: &str,
    generation: i64,
    approval: Option<Option<&str>>,
) -> Result<()> {
    let (head, decision) =
        snapshot(conn, store, run, state, approval.is_some(), None, false).await?;
    ensure!(head == generation, "transition_generation_changed");
    ensure!(
        approval.is_none_or(|expected| expected == decision.as_deref()),
        "transition_approval_changed"
    );
    Ok(())
}

pub(crate) async fn decision(
    store: &Store,
    run: RunId,
    state: &str,
    attempt: Option<domain::ids::StageExecutionId>,
    legacy_files: bool,
) -> Result<Option<String>> {
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await
        .context("approval_owner_timeout")?;
    let (_, decision) = snapshot(&store.pg, store, run, state, true, attempt, legacy_files).await?;
    Ok(decision)
}

async fn snapshot<'e>(
    executor: impl Executor<'e, Database = Postgres>,
    store: &Store,
    run: RunId,
    state: &str,
    uses_approval: bool,
    attempt: Option<domain::ids::StageExecutionId>,
    legacy_files: bool,
) -> Result<(i64, Option<String>)> {
    native::require_confirmed(store)?;
    let frontier = store.execution_confirmed();
    // decision_for_attempt(..., None, false) orders both attempts and requests
    // by insertion, not timestamps. Pair both images before applying LIMIT
    // so a missing or moved guard cannot expose an older decision.
    let pinned = bounded(
        sqlx::query_as(
            r#"WITH scoped AS (
                 SELECT relation, identity, facts FROM public.publication_guards
                 WHERE $6 AND store_id=$1 AND facts->>'run_id'=$4 AND facts->>'stage_id'=$5
                   AND relation IN ('stage_executions','control_stage_executions',
                                    'approvals','control_approvals')
               ), paired AS (
                 SELECT g.relation, g.identity, g.facts, c.facts AS body, l.facts AS link,
                        (g.facts->>'rowid')::bigint AS insertion_order
                 FROM (SELECT relation, identity, facts FROM scoped
                       WHERE relation IN ('stage_executions','approvals')) g
                 FULL JOIN (SELECT relation, identity, facts FROM scoped
                            WHERE relation IN ('control_stage_executions','control_approvals')) c
                   ON c.relation='control_'||g.relation AND c.identity=g.identity
                 LEFT JOIN public.publication_guards l
                   ON g.relation='approvals' AND l.store_id=$1
                  AND l.relation='workflow_gate_approval_attempts' AND l.identity=g.identity
               ), target AS (
                 SELECT identity,body FROM paired
                 WHERE relation='stage_executions' AND ($7::text IS NULL OR identity=$7)
                 ORDER BY insertion_order DESC LIMIT 1
               )
               SELECT COALESCE((SELECT MAX(generation) FROM public.workflow_output_generations
                                WHERE store_id=$1 AND run_id=$4),0),
                      (SELECT a.facts->>'decision' FROM paired a CROSS JOIN target st
                       WHERE a.relation='approvals' AND (
                         a.link->>'stage_execution_id'=st.identity
                         OR CASE WHEN $8 AND a.link IS NULL THEN
                           (st.body->>'started_at')::timestamptz <= (a.body->>'requested_at')::timestamptz
                           AND (st.body->>'completed_at' IS NULL
                             OR (a.body->>'requested_at')::timestamptz <= (st.body->>'completed_at')::timestamptz)
                           AND NOT EXISTS (
                               SELECT 1 FROM paired other
                               WHERE other.relation='stage_executions' AND other.identity<>st.identity
                                 AND (other.body->>'started_at' IS NULL OR
                                   ((other.body->>'started_at')::timestamptz <= (a.body->>'requested_at')::timestamptz
                                    AND (other.body->>'completed_at' IS NULL
                                      OR (other.body->>'completed_at')::timestamptz >= (a.body->>'requested_at')::timestamptz))))
                         ELSE FALSE END)
                       ORDER BY a.insertion_order DESC LIMIT 1)
               FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
               JOIN public.publication_guards r
                 ON r.store_id=s.store_id AND r.relation='control_runs' AND r.identity=$4
               JOIN public.publication_guards g
                 ON g.store_id=s.store_id AND g.relation='runs' AND g.identity=$4
               JOIN public.publication_guards p
                 ON p.store_id=s.store_id AND p.relation='control_run_snapshots' AND p.identity=$4
               WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
                 AND current_setting('synchronous_commit')='on'
                 AND NOT EXISTS (SELECT 1 FROM public.publication_guards q
                     WHERE q.store_id=$1 AND q.relation='review_source_quarantine')
                 AND r.facts->>'id'=$4 AND g.facts->>'id'=$4 AND p.facts->>'id'=$4
                 AND g.facts ?& ARRAY['idea_id','current_state','status','cancellation_requested_at',
                                      'workflow_snapshot_hash','catalog_snapshot_hash']
                 AND p.facts ?& ARRAY['workflow_snapshot_json','catalog_snapshot_json']
                 AND g.facts->'context_valid'='1'::jsonb
                 AND g.facts->'context_version' IN ('null'::jsonb,'"v1"'::jsonb)
                 AND g.facts->'context_version'=COALESCE(
                     (p.facts->>'workflow_snapshot_json')::jsonb #> '{workflow,review_context_contract_version}',
                     'null'::jsonb)
                 AND r.facts @> (g.facts-'context_version'-'context_valid')
                 AND p.facts->'workflow_snapshot_hash'=r.facts->'workflow_snapshot_hash'
                 AND p.facts->'catalog_snapshot_hash'=r.facts->'catalog_snapshot_hash'
                 AND NOT EXISTS (
                     SELECT 1 FROM paired WHERE (
                       facts->>'id'=identity AND body @> (facts-'rowid')
                       AND jsonb_typeof(facts->'rowid')='number'
                       AND (relation='stage_executions' OR (
                          jsonb_typeof(facts->'decision')='string'
                          AND (link IS NULL OR (link->>'approval_id'=identity
                               AND jsonb_typeof(link->'stage_execution_id')='string'))))
                     ) IS NOT TRUE)
                 AND NOT EXISTS (SELECT 1 FROM paired GROUP BY relation, insertion_order HAVING COUNT(*)>1)"#,
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(frontier)
        .bind(run.to_string())
        .bind(state)
        .bind(uses_approval)
        .bind(attempt.map(|id| id.to_string()))
        .bind(legacy_files)
        .fetch_one(executor),
    )
    .await
    .context("transition_inputs_unavailable")?;
    native::require_confirmed(store)?;
    ensure!(
        store.execution_confirmed() == frontier,
        "transition_frontier_changed"
    );
    Ok(pinned)
}

pub type Advisory = (String, Option<String>, Option<String>, Option<String>);

/// Resolve the newest live hint for each output at the generation pinned by
/// the evaluator. A later absence also supersedes an earlier suggestion.
pub async fn advisories(
    pool: &PgPool, run: RunId, through: Option<i64>,
) -> Result<Vec<Advisory>> {
    let Some(store) = super::operator_owner(pool).await? else {
            let rows: Vec<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT v.name, g.agent_execution_id, v.next_stage_hint, v.next_action_hint
                 FROM workflow_output_versions v
                 JOIN workflow_output_generations g USING (run_id, generation)
                 WHERE v.run_id = $1 AND (v.next_stage_hint IS NOT NULL OR v.next_action_hint IS NOT NULL)
                   AND NOT EXISTS (SELECT 1 FROM workflow_output_versions n
                        WHERE n.run_id = v.run_id AND n.name = v.name AND n.generation > v.generation)
                   AND NOT EXISTS (SELECT 1 FROM workflow_output_absences a
                        WHERE a.run_id = v.run_id AND a.name = v.name AND a.generation > v.generation)
                 ORDER BY v.name",
            ).bind(run.to_string()).fetch_all(pool).await?;

        return Ok(rows);
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read()).await?;
    native::require_confirmed(&store)?;
    let rows = bounded(sqlx::query_as::<_, Advisory>(
        r#"SELECT v.name,g.agent_execution_id,v.next_stage_hint,v.next_action_hint
           FROM public.workflow_output_versions v
           JOIN public.workflow_output_generations g USING (store_id,run_id,generation)
           WHERE v.store_id=$1 AND v.run_id=$2 AND v.generation <= $3
             AND (v.next_stage_hint IS NOT NULL OR v.next_action_hint IS NOT NULL)
             AND NOT EXISTS (SELECT 1 FROM public.workflow_output_versions n
                 WHERE n.store_id=v.store_id AND n.run_id=v.run_id AND n.name=v.name
                   AND n.generation > v.generation AND n.generation <= $3)
             AND NOT EXISTS (SELECT 1 FROM public.workflow_output_absences a
                 WHERE a.store_id=v.store_id AND a.run_id=v.run_id AND a.name=v.name
                   AND a.generation > v.generation AND a.generation <= $3)
           ORDER BY v.name COLLATE "C""#,
    ).bind(&store.id).bind(run.to_string()).bind(through.unwrap_or(i64::MAX))
      .fetch_all(&store.pg)).await?;
    native::require_confirmed(&store)?;
    Ok(rows)
}
