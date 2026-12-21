//! PostgreSQL owns AdvanceRun admission, selection and attempt state. The
//! store-wide coordinator lock orders claims across worker pools. The shorter
//! allocator lock is shared with native publication for deterministic FIFO.
use super::{queue, Store};
use crate::{
    repos::work_items::{self, PreparedAdvanceClaim},
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer::owner::{self, AdvanceClaims},
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::collections::HashSet;

pub(in crate::session_store) mod receipts;

#[cfg(test)]
mod tests;

/// Separate the PostgreSQL allocator from imported historical row numbers.
pub(crate) const FIRST: i64 = 1_i64 << 62;

pub(crate) async fn begin(store: &Store) -> Result<Transaction<'static, Postgres>> {
    let mut pg = crate::review_storage::bounded(store.pg.begin()).await?;
    crate::review_storage::bounded(
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended(store_id,0)),
                pg_advisory_xact_lock_shared(hashtextextended(store_id,1)),
                pg_advisory_xact_lock(hashtextextended(store_id,3)),
                set_config('statement_timeout','2s',TRUE)
         FROM public.session_stores JOIN public.execution_frontiers f USING(store_id)
         WHERE store_id=$1 AND import_sha256=$2 AND f.applied_seq >= $3
           AND current_setting('synchronous_commit')='on'",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .fetch_one(&mut *pg),
    )
    .await
    .context("advance_owner_unavailable")?;
    Ok(pg)
}

pub(super) fn validate(item: &WorkItem) -> Result<()> {
    ensure!(
        item.kind == WorkItemKind::AdvanceRun
            && item.status == WorkItemStatus::Pending
            && item.attempt_count == 0
            && !item.id.is_empty(),
        "invalid_advance"
    );
    Ok(())
}

pub(crate) async fn insert(pg: &mut PgConnection, store: &str, item: &WorkItem) -> Result<()> {
    validate(item)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,2))")
        .bind(store)
        .execute(&mut *pg)
        .await?;
    sqlx::query(
        "INSERT INTO public.work_items
           (store_id,id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count,last_error,worktree_access_mode,queue_rowid)
         SELECT $1,$2,'advance_run',$3,'pending',$4,$5,$6,$7,0,$8,'none',
           GREATEST($9,COALESCE(MAX(queue_rowid),0)+1)
         FROM public.work_items WHERE store_id=$1
         HAVING NOT EXISTS (SELECT 1 FROM public.publication_guards
             WHERE store_id=$1 AND relation='review_source_quarantine')
         RETURNING queue_rowid")
        .bind(store).bind(&item.id).bind(&item.payload_json)
        .bind(item.run_id.map(|x|x.to_string())).bind(&item.stage_id)
        .bind(item.created_at.to_rfc3339()).bind(item.scheduled_at.to_rfc3339())
        .bind(&item.last_error).bind(FIRST).fetch_one(pg).await.context("advance_enqueue_denied")?;
    Ok(())
}

pub(crate) async fn enqueue(store: &Store, item: &WorkItem) -> Result<()> {
    let mut pg = begin(store).await?;
    insert(&mut pg, &store.id, item).await?;
    pg.commit().await.context("advance_enqueue_outcome_unknown")
}

pub(crate) fn decode(row: sqlx::postgres::PgRow) -> Result<WorkItem> {
    work_items::parse_work_item_row(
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
}

pub(crate) async fn read(
    store: &Store,
    id: Option<&str>,
    run: Option<String>,
    status: Option<String>,
) -> Result<Vec<WorkItem>> {
    let rows = crate::review_storage::bounded(
        sqlx::query(
            "SELECT w.id,w.kind,w.payload_json,w.status,w.run_id,w.stage_id,
                w.created_at,w.scheduled_at,w.attempt_count,w.last_error FROM public.session_stores s
         JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN public.work_items w ON w.store_id=s.store_id
           AND ($3::text IS NULL OR w.id=$3)
           AND ($4::text IS NULL OR w.run_id=$4)
           AND ($5::text IS NULL OR w.status=$5)
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq >= $6
           AND current_setting('synchronous_commit')='on'
         ORDER BY w.created_at COLLATE \"C\",w.queue_rowid",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(id)
        .bind(run)
        .bind(status)
        .bind(store.execution_confirmed())
        .fetch_all(&store.pg),
    )
    .await?;
    ensure!(!rows.is_empty(), "advance_owner_missing");
    rows.into_iter()
        .filter(|r| r.get::<Option<String>, _>("id").is_some())
        .map(decode)
        .collect()
}

pub(crate) enum Dispatch {
    Empty,
    Stopped,
    Other(queue::Permit),
    Single(WorkItem),
    Prefix(Vec<PreparedAdvanceClaim>),
}

pub(crate) async fn claim(
    identity: Option<&str>,
    store: &Store,
    lane: queue::Lane,
    claims: Option<&AdvanceClaims>,
    mut stopping: impl FnMut() -> bool + Send,
    mut clock: impl FnMut() -> DateTime<Utc> + Send,
) -> Result<Dispatch> {
    if stopping() {
        return Ok(Dispatch::Stopped);
    }
    // A control writer marks the frontier uncertain while COMMIT is in
    // flight. All entry points (including single-step dispatch) must join
    // its barrier before checking the reply or taking a pool connection.
    // Keep the guard through selection and commit so another writer cannot
    // enter that interval between the check and the PostgreSQL queue lock.
    let _admission = tokio::time::timeout(
        crate::review_storage::REMOTE_DEADLINE,
        store.publication_read(),
    ).await.context("advance_admission_timeout")?;
    super::native::require_confirmed(store)?;
    if stopping() {
        return Ok(Dispatch::Stopped);
    }
    let mut pg = begin(store).await?;
    let now = clock();
    let (live_ids, live_runs) = owner::live_snapshot(identity);
    let page = queue::page(
        &mut pg,
        store,
        lane,
        now,
        work_items::DUE_METADATA_PAGE_SIZE,
        &live_ids,
        &live_runs,
    )
    .await?;
    let Some(first) = page.first() else {
        pg.rollback().await?;
        return Ok(if stopping() {
            Dispatch::Stopped
        } else {
            Dispatch::Empty
        });
    };
    if first.2 != "advance_run" {
        pg.rollback().await?;
        return Ok(Dispatch::Other(first.clone()));
    }
    ensure!(first.0 >= FIRST, "legacy_dispatch_not_supported");
    // A coordinator may own either the column or payload run. Select at most
    // one per identity, without crossing another kind or a startup barrier.
    let ids: Vec<&str> = page
        .iter()
        .take_while(|r| r.2 == "advance_run" && r.0 >= FIRST)
        .map(|r| r.1.as_str())
        .collect();
    let rows=sqlx::query(
        "SELECT w.id,w.kind,w.payload_json,w.status,w.run_id,w.stage_id,
                w.created_at,w.scheduled_at,w.attempt_count,w.last_error, w.queue_rowid,
             ARRAY(SELECT scheduled_at FROM public.work_items repair
               WHERE repair.store_id=$1 AND repair.kind='startup_repair'
                 AND repair.status='pending') AS repairs,
             (SELECT COUNT(*) FROM public.work_items r WHERE r.store_id=$1 AND r.kind='advance_run'
              AND r.status='running' AND r.id<>ALL($3::text[])) AS running
         FROM public.work_items w
         WHERE w.store_id=$1 AND w.id=ANY($2::text[]) AND w.kind='advance_run' AND w.status='pending'
         ORDER BY w.scheduled_at COLLATE \"C\", w.queue_rowid FOR UPDATE OF w")
        .bind(&store.id).bind(&ids).bind(&live_ids).fetch_all(&mut *pg).await?;
    ensure!(rows.len() == ids.len(), "advance_selection_changed");
    let limit = if claims.is_some() {
        work_items::MAX_ADVANCE_CLAIM_PREFIX
    } else {
        1
    };
    let mut selected = vec![];
    let mut held = HashSet::new();
    let mut reservations = vec![];
    let mut starts = Vec::new();
    let mut quarantined = false;
    for (row, key) in rows.into_iter().zip(&page) {
        if stopping() || selected.len() >= limit {
            break;
        }
        let active: i64 = row.try_get("running")?;
        if active + live_ids.len() as i64 + selected.len() as i64
            >= work_items::MAX_CONCURRENT_ADVANCE_RUNS
        {
            break;
        }
        ensure!(
            row.try_get::<i64, _>("queue_rowid")? == key.0
                && row.try_get::<String, _>("id")? == key.1
                && row.try_get::<String, _>("created_at")? == key.3
                && row.try_get::<String, _>("scheduled_at")? == key.4
                && row.try_get::<i64, _>("attempt_count")? == key.5,
            "advance_selection_changed"
        );
        // A scheduled repair may become due during a prefix. Preserve the
        // exact sample of each claim, including sub-microsecond precision.
        let at = if selected.is_empty() { now } else { clock() };
        if !selected.is_empty() {
            let upper = work_items::indexable_due_timestamp(at);
            if row.try_get::<Vec<String>,_>("repairs")?.iter().any(|stamp| {
                stamp <= &upper && DateTime::parse_from_rfc3339(stamp)
                    .map_or(true, |v| v.with_timezone(&Utc) <= at)
            }) || !work_items::pending_timestamp(&key.4, &key.1,"scheduled_at")
                .is_some_and(|stamp| stamp <= at) { break; }
        }
        let mut item = decode(row)?;
        if let work_items::AdvancePayloadScope::Malformed(code) =
            work_items::classify_advance_payload_scope(&item.payload_json) {
            sqlx::query("UPDATE public.work_items w SET status='failed',failed_at=$4,last_error=$5
                WHERE store_id=$1 AND id=$2 AND kind='advance_run' AND status='pending'
                  AND attempt_count=$3 AND NOT EXISTS (SELECT 1 FROM public.publication_guards g
                    WHERE g.store_id=w.store_id AND g.relation='review_source_quarantine')
                RETURNING id")
                .bind(&store.id).bind(&item.id).bind(item.attempt_count)
                .bind(at.to_rfc3339()).bind(code).fetch_one(&mut *pg).await?;
            quarantined = true;
            continue;
        }
        let mut runs: Vec<_> = item.run_id.iter().map(ToString::to_string).collect();
        if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&item.payload_json) {
            if let Some(run) = payload["run_id"].as_str() {
                runs.push(run.to_owned());
            }
        }
        if runs.iter().any(|id| held.contains(id)) {
            continue;
        }
        held.extend(runs.iter().cloned());
        item.attempt_count = item
            .attempt_count
            .checked_add(1)
            .context("advance_attempt_overflow")?;
        item.status = WorkItemStatus::Running;
        if owner::capturing_claims() {
            let store_key = identity.context("missing_dispatch_identity")?;
            let reservation = owner::reserve_claim(store_key, &item.id, item.attempt_count, runs)
                .context("advance_owner_missing")?;
            reservations.push(reservation);
        } else {
            ensure!(claims.is_none(), "advance_capture_missing");
        }
        starts.push(at.to_rfc3339());
        selected.push(item);
    }
    if selected.is_empty() {
        if quarantined { pg.commit().await.context("advance_quarantine_outcome_unknown")?; }
        else { pg.rollback().await?; }
        return Ok(Dispatch::Stopped);
    }
    let selected_ids: Vec<&str> = selected.iter().map(|item| item.id.as_str()).collect();
    let updated=sqlx::query(
        "UPDATE public.work_items w SET status='running', started_at=chosen.started, attempt_count=attempt_count+1
         FROM unnest($2::text[], $3::text[]) AS chosen(item_id,started)
         WHERE store_id=$1 AND w.id=chosen.item_id AND status='pending' AND kind='advance_run'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards g WHERE g.store_id=w.store_id
                           AND g.relation='review_source_quarantine')")
        .bind(&store.id).bind(&selected_ids).bind(&starts).execute(&mut *pg).await
        .context("mark work item running")?;
    ensure!(
        updated.rows_affected() == selected.len() as u64,
        "advance_claim_denied"
    );
    // Check the whole owner set after SQL and before extracting any
    // producer root. Cancellation or an owner replacement rolls back the
    // transaction and removes only reservations from this attempt.
    let mut prepared = Vec::new();
    if let Some(claims) = claims {
        let identity = identity.context("missing_dispatch_identity")?;
        let keys:Vec<_> = selected.iter().map(|item| owner::ClaimKey{
            store:identity.to_owned(),item_id:item.id.clone(),attempt:item.attempt_count
        }).collect();
        ensure!(reservations.len()==keys.len(),"advance_reservation_missing");
        #[cfg(test)]
        work_items::advance_prefix_tests::before_prepare(claims,&keys)?;
        let all=claims.all();
        let mut unique=HashSet::new();
        let owners=keys.iter().zip(&reservations).map(|(key,reservation)|{
            ensure!(unique.insert(key), "duplicate exact Advance prefix key");
            let mut matching=all.iter().filter(|claim|claim.owner.key()==key);
            let claim=matching.next().context("Advance prefix captured owner missing before commit")?.clone();
            ensure!(matching.next().is_none() && reservation.owns_claim(&claim),
                 "advance_reservation_changed");
            Ok(claim)
        }).collect::<Result<Vec<_>>>()?;
        for (item,claim) in selected.iter().cloned().zip(owners) {
            let root=claim.take_root();
            prepared.push(PreparedAdvanceClaim{item,claim,root});
        }
        #[cfg(test)]
        work_items::advance_prefix_tests::before_commit().await;
    }
    pg.commit().await.context("advance_claim_outcome_unknown")?;
    for reservation in reservations {
        reservation.commit();
    }
    for item in &selected {
        work_items::trace_claim_diagnostic(identity, "claimed", Some(&item.id),
            Some((&item.kind,item.attempt_count)),Some(false),Some(live_ids.len()),Some(live_runs.len()),0,None,Some(1));
    }
    if claims.is_some() {
        Ok(Dispatch::Prefix(prepared))
    } else {
        Ok(Dispatch::Single(selected.remove(0)))
    }
}

pub(crate) fn native_row(row: &serde_json::Value) -> bool {
    row["kind"] == "advance_run" && row["queue_rowid"].as_i64().is_some_and(|id| id >= FIRST)
}
