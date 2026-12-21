//! Record fairness together with the report for the exact running attempt.
//! Read all candidate runs in a single snapshot, even at full queue depth.
use super::*;
use crate::{
    review_storage::bounded,
    session_store::{self, Store},
};
use anyhow::ensure;
use sqlx::PgConnection;

pub async fn last_served_by_run(
    pool: &PgPool,
    runs: &[String],
) -> Result<BTreeMap<String, DateTime<Utc>>> {
    if runs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let states = match session_store::get(pool) {
        Some(store) => latest(&store, "run", runs).await?,
        None => {
            let mut rows = Vec::new();
            for run in runs {
                if let Some(state) = get_service_state(pool, "run", run).await? {
                    rows.push(state);
                }
            }
            rows
        }
    };
    Ok(states
        .into_iter()
        .filter_map(|s| Some((s.scope_id, s.last_served_at?)))
        .collect())
}

pub(super) async fn latest(
    store: &Store,
    scope: &str,
    ids: &[String],
) -> Result<Vec<SchedulerServiceState>> {
    session_store::authority::native::wait_confirmed(store).await?;
    let rows: Vec<(String, Option<String>)> = bounded(
        sqlx::query_as(
            "SELECT requested.id,
              CASE WHEN e.facts IS NOT NULL AND (h.service IS NULL OR
                     (e.facts->>'updated_at')::timestamptz > (h.service->>'updated_at')::timestamptz)
                   THEN e.facts::text ELSE h.service::text END
          FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
          CROSS JOIN UNNEST($4::TEXT[]) requested(id)
          LEFT JOIN LATERAL (
              SELECT service FROM public.scheduler_reports
               WHERE store_id=s.store_id AND service IS NOT NULL
                 AND service->>'scope'=$3 AND service->>'scope_id'=requested.id
               ORDER BY revision DESC LIMIT 1
          ) h ON TRUE
          LEFT JOIN public.publication_guards e ON e.store_id=s.store_id
             AND e.relation='record_scheduler_service_state'
             AND e.identity=array_to_json(ARRAY[$3::text,requested.id])::text
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$5
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards g
                            WHERE g.store_id=s.store_id AND g.relation='review_source_quarantine')",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(scope)
        .bind(ids)
        .bind(store.execution_confirmed())
        .fetch_all(&store.pg),
    )
    .await?;
    ensure!(rows.len() == ids.len(), "scheduler_service_owner_missing");
    let mut states = Vec::new();
    for (id, value) in rows {
        if let Some(raw) = value {
            let state: SchedulerServiceState = serde_json::from_str(&raw)?;
            ensure!(
                state.scope == scope && state.scope_id == id,
                "scheduler_service_scope_mismatch"
            );
            states.push(state);
        }
    }
    Ok(states)
}

pub(super) async fn check_claim(
    conn: &mut PgConnection,
    store: &Store,
    state: &SchedulerServiceState,
) -> Result<()> {
    ensure!(
        state.scope == "run" && state.last_served_at.is_some(),
        "scheduler_invalid_service"
    );
    let work = state
        .last_claimed_work_item_id
        .as_deref()
        .context("scheduler_missing_claim")?;
    sqlx::query(
        "SELECT 1 FROM public.work_items
         WHERE store_id=$1 AND id=$2 AND run_id=$3 AND kind='invoke_agent'
           AND status='running' AND attempt_count>0 FOR SHARE",
    )
    .bind(&store.id)
    .bind(work)
    .bind(&state.scope_id)
    .fetch_one(conn)
    .await
    .context("scheduler_claim_mismatch")?;
    Ok(())
}
