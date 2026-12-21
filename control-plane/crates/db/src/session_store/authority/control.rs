//! The caller holds exclusive admission. Apply the command, dispatch
//! actions, report and their receipt on the original PostgreSQL connection.
//! A lost COMMIT reply fences the owner until a verified restart.
use super::{get, native};
use anyhow::{ensure, Context, Result};
use sqlx::{PgPool, Postgres, Transaction};

pub(crate) async fn commit(pool: &PgPool, tx: Transaction<'static, Postgres>) -> Result<()> {
    commit_with_advances(pool, tx, Vec::new(), None).await
}

pub(crate) async fn commit_with_advances(
    pool: &PgPool,
    mut tx: Transaction<'static, Postgres>,
    actions: Vec<super::advance_lifecycle::AdvanceAction>,
    report: Option<&str>,
) -> Result<()> {
    let store = get(pool).context("control_owner_required")?;
    native::require_confirmed(&store)?;
    ensure!(
        crate::session_store::connection::identity(&mut tx).await? == store.id,
        "execution_owner_changed"
    );
    for action in &actions {
        super::advance_lifecycle::apply(&mut tx, &store.id, action).await?;
    }
    if let Some(report) = report {
        sqlx::query(
            "INSERT INTO public.scheduler_reports(store_id,revision,snapshot,summaries,operation,wait_ms)
             SELECT $1,(s->>'revision')::bigint,s->'snapshot',s->'summaries',s->>'operation',(s->>'wait_ms')::bigint
             FROM (SELECT $2::jsonb AS s) AS input")
            .bind(&store.id).bind(report).execute(&mut *tx).await?;
    }
    // A read-only turn leaves the frontier unchanged. A mutation advances
    // it once for this transaction, including all trigger-generated guards.
    let dirty = !actions.is_empty()
        || report.is_some()
        || sqlx::query_scalar::<_, bool>(
            "SELECT coalesce(current_setting('chainworks.control_dirty',true)='1',false)",
        )
        .fetch_one(&mut *tx)
        .await?;
    let prior = store.execution_token();
    let token = if dirty {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        prior.clone()
    };
    let seq = if dirty {
        sqlx::query_scalar(
            "UPDATE public.execution_frontiers SET applied_seq=applied_seq+1,token=$3
             WHERE store_id=$1 AND applied_seq=$2 AND token=$5 AND current_setting('synchronous_commit')='on'
               AND (NOT ($4 OR coalesce(current_setting('chainworks.dispatching',true)='1',false))
                    OR NOT EXISTS (SELECT 1 FROM public.publication_guards
                                    WHERE store_id=$1 AND relation='review_source_quarantine'))
               AND NOT EXISTS (
                 SELECT 1 FROM jsonb_array_elements_text(
                     NULLIF(current_setting('chainworks.checkpoint_runs',true),'')::jsonb) AS touched(run_id)
                 JOIN public.run_progress p ON p.store_id=$1 AND p.run_id=touched.run_id
                 LEFT JOIN public.publication_guards g ON g.store_id=$1
                      AND g.relation='control_runs' AND g.identity=touched.run_id
                 WHERE p.applied_revision<p.revision
                   AND p.run_status IN ('completed','cancelled','failed','waiting_approval','blocked')
                   AND (g.identity IS NULL OR (p.run_status,p.current_state,p.completed_at)
                     IS DISTINCT FROM (g.facts->>'status',g.facts->>'current_state',g.facts->>'completed_at')))
             RETURNING applied_seq")
            .bind(&store.id).bind(store.execution_confirmed())
            .bind(&token).bind(!actions.is_empty()).bind(prior)
            .fetch_one(&mut *tx).await?
    } else {
        store.execution_confirmed()
    };
    let authority = &store.authority;
    authority.set_uncertain(true);
    let response = tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, tx.commit())
        .await
        .context("control_outcome_unknown")?;
    if let Err(error) = response {
        // Only a definitive server-side constraint rollback permits reuse.
        // Cancellation, transport loss and an indeterminate outcome stay fenced.
        if error
            .as_database_error()
            .and_then(|db| db.code())
            .is_some_and(|code| {
                matches!(
                    code.as_ref(),
                    "23502" | "23503" | "23505" | "23514" | "23P01"
                )
            })
        {
            authority.set_uncertain(false);
            return Err(error.into());
        }
        return Err(error).context("control_outcome_unknown");
    }
    authority.install_frontier(seq, token);
    authority.observe(seq);
    authority.set_uncertain(false);
    Ok(())
}

#[cfg(test)]
mod tests;
