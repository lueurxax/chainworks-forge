//! PostgreSQL decides the eligible page. Native coordinators claim under
//! the dispatch lock. For projected work the writer may only narrow this set.

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Row, PgPool};

use crate::repos::work_items::{
    indexable_due_timestamp, parse_work_item_row, pending_timestamp, DUE_METADATA_PAGE_SIZE,
    MAX_CONCURRENT_ADVANCE_RUNS,
};
use crate::review_storage::{bounded, StorageError, REMOTE_DEADLINE};
use crate::work_item::WorkItem;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    All,
    Coordinator,
    Invoke,
}

/// Reuse the command transaction when dispatch is part of an operation.
/// The gate and frontier are acquired on this connection before any
/// eligibility reads. A detached pool cannot obtain a dispatch permit.
pub(crate) async fn dispatch(conn:&mut sqlx::PgConnection) -> Result<String> {
    let owner=crate::session_store::connection::identity(conn).await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1,0)),
            pg_advisory_xact_lock_shared(hashtextextended($1,1)),
            pg_advisory_xact_lock(hashtextextended($1,3))
        FROM public.execution_frontiers f WHERE f.store_id=$1
            AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
                WHERE q.store_id=f.store_id AND q.relation='review_source_quarantine')")
        .bind(&owner).fetch_one(&mut *conn).await?;
    Ok(owner)
}

/// Startup runs before dispatch. A committed native publication already
/// settled the attempt. Only running rows can need a legacy repair record.
/// Read the binding and the queue in one statement so owner loss, quarantine
/// or an unconfirmed control commit can never count as an empty queue.
pub(crate) async fn startup_idle(
    pool: &PgPool,
    kind: crate::work_item::WorkItemKind,
) -> Result<bool> {
    let Some(store) = crate::session_store::operator_owner(pool).await? else {
        return Ok(false);
    };
    let _admission = tokio::time::timeout(REMOTE_DEADLINE, store.publication_read())
        .await.context("startup_queue_admission_timeout")?;
    super::native::require_confirmed(&store)?;
    bounded(sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM public.work_items w
             WHERE w.store_id=s.store_id AND w.status='running' AND w.kind=$4)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq=$3
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
               WHERE q.store_id=s.store_id AND q.relation='review_source_quarantine')"
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(store.execution_confirmed())
    .bind(kind.to_string())
    .fetch_one(&store.pg))
    .await
}

/// This is only a preclaim. The eventual writer compares the original payload,
/// scope, attempt and both timestamps and rechecks the completion barrier.
pub(crate) async fn invokes(
    pool: &PgPool,
    store: &super::Store,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<WorkItem>> {
    // Let an in-flight control commit finish. A pre-existing raw suffix is
    // delivered by the owner, never by opening a local reader in this poll.
    if super::native::require_confirmed(store).is_err() {
        tokio::time::timeout(REMOTE_DEADLINE, async {
            let admission = crate::session_store::publication_read(pool)
                .await
                .context("execution_queue_binding_missing")?;
            super::native::require_known(store)?;
            drop(admission);
            while store.authority.pending() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            super::native::require_confirmed(store)
        })
        .await
        .map_err(|_| StorageError::Unavailable)??;
    }

    // Hold one snapshot across metadata pages and the payload read. A bad
    // timestamp or a future fraction cannot cause a large body to be copied.
    let mut pg = bounded(
        store
            .pg
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY"),
    )
    .await?;
    let permits = page(&mut pg, store, Lane::Invoke, now, limit, &[], &[]).await?;
    if permits.is_empty() {
        bounded(pg.commit()).await?;
        return Ok(Vec::new());
    }
    let ids: Vec<_> = permits.iter().map(|p| p.1.as_str()).collect();
    let rows = bounded(
        sqlx::query(
            r#"SELECT id,kind,payload_json,status,run_id,stage_id,created_at,
                      scheduled_at,attempt_count,last_error
               FROM public.work_items
               WHERE store_id=$1 AND id=ANY($2::text[])
                 AND kind='invoke_agent' AND status='pending'
               ORDER BY scheduled_at COLLATE "C", queue_rowid"#,
        )
        .bind(&store.id)
        .bind(&ids)
        .fetch_all(&mut *pg),
    )
    .await
    .context("execution_queue_payload_unavailable")?;
    bounded(pg.commit()).await?;
    ensure!(rows.len() == ids.len(), "invoke_selection_changed");
    rows.into_iter()
        .map(|row| {
            parse_work_item_row(
                row.try_get("id")?,
                row.try_get("kind")?,
                row.try_get("payload_json")?,
                row.try_get("status")?,
                row.try_get("run_id")?,
                row.try_get("stage_id")?,
                row.try_get("created_at")?,
                row.try_get("scheduled_at")?,
                row.try_get("attempt_count")?,
                row.try_get("last_error")?,
            )
        })
        .collect()
}

pub(crate) type Permit = (i64, String, String, String, String, i64);

pub(super) fn completion_runs(alias: &str, lane: Lane) -> String {
    if lane == Lane::Invoke {
        // jsonb keeps only the last copy of a duplicate key. The old local
        // hold checked the first. Keep both fences in either run identity.
        format!(
            "ARRAY[{alias}.run_id] || ARRAY(
                SELECT value FROM json_each_text(
                    CASE WHEN pg_input_is_valid({alias}.payload_json,'json')
                         THEN CASE WHEN json_typeof({alias}.payload_json::json)='object'
                                   THEN {alias}.payload_json::json END END
                ) WHERE key='run_id')"
        )
    } else {
        format!(
            "ARRAY[{alias}.run_id, CASE WHEN pg_input_is_valid({alias}.payload_json,'jsonb')
                   THEN {alias}.payload_json::jsonb->>'run_id' END]"
        )
    }
}

// Pending and running exports always fence siblings. A failed row releases
// them only when that same attempt already finished every mandatory effect.
pub(super) const EXPORT_OWED: &str = "(
    owed.status IN ('pending','running') OR
    (owed.status='failed' AND (owed.run_id IS NULL OR owed.transition_export_sha256 IS DISTINCT FROM
        encode(sha256(convert_to(owed.store_id||'/'||owed.id||'/'||owed.run_id||'/'||
            owed.attempt_count::text||'/'||owed.payload_json,'UTF8')),'hex'))))";

/// A native coordinator reads and claims under one PostgreSQL dispatch lock.
pub(crate) async fn page(
    pg: &mut sqlx::PgConnection,
    store: &super::Store,
    lane: Lane,
    now: DateTime<Utc>,
    limit: i64,
    live_ids: &[String],
    live_runs: &[String],
) -> Result<Vec<Permit>> {
    let upper = indexable_due_timestamp(now);
    let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut permits = Vec::new();
    // A provider poll normally requests 128 entries. Keep that common case
    // in one snapshot, even when the backlog is larger than a metadata page.
    let page_size = limit.clamp(DUE_METADATA_PAGE_SIZE, 2 * DUE_METADATA_PAGE_SIZE);
    let mut after = (String::new(), i64::MIN);
    let predicate = match lane {
        Lane::All => "c.kind <> 'prepare_run_continuation'",
        Lane::Coordinator => "c.kind NOT IN ('invoke_agent','prepare_run_continuation')",
        Lane::Invoke => "c.kind = 'invoke_agent'",
    };
    let held_runs = completion_runs("held", lane);
    let candidate_runs = completion_runs("c", lane);
    // Empty polls cost one indexed read and return no payload. The left join
    // distinguishes a missing binding/frontier from a genuine empty queue.
    let sql = format!(
        r#"
        SELECT page.id, page.kind, page.created_at, page.scheduled_at,
               page.queue_rowid, page.attempt_count,
               CASE WHEN $9 AND page.id IS NOT NULL AND row_number() OVER
                    (ORDER BY page.scheduled_at COLLATE "C", page.queue_rowid)=1 THEN ARRAY(
                   SELECT scheduled_at FROM public.work_items
                    WHERE store_id=$1 AND status='pending' AND kind='startup_repair'
                      AND scheduled_at COLLATE "C" <= $3
               ) END AS repair_stamps
        FROM public.session_stores s
        JOIN public.execution_frontiers f USING (store_id)
        LEFT JOIN LATERAL (
          SELECT c.id, c.kind, c.created_at, c.scheduled_at, c.queue_rowid, c.attempt_count
            FROM public.work_items c
           WHERE c.store_id=s.store_id AND c.status='pending' AND ({predicate})
             AND c.scheduled_at COLLATE "C" <= $3
             AND (c.scheduled_at COLLATE "C", c.queue_rowid) > ($4,$5)
             -- A sibling queued before the transition may be older than
             -- the continuation which owns its mandatory export. After a
             -- lost reply the oldest export must reconcile its own child
             -- before the child becomes eligible. Retry dates can reorder.
             AND (c.kind NOT IN ('advance_run','invoke_agent') OR NOT EXISTS (
                 SELECT 1 FROM public.work_items owed
                  WHERE owed.store_id=$1 AND owed.kind='advance_run'
                    AND starts_with(owed.id,'transition-export:')
                    AND {EXPORT_OWED}
                    AND (c.kind<>'advance_run' OR NOT starts_with(c.id,'transition-export:')
                         OR owed.queue_rowid<c.queue_rowid)
                    AND ARRAY[owed.run_id] && ({candidate_runs})
             ))
             AND NOT EXISTS (
                 SELECT 1 FROM public.work_items held
                  WHERE held.store_id=$1 AND held.status='completion_pending'
                    AND (held.kind='startup_repair' OR c.kind='startup_repair'
                         OR c.id='advance-after-invoke:' || held.id
                         OR ({held_runs}) && ({candidate_runs}))
             )
             AND (c.kind='invoke_agent' OR (
                 c.id <> ALL($6::text[]) AND COALESCE(c.run_id,'') <> ALL($7::text[])
                 AND (cardinality($7::text[])=0 OR COALESCE(
                     CASE WHEN pg_input_is_valid(c.payload_json,'jsonb')
                          THEN c.payload_json::jsonb->>'run_id' END,'') <> ALL($7))
                 AND (c.kind <> 'advance_run' OR cardinality($6) + (
                     SELECT count(*) FROM public.work_items a
                      WHERE a.store_id=$1 AND a.kind='advance_run'
                        AND a.status='running' AND a.id <> ALL($6)
                 ) < {MAX_CONCURRENT_ADVANCE_RUNS})
                 AND (c.kind <> 'startup_repair' OR cardinality($6)=0)
                 AND NOT EXISTS (
                     SELECT 1 FROM public.work_items a
                      WHERE a.store_id=$1 AND a.status='running' AND a.kind <> 'invoke_agent'
                        AND (a.kind='startup_repair' OR c.kind='startup_repair'
                            OR ARRAY[a.run_id, CASE WHEN pg_input_is_valid(a.payload_json,'jsonb')
                                  THEN a.payload_json::jsonb->>'run_id' END]
                              && ARRAY[c.run_id, CASE WHEN pg_input_is_valid(c.payload_json,'jsonb')
                                  THEN c.payload_json::jsonb->>'run_id' END])
                 )
             ))
           ORDER BY c.scheduled_at COLLATE "C", c.queue_rowid LIMIT $8
        ) page ON TRUE
        WHERE s.store_id=$1 AND s.import_sha256=$2 AND current_setting('synchronous_commit')='on'
          AND f.applied_seq >= $10
          AND ($9 OR NOT EXISTS (SELECT 1 FROM public.publication_guards
            WHERE store_id=$1 AND relation='review_source_quarantine'))
        ORDER BY page.scheduled_at COLLATE "C", page.queue_rowid
    "#
    );
    let frontier = store.execution_confirmed();
    while permits.len() < wanted {
        let rows = crate::review_storage::bounded(
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(&store.id)
                .bind(&store.digest)
                .bind(&upper)
                .bind(&after.0)
                .bind(after.1)
                .bind(&live_ids)
                .bind(&live_runs)
                .bind(page_size)
                .bind(lane != Lane::Invoke)
                .bind(frontier)
                .fetch_all(&mut *pg),
        )
        .await
        .context("execution_queue_unavailable")?;
        let first = rows.first().context("execution_queue_binding_missing")?;
        // Never round RFC3339 timestamps to PostgreSQL microseconds. A broken
        // repair schedule in the indexed cohort must still drain this lane.
        let repair = first
            .try_get::<Option<Vec<String>>, _>("repair_stamps")?
            .unwrap_or_default()
            .iter()
            .any(|stamp| {
                DateTime::parse_from_rfc3339(stamp).map_or(true, |at| at.with_timezone(&Utc) <= now)
            });
        let exhausted = rows.len() < page_size as usize;
        for row in rows {
            let Some(id) = row.try_get::<Option<String>, _>("id")? else {
                break;
            };
            let kind: String = row.try_get("kind")?;
            let created: String = row.try_get("created_at")?;
            let scheduled: String = row.try_get("scheduled_at")?;
            let rowid: i64 = row.try_get("queue_rowid")?;
            let attempt: i64 = row.try_get("attempt_count")?;
            after = (scheduled.clone(), rowid);
            if repair && !matches!(kind.as_str(), "startup_repair" | "invoke_agent") {
                continue;
            }
            if pending_timestamp(&created, &id, "created_at").is_some()
                && pending_timestamp(&scheduled, &id, "scheduled_at").is_some_and(|due| due <= now)
            {
                permits.push((rowid, id, kind, created, scheduled, attempt));
                if permits.len() == wanted {
                    break;
                }
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(permits)
}
