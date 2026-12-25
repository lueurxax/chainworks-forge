pub use crate::session_store::authority::native::claim::{claim_invoke, InvokeStart};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{Row, Postgres, PgPool, Transaction};
use std::time::Instant;

use domain::agent::{AgentStatus, ArtifactSourceClaimState};
use domain::artifact_contracts::ArtifactSourceGenerationClaimKey;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use domain::provider::InvokeAgentCapacityConfig;
use domain::retry_authority::AdvanceRunPayloadV1;

use crate::pool::log_write_transaction;
use crate::session_store::authority::{advance, advance::Dispatch, queue};
use crate::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use crate::writer::begin_registered_immediate_transaction;

use super::scheduler;

mod accepted_output_completion;
mod invocation;
pub use invocation::Invocation;
#[cfg(test)]
mod advance_claim_tests;
#[cfg(test)]
mod due_time_tests;
#[cfg(test)]
mod noninvoke_absence_tests;
pub use accepted_output_completion::{
    complete_accepted_workflow_output_attempt, AcceptedWorkflowOutputCompletionDeferred,
};

// Persisted UTC timestamps use mixed RFC3339 precision and Z/+00:00 suffixes.
// This is an inclusive index bound for the current second, not proof that a
// candidate is due. Exact DateTime comparison below rejects future fractions.
pub(crate) fn indexable_due_timestamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub(crate) fn pending_timestamp(raw: &str, item_id: &str, field: &'static str) -> Option<DateTime<Utc>> {
    match DateTime::parse_from_rfc3339(raw) {
        Ok(time) => Some(time.with_timezone(&Utc)),
        Err(_) => {
            // Preserve malformed legacy rows and their original bytes. They
            // must not repeatedly hide a later valid candidate in the index.
            tracing::warn!(work_item_id = item_id, timestamp_field = field,
                "Skipped pending work item with invalid timestamp");
            None
        }
    }
}

pub async fn enqueue(pool: &PgPool, item: &WorkItem) -> Result<()> {
    if let Some(store) = crate::session_store::get(pool) {
        match item.kind {
            WorkItemKind::AdvanceRun => return advance::enqueue(&store, item).await,
            WorkItemKind::InvokeAgent => {
                return crate::session_store::authority::native::enqueue::invoke(pool, item).await;
            }
            _ => {}
        }
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.enqueue",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.enqueue",
        ),
        "work_items.enqueue",
    )
    .await?;
    enqueue_tx(&mut tx, item).await?;
    tx.commit().await?;
    log_write_transaction("work_items.enqueue", tx_started);
    Ok(())
}

/// Stage only in the owning Rust request. The command and its wake are
/// committed by the same PostgreSQL transaction, including on client loss.
pub async fn enqueue_coupled(tx: &mut crate::writer::QueuedTransaction, item: &WorkItem) -> Result<()> {
    if item.kind == WorkItemKind::AdvanceRun
        && tx.stage_advance_action(crate::session_store::AdvanceAction::Enqueue(item.clone()))
    {
        return Ok(());
    }
    enqueue_tx(tx, item).await
}

pub async fn enqueue_tx(tx: &mut Transaction<'_, Postgres>, item: &WorkItem) -> Result<()> {
    if item.kind == WorkItemKind::AdvanceRun {
        let id=queue::dispatch(tx).await?;
        return advance::insert(tx,&id,item).await;
    }
    let kind = item.kind.to_string();
    let status = item.status.to_string();
    let run_id = item.run_id.map(|r| r.to_string());
    let created_at = item.created_at.to_rfc3339();
    let scheduled_at = item.scheduled_at.to_rfc3339();

    let mut payload_json = std::borrow::Cow::Borrowed(item.payload_json.as_str());
    // Targeted retries may be constructed from a legacy payload retained
    // before backfill. Resolve its original authority in the enqueue transaction.
    if item.kind == WorkItemKind::InvokeAgent && item.payload_json.contains("p113_reviewer_assignment") {
        let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
        if payload.get("p113_reviewer_assignment").is_some() && payload.get("targeted_retry").is_some() {
            super::review_context::reviewer_assignments::normalize_retry_payload_tx(
                tx,item.run_id.context("missing reviewer work run")?,&item.id,&mut payload).await?;
            payload_json=std::borrow::Cow::Owned(payload.to_string());
        }
    }

    sqlx::query(
        r#"
        INSERT INTO work_items (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        "#,
    )
    .bind(&item.id)
    .bind(kind)
    .bind(payload_json.as_ref())
    .bind(status)
    .bind(run_id)
    .bind(&item.stage_id)
    .bind(created_at)
    .bind(scheduled_at)
    .bind(item.attempt_count)
    .bind(&item.last_error)
    .execute(&mut **tx)
    .await
    .context("enqueue work item")?;
    Ok(())
}

pub async fn claim_next(pool: &PgPool) -> Result<Option<WorkItem>> {
    claim_next_where(pool, "1 = 1").await
}

pub async fn claim_next_non_invoke(pool: &PgPool) -> Result<Option<WorkItem>> {
    claim_next_where(pool, NON_INVOKE_PREDICATE).await
}

const NON_INVOKE_PREDICATE: &str = "kind != 'invoke_agent'";

// Check both queue and payload identities on both sides.
// The caller supplies only the static alias of the candidate row.
macro_rules! completion_hold {
    ($candidate:literal) => {
        concat!(
            "(CASE WHEN EXISTS (SELECT 1 FROM work_items WHERE status='completion_pending')
              THEN EXISTS (
                  SELECT 1 FROM work_items AS held WHERE held.status='completion_pending'
                    AND (held.kind='startup_repair' OR ",
            $candidate,
            ".kind='startup_repair'
                      OR ",
            $candidate,
            ".id='advance-after-invoke:' || held.id
                      OR held.run_id IN (",
            $candidate,
            ".run_id,
                          CASE WHEN forge.valid_json(",
            $candidate,
            ".payload_json)
                            THEN forge.field(",
            $candidate,
            ".payload_json,'$.run_id') END)
                      OR CASE WHEN forge.valid_json(held.payload_json)
                            THEN forge.field(held.payload_json,'$.run_id') END IN (",
            $candidate,
            ".run_id,
                          CASE WHEN forge.valid_json(",
            $candidate,
            ".payload_json)
                            THEN forge.field(",
            $candidate,
            ".payload_json,'$.run_id') END))
              ) ELSE false END)"
        )
    };
}

/// Check a reservation in the writer snapshot, including a stale preclaim
/// selected before completion of its predecessor.
pub async fn completion_blocks_claim_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
) -> Result<bool> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS(SELECT 1 FROM work_items AS candidate WHERE candidate.id=$1 AND ",
        completion_hold!("candidate"),
        ")"
    ))
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await?)
}

// Selection, quota decisions and capacity checks all precede writer admission.
// Compare the selected invocation in the writer snapshot, preserving RFC3339
// precision even on older queues that used a different UTC suffix.
async fn still_pending_invoke_tx(
    tx: &mut Transaction<'_, Postgres>,
    expected: &WorkItem,
) -> Result<bool> {
    let stamps: Option<(String, String)> = sqlx::query_as(
        "SELECT created_at,scheduled_at FROM work_items
         WHERE id=$1 AND kind='invoke_agent' AND status='pending' AND attempt_count=$2
           AND payload_json=$3 AND run_id IS NOT DISTINCT FROM $4 AND stage_id IS NOT DISTINCT FROM $5",
    )
    .bind(&expected.id)
    .bind(expected.attempt_count)
    .bind(&expected.payload_json)
    .bind(expected.run_id.map(|run| run.to_string()))
    .bind(&expected.stage_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(stamps.is_some_and(|(created, scheduled)| {
        pending_timestamp(&created, &expected.id, "created_at") == Some(expected.created_at)
            && pending_timestamp(&scheduled, &expected.id, "scheduled_at") == Some(expected.scheduled_at)
    }))
}

/// Recheck eligibility in the pending-to-running CAS. A plain preclaim must
/// not rewrite payload_json or activate its assignment-preservation triggers.
pub async fn claim_invoke_unless_held_tx(
    tx: &mut Transaction<'_, Postgres>,
    expected: &WorkItem,
    payload_json: Option<&str>,
    started_at: &str,
) -> Result<bool> {
    if !still_pending_invoke_tx(tx, expected).await? {
        return Ok(false);
    }
    let id = &expected.id;
    let claim = match payload_json {
        Some(payload) => sqlx::query(concat!(
            "UPDATE work_items AS candidate SET status='running',started_at=$1,failed_at=NULL,
                last_error=NULL,attempt_count=attempt_count+1,payload_json=$3
             WHERE id=$2 AND status='pending' AND NOT ",
            completion_hold!("candidate")
        ))
        .bind(started_at)
        .bind(id)
        .bind(payload),
        None => sqlx::query(concat!(
            "UPDATE work_items AS candidate SET status='running',started_at=$1,failed_at=NULL,
                last_error=NULL,attempt_count=attempt_count+1
             WHERE id=$2 AND status='pending' AND NOT ",
            completion_hold!("candidate")
        ))
        .bind(started_at)
        .bind(id),
    };
    Ok(claim.execute(&mut **tx).await?.rows_affected() == 1)
}

/// Bound native advancement across all workers sharing this durable queue.
/// Provider starts retain their independent capacity admission.
pub const MAX_CONCURRENT_ADVANCE_RUNS: i64 = 8;

async fn claim_next_where(pool: &PgPool, kind_predicate: &str) -> Result<Option<WorkItem>> {
    claim_next_where_with_clock(pool, kind_predicate, Utc::now).await
}

async fn claim_next_where_with_clock(
    pool: &PgPool,
    kind_predicate: &str,
    clock: impl FnOnce() -> DateTime<Utc> + Send,
) -> Result<Option<WorkItem>> {
    let lane = if kind_predicate == NON_INVOKE_PREDICATE {
        queue::Lane::Coordinator
    } else {
        queue::Lane::All
    };
    let store = crate::session_store::get(pool).context("execution_owner_required")?;
    let identity = crate::writer::owner::pool_store_identity(pool);
    let at = clock();
    crate::writer::require_dispatch(pool).await?;
    match advance::claim(identity.as_deref(), &store, lane, None, ||false, ||at).await? {
        Dispatch::Single(item) => Ok(Some(item)),
        Dispatch::Empty | Dispatch::Stopped => Ok(None),
        Dispatch::Other(key) => claim_other(pool, &store, lane, key, at, ||false).await,
        Dispatch::Prefix(_) => anyhow::bail!("unexpected advance prefix"),
    }
}

// Empty polls and AdvanceRun never enter the command writer. Other kinds
// keep the command transaction and its durability barrier. A permit is only
// a hint across that boundary. Repeat the same owner-bound queue selection
// under the writer's dispatch lock and reject a changed head, including any
// difference in the original timestamp strings or attempt number.
async fn claim_other(
    pool: &PgPool, store: &crate::session_store::Store,
    lane: queue::Lane, permit: queue::Permit, now: DateTime<Utc>,
    mut stopping: impl FnMut() -> bool + Send,
) -> Result<Option<WorkItem>> {
    anyhow::ensure!(permit.2 != "advance_run", "invalid_dispatch_permit");
    let started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.claim_next",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.claim_next",
        ),
        "work_items.claim_next",
    ).await.context("begin claim_next transaction")?;
    let identity = crate::writer::owner::connection_store(&mut tx).await?;
    let (ids,runs) = crate::writer::owner::live_snapshot(identity.as_deref());
    let current = queue::page(&mut tx, store, lane, now, 1, &ids, &runs).await?;
    if current.first() != Some(&permit) || stopping() {
        tx.commit().await.context("commit empty claim_next")?;
        return Ok(None);
    }
    let raw = sqlx::query("UPDATE work_items
        SET status='running', started_at=$1, attempt_count=attempt_count+1
        WHERE id=$2 AND rowid=$3 AND kind=$4 AND created_at=$5 AND scheduled_at=$6
          AND status='pending' AND attempt_count=$7
        RETURNING id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count,last_error")
        .bind(now.to_rfc3339()).bind(&permit.1).bind(permit.0).bind(&permit.2)
        .bind(&permit.3).bind(&permit.4).bind(permit.5)
        .fetch_one(&mut **tx).await.context("claim_next CAS failed")?;
    let item = advance::decode(raw)?;
    tx.commit().await.context("commit claim_next")?;
    log_write_transaction("work_items.claim_next",started);
    trace_claim_diagnostic(identity.as_deref(),"claimed",Some(&item.id),
        Some((&item.kind,item.attempt_count)),None,Some(ids.len()),Some(runs.len()),0,None,Some(1));
    Ok(Some(item))
}

/// This is the runtime's atomic admission grain, not global execution capacity.
pub const MAX_ADVANCE_CLAIM_PREFIX: usize = 4;

pub struct PreparedAdvanceClaim {
    pub(crate) item: WorkItem,
    pub(crate) claim: std::sync::Arc<crate::writer::owner::AdvanceClaim>,
    pub(crate) root: crate::writer::owner::OwnerPermit,
}
impl PreparedAdvanceClaim {
    pub fn item(&self) -> &WorkItem { &self.item }
    pub fn matches_store(&self, pool: &PgPool) -> bool {
        crate::writer::owner::pool_store_identity(pool).as_deref() == Some(self.claim.owner.key().store.as_str())
    }
    pub fn claim(&self) -> &std::sync::Arc<crate::writer::owner::AdvanceClaim> { &self.claim }
    pub fn into_parts(self) -> (WorkItem, std::sync::Arc<crate::writer::owner::AdvanceClaim>, crate::writer::owner::OwnerPermit) {
        (self.item, self.claim, self.root)
    }
}

pub enum NoninvokeClaimPrefix {
    /// A committed nonempty prefix of at most four, with its existing roots.
    Advance(Vec<PreparedAdvanceClaim>),
    /// The one first eligible nonAdvance coordinator, claimed normally.
    Other(WorkItem),
    /// No eligible noninvoke item; only this outcome permits provider fallback.
    Empty,
    /// Stopped before admitting a prefix; provider fallback is forbidden.
    AdmissionStopped,
}

/// Admit a bounded FIFO runtime unit; this does not change the single-item API.
pub async fn claim_noninvoke_prefix(
    pool: &PgPool,
    claims: &crate::writer::owner::AdvanceClaims,
    is_stopping: impl FnMut() -> bool + Send,
) -> Result<NoninvokeClaimPrefix> {
    claim_noninvoke_prefix_with_clock(pool, claims, is_stopping, Utc::now).await
}

async fn claim_noninvoke_prefix_with_clock(
    pool: &PgPool,
    claims: &crate::writer::owner::AdvanceClaims,
    mut is_stopping: impl FnMut() -> bool + Send,
    mut clock: impl FnMut() -> DateTime<Utc> + Send,
) -> Result<NoninvokeClaimPrefix> {
    claims.capture(async {
        if is_stopping() { return Ok(NoninvokeClaimPrefix::AdmissionStopped); }
        crate::writer::require_dispatch(pool).await?;
        let store = crate::session_store::get(pool).context("execution_owner_required")?;
        let identity = crate::writer::owner::pool_store_identity(pool);
        match advance::claim(identity.as_deref(), &store, queue::Lane::Coordinator, Some(claims), &mut is_stopping, &mut clock).await? {
            Dispatch::Prefix(batch) => Ok(NoninvokeClaimPrefix::Advance(batch)),
            Dispatch::Empty => Ok(NoninvokeClaimPrefix::Empty),
            Dispatch::Stopped => Ok(NoninvokeClaimPrefix::AdmissionStopped),
            Dispatch::Single(_) => anyhow::bail!("missing runtime claim roots"),
            Dispatch::Other(key) => {
                let item = claim_other(pool,&store,queue::Lane::Coordinator,key,clock(),is_stopping).await?;
                // A stale candidate cannot prove absence for provider fallback.
                Ok(item.map_or(NoninvokeClaimPrefix::AdmissionStopped, NoninvokeClaimPrefix::Other))
            }
        }
    }).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn trace_claim_diagnostic(store: Option<&str>, reason: &'static str, item: Option<&str>,
    claimed: Option<(&WorkItemKind, i64)>, due_repair: Option<bool>, live_owner_ids: Option<usize>,
    live_owner_runs: Option<usize>, timestamp_skip_count: u64, quarantine_code: Option<&'static str>, actual_rows: Option<u64>) {
    let turn = crate::writer::owner::diagnostic_queue_turn();
    let store_hash = store.map(crate::writer::owner::trace_item_id);
    let item_hash = item.map(crate::writer::owner::trace_item_id);
    let kind = claimed.map(|(kind, _)| kind.to_string());
    tracing::trace!(target: "chainworks_queue_diagnostic",
        diagnostic_event = "claim_branch", event_version = 1,
        worker_seq = turn.as_ref().map(|t| t.worker_seq), turn_seq = turn.as_ref().map(|t| t.turn_seq),
        queue_family_seq = turn.as_ref().map(|t| t.queue_family_seq),
        store_hash = store_hash.as_deref().or_else(|| turn.as_ref().and_then(|t| t.store_hash.as_deref())).unwrap_or("unknown"),
        event_mono_us = crate::writer::owner::trace_mono_us(), reason, cap_reason = "unknown",
        work_item_id_hash = item_hash.as_deref(), work_item_attempt = claimed.map(|(_, attempt)| attempt),
        kind = kind.as_deref(), due_repair, live_owner_ids, live_owner_runs, timestamp_skip_count, quarantine_code, actual_rows,
        "Queue turn diagnostic");
}

pub async fn select_next_pending_invoke_agent_for_start_tx(
    tx: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
) -> Result<Option<WorkItem>> {
    Ok(select_pending_invoke_agents_for_start_tx(tx, now, 1)
        .await?
        .into_iter()
        .next())
}

pub async fn select_pending_invoke_agents_for_start(
    pool: &PgPool,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<WorkItem>> {
    let store=crate::session_store::get(pool).context("execution_owner_required")?;
    queue::invokes(pool,&store,now,limit).await
}

pub async fn select_pending_invoke_agents_for_start_tx(
    tx: &mut Transaction<'_, Postgres>,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<WorkItem>> {
    select_due_invoke_agents(&mut **tx, now, limit).await
}

pub(crate) const DUE_METADATA_PAGE_SIZE: i64 = 64;
const INVOKE_DUE_METADATA_SQL: &str = concat!(
    "SELECT id,created_at,scheduled_at,rowid AS queue_rowid FROM work_items
     WHERE status='pending' AND kind='invoke_agent' AND scheduled_at COLLATE \"C\"<=$1
       AND NOT ",
    completion_hold!("work_items"),
    " AND ($2::text IS NULL OR (scheduled_at COLLATE \"C\",rowid)>($2,$3))
     ORDER BY scheduled_at COLLATE \"C\" ASC,rowid ASC LIMIT $4"
);

async fn select_due_invoke_agents(
    conn: &mut sqlx::PgConnection,
    exact_now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<WorkItem>> {
    queue::dispatch(conn).await?;
    let wanted = if limit < 0 { usize::MAX } else { limit as usize };
    if wanted == 0 {
        return Ok(Vec::new());
    }
    let upper = indexable_due_timestamp(exact_now);
    let mut after: Option<(String, i64)> = None;
    let mut items = Vec::new();
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(INVOKE_DUE_METADATA_SQL))
            .bind(&upper)
            .bind(after.as_ref().map(|(stamp, _)| stamp.as_str()))
            .bind(after.as_ref().map(|(_, rowid)| *rowid).unwrap_or(0))
            .bind(DUE_METADATA_PAGE_SIZE)
            .fetch_all(&mut *conn)
            .await
            .context("select pending InvokeAgent metadata")?;
        let exhausted = rows.len() < DUE_METADATA_PAGE_SIZE as usize;
        let mut due_ids = Vec::new();
        for row in rows {
            let id: String = row.get("id");
            let scheduled: &str = row.get("scheduled_at");
            after = Some((scheduled.to_owned(), row.get("queue_rowid")));
            if pending_timestamp(row.get("created_at"), &id, "created_at").is_some()
                && pending_timestamp(scheduled, &id, "scheduled_at")
                    .is_some_and(|due| due <= exact_now)
            {
                due_ids.push(id);
            }
        }
        // Metadata and payload reads share one transaction/snapshot. Future or
        // invalid rows never consume the requested limit or copy large payloads.
        let take = due_ids.len().min(wanted.saturating_sub(items.len()));
        if take > 0 {
            let rows = sqlx::query(
                "SELECT id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,attempt_count,last_error
                 FROM work_items WHERE id IN (SELECT value FROM forge.entries($1))
                 ORDER BY scheduled_at ASC,rowid ASC",
            )
            .bind(serde_json::to_string(&due_ids[..take])?)
            .fetch_all(&mut *conn)
            .await
            .context("load due InvokeAgent payloads")?;
            for row in rows {
                items.push(parse_work_item_row(
                    row.get("id"), row.get("kind"), row.get("payload_json"), row.get("status"),
                    row.get("run_id"), row.get("stage_id"), row.get("created_at"),
                    row.get("scheduled_at"), row.get("attempt_count"), row.get("last_error"),
                )?);
            }
        }
        if items.len() >= wanted || exhausted {
            return Ok(items);
        }
    }
}

pub async fn list_pending_invoke_agents_for_run_stage_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_id: &str,
) -> Result<Vec<WorkItem>> {
    let pending_status = WorkItemStatus::Pending.to_string();
    let invoke_kind = WorkItemKind::InvokeAgent.to_string();
    let rows = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items
           WHERE status = $1 AND kind = $2 AND run_id = $3 AND stage_id = $4
           ORDER BY scheduled_at ASC, rowid ASC"#,
    )
    .bind(&pending_status)
    .bind(&invoke_kind)
    .bind(run_id.to_string())
    .bind(stage_id)
    .fetch_all(&mut **tx)
    .await
    .context("list pending InvokeAgent work items for run stage")?;

    rows.into_iter()
        .map(|row| {
            parse_work_item_row(
                row.get("id"),
                row.get("kind"),
                row.get("payload_json"),
                row.get("status"),
                row.get("run_id"),
                row.get("stage_id"),
                row.get("created_at"),
                row.get("scheduled_at"),
                row.get("attempt_count"),
                row.get("last_error"),
            )
        })
        .collect()
}

pub async fn release_pending_invoke_agent_quota_wait_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let pending_status = WorkItemStatus::Pending.to_string();
    let invoke_kind = WorkItemKind::InvokeAgent.to_string();
    let updated = sqlx::query(
        r#"UPDATE work_items
           SET scheduled_at = $1, last_error = NULL
           WHERE id = $2 AND status = $3 AND kind = $4"#,
    )
    .bind(now.to_rfc3339())
    .bind(work_item_id)
    .bind(&pending_status)
    .bind(&invoke_kind)
    .execute(&mut **tx)
    .await
    .context("release pending InvokeAgent provider quota wait")?
    .rows_affected();
    Ok(updated > 0)
}

pub async fn record_pending_invoke_agent_wait_reason(
    pool: &PgPool,
    expected: &WorkItem,
    reason: &str,
) -> Result<()> {
    const OPERATION: &str = "work_items.record_pending_invoke_agent_wait_reason";
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            OPERATION,
            crate::write_class::WriteLane::CriticalBarrier,
            format!("{OPERATION}:{}", expected.id),
        ),
        OPERATION,
    )
    .await?;
    if still_pending_invoke_tx(&mut tx, expected).await? {
        sqlx::query(
            "UPDATE work_items SET last_error=$1 WHERE id=$2 AND status='pending'
             AND kind='invoke_agent' AND last_error IS DISTINCT FROM $1",
        )
        .bind(reason)
        .bind(&expected.id)
        .execute(&mut **tx)
        .await
        .context("record pending InvokeAgent wait reason")?;
    }
    tx.commit().await?;
    Ok(())
}

/// Confirm the new backend before any provider can be started with it.
pub async fn apply_invoke_quota_fallback(
    pool: &PgPool,
    expected: &WorkItem,
    payload_json: &str,
) -> Result<bool> {
    const OPERATION: &str = "work_items.apply_invoke_quota_fallback";
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            OPERATION,
            crate::write_class::WriteLane::CriticalBarrier,
            format!("{OPERATION}:{}", expected.id),
        ),
        OPERATION,
    )
    .await?;
    if !still_pending_invoke_tx(&mut tx, expected).await?
        || completion_blocks_claim_tx(&mut tx, &expected.id).await?
    {
        tx.rollback().await?;
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE work_items SET payload_json=$1,last_error=NULL
         WHERE id=$2 AND status='pending' AND kind='invoke_agent'",
    )
    .bind(payload_json)
    .bind(&expected.id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(updated == 1)
}

pub async fn mark_claimed_running_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    now: DateTime<Utc>,
) -> Result<WorkItem> {
    anyhow::ensure!(
        !completion_blocks_claim_tx(tx, work_item_id).await?,
        "completion_receipt_pending"
    );
    queue::dispatch(tx).await?;
    let running_status = WorkItemStatus::Running.to_string();
    let pending_status = WorkItemStatus::Pending.to_string();
    let updated = sqlx::query(
        r#"UPDATE work_items
           SET status = $1, started_at = $2, attempt_count = attempt_count + 1
           WHERE id = $3 AND status = $4 AND kind='invoke_agent'"#,
    )
    .bind(&running_status)
    .bind(now.to_rfc3339())
    .bind(work_item_id)
    .bind(&pending_status)
    .execute(&mut **tx)
    .await
    .context("mark InvokeAgent work item running")?
    .rows_affected();
    if updated != 1 {
        anyhow::bail!("claim/start CAS failed for InvokeAgent work item {work_item_id}");
    }

    let row = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items
           WHERE id = $1"#,
    )
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await
    .context("load claimed work item")?;

    parse_work_item_row(
        row.get("id"),
        row.get("kind"),
        row.get("payload_json"),
        row.get("status"),
        row.get("run_id"),
        row.get("stage_id"),
        row.get("created_at"),
        row.get("scheduled_at"),
        row.get("attempt_count"),
        row.get("last_error"),
    )
}

pub async fn update_payload_json_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    payload_json: &str,
) -> Result<()> {
    sqlx::query(
        r#"UPDATE work_items
           SET payload_json = $1
           WHERE id = $2"#,
    )
    .bind(payload_json)
    .bind(work_item_id)
    .execute(&mut **tx)
    .await
    .context("update work item payload_json")?;
    Ok(())
}

pub async fn requeue_running_preclaimed_invoke_for_stage(
    pool: &PgPool,
    run_id: RunId,
    stage_execution_id: domain::ids::StageExecutionId,
    stage_id: &str,
) -> Result<usize> {
    let stage_execution_id = stage_execution_id.to_string();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_preclaimed_invoke",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_preclaimed_invoke",
        ),
        "work_items.requeue_preclaimed_invoke",
    )
    .await?;
    let requeued = requeue_running_preclaimed_invoke_for_stage_tx(
        &mut tx,
        run_id,
        &stage_execution_id,
        stage_id,
    )
    .await?;
    tx.commit()
        .await
        .context("commit preclaimed InvokeAgent requeue")?;
    Ok(requeued)
}

pub async fn requeue_running_preclaimed_invoke_for_stage_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_execution_id: &str,
    stage_id: &str,
) -> Result<usize> {
    let rows = sqlx::query(
        r#"SELECT wi.id, wi.payload_json
	           FROM work_items wi
	           LEFT JOIN agent_executions ae
	             ON forge.valid_json(wi.payload_json)
	             AND ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
           LEFT JOIN agent_execution_runtime_facts facts
             ON facts.agent_execution_id = ae.id
	           WHERE wi.run_id = $1 AND wi.stage_id = $2 AND wi.kind = $3 AND wi.status = $4
	             AND forge.valid_json(wi.payload_json)
	             AND NOT (
               forge.field_type(wi.payload_json, '$.targeted_retry') IS NOT NULL
                AND ae.status IN ($5, $6)
               AND facts.output_settlement IN (
                 'valid_outputs_from_completed_execution',
                 'valid_outputs_from_failed_execution'
               )
               AND COALESCE(facts.valid_required_outputs, 0) > 0
             )
             AND NOT EXISTS (SELECT 1 FROM workflow_native_release_holds h
                             WHERE h.run_id=wi.run_id AND h.agent_execution_id=ae.id)
           ORDER BY wi.scheduled_at ASC, wi.rowid ASC"#,
    )
    .bind(run_id.to_string())
    .bind(stage_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(AgentStatus::Completed.to_string())
    .bind(AgentStatus::Failed.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load running preclaimed InvokeAgent work items")?;

    let mut requeued = 0usize;
    for row in rows {
        let payload_json: String = row.get("payload_json");
        let mut payload = match serde_json::from_str::<serde_json::Value>(&payload_json) {
            Ok(payload) => payload,
            Err(_) => continue,
        };
        let has_preclaimed = payload
            .pointer("/p058_claimed/agent_execution_id")
            .is_some();
        let payload_stage_execution_id = payload
            .get("stage_execution_id")
            .and_then(|value| value.as_str());
        if !has_preclaimed || payload_stage_execution_id != Some(stage_execution_id) {
            continue;
        }
        supersede_abandoned_preclaim_for_retry_tx(
            tx,
            &row.get::<String, _>("id"),
            &payload,
            Utc::now(),
        )
        .await?;
        if let Some(object) = payload.as_object_mut() {
            object.remove("p058_claimed");
            object.insert(
                "p061_startup_recovery".to_string(),
                serde_json::json!({
                    "requeued_at": Utc::now().to_rfc3339(),
                    "reason": "startup_repair_preclaimed_invoke_agent",
                }),
            );
        }
        let payload_json = serde_json::to_string(&payload)
            .context("serialize startup recovery requeued InvokeAgent payload")?;

        sqlx::query(
            r#"UPDATE work_items
               SET status = $1, payload_json = $2, started_at = NULL, failed_at = NULL, last_error = NULL
               WHERE id = $3 AND status = $4"#,
        )
        .bind(WorkItemStatus::Pending.to_string())
        .bind(payload_json)
        .bind(row.get::<String, _>("id"))
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("requeue running preclaimed InvokeAgent work item")?;
        requeued += 1;
    }
    Ok(requeued)
}

pub async fn has_pending_or_running_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
) -> Result<bool> {
    let count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM work_items
           WHERE run_id = $1 AND status IN ($2, $3, 'completion_pending')"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_one(&mut **tx)
    .await
    .context("count pending/running work items by run")?;
    Ok(count > 0)
}

pub async fn settle_terminal_preclaimed_invoke_agent_executions(
    pool: &PgPool,
    fallback_completed_at: DateTime<Utc>,
) -> Result<u64> {
    // Settlement only changes preclaimed executions that are still marked
    // running. Avoid scanning every historical terminal InvokeAgent item when
    // there is no active execution to settle.
    let has_running_agent_execution: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_executions WHERE status = $1)")
            .bind(AgentStatus::Running.to_string())
            .fetch_one(pool)
            .await
            .context("check for running agent executions before terminal preclaim settlement")?;
    if !has_running_agent_execution {
        return Ok(0);
    }

    let times = crate::session_store::completion::unsettled_times(pool).await?;
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.settle_terminal_preclaimed_invoke_agent_executions",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.settle_terminal_preclaimed_invoke_agent_executions",
        ),
        "work_items.settle_terminal_preclaimed_invoke_agent_executions",
    )
    .await?;
    let settled = settle_terminal_with_times(&mut tx, fallback_completed_at, times.as_ref()).await?;
    tx.commit()
        .await
        .context("commit terminal preclaimed InvokeAgent execution settlement")?;
    log_write_transaction(
        "work_items.settle_terminal_preclaimed_invoke_agent_executions",
        tx_started,
    );
    Ok(settled)
}

pub async fn settle_terminal_preclaimed_invoke_agent_executions_tx(
    tx: &mut Transaction<'_, Postgres>,
    fallback_completed_at: DateTime<Utc>,
) -> Result<u64> {
    settle_terminal_with_times(tx, fallback_completed_at, None).await
}

async fn settle_terminal_with_times(
    tx: &mut Transaction<'_, Postgres>,
    fallback_completed_at: DateTime<Utc>,
    times: Option<&std::collections::HashMap<String, Option<String>>>,
) -> Result<u64> {
    let rows = sqlx::query(
        r#"SELECT id, payload_json, status, completed_at, failed_at
           FROM work_items
           WHERE kind = $1 AND status IN ($2, $3, $4)
           ORDER BY created_at ASC, rowid ASC"#,
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Completed.to_string())
    .bind(WorkItemStatus::Failed.to_string())
    .bind(WorkItemStatus::Cancelled.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load terminal preclaimed InvokeAgent work items")?;

    let mut settled = 0_u64;
    for row in rows {
        let payload_json: String = row.get("payload_json");
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
            continue;
        };
        let Some(agent_execution_id) = payload
            .pointer("/p058_claimed/agent_execution_id")
            .and_then(|value| value.as_str())
        else {
            continue;
        };

        let work_item_status: String = row.get("status");
        let agent_status = match work_item_status.as_str() {
            "completed" => AgentStatus::Completed,
            "failed" => AgentStatus::Failed,
            "cancelled" => AgentStatus::Cancelled,
            _ => continue,
        };
        let completed_at = row
            .get::<Option<String>, _>("completed_at")
            .or_else(|| times?.get(row.get::<&str, _>("id"))?.clone())
            .or_else(|| row.get::<Option<String>, _>("failed_at"))
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or(fallback_completed_at);

        let result = sqlx::query(
            r#"UPDATE agent_executions
               SET status = $1, completed_at = $2
               WHERE id = $3 AND status = $4"#,
        )
        .bind(agent_status.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(agent_execution_id)
        .bind(AgentStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!(
                "settle terminal preclaimed InvokeAgent execution for work item {}",
                row.get::<String, _>("id")
            )
        })?;
        settled += result.rows_affected();
        sqlx::query(
            r#"UPDATE artifact_source_generation_claims
               SET claim_state = $1,
                   closed_at = COALESCE(closed_at, $2),
                   updated_at = $2
               WHERE source_work_item_id = $3
                 AND agent_execution_id = $4
                 AND claim_state = $5"#,
        )
        .bind("closed")
        .bind(completed_at.to_rfc3339())
        .bind(row.get::<String, _>("id"))
        .bind(agent_execution_id)
        .bind("active")
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!(
                "close terminal preclaimed InvokeAgent source-generation claim for work item {}",
                row.get::<String, _>("id")
            )
        })?;
    }

    Ok(settled)
}

async fn supersede_abandoned_preclaim_for_retry_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    payload: &serde_json::Value,
    settled_at: DateTime<Utc>,
) -> Result<()> {
    let Some(claimed) = payload.get("p058_claimed") else {
        return Ok(());
    };
    let Some(agent_execution_id) = claimed
        .get("agent_execution_id")
        .and_then(|value| value.as_str())
    else {
        return Ok(());
    };
    let settled_at = settled_at.to_rfc3339();
    sqlx::query(
        r#"UPDATE agent_executions
           SET status = $1, completed_at = COALESCE(completed_at, $2)
           WHERE id = $3 AND status = $4"#,
    )
    .bind(AgentStatus::Cancelled.to_string())
    .bind(&settled_at)
    .bind(agent_execution_id)
    .bind(AgentStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("settle abandoned preclaimed InvokeAgent execution before retry")?;

    let Some(claim_key) = claimed
        .get("artifact_claim_key")
        .cloned()
        .and_then(|value| serde_json::from_value::<ArtifactSourceGenerationClaimKey>(value).ok())
    else {
        return Ok(());
    };
    sqlx::query(
        r#"UPDATE artifact_source_generation_claims
           SET claim_state = $1,
               superseding_work_item_id = $2,
               superseded_at = $3,
               updated_at = $3
           WHERE run_id = $4 AND owner_kind = $5 AND owner_id = $6 AND agent_execution_id = $7
             AND source_work_item_id = $8 AND claim_state = $9"#,
    )
    .bind(ArtifactSourceClaimState::SupersededPendingRetry.to_string())
    .bind(work_item_id)
    .bind(&settled_at)
    .bind(claim_key.run_id.to_string())
    .bind(claim_key.owner_kind.to_string())
    .bind(&claim_key.owner_id)
    .bind(agent_execution_id)
    .bind(&claim_key.source_work_item_id)
    .bind(ArtifactSourceClaimState::Active.to_string())
    .execute(&mut **tx)
    .await
    .context("supersede abandoned preclaimed source-generation claim before retry")?;

    Ok(())
}

pub async fn p080_requeue_running_invoke_agent_by_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    run_id: &str,
    stage_id: &str,
    scheduled_at: DateTime<Utc>,
    reason: &str,
    stale_class: &str,
) -> Result<bool> {
    let Some(row) = sqlx::query(
        r#"SELECT payload_json
           FROM work_items
           WHERE id = $1
             AND run_id = $2
             AND stage_id = $3
             AND kind = $4
             AND status = $5"#,
    )
    .bind(work_item_id)
    .bind(run_id)
    .bind(stage_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_optional(&mut **tx)
    .await
    .context("p080 load running InvokeAgent work item for repair")?
    else {
        return Ok(false);
    };

    let payload_json: String = row.get("payload_json");
    let mut payload = serde_json::from_str::<serde_json::Value>(&payload_json)
        .unwrap_or_else(|_| serde_json::json!({}));
    supersede_abandoned_preclaim_for_retry_tx(tx, work_item_id, &payload, scheduled_at).await?;

    if let Some(object) = payload.as_object_mut() {
        object.remove("p058_claimed");
        object.insert(
            "p080_reconciliation".to_string(),
            serde_json::json!({
                "requeued_at": scheduled_at.to_rfc3339(),
                "reason": reason,
                "source_work_item_id": work_item_id,
                "stale_class": stale_class
            }),
        );
    }

    let updated = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               payload_json = $2,
               scheduled_at = $3,
               started_at = NULL,
               completed_at = NULL,
               failed_at = NULL,
               last_error = $4
           WHERE id = $5
             AND run_id = $6
             AND stage_id = $7
             AND kind = $8
             AND status = $9"#,
    )
    .bind(WorkItemStatus::Pending.to_string())
    .bind(serde_json::to_string(&payload)?)
    .bind(scheduled_at.to_rfc3339())
    .bind(reason)
    .bind(work_item_id)
    .bind(run_id)
    .bind(stage_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("p080 requeue running InvokeAgent work item")?
    .rows_affected();

    Ok(updated == 1)
}

pub use crate::session_store::authority::advance_lifecycle::{
    native_active_advance_runs, recover_native_terminal_advances, recover_terminal_run_advances,
};
use crate::session_store::authority::advance_lifecycle::{self, Sweep};

/// PostgreSQL reads the active target identities under the dispatch lock.
/// The pre-binding adapter still uses its older, per-authority transactions.
pub async fn requeue_native_targeted_advances(
    pool: &PgPool,
    run: RunId,
    at: DateTime<Utc>,
) -> Result<Option<u64>> {
    advance_lifecycle::sweep(
        pool,
        Sweep::Restart { run, targeted: true },
        at,
        "startup_repair_abandoned_targeted_advance_run",
    )
    .await
}

pub async fn requeue_running_advance_by_run(
    pool: &PgPool,
    run_id: RunId,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::Restart { run: run_id, targeted: false },
        scheduled_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_running_advance_by_run",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_running_advance_by_run",
        ),
        "work_items.requeue_running_advance_by_run",
    )
    .await?;
    let requeued = requeue_running_advance_by_run_tx(&mut tx, run_id, scheduled_at, reason).await?;
    tx.commit()
        .await
        .context("commit requeue running AdvanceRun work items by run")?;
    log_write_transaction("work_items.requeue_running_advance_by_run", tx_started);
    Ok(requeued)
}

pub async fn requeue_running_advance_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1
             AND kind = $2
             AND status = $3"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("select running AdvanceRun work items by run")?;
    let mut requeued = 0;
    for row in rows {
        let id: String = row.get("id");
        if !advance_mutation_allowed_tx(tx, &id).await? {continue;}
        let payload: String = row.get("payload_json");
        match classify_advance_payload_scope(&payload) {
            AdvancePayloadScope::LegacyRunScoped => {
                let result = sqlx::query(
                    r#"UPDATE work_items
                       SET status = $1,
                           scheduled_at = $2,
                           attempt_count = attempt_count + 1,
                           last_error = $3
                       WHERE id = $4
                         AND status = $5"#,
                )
                .bind(WorkItemStatus::Pending.to_string())
                .bind(scheduled_at.to_rfc3339())
                .bind(reason)
                .bind(id)
                .bind(WorkItemStatus::Running.to_string())
                .execute(&mut **tx)
                .await
                .context("requeue run-scoped AdvanceRun work item")?;
                requeued += result.rows_affected();
            }
            AdvancePayloadScope::Targeted => {}
            AdvancePayloadScope::Malformed(code) => {
                quarantine_advance_work_item_tx(tx, &id, code).await?;
            }
        }
    }
    Ok(requeued)
}

pub async fn requeue_running_advance_by_retry_authority_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    retry_authority_id: &str,
    target_stage_execution_id: StageExecutionId,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1
             AND kind = $2
             AND status = $3"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("select running targeted AdvanceRun work items")?;

    let mut requeued = 0;
    for row in rows {
        let id: String = row.get("id");
        if !advance_mutation_allowed_tx(tx, &id).await? {continue;}
        let payload: String = row.get("payload_json");
        match advance_payload_matches_authority(
            &payload,
            retry_authority_id,
            target_stage_execution_id,
        ) {
            AdvancePayloadAuthorityMatch::Match => {}
            AdvancePayloadAuthorityMatch::NoMatch => continue,
            AdvancePayloadAuthorityMatch::Malformed(code) => {
                quarantine_advance_work_item_tx(tx, &id, code).await?;
                continue;
            }
        }
        let result = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   scheduled_at = $2,
                   attempt_count = attempt_count + 1,
                   last_error = $3
               WHERE id = $4
                 AND status = $5"#,
        )
        .bind(WorkItemStatus::Pending.to_string())
        .bind(scheduled_at.to_rfc3339())
        .bind(reason)
        .bind(id)
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("requeue targeted AdvanceRun work item")?;
        requeued += result.rows_affected();
    }
    Ok(requeued)
}

pub async fn complete_targeted_advance_runs_with_existing_invokes(
    pool: &PgPool,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::ExistingInvoke,
        completed_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.complete_targeted_advance_runs_with_existing_invokes",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.complete_targeted_advance_runs_with_existing_invokes",
        ),
        "work_items.complete_targeted_advance_runs_with_existing_invokes",
    )
    .await?;
    let completed =
        complete_targeted_advance_runs_with_existing_invokes_tx(&mut tx, completed_at, reason)
            .await?;
    tx.commit()
        .await
        .context("commit targeted AdvanceRun existing-invoke completion")?;
    log_write_transaction(
        "work_items.complete_targeted_advance_runs_with_existing_invokes",
        tx_started,
    );
    if completed > 0 {
        crate::session_store::flush_completions(pool).await?;
    }
    Ok(completed)
}

pub async fn complete_targeted_advance_runs_with_existing_invokes_tx(
    tx: &mut Transaction<'_, Postgres>,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, run_id, payload_json
           FROM work_items
           WHERE kind = $1
             AND status IN ($2, $3)"#,
    )
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("select pending/running targeted AdvanceRun items")?;

    let mut completed = 0;
    for row in rows {
        let id: String = row.get("id");
        if !advance_mutation_allowed_tx(tx, &id).await? {continue;}
        let run_id: Option<String> = row.get("run_id");
        let payload_json: String = row.get("payload_json");
        let payload =
            match parse_verified_targeted_advance_payload_tx(tx, &id, &payload_json).await? {
                Some(payload) => payload,
                None => continue,
            };
        if run_id.as_deref() != Some(payload.run_id.to_string().as_str()) {
            quarantine_advance_work_item_tx(tx, &id, "advance_run_payload_run_id_mismatch").await?;
            continue;
        }
        // An existing Invoke proves an entry dispatch already happened. Its
        // post-invoke Advance must still settle the stage and advance the run.
        if matches!(
            payload.enqueue_reason,
            Some(
                domain::retry_authority::AdvanceRunEnqueueReason::PostInvokeCompletion
                    | domain::retry_authority::AdvanceRunEnqueueReason::PostInvokeFailure
            )
        ) {
            continue;
        }
        let Some(target_stage_execution_id) = payload.target_stage_execution_id else {
            continue;
        };
        if !target_invoke_exists_tx(tx, &payload.run_id.to_string(), &target_stage_execution_id)
            .await?
        {
            continue;
        }
        let result = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   completed_at = $2,
                   last_error = $3
               WHERE id = $4
                 AND kind = $5
                 AND status IN ($6, $7)"#,
        )
        .bind(WorkItemStatus::Completed.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(reason)
        .bind(id)
        .bind(WorkItemKind::AdvanceRun.to_string())
        .bind(WorkItemStatus::Pending.to_string())
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("complete targeted AdvanceRun with existing InvokeAgent")?;
        completed += result.rows_affected();
    }
    Ok(completed)
}

pub async fn requeue_stale_running_targeted_advance_items(
    pool: &PgPool,
    stale_before: DateTime<Utc>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::Watchdog { before: stale_before, targeted_only: true },
        scheduled_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_stale_running_targeted_advance_items",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_stale_running_targeted_advance_items",
        ),
        "work_items.requeue_stale_running_targeted_advance_items",
    )
    .await?;
    let requeued = requeue_stale_running_targeted_advance_items_tx(
        &mut tx,
        stale_before,
        scheduled_at,
        reason,
    )
    .await?;
    tx.commit()
        .await
        .context("commit stale targeted AdvanceRun watchdog requeue")?;
    log_write_transaction(
        "work_items.requeue_stale_running_targeted_advance_items",
        tx_started,
    );
    Ok(requeued)
}

pub async fn requeue_stale_running_targeted_advance_items_tx(
    tx: &mut Transaction<'_, Postgres>,
    stale_before: DateTime<Utc>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, run_id, payload_json
           FROM work_items
           WHERE kind = $1
             AND status = $2
             AND COALESCE(started_at, scheduled_at) <= $3"#,
    )
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(stale_before.to_rfc3339())
    .fetch_all(&mut **tx)
    .await
    .context("select stale running targeted AdvanceRun items")?;

    let mut requeued = 0;
    for row in rows {
        let id: String = row.get("id");
        if !advance_mutation_allowed_tx(tx, &id).await? {continue;}
        let run_id: Option<String> = row.get("run_id");
        let payload_json: String = row.get("payload_json");
        let payload =
            match parse_verified_targeted_advance_payload_tx(tx, &id, &payload_json).await? {
                Some(payload) => payload,
                None => continue,
            };
        if run_id.as_deref() != Some(payload.run_id.to_string().as_str()) {
            quarantine_advance_work_item_tx(tx, &id, "advance_run_payload_run_id_mismatch").await?;
            continue;
        }
        requeued +=
            requeue_running_advance_work_item_by_id_tx(tx, &id, scheduled_at, reason).await?;
    }
    Ok(requeued)
}

pub async fn requeue_stale_running_advance_items(
    pool: &PgPool,
    stale_before: DateTime<Utc>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::Watchdog { before: stale_before, targeted_only: false },
        scheduled_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_stale_running_advance_items",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_stale_running_advance_items",
        ),
        "work_items.requeue_stale_running_advance_items",
    )
    .await?;
    let requeued =
        requeue_stale_running_advance_items_tx(&mut tx, stale_before, scheduled_at, reason).await?;
    tx.commit()
        .await
        .context("commit stale running AdvanceRun watchdog requeue")?;
    log_write_transaction("work_items.requeue_stale_running_advance_items", tx_started);
    Ok(requeued)
}

pub async fn requeue_stale_running_advance_items_tx(
    tx: &mut Transaction<'_, Postgres>,
    stale_before: DateTime<Utc>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, run_id, payload_json
           FROM work_items
           WHERE kind = $1
             AND status = $2
             AND COALESCE(started_at, scheduled_at) <= $3"#,
    )
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(stale_before.to_rfc3339())
    .fetch_all(&mut **tx)
    .await
    .context("select stale running AdvanceRun work items")?;

    let mut requeued = 0;
    for row in rows {
        let id: String = row.get("id");
        if !advance_mutation_allowed_tx(tx, &id).await? {continue;}
        let run_id: Option<String> = row.get("run_id");
        let payload: String = row.get("payload_json");
        match classify_advance_payload_scope(&payload) {
            AdvancePayloadScope::LegacyRunScoped => {
                requeued +=
                    requeue_running_advance_work_item_by_id_tx(tx, &id, scheduled_at, reason)
                        .await?;
            }
            AdvancePayloadScope::Targeted => {
                let payload = AdvanceRunPayloadV1::parse_json(&payload)
                    .context("parse targeted stale AdvanceRun payload")?;
                let Some(authority_id) = payload.retry_authority_id.as_deref() else {
                    quarantine_advance_work_item_tx(
                        tx,
                        &id,
                        "advance_run_payload_missing_retry_authority",
                    )
                    .await?;
                    continue;
                };
                let Some(target_stage_execution_id) = payload.target_stage_execution_id else {
                    quarantine_advance_work_item_tx(
                        tx,
                        &id,
                        "advance_run_payload_missing_target_for_authority",
                    )
                    .await?;
                    continue;
                };
                let payload_run_id = payload.run_id.to_string();
                let active_authority =
                    find_active_retry_authority_by_id_tx(tx, &payload_run_id, authority_id).await?;
                let Some(active_authority) = active_authority else {
                    continue;
                };
                let authority_target: String = active_authority.get("target_stage_execution_id");
                if authority_target != target_stage_execution_id.to_string() {
                    quarantine_advance_work_item_tx(
                        tx,
                        &id,
                        "advance_run_payload_target_authority_mismatch",
                    )
                    .await?;
                    continue;
                }
                if run_id.as_deref() != Some(payload.run_id.to_string().as_str()) {
                    quarantine_advance_work_item_tx(tx, &id, "advance_run_payload_run_id_mismatch")
                        .await?;
                    continue;
                }
                requeued +=
                    requeue_running_advance_work_item_by_id_tx(tx, &id, scheduled_at, reason)
                        .await?;
            }
            AdvancePayloadScope::Malformed(code) => {
                quarantine_advance_work_item_tx(tx, &id, code).await?;
            }
        }
    }
    Ok(requeued)
}

pub async fn requeue_running_advance_work_item_by_id(
    pool: &PgPool,
    id: &str,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::Abandoned(id),
        scheduled_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_running_advance_work_item_by_id",
            crate::write_class::WriteLane::CriticalBarrier,
            format!("work_items.requeue_running_advance_work_item_by_id:{id}"),
        ),
        "work_items.requeue_running_advance_work_item_by_id",
    )
    .await?;
    let requeued =
        requeue_running_advance_work_item_by_id_tx(&mut tx, id, scheduled_at, reason).await?;
    tx.commit()
        .await
        .context("commit requeue running AdvanceRun work item by id")?;
    log_write_transaction(
        "work_items.requeue_running_advance_work_item_by_id",
        tx_started,
    );
    Ok(requeued)
}

async fn requeue_running_advance_work_item_by_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if !advance_mutation_allowed_tx(tx, id).await? {return Ok(0);}
    let result = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               scheduled_at = $2,
               started_at = NULL,
               failed_at = NULL,
               attempt_count = attempt_count + 1,
               last_error = $3
           WHERE id = $4
             AND kind = $5
             AND status = $6"#,
    )
    .bind(WorkItemStatus::Pending.to_string())
    .bind(scheduled_at.to_rfc3339())
    .bind(reason)
    .bind(id)
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("requeue stale running AdvanceRun work item")?;
    Ok(result.rows_affected())
}

pub async fn requeue_running_steward_analysis_on_startup(
    pool: &PgPool,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if queue::startup_idle(pool, WorkItemKind::StewardAnalysis).await? {
        return Ok(0);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_running_steward_analysis_on_startup",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_running_steward_analysis_on_startup",
        ),
        "work_items.requeue_running_steward_analysis_on_startup",
    )
    .await?;
    let requeued =
        requeue_running_steward_analysis_on_startup_tx(&mut tx, scheduled_at, reason).await?;
    tx.commit()
        .await
        .context("commit requeue running StewardAnalysis work items")?;
    log_write_transaction(
        "work_items.requeue_running_steward_analysis_on_startup",
        tx_started,
    );
    Ok(requeued)
}

pub async fn requeue_running_steward_analysis_on_startup_tx(
    tx: &mut Transaction<'_, Postgres>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let pending = WorkItemStatus::Pending.to_string();
    let running = WorkItemStatus::Running.to_string();
    let result = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               scheduled_at = $2,
               started_at = NULL,
               completed_at = NULL,
               failed_at = NULL,
               attempt_count = attempt_count + 1,
               last_error = $3
           WHERE kind = $4
             AND status = $5"#,
    )
    .bind(pending)
    .bind(scheduled_at.to_rfc3339())
    .bind(reason)
    .bind(WorkItemKind::StewardAnalysis.to_string())
    .bind(running)
    .execute(&mut **tx)
    .await
    .context("requeue running StewardAnalysis work items on startup")?;
    Ok(result.rows_affected())
}

pub async fn requeue_running_invoke_agent_on_startup(
    pool: &PgPool,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if queue::startup_idle(pool, WorkItemKind::InvokeAgent).await? {
        return Ok(0);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_running_invoke_on_startup",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_running_invoke_on_startup",
        ),
        "work_items.requeue_running_invoke_on_startup",
    )
    .await?;
    let requeued =
        requeue_running_invoke_agent_on_startup_tx(&mut tx, scheduled_at, reason).await?;
    tx.commit()
        .await
        .context("commit requeue running InvokeAgent work items")?;
    log_write_transaction("work_items.requeue_running_invoke_on_startup", tx_started);
    Ok(requeued)
}

fn p082_source_command_journal_id_from_payload(payload: &serde_json::Value) -> Option<String> {
    [
        "/targeted_retry/journal_id",
        "/operator_retry_instruction/journal_id",
        "/source_command_journal_id",
        "/journal_id",
    ]
    .iter()
    .find_map(|pointer| {
        payload
            .pointer(pointer)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

async fn p082_latest_command_journal_id_for_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
) -> Result<Option<String>> {
    if run_id.trim().is_empty() {
        return Ok(None);
    }
    sqlx::query_scalar::<_, String>(
        r#"SELECT id
           FROM command_journal
           WHERE run_id = $1
           ORDER BY created_at DESC, id DESC
           LIMIT 1"#,
    )
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .context("load latest command journal id for P082 startup repair")
}

async fn p082_command_journal_run_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    journal_id: &str,
) -> Result<Option<String>> {
    if journal_id.trim().is_empty() {
        return Ok(None);
    }
    sqlx::query_scalar::<_, String>(
        r#"SELECT run_id
           FROM command_journal
           WHERE id = $1
           LIMIT 1"#,
    )
    .bind(journal_id)
    .fetch_optional(&mut **tx)
    .await
    .context("load command journal run owner for P082 startup repair")
}

async fn p082_resolve_source_command_journal_id_for_work_item_tx(
    tx: &mut Transaction<'_, Postgres>,
    payload: &serde_json::Value,
    authoritative_run_id: &str,
) -> Result<(Option<String>, &'static str)> {
    let mut integrity = "valid";
    if payload
        .get("run_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|payload_run_id| payload_run_id != authoritative_run_id)
    {
        integrity = "tamper_detected";
    }

    if let Some(journal_id) = p082_source_command_journal_id_from_payload(payload) {
        match p082_command_journal_run_id_tx(tx, &journal_id).await? {
            Some(journal_run_id) if journal_run_id == authoritative_run_id => {
                return Ok((Some(journal_id), integrity));
            }
            _ => {
                integrity = "tamper_detected";
            }
        }
    }

    Ok((
        p082_latest_command_journal_id_for_run_tx(tx, authoritative_run_id).await?,
        integrity,
    ))
}

pub async fn requeue_running_invoke_agent_on_startup_tx(
    tx: &mut Transaction<'_, Postgres>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let rows = sqlx::query(
        r#"SELECT wi.id, wi.run_id, wi.payload_json
	           FROM work_items wi
	           LEFT JOIN agent_executions ae
	             ON forge.valid_json(wi.payload_json)
	             AND ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
           LEFT JOIN agent_execution_runtime_facts facts
             ON facts.agent_execution_id = ae.id
	           WHERE wi.kind = $1 AND wi.status = $2
	             AND forge.valid_json(wi.payload_json)
	             AND NOT (
               forge.field_type(wi.payload_json, '$.targeted_retry') IS NOT NULL
               AND ae.status = 'completed'
               AND facts.output_settlement IN (
                 'valid_outputs_from_completed_execution',
                 'valid_outputs_from_failed_execution'
               )
               AND COALESCE(facts.valid_required_outputs, 0) > 0
             )
             AND NOT EXISTS (SELECT 1 FROM workflow_native_release_holds h
                             WHERE h.run_id=wi.run_id AND h.agent_execution_id=ae.id)
           ORDER BY wi.scheduled_at ASC, wi.rowid ASC"#,
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load running InvokeAgent work items on startup")?;

    let pending = WorkItemStatus::Pending.to_string();
    let running = WorkItemStatus::Running.to_string();
    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let mut requeued = 0_u64;
    for row in rows {
        let item_id: String = row.get("id");
        let run_id_for_repair: String = row.get("run_id");
        let payload_json: String = row.get("payload_json");
        let mut payload = serde_json::from_str::<serde_json::Value>(&payload_json)
            .unwrap_or_else(|_| serde_json::json!({}));
        let interrupted_execution_id = payload
            .pointer("/p058_claimed/agent_execution_id")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        supersede_abandoned_preclaim_for_retry_tx(tx, &item_id, &payload, scheduled_at).await?;
        let (source_command_journal_id_opt, projection_integrity) =
            p082_resolve_source_command_journal_id_for_work_item_tx(
                tx,
                &payload,
                &run_id_for_repair,
            )
            .await?;
        let Some(source_command_journal_id) = source_command_journal_id_opt else {
            // No command journal entry can be resolved for this work item.
            // P082-R01 requires a real command_journal.id; skip the startup repair record
            // and do a plain requeue without P082 metadata. Still strip p058_claimed so the
            // retried execution gets a fresh claim, and stamp p061_startup_recovery for parity.
            if let Some(object) = payload.as_object_mut() {
                object.remove("p058_claimed");
                object.insert(
                    "p061_startup_recovery".to_string(),
                    serde_json::json!({
                        "requeued_at": scheduled_at_rfc3339.clone(),
                        "reason": reason,
                        "source_work_item_id": item_id,
                        "requeue_generation": 1,
                        "max_requeue_generation": 1,
                    }),
                );
            }
            let updated = sqlx::query(
                r#"UPDATE work_items
                   SET status = $1,
                       payload_json = $2,
                       started_at = NULL,
                       completed_at = NULL,
                       failed_at = NULL,
                       last_error = $3
                   WHERE id = $4 AND status = $5"#,
            )
            .bind(&pending)
            .bind(serde_json::to_string(&payload)?)
            .bind(reason)
            .bind(&item_id)
            .bind(&running)
            .execute(&mut **tx)
            .await
            .context("requeue running InvokeAgent work item on startup (no journal)")?
            .rows_affected();
            if updated > 0 {
                settle_host_cleanup_after_startup_requeue_tx(
                    tx,
                    &item_id,
                    interrupted_execution_id.as_deref(),
                    scheduled_at,
                )
                .await?;
            }
            requeued += updated;
            continue;
        };
        // P082-R01: build the startup repair idempotency key and summary.
        // Key format: p082-requeue:{command_journal.id}:{source_work_item_id}:1.
        let repair_id = format!("p082-requeue:{source_command_journal_id}:{item_id}:1");
        let p082_summary = domain::recovery_matrix::build_startup_repair_summary(
            &repair_id,
            &item_id,
            &source_command_journal_id,
            1,
            1,
            false,
            60_000,
            &scheduled_at_rfc3339,
            false,
            None,
            "global",
        );
        let p082_readback = domain::recovery_matrix::build_readback_v1(
            "P082-R01",
            "repaired",
            "retry",
            domain::recovery_matrix::REASON_STARTUP_REQUEUE_ONCE,
            "Startup recovery requeued abandoned InvokeAgent work item.",
            "startup_repairs, work_items, command_journal",
            "startup_repairs, work_items",
            &repair_id,
            Some("startup_repairs.notes.p082_recovery_matrix_readback"),
            projection_integrity,
            &scheduled_at_rfc3339,
        );
        let p082_readback_with_summary =
            domain::recovery_matrix::set_readback_startup_repair(p082_readback, p082_summary, None);
        let notes_json = serde_json::json!({
            "p082_recovery_matrix_readback": p082_readback_with_summary,
        });
        // A duplicate INSERT aborts a PostgreSQL transaction, including any
        // subsequent attempt to classify the repair. Read the key while the
        // startup writer owns this transaction. Never interpret a failed
        // INSERT (including an unexpected concurrent insert) as a replay.
        let prior: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT run_id, repair_kind, notes FROM startup_repairs WHERE id = $1 FOR UPDATE",
        )
        .bind(&repair_id)
        .fetch_optional(&mut **tx)
        .await
        .context("load P082 startup repair before requeue")?;
        if let Some((owner, kind, existing_notes)) = prior {
            anyhow::ensure!(
                owner == run_id_for_repair && matches!(kind.as_str(), "p082_requeue_once" | "requeue_once"),
                "startup repair owner or kind mismatch"
            );
            let existing_r01_replay = existing_notes
                .as_deref()
                .and_then(|notes| serde_json::from_str::<serde_json::Value>(notes).ok())
                .is_some_and(|notes_json| {
                    notes_json
                        .pointer("/p082_recovery_matrix_readback/scenario_id")
                        .and_then(|value| value.as_str())
                        == Some("P082-R01")
                        && notes_json
                            .pointer("/p082_recovery_matrix_readback/recovery_reason_code")
                            .and_then(|value| value.as_str())
                            == Some(domain::recovery_matrix::REASON_STARTUP_REQUEUE_ONCE)
                        && notes_json
                            .pointer(
                                "/p082_recovery_matrix_readback/recovery_startup_repair_summary/startup_repair_id",
                            )
                            .and_then(|value| value.as_str())
                            == Some(repair_id.as_str())
                        && notes_json
                            .pointer(
                                "/p082_recovery_matrix_readback/recovery_startup_repair_summary/source_work_item_id",
                            )
                            .and_then(|value| value.as_str())
                            == Some(item_id.as_str())
                        && notes_json
                            .pointer(
                                "/p082_recovery_matrix_readback/recovery_startup_repair_summary/requeue_generation",
                            )
                            .and_then(|value| value.as_i64())
                            == Some(1)
                });
            let stamped_replay = payload
                .pointer("/p061_startup_recovery/startup_repair_id")
                .and_then(|value| value.as_str())
                == Some(repair_id.as_str())
                && payload
                    .pointer("/p061_startup_recovery/requeue_generation")
                    .and_then(|value| value.as_i64())
                    == Some(1)
                && payload
                    .pointer("/p061_startup_recovery/source_work_item_id")
                    .and_then(|value| value.as_str())
                    == Some(item_id.as_str());
            if stamped_replay || existing_r01_replay {
                if let Some(existing_notes) = existing_notes {
                    if let Ok(mut notes_json) =
                        serde_json::from_str::<serde_json::Value>(&existing_notes)
                    {
                        if let Some(summary) = notes_json
                            .get_mut("p082_recovery_matrix_readback")
                            .and_then(|rb| rb.get_mut("recovery_startup_repair_summary"))
                            .and_then(|summary| summary.as_object_mut())
                        {
                            summary.insert("replayed".to_string(), serde_json::Value::Bool(true));
                            summary.insert(
                                "next_retry_or_backoff_time".to_string(),
                                serde_json::Value::String(scheduled_at_rfc3339.clone()),
                            );
                            sqlx::query("UPDATE startup_repairs SET notes = $1 WHERE id = $2")
                                .bind(notes_json.to_string())
                                .bind(&repair_id)
                                .execute(&mut **tx)
                                .await
                                .context("record P082 startup repair replay")?;
                        }
                    }
                }
                if let Some(object) = payload.as_object_mut() {
                    object.remove("p058_claimed");
                    object.insert(
                        "p061_startup_recovery".to_string(),
                        serde_json::json!({
                            "requeued_at": scheduled_at_rfc3339.clone(),
                            "reason": reason,
                            "startup_repair_id": repair_id,
                            "source_command_journal_id": source_command_journal_id,
                            "source_work_item_id": item_id,
                            "requeue_generation": 1,
                            "max_requeue_generation": 1,
                            "replayed": true,
                        }),
                    );
                }
                let updated = sqlx::query(
                    r#"UPDATE work_items
                       SET status = $1,
                           payload_json = $2,
                           started_at = NULL,
                           completed_at = NULL,
                           failed_at = NULL,
                           last_error = $3
                       WHERE id = $4 AND status = $5"#,
                )
                .bind(&pending)
                .bind(serde_json::to_string(&payload)?)
                .bind(reason)
                .bind(&item_id)
                .bind(&running)
                .execute(&mut **tx)
                .await
                .context("replay startup requeue for InvokeAgent work item")?
                .rows_affected();
                if updated > 0 {
                    settle_host_cleanup_after_startup_requeue_tx(
                        tx,
                        &item_id,
                        interrupted_execution_id.as_deref(),
                        scheduled_at,
                    )
                    .await?;
                    crate::metrics::increment_counter_with_label(
                        "p082_recovery_idempotency_replay_total",
                        "P082-R15:repair_crash_resume_idempotent",
                    );
                    requeued += updated;
                }
                continue;
            }
            // P082-R16: idempotency key already exists — generation 1 was already consumed.
            // Do NOT write a second startup_repairs row (one-idempotency-row invariant).
            // UPDATE startup_repairs.notes with the R16 readback so Source 1 of the
            // readbacks_for_run accessor surfaces it from the approved storage owner
            // (startup_repairs.notes.p082_recovery_matrix_readback).
            // replayed=true: the same exhausted key was re-observed (semantically correct).
            // Source 10 (R15 classifier) guards against misclassification by checking
            // recovery_reason_code != startup_requeue_exhausted before emitting R15.
            let held_summary = domain::recovery_matrix::build_startup_repair_summary(
                &repair_id,
                &item_id,
                &source_command_journal_id,
                1,
                1,
                true,
                60_000,
                &scheduled_at_rfc3339,
                false,
                None,
                "global",
            );
            let held_readback = domain::recovery_matrix::set_readback_startup_repair(
                domain::recovery_matrix::build_readback_v1(
                    "P082-R16",
                    "held",
                    "wait",
                    domain::recovery_matrix::REASON_STARTUP_REQUEUE_EXHAUSTED,
                    "Startup requeue generation 1 was already consumed; no duplicate work was enqueued.",
                    "startup_repairs, work_items",
                    "startup_repairs, work_items",
                    &repair_id,
                    Some("startup_repairs.notes.p082_recovery_matrix_readback"),
                    "valid",
                    &scheduled_at_rfc3339,
                ),
                held_summary,
                Some("Startup requeue exhausted: generation 1 was already consumed. Use existing recovery inspection or cancellation paths to clear the hold."),
            );
            let r16_notes = serde_json::json!({
                "p082_recovery_matrix_readback": held_readback,
            });
            sqlx::query("UPDATE startup_repairs SET notes = $1 WHERE id = $2")
                .bind(r16_notes.to_string())
                .bind(&repair_id)
                .execute(&mut **tx)
                .await
                .context("update startup_repairs notes for P082-R16 held state")?;
            crate::metrics::increment_counter_with_label(
                "p082_recovery_idempotency_replay_total",
                "P082-R16:startup_requeue_exhausted",
            );
            sqlx::query(
                r#"UPDATE work_items
                   SET status = $1, failed_at = $2, last_error = $3
                   WHERE id = $4 AND status = $5"#,
            )
            .bind(WorkItemStatus::Failed.to_string())
            .bind(scheduled_at.to_rfc3339())
            .bind("startup_requeue_exhausted: generation 1 already consumed")
            .bind(&item_id)
            .bind(WorkItemStatus::Running.to_string())
            .execute(&mut **tx)
            .await
            .context("fail running InvokeAgent work item on startup requeue exhaustion")?;
            continue;
        }
        super::startup_repairs::record_tx(
            &mut **tx,
            &repair_id,
            &run_id_for_repair,
            "p082_requeue_once",
            scheduled_at,
            Some(&notes_json.to_string()),
        )
        .await?;
        if let Some(object) = payload.as_object_mut() {
            object.remove("p058_claimed");
            object.insert(
                "p061_startup_recovery".to_string(),
                serde_json::json!({
                    "requeued_at": scheduled_at_rfc3339.clone(),
                    "reason": reason,
                    "startup_repair_id": repair_id,
                    "source_command_journal_id": source_command_journal_id,
                    "source_work_item_id": item_id,
                    "requeue_generation": 1,
                    "max_requeue_generation": 1,
                }),
            );
        }
        let updated = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   payload_json = $2,
                   started_at = NULL,
                   completed_at = NULL,
                   failed_at = NULL,
                   last_error = $3
               WHERE id = $4 AND status = $5"#,
        )
        .bind(&pending)
        .bind(serde_json::to_string(&payload)?)
        .bind(reason)
        .bind(&item_id)
        .bind(&running)
        .execute(&mut **tx)
        .await
        .context("requeue running InvokeAgent work item on startup")?
        .rows_affected();
        if updated > 0 {
            settle_host_cleanup_after_startup_requeue_tx(
                tx,
                &item_id,
                interrupted_execution_id.as_deref(),
                scheduled_at,
            )
            .await?;
            crate::metrics::increment_counter_with_label(
                "p082_recovery_idempotency_replay_total",
                "P082-R01:startup_requeue_once",
            );
        }
        requeued += updated;
    }
    Ok(requeued)
}

async fn settle_host_cleanup_after_startup_requeue_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    agent_execution_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    let Some(agent_execution_id) = agent_execution_id else {
        return Ok(());
    };
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        r#"SELECT h.epoch_id, ae.session_generation_id
           FROM host_interruption_affected_executions h
           JOIN agent_executions ae ON ae.id = h.agent_execution_id AND ae.stage_execution_id = h.stage_execution_id
           JOIN work_items wi ON wi.id = $1 AND wi.run_id = h.run_id
             AND forge.valid_json(wi.payload_json) AND forge.field(wi.payload_json,'$.stage_execution_id') = h.stage_execution_id
           WHERE h.agent_execution_id = $2 AND h.settlement_status = 'cleanup_pending'
             AND h.cleanup_status = 'pending' AND wi.status = 'pending'"#,
    ).bind(work_item_id).bind(agent_execution_id).fetch_all(&mut **tx).await?;
    for (epoch_id, generation_id) in rows {
        if let Some(generation_id) = generation_id {
            if let Some(generation) =
                super::sessions::find_generation_by_id_tx(tx, &generation_id).await?
            {
                if generation.status == domain::session::SessionGenerationStatus::Active {
                    super::sessions::end_generation_tx(
                        tx,
                        &generation_id,
                        domain::session::SessionGenerationStatus::Invalidated,
                        "host_interruption_startup_recovery",
                        now,
                    )
                    .await?;
                    super::sessions::insert_event_tx(tx, &domain::session::SessionEvent {
                        id: uuid::Uuid::new_v4().to_string(),
                        lineage_id: generation.lineage_id,
                        generation_id,
                        event_type: domain::session::SessionEventType::Invalidated,
                        recorded_at: now,
                        details_json: Some(serde_json::json!({
                            "reason": "host_interruption_startup_recovery", "epoch_id": epoch_id,
                        }).to_string()),
                    }).await?;
                }
            }
        }
        // Startup repair owns this retry. Do not claim the interrupted cleanup
        // succeeded or let its old generation/phase-one fence leak into reuse.
        sqlx::query(
            r#"UPDATE host_interruption_affected_executions
               SET settlement_status = 'retry_recovered_on_startup', cleanup_status = 'unknown_after_restart', retry_enqueued_at = $1
               WHERE epoch_id = $2 AND agent_execution_id = $3 AND settlement_status = 'cleanup_pending'"#,
        ).bind(now.to_rfc3339()).bind(epoch_id).bind(agent_execution_id)
            .execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
    pool: &PgPool,
    _reason: &str,
) -> Result<u64> {
    if let Some(store) = crate::session_store::operator_owner(pool).await? {
        // A native publication closes the agent and work in one transaction.
        // Old coupled settlements may leave terminal agents on running work.
        // Determine whether there is anything to reconcile from the owning
        // snapshot, even during startup or before the first local projection.
        if !crate::session_store::authority::finish::needs_reconciliation(&store).await? {
            return Ok(0);
        }
    }
    // This recovery only applies to already-claimed InvokeAgent items. Avoid
    // the expensive artifact-claim join while the queue has no such work: the
    // executor calls this sweep before every scheduling pass.
    let has_running_invoke: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE kind = $1 AND status = $2)",
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_one(pool)
    .await
    .context("check for running InvokeAgent work items before terminal recovery")?;
    if !has_running_invoke {
        return Ok(0);
    }

    let rows = sqlx::query(
        r#"
	        SELECT wi.id, wi.attempt_count, ae.id AS execution,
                forge.field(wi.payload_json,'$.workflow_data_plane') AS plane
	        FROM work_items wi
	        JOIN stage_executions se
	          ON forge.valid_json(wi.payload_json)
	         AND se.id = forge.field(wi.payload_json,'$.stage_execution_id')
	         AND se.run_id = wi.run_id
	        JOIN agent_executions ae
	          ON forge.valid_json(wi.payload_json)
	         AND ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
         AND ae.stage_execution_id = se.id
	         AND ae.status IN ($1, $8)
        JOIN artifact_source_generation_claims claim
          ON claim.run_id = wi.run_id
         AND claim.stage_execution_id = se.id
         AND claim.agent_execution_id = ae.id
         AND claim.source_work_item_id = wi.id
         AND claim.claim_state IN ($4, $5)
        JOIN agent_execution_runtime_facts facts
          ON facts.agent_execution_id = ae.id
	        WHERE wi.kind = $6
	          AND wi.status = $7
	          AND forge.valid_json(wi.payload_json)
	          AND wi.id NOT LIKE 'auto-contract-output-retry:%'
          AND (
            (
              facts.output_settlement IN ($2, $3)
              AND COALESCE(facts.valid_required_outputs, 0) > 0
            )
            OR EXISTS (
              SELECT 1
              FROM artifact_contract_generations gen
              WHERE gen.run_id = wi.run_id
                AND gen.source_stage_execution_id = se.id
                AND gen.source_agent_execution_id = ae.id
                AND gen.source_work_item_id = wi.id
                AND gen.output_settlement IN ($2, $3)
                AND gen.valid = 1
                AND gen.source_generation_verified = 1
            )
            OR EXISTS (
              SELECT 1
              FROM agent_execution_discovery_diagnostics diag
              WHERE diag.agent_execution_id = ae.id
                AND COALESCE(diag.missing_required_output_count, 0) = 0
                AND COALESCE(diag.rejected_output_count, 0) = 0
                AND COALESCE(diag.stale_output_count, 0) = 0
            )
          )
          AND (
            (
              forge.field_type(wi.payload_json, '$.retry_authority_id') IS NULL
              AND forge.field_type(wi.payload_json, '$.targeted_retry') IS NULL
            )
            OR (
              forge.field(wi.payload_json,'$.targeted_retry.target_stage_execution_id')
                = forge.field(wi.payload_json,'$.p058_claimed.artifact_claim_key.stage_execution_id')
              AND forge.field(wi.payload_json,'$.targeted_retry.retry_authority_id')
                = forge.field(wi.payload_json,'$.retry_authority_id')
              AND forge.field(wi.payload_json,'$.targeted_retry.target_stage_execution_id') IS NOT NULL
              AND forge.field(wi.payload_json,'$.p058_claimed.artifact_claim_key.stage_execution_id') IS NOT NULL
            )
          )
          AND forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id') IS NOT NULL
        ORDER BY wi.scheduled_at ASC, wi.rowid ASC
        "#,
    )
    .bind(AgentStatus::Completed.to_string())
    .bind("valid_outputs_from_completed_execution")
    .bind("valid_outputs_from_failed_execution")
    .bind(ArtifactSourceClaimState::Active.to_string())
    .bind(ArtifactSourceClaimState::Closed.to_string())
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(AgentStatus::Failed.to_string())
    .fetch_all(pool)
    .await
    .context("select running InvokeAgent work items with terminal valid agent outputs")?;

    let mut completed = 0_u64;
    for row in rows {
        let item_id: String = row.get("id");
        let execution = row.try_get::<String, _>("execution")?.parse::<AgentExecutionId>()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let capacity = InvokeAgentCapacityConfig::default();
        if row.try_get::<Option<String>, _>("plane")?.as_deref() == Some("forge_api_v1") {
            // Terminal runtime facts and delivery diagnostics cannot stand
            // in for the immutable acceptance of this particular attempt.
            if complete_accepted_workflow_output_attempt(pool, &item_id, execution, &capacity)
                .await?.is_none()
            {
                let error = super::workflow_outputs::OutputError::Scope;
                fail_checked_attempt(pool, &item_id, &error.to_string(), Some(execution),
                    &capacity, Some(row.try_get("attempt_count")?)).await?;
                return Err(error.into());
            }
        } else {
            complete_attempt_with_capacity(pool, &item_id, Some(execution), &capacity)
                .await
                .with_context(|| format!("complete recovered InvokeAgent work item {item_id}"))?;
        }
        completed += 1;
    }

    Ok(completed)
}

pub async fn fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
    pool: &PgPool,
    reason: &str,
) -> Result<u64> {
    if queue::startup_idle(pool, WorkItemKind::InvokeAgent).await? {
        return Ok(0);
    }
    let rows = sqlx::query(
        r#"
		        SELECT wi.id
		        FROM work_items wi
		        JOIN stage_executions se
		          ON forge.valid_json(wi.payload_json)
		         AND se.id = forge.field(wi.payload_json,'$.stage_execution_id')
		         AND se.run_id = wi.run_id
		        JOIN agent_executions ae
		          ON ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
		         AND ae.stage_execution_id = se.id
	         AND ae.status IN ($1, $2)
        LEFT JOIN agent_execution_runtime_facts facts
          ON facts.agent_execution_id = ae.id
	        WHERE wi.kind = $3
	          AND wi.status = $4
	          AND forge.valid_json(wi.payload_json)
          AND NOT (
            facts.output_settlement IN ($5, $6)
            AND COALESCE(facts.valid_required_outputs, 0) > 0
          )
          AND NOT EXISTS (
            SELECT 1
            FROM agent_execution_discovery_diagnostics diag
            WHERE diag.agent_execution_id = ae.id
              AND COALESCE(diag.missing_required_output_count, 0) = 0
              AND COALESCE(diag.rejected_output_count, 0) = 0
              AND COALESCE(diag.stale_output_count, 0) = 0
          )
          AND forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id') IS NOT NULL
        ORDER BY wi.scheduled_at ASC, wi.rowid ASC
        "#,
    )
    .bind(AgentStatus::Failed.to_string())
    .bind(AgentStatus::Cancelled.to_string())
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind("valid_outputs_from_completed_execution")
    .bind("valid_outputs_from_failed_execution")
    .fetch_all(pool)
    .await
    .context("select running InvokeAgent work items with terminal failed agent outputs")?;

    let mut failed = 0_u64;
    for row in rows {
        let item_id: String = row.get("id");
        fail(pool, &item_id, reason)
            .await
            .with_context(|| format!("fail recovered InvokeAgent work item {item_id}"))?;
        failed += 1;
    }

    Ok(failed)
}

pub async fn running_invoke_agent_has_terminal_failed_outputs(
    pool: &PgPool,
    work_item_id: &str,
) -> Result<bool> {
    let count = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(*)
        FROM work_items wi
        JOIN stage_executions se
          ON forge.valid_json(wi.payload_json)
         AND se.id = forge.field(wi.payload_json,'$.stage_execution_id')
         AND se.run_id = wi.run_id
        JOIN agent_executions ae
          ON ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
         AND ae.stage_execution_id = se.id
         AND ae.status IN ($1, $2)
        LEFT JOIN agent_execution_runtime_facts facts
          ON facts.agent_execution_id = ae.id
        WHERE wi.id = $3
          AND wi.kind = $4
          AND wi.status = $5
          AND forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id') IS NOT NULL
          AND NOT (
            facts.output_settlement IN ($6, $7)
            AND COALESCE(facts.valid_required_outputs, 0) > 0
          )
          AND NOT EXISTS (
            SELECT 1
            FROM agent_execution_discovery_diagnostics diag
            WHERE diag.agent_execution_id = ae.id
              AND COALESCE(diag.missing_required_output_count, 0) = 0
              AND COALESCE(diag.rejected_output_count, 0) = 0
              AND COALESCE(diag.stale_output_count, 0) = 0
          )
        "#,
    )
    .bind(AgentStatus::Failed.to_string())
    .bind(AgentStatus::Cancelled.to_string())
    .bind(work_item_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind("valid_outputs_from_completed_execution")
    .bind("valid_outputs_from_failed_execution")
    .fetch_one(pool)
    .await
    .with_context(|| {
        format!("check terminal failed InvokeAgent outputs before failing work item {work_item_id}")
    })?;
    Ok(count > 0)
}

pub async fn requeue_stale_starting_invoke_agent_sessions(
    pool: &PgPool,
    scheduled_at: DateTime<Utc>,
    standard_stale_cutoff: DateTime<Utc>,
    xcode_stale_cutoff: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_stale_starting_invoke_agent_sessions",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_stale_starting_invoke_agent_sessions",
        ),
        "work_items.requeue_stale_starting_invoke_agent_sessions",
    )
    .await?;
    let requeued = requeue_stale_starting_invoke_agent_sessions_tx(
        &mut tx,
        scheduled_at,
        standard_stale_cutoff,
        xcode_stale_cutoff,
        reason,
    )
    .await?;
    tx.commit()
        .await
        .context("commit stale ACP startup InvokeAgent requeue")?;
    log_write_transaction(
        "work_items.requeue_stale_starting_invoke_agent_sessions",
        tx_started,
    );
    Ok(requeued)
}

pub async fn requeue_stale_pre_session_invoke_agents(
    pool: &PgPool,
    scheduled_at: DateTime<Utc>,
    standard_stale_cutoff: DateTime<Utc>,
    xcode_stale_cutoff: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_stale_pre_session_invoke_agents",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_stale_pre_session_invoke_agents",
        ),
        "work_items.requeue_stale_pre_session_invoke_agents",
    )
    .await?;
    let requeued = requeue_stale_pre_session_invoke_agents_tx(
        &mut tx,
        scheduled_at,
        standard_stale_cutoff,
        xcode_stale_cutoff,
        reason,
    )
    .await?;
    tx.commit()
        .await
        .context("commit stale pre-session InvokeAgent requeue")?;
    log_write_transaction(
        "work_items.requeue_stale_pre_session_invoke_agents",
        tx_started,
    );
    Ok(requeued)
}

pub async fn requeue_stale_pre_session_invoke_agents_tx(
    tx: &mut Transaction<'_, Postgres>,
    scheduled_at: DateTime<Utc>,
    standard_stale_cutoff: DateTime<Utc>,
    xcode_stale_cutoff: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let rows = sqlx::query(
        r#"SELECT wi.id,
                  wi.run_id,
                  wi.payload_json,
                  COALESCE(wi.started_at, wi.scheduled_at) AS work_started_at
	           FROM work_items wi
	           INNER JOIN agent_executions ae
	             ON forge.valid_json(wi.payload_json)
	             AND ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
           WHERE wi.kind = $1
             AND wi.status = $2
             AND ae.status = $3
             AND ae.session_generation_id IS NULL
             AND NOT EXISTS (SELECT 1 FROM workflow_native_release_holds h
                             WHERE h.run_id=wi.run_id AND h.agent_execution_id=ae.id)
           ORDER BY wi.scheduled_at ASC, wi.rowid ASC"#,
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(AgentStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load stale pre-session InvokeAgent work")?;

    let pending = WorkItemStatus::Pending.to_string();
    let running = WorkItemStatus::Running.to_string();
    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let standard_stale_cutoff_rfc3339 = standard_stale_cutoff.to_rfc3339();
    let xcode_stale_cutoff_rfc3339 = xcode_stale_cutoff.to_rfc3339();
    let mut requeued = 0_u64;

    for row in rows {
        let item_id: String = row.get("id");
        let run_id_for_repair: String = row.get("run_id");
        let payload_json: String = row.get("payload_json");
        let mut payload = serde_json::from_str::<serde_json::Value>(&payload_json)
            .unwrap_or_else(|_| serde_json::json!({}));
        let xcode_required = payload
            .get("xcode_broker_required")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
            || payload
                .get("requested_mcp_server_ids")
                .and_then(|value| value.as_array())
                .map(|servers| {
                    servers
                        .iter()
                        .any(|server| server.as_str() == Some("xcode"))
                })
                .unwrap_or(false);
        let stale_cutoff = if xcode_required {
            xcode_stale_cutoff
        } else {
            standard_stale_cutoff
        };
        let work_started_at = row
            .get::<Option<String>, _>("work_started_at")
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc));
        if work_started_at.is_none_or(|started| started > stale_cutoff) {
            continue;
        }

        supersede_abandoned_preclaim_for_retry_tx(tx, &item_id, &payload, scheduled_at).await?;
        let (source_cj_id_opt, mut integrity) =
            p082_resolve_source_command_journal_id_for_work_item_tx(
                tx,
                &payload,
                &run_id_for_repair,
            )
            .await?;
        let (source_cj_id, integrity) = match source_cj_id_opt {
            Some(ref id) => (id.clone(), integrity),
            None => {
                if integrity != "tamper_detected" {
                    integrity = "unavailable";
                }
                ("no-journal-found".to_string(), integrity)
            }
        };
        let stale_after_ms = if xcode_required {
            domain::recovery_matrix::XCODE_STARTUP_GRACE_SECONDS * 1_000_i64
        } else {
            domain::recovery_matrix::STANDARD_STARTUP_GRACE_SECONDS * 1_000_i64
        };
        let repair_id = format!("p082-stale-pre-session:{item_id}");
        let operator_message = if xcode_required {
            Some(format!(
                "Xcode startup grace exceeded 12 minutes (cutoff: {}); \
                 pre-session work item {item_id} requeued for retry. \
                 Next check: daemon scheduler next cycle (no manual intervention required).",
                stale_cutoff.to_rfc3339()
            ))
        } else {
            None
        };
        let summary = domain::recovery_matrix::build_startup_repair_summary(
            &repair_id,
            &item_id,
            &source_cj_id,
            1,
            1,
            false,
            stale_after_ms,
            &stale_cutoff.to_rfc3339(),
            xcode_required,
            None,
            "startup",
        );
        let p082_readback = domain::recovery_matrix::set_readback_startup_repair(
            domain::recovery_matrix::build_readback_v1(
                "P082-R05",
                "repaired",
                "retry",
                domain::recovery_matrix::REASON_STARTUP_STALLED,
                "Stale ACP pre-session startup repaired; work item requeued.",
                "work_items, agent_executions",
                "work_items",
                &item_id,
                Some("work_items.payload_json.p061_startup_recovery"),
                integrity,
                &scheduled_at_rfc3339,
            ),
            summary,
            operator_message.as_deref(),
        );
        if let Some(object) = payload.as_object_mut() {
            object.remove("p058_claimed");
            object.insert(
                "p061_startup_recovery".to_string(),
                serde_json::json!({
                    "requeued_at": scheduled_at_rfc3339.clone(),
                    "reason": reason,
                    "stale_cutoff": stale_cutoff.to_rfc3339(),
                    "xcode_grace_applied": xcode_required,
                    "standard_stale_cutoff": standard_stale_cutoff_rfc3339,
                    "xcode_stale_cutoff": xcode_stale_cutoff_rfc3339,
                    "p082_recovery_matrix_readback": p082_readback,
                }),
            );
        }
        let updated = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   payload_json = $2,
                   started_at = NULL,
                   completed_at = NULL,
                   failed_at = NULL,
                   last_error = $3
               WHERE id = $4 AND status = $5"#,
        )
        .bind(&pending)
        .bind(serde_json::to_string(&payload)?)
        .bind(reason)
        .bind(&item_id)
        .bind(&running)
        .execute(&mut **tx)
        .await
        .context("requeue stale pre-session InvokeAgent work item")?
        .rows_affected();
        requeued += updated;
    }
    Ok(requeued)
}

pub async fn requeue_stale_starting_invoke_agent_sessions_tx(
    tx: &mut Transaction<'_, Postgres>,
    scheduled_at: DateTime<Utc>,
    standard_stale_cutoff: DateTime<Utc>,
    xcode_stale_cutoff: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let rows = sqlx::query(
        r#"SELECT wi.id,
                  wi.run_id,
                  wi.payload_json,
                  COALESCE(wi.started_at, wi.scheduled_at) AS work_started_at,
                  ae.session_generation_id AS session_generation_id,
                  sg.lineage_id AS session_lineage_id,
                  sg.created_at AS generation_created_at,
                  sg.invocation_owner_key AS invocation_owner_key
           FROM work_items wi
	           INNER JOIN agent_executions ae
	             ON forge.valid_json(wi.payload_json)
	             AND ae.id = forge.field(wi.payload_json,'$.p058_claimed.agent_execution_id')
           INNER JOIN session_generations sg
             ON sg.id = ae.session_generation_id
           WHERE wi.kind = $1
             AND wi.status = $2
             AND ae.status = $3
             AND sg.status = 'active'
             AND sg.provider_session_id IS NULL
             AND sg.last_activity_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM workflow_native_release_holds h
                             WHERE h.run_id=wi.run_id AND h.agent_execution_id=ae.id)
           ORDER BY wi.scheduled_at ASC, wi.rowid ASC"#,
    )
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(AgentStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load stale starting InvokeAgent sessions")?;

    let pending = WorkItemStatus::Pending.to_string();
    let running = WorkItemStatus::Running.to_string();
    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let mut requeued = 0_u64;

    for row in rows {
        let item_id: String = row.get("id");
        let run_id_for_repair: String = row.get("run_id");
        let payload_json: String = row.get("payload_json");
        let _owner_key: String = row
            .try_get::<Option<String>, _>("invocation_owner_key")
            .ok()
            .flatten()
            .unwrap_or_default();
        let mut payload = serde_json::from_str::<serde_json::Value>(&payload_json)
            .unwrap_or_else(|_| serde_json::json!({}));
        let xcode_required = payload
            .get("xcode_broker_required")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
            || payload
                .get("requested_mcp_server_ids")
                .and_then(|value| value.as_array())
                .map(|servers| {
                    servers
                        .iter()
                        .any(|server| server.as_str() == Some("xcode"))
                })
                .unwrap_or(false);
        let stale_cutoff = if xcode_required {
            xcode_stale_cutoff
        } else {
            standard_stale_cutoff
        };
        let stale_cutoff_rfc3339 = stale_cutoff.to_rfc3339();
        let work_started_at = row
            .get::<Option<String>, _>("work_started_at")
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc));
        let generation_created_at = row
            .get::<Option<String>, _>("generation_created_at")
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc));
        if work_started_at.is_none_or(|started| started > stale_cutoff)
            || generation_created_at.is_none_or(|created| created > stale_cutoff)
        {
            continue;
        }

        supersede_abandoned_preclaim_for_retry_tx(tx, &item_id, &payload, scheduled_at).await?;

        let session_generation_id: String = row.get("session_generation_id");
        let session_lineage_id: String = row.get("session_lineage_id");
        sqlx::query(
            r#"UPDATE session_generations
               SET status = 'invalidated',
                   ended_at = $1,
                   end_reason = $2
               WHERE id = $3
                 AND status = 'active'
                 AND provider_session_id IS NULL"#,
        )
        .bind(&scheduled_at_rfc3339)
        .bind("stale_acp_startup_without_provider_session")
        .bind(&session_generation_id)
        .execute(&mut **tx)
        .await
        .context("invalidate stale ACP startup session generation")?;
        sqlx::query(
            r#"INSERT INTO session_events
               (id, lineage_id, generation_id, event_type, recorded_at, details_json)
               VALUES ($1, $2, $3, 'invalidated', $4, $5)"#,
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&session_lineage_id)
        .bind(&session_generation_id)
        .bind(&scheduled_at_rfc3339)
        .bind(
            serde_json::json!({
                "reason": "stale_acp_startup_without_provider_session",
                "stale_cutoff": stale_cutoff_rfc3339,
                "source_work_item_id": item_id,
            })
            .to_string(),
        )
        .execute(&mut **tx)
        .await
        .context("insert stale ACP startup session invalidation event")?;

        let stale_after_ms = if xcode_required {
            domain::recovery_matrix::XCODE_STARTUP_GRACE_SECONDS * 1_000_i64
        } else {
            domain::recovery_matrix::STANDARD_STARTUP_GRACE_SECONDS * 1_000_i64
        };
        let repair_id = format!("p082-stale-startup:{session_generation_id}");
        let operator_message = if xcode_required {
            Some(format!(
                "Xcode startup grace exceeded 12 minutes (cutoff: {stale_cutoff_rfc3339}); \
                 session generation {session_generation_id} invalidated and work item requeued for retry. \
                 Next check: daemon scheduler next cycle (no manual intervention required)."
            ))
        } else {
            None
        };
        // Resolve the source command journal id with the same ownership check
        // used by the other P082 startup-repair paths. A payload-provided id
        // is only valid if command_journal.run_id matches the authoritative
        // work_items.run_id; otherwise the readback must record tamper evidence
        // and fall back to a same-run journal id.
        let (source_cj_id_opt, mut integrity) =
            p082_resolve_source_command_journal_id_for_work_item_tx(
                tx,
                &payload,
                &run_id_for_repair,
            )
            .await?;
        let (source_cj_id, integrity) = match source_cj_id_opt {
            Some(ref id) => (id.clone(), integrity),
            None => {
                if integrity != "tamper_detected" {
                    integrity = "unavailable";
                }
                ("no-journal-found".to_string(), integrity)
            }
        };
        let summary = domain::recovery_matrix::build_startup_repair_summary(
            &repair_id,
            &item_id,
            &source_cj_id,
            1,
            1,
            false,
            stale_after_ms,
            &stale_cutoff_rfc3339,
            xcode_required,
            None,
            "startup",
        );
        let p082_readback = domain::recovery_matrix::set_readback_startup_repair(
            domain::recovery_matrix::build_readback_v1(
                "P082-R05",
                "repaired",
                "retry",
                domain::recovery_matrix::REASON_STARTUP_STALLED,
                "Stale ACP startup repaired; session generation invalidated and work item requeued.",
                "work_items, session_generations, session_events",
                "work_items, sessions, startup_repairs",
                &item_id,
                Some("work_items.payload_json.p061_startup_recovery"),
                integrity,
                &scheduled_at_rfc3339,
            ),
            summary.clone(),
            operator_message.as_deref(),
        );
        if let Some(object) = payload.as_object_mut() {
            object.remove("p058_claimed");
            object.insert(
                "p061_startup_recovery".to_string(),
                serde_json::json!({
                    "requeued_at": scheduled_at_rfc3339.clone(),
                    "reason": reason,
                    "stale_cutoff": stale_cutoff_rfc3339,
                    "p082_recovery_matrix_readback": p082_readback,
                }),
            );
        }
        let updated = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   payload_json = $2,
                   started_at = NULL,
                   completed_at = NULL,
                   failed_at = NULL,
                   last_error = $3
               WHERE id = $4 AND status = $5"#,
        )
        .bind(&pending)
        .bind(serde_json::to_string(&payload)?)
        .bind(reason)
        .bind(&item_id)
        .bind(&running)
        .execute(&mut **tx)
        .await
        .context("requeue stale starting InvokeAgent work item")?
        .rows_affected();
        requeued += updated;

        let notes = serde_json::json!({
            "p082_startup_repair_summary": summary,
        });
        super::startup_repairs::record_tx(
            &mut **tx,
            &repair_id,
            &run_id_for_repair,
            "p082_stale_startup_repair",
            scheduled_at,
            Some(&notes.to_string()),
        )
        .await
        .context("write P082-R05 startup repair readback")?;
    }
    Ok(requeued)
}

pub async fn cancel_pending_or_running_advance_by_run(
    pool: &PgPool,
    run_id: RunId,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    if let Some(changed) = advance_lifecycle::sweep(
        pool,
        Sweep::Parked(run_id),
        completed_at,
        reason,
    )
    .await?
    {
        return Ok(changed);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.cancel_advance_for_parked_cursor",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.cancel_advance_for_parked_cursor",
        ),
        "work_items.cancel_advance_for_parked_cursor",
    )
    .await?;
    let cancelled =
        cancel_pending_or_running_advance_by_run_tx(&mut tx, run_id, completed_at, reason).await?;
    tx.commit()
        .await
        .context("commit cancel pending/running AdvanceRun work items by run")?;
    log_write_transaction("work_items.cancel_advance_for_parked_cursor", tx_started);
    Ok(cancelled)
}

pub async fn cancel_pending_or_running_advance_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1
             AND kind = $2
             AND status IN ($3, $4)"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("select pending/running AdvanceRun work items by run")?;
    let mut cancelled = 0;
    for row in rows {
        let id: String = row.get("id");
        let payload: String = row.get("payload_json");
        match classify_advance_payload_scope(&payload) {
            AdvancePayloadScope::LegacyRunScoped => {
                let result = sqlx::query(
                    r#"UPDATE work_items
                       SET status = $1, completed_at = $2, last_error = $3
                       WHERE id = $4
                         AND status IN ($5, $6)"#,
                )
                .bind(WorkItemStatus::Cancelled.to_string())
                .bind(completed_at.to_rfc3339())
                .bind(reason)
                .bind(id)
                .bind(WorkItemStatus::Pending.to_string())
                .bind(WorkItemStatus::Running.to_string())
                .execute(&mut **tx)
                .await
                .context("cancel run-scoped AdvanceRun work item")?;
                cancelled += result.rows_affected();
            }
            AdvancePayloadScope::Targeted => {}
            AdvancePayloadScope::Malformed(code) => {
                quarantine_advance_work_item_tx(tx, &id, code).await?;
            }
        }
    }
    Ok(cancelled)
}

pub async fn cancel_pending_or_running_advance_by_retry_authority_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    retry_authority_id: &str,
    target_stage_execution_id: StageExecutionId,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    queue::dispatch(&mut **tx).await?;
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1
             AND kind = $2
             AND status IN ($3, $4)"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("select pending/running targeted AdvanceRun work items")?;

    let mut cancelled = 0;
    for row in rows {
        let id: String = row.get("id");
        let payload: String = row.get("payload_json");
        match advance_payload_matches_authority(
            &payload,
            retry_authority_id,
            target_stage_execution_id,
        ) {
            AdvancePayloadAuthorityMatch::Match => {}
            AdvancePayloadAuthorityMatch::NoMatch => continue,
            AdvancePayloadAuthorityMatch::Malformed(code) => {
                quarantine_advance_work_item_tx(tx, &id, code).await?;
                continue;
            }
        }
        let result = sqlx::query(
            r#"UPDATE work_items
               SET status = $1, completed_at = $2, last_error = $3
               WHERE id = $4
                 AND status IN ($5, $6)"#,
        )
        .bind(WorkItemStatus::Cancelled.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(reason)
        .bind(id)
        .bind(WorkItemStatus::Pending.to_string())
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("cancel targeted AdvanceRun work item")?;
        cancelled += result.rows_affected();
    }
    Ok(cancelled)
}

pub async fn requeue_running_invoke_agent_by_stage_for_host_interruption(
    pool: &PgPool,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: StageExecutionId,
    scheduled_at: DateTime<Utc>,
) -> Result<Vec<String>> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_host_interruption_invoke",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_host_interruption_invoke",
        ),
        "work_items.requeue_host_interruption_invoke",
    )
    .await?;
    let requeued = requeue_running_invoke_agent_by_stage_for_host_interruption_tx(
        &mut tx,
        run_id,
        stage_id,
        stage_execution_id,
        scheduled_at,
    )
    .await?;
    tx.commit()
        .await
        .context("commit host interruption InvokeAgent requeue")?;
    log_write_transaction("work_items.requeue_host_interruption_invoke", tx_started);
    Ok(requeued)
}

pub async fn requeue_running_invoke_agent_by_stage_for_host_interruption_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: StageExecutionId,
    scheduled_at: DateTime<Utc>,
) -> Result<Vec<String>> {
    requeue_host_interrupted_invoke_tx(tx, run_id, stage_id, stage_execution_id, scheduled_at, None)
        .await
}

pub async fn requeue_running_invoke_agent_for_host_interruption_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    scheduled_at: DateTime<Utc>,
    epoch_id: &str,
) -> Result<Vec<String>> {
    requeue_host_interrupted_invoke_tx(
        tx,
        run_id,
        stage_id,
        stage_execution_id,
        scheduled_at,
        Some((agent_execution_id, epoch_id)),
    )
    .await
}

async fn requeue_host_interrupted_invoke_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_id: &str,
    stage_execution_id: StageExecutionId,
    scheduled_at: DateTime<Utc>,
    execution: Option<(AgentExecutionId, &str)>,
) -> Result<Vec<String>> {
    let run_id = run_id.to_string();
    let stage_execution_id = stage_execution_id.to_string();
    let running = WorkItemStatus::Running.to_string();
    let invoke_agent = WorkItemKind::InvokeAgent.to_string();
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1 AND stage_id = $2 AND kind = $3 AND status = $4
           ORDER BY scheduled_at ASC, rowid ASC"#,
    )
    .bind(&run_id)
    .bind(stage_id)
    .bind(&invoke_agent)
    .bind(&running)
    .fetch_all(&mut **tx)
    .await
    .context("load running InvokeAgent work items for host interruption requeue")?;

    let legacy_agent_id = if let Some((agent_execution_id, _)) = execution {
        sqlx::query_scalar::<_, String>("SELECT agent_id FROM agent_executions WHERE id = $1")
            .bind(agent_execution_id.to_string())
            .fetch_optional(&mut **tx)
            .await?
    } else {
        None
    };
    let candidate_count = rows.len();

    let pending = WorkItemStatus::Pending.to_string();
    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let mut requeued = Vec::new();

    for row in rows {
        let item_id: String = row.get("id");
        let payload_json: String = row.get("payload_json");
        let mut payload = match serde_json::from_str::<serde_json::Value>(&payload_json) {
            Ok(payload) => payload,
            Err(_) => continue,
        };
        if payload
            .get("stage_execution_id")
            .and_then(|value| value.as_str())
            != Some(stage_execution_id.as_str())
        {
            continue;
        }
        if let Some((agent_execution_id, _)) = execution {
            let matches_execution = if let Some(claimed) = payload.get("p058_claimed") {
                claimed
                    .get("agent_execution_id")
                    .and_then(|value| value.as_str())
                    == Some(agent_execution_id.to_string().as_str())
            } else {
                // Older unclaimed fixtures/rows are safe only when there is a
                // single unambiguous stage candidate for this exact agent.
                candidate_count == 1
                    && legacy_agent_id.is_some()
                    && payload.get("agent_id").and_then(|value| value.as_str())
                        == legacy_agent_id.as_deref()
            };
            if !matches_execution {
                continue;
            }
        }
        supersede_abandoned_preclaim_for_retry_tx(tx, &item_id, &payload, scheduled_at).await?;
        if let Some(object) = payload.as_object_mut() {
            object.remove("p058_claimed");
            object.insert(
                "host_interruption_retry".to_string(),
                serde_json::json!({
                    "stage_execution_id": stage_execution_id.clone(),
                    "scheduled_at": scheduled_at_rfc3339.clone(),
                }),
            );
        }
        let updated = sqlx::query(
            r#"UPDATE work_items
               SET status = $1,
                   payload_json = $2,
                   scheduled_at = $3,
                   started_at = NULL,
                   completed_at = NULL,
                   failed_at = NULL,
                   last_error = NULL
               WHERE id = $4 AND status = $5"#,
        )
        .bind(&pending)
        .bind(serde_json::to_string(&payload)?)
        .bind(&scheduled_at_rfc3339)
        .bind(&item_id)
        .bind(&running)
        .execute(&mut **tx)
        .await
        .context("requeue running InvokeAgent work item for host interruption")?
        .rows_affected();
        if updated == 1 {
            if let Some((agent_execution_id, epoch_id)) = execution {
                sqlx::query(
                    r#"UPDATE artifact_source_generation_claims
                       SET claim_state = 'superseded_pending_retry', superseding_work_item_id = $1,
                           supersession_journal_id = $2, superseded_at = COALESCE(superseded_at, $3), updated_at = $3
                       WHERE run_id = $4 AND owner_kind = 'stage_execution' AND owner_id = $5
                         AND stage_execution_id = $5 AND agent_execution_id = $6 AND source_work_item_id = $1
                         AND (claim_state = 'active' OR (claim_state = 'superseded_pending_retry' AND superseding_work_item_id = $1))"#,
                )
                .bind(&item_id).bind(epoch_id).bind(&scheduled_at_rfc3339).bind(&run_id)
                .bind(&stage_execution_id).bind(agent_execution_id.to_string())
                .execute(&mut **tx).await.context("supersede exact host-interrupted source claim")?;
            }
            requeued.push(item_id);
        }
    }

    Ok(requeued)
}

/// Durable supersession, not a lingering payload marker, fences the old invocation
/// even after the host retry has been claimed or completed.
pub async fn host_interruption_retry_supersedes_claim_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    claim_key: &ArtifactSourceGenerationClaimKey,
) -> Result<bool> {
    let superseded: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (
            SELECT 1 FROM artifact_source_generation_claims c
            INNER JOIN host_interruption_affected_executions h
                ON h.agent_execution_id = c.agent_execution_id
                AND h.run_id = c.run_id AND h.stage_execution_id = c.stage_execution_id
            WHERE c.run_id = $1 AND c.owner_kind = $2 AND c.owner_id = $3
                AND c.agent_execution_id = $4 AND c.source_work_item_id = $5
                AND c.source_work_item_id = $6 AND c.superseding_work_item_id = $6
                AND c.claim_state IN ('superseded_pending_retry', 'superseded')
                AND h.cleanup_status IN ('succeeded', 'not_required')
                AND h.settlement_status IN ('retry_enqueued', 'retry_deferred_capacity')
                AND h.retry_enqueued_at IS NOT NULL
        )"#,
    )
    .bind(claim_key.run_id.to_string())
    .bind(claim_key.owner_kind.to_string())
    .bind(&claim_key.owner_id)
    .bind(claim_key.agent_execution_id.to_string())
    .bind(&claim_key.source_work_item_id)
    .bind(work_item_id)
    .fetch_one(&mut **tx)
    .await
    .context("check host interruption ownership of superseded invocation")?;
    Ok(superseded)
}

/// Phase-one ownership is durable while runtime cleanup runs without a DB lock.
pub async fn host_interruption_cleanup_holds_attempt_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: AgentExecutionId,
) -> Result<bool> {
    let held: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (
            SELECT 1 FROM host_interruption_affected_executions
            WHERE agent_execution_id = $1 AND settlement_status = 'cleanup_pending'
              AND cleanup_status = 'pending' AND retry_enqueued_at IS NULL
        )"#,
    )
    .bind(agent_execution_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    Ok(held)
}

/// Read the confirmed interruption fence after admission. The same execution
/// may belong to several epochs. Settlement rechecks inside its writer.
pub async fn host_interruption_owns_bound_attempt(
    pool: &PgPool,
    agent_execution_id: AgentExecutionId,
) -> Result<Option<bool>> {
    let Some(_guard) = crate::session_store::publication_read(pool).await else {
        anyhow::bail!("execution_owner_required");
    };
    let owner = crate::session_store::get(pool).context("execution_owner_required")?;
    crate::session_store::authority::native::require_known(&owner)?;
    crate::session_store::authority::confirm(pool).await?;
    let owned = crate::review_storage::bounded(
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.publication_guards g
                  WHERE g.store_id=s.store_id AND g.relation='host_interruption_affected_executions'
                    AND g.facts->>'agent_execution_id'=$3)
             FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
             WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4",
        )
        .bind(&owner.id)
        .bind(&owner.digest)
        .bind(agent_execution_id.to_string())
        .bind(owner.execution_confirmed())
        .fetch_one(&owner.pg),
    )
    .await
    .context("check durable host ownership of provider result")?;
    Ok(Some(owned))
}

/// An affected attempt never regains result authority when cleanup settles.
pub async fn host_interruption_owns_attempt_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: AgentExecutionId,
) -> Result<bool> {
    let affected: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM host_interruption_affected_executions WHERE agent_execution_id = $1)",
    )
    .bind(agent_execution_id.to_string())
    .fetch_one(&mut **tx)
    .await
    .context("check durable host ownership of provider result")?;
    Ok(affected)
}

pub async fn requeue_running_invoke_agent_after_active_prompt_close(
    pool: &PgPool,
    work_item_id: &str,
    claim_key: &ArtifactSourceGenerationClaimKey,
    failed_session_generation_id: Option<&str>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<bool> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_active_prompt_closed_invoke",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_active_prompt_closed_invoke",
        ),
        "work_items.requeue_active_prompt_closed_invoke",
    )
    .await?;
    let requeued = requeue_running_invoke_agent_after_active_prompt_close_tx(
        &mut tx,
        work_item_id,
        claim_key,
        failed_session_generation_id,
        scheduled_at,
        reason,
    )
    .await?;
    tx.commit()
        .await
        .context("commit active prompt close InvokeAgent requeue")?;
    log_write_transaction("work_items.requeue_active_prompt_closed_invoke", tx_started);
    Ok(requeued)
}

pub async fn requeue_running_invoke_agent_after_active_prompt_close_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    claim_key: &ArtifactSourceGenerationClaimKey,
    failed_session_generation_id: Option<&str>,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<bool> {
    let row = sqlx::query(
        r#"SELECT payload_json
           FROM work_items
           WHERE id = $1 AND kind = $2 AND status = $3"#,
    )
    .bind(work_item_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_optional(&mut **tx)
    .await
    .context("load running InvokeAgent work item for active prompt close requeue")?;

    let Some(row) = row else {
        return Ok(false);
    };
    let payload_json: String = row.get("payload_json");
    let mut payload: serde_json::Value =
        serde_json::from_str(&payload_json).context("parse InvokeAgent payload for requeue")?;
    let current_claim = payload
        .pointer("/p058_claimed/artifact_claim_key")
        .cloned()
        .and_then(|value| serde_json::from_value::<ArtifactSourceGenerationClaimKey>(value).ok());
    if current_claim.as_ref() != Some(claim_key)
        || claim_key.source_work_item_id != work_item_id
        || payload
            .pointer("/p058_claimed/agent_execution_id")
            .and_then(|value| value.as_str())
            != Some(claim_key.agent_execution_id.to_string().as_str())
    {
        return Ok(false);
    }
    if let Some(object) = payload.as_object_mut() {
        object.remove("p058_claimed");
        object.insert(
            "acp_active_prompt_recovery".to_string(),
            serde_json::json!({
                "reason": reason,
                "failed_agent_execution_id": claim_key.agent_execution_id.to_string(),
                "failed_session_generation_id": failed_session_generation_id,
                "requeued_at": scheduled_at.to_rfc3339(),
            }),
        );
    }

    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let updated = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               payload_json = $2,
               scheduled_at = $3,
               started_at = NULL,
               completed_at = NULL,
               failed_at = NULL,
               last_error = NULL
           WHERE id = $4 AND status = $5"#,
    )
    .bind(WorkItemStatus::Pending.to_string())
    .bind(serde_json::to_string(&payload)?)
    .bind(&scheduled_at_rfc3339)
    .bind(work_item_id)
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("requeue running InvokeAgent work item after active prompt close")?
    .rows_affected();

    if updated != 1 {
        return Ok(false);
    }

    let now = scheduled_at_rfc3339;
    sqlx::query(
        r#"UPDATE artifact_source_generation_claims
           SET claim_state = $1,
               superseding_work_item_id = $2,
               superseded_at = $3,
               updated_at = $3
           WHERE run_id = $4 AND owner_kind = $5 AND owner_id = $6 AND agent_execution_id = $7
             AND source_work_item_id = $8 AND claim_state = $9"#,
    )
    .bind(ArtifactSourceClaimState::SupersededPendingRetry.to_string())
    .bind(work_item_id)
    .bind(&now)
    .bind(claim_key.run_id.to_string())
    .bind(claim_key.owner_kind.to_string())
    .bind(&claim_key.owner_id)
    .bind(claim_key.agent_execution_id.to_string())
    .bind(&claim_key.source_work_item_id)
    .bind(ArtifactSourceClaimState::Active.to_string())
    .execute(&mut **tx)
    .await
    .context("mark active source-generation claim superseded for active prompt close retry")?;

    Ok(true)
}

pub async fn requeue_running_invoke_agent_after_provider_capacity_wait(
    pool: &PgPool,
    work_item_id: &str,
    claim_key: &ArtifactSourceGenerationClaimKey,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<bool> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_provider_capacity_invoke",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_provider_capacity_invoke",
        ),
        "work_items.requeue_provider_capacity_invoke",
    )
    .await?;
    let requeued = requeue_running_invoke_agent_after_provider_capacity_wait_tx(
        &mut tx,
        work_item_id,
        claim_key,
        scheduled_at,
        reason,
    )
    .await?;
    tx.commit()
        .await
        .context("commit provider capacity InvokeAgent requeue")?;
    log_write_transaction("work_items.requeue_provider_capacity_invoke", tx_started);
    Ok(requeued)
}

pub async fn requeue_running_invoke_agent_after_provider_capacity_wait_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    claim_key: &ArtifactSourceGenerationClaimKey,
    scheduled_at: DateTime<Utc>,
    reason: &str,
) -> Result<bool> {
    let row = sqlx::query(
        r#"SELECT payload_json
           FROM work_items
           WHERE id = $1 AND kind = $2 AND status = $3"#,
    )
    .bind(work_item_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_optional(&mut **tx)
    .await
    .context("load running InvokeAgent work item for provider capacity requeue")?;

    let Some(row) = row else {
        return Ok(false);
    };
    let payload_json: String = row.get("payload_json");
    let mut payload: serde_json::Value = serde_json::from_str(&payload_json)
        .context("parse InvokeAgent payload for provider capacity requeue")?;
    if let Some(object) = payload.as_object_mut() {
        object.remove("p058_claimed");
        object.insert(
            "acp_provider_capacity_recovery".to_string(),
            serde_json::json!({
                "reason": reason,
                "failed_agent_execution_id": claim_key.agent_execution_id.to_string(),
                "requeued_at": scheduled_at.to_rfc3339(),
            }),
        );
    }

    let scheduled_at_rfc3339 = scheduled_at.to_rfc3339();
    let updated = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               payload_json = $2,
               scheduled_at = $3,
               started_at = NULL,
               completed_at = NULL,
               failed_at = NULL,
               last_error = $4
           WHERE id = $5 AND status = $6"#,
    )
    .bind(WorkItemStatus::Pending.to_string())
    .bind(serde_json::to_string(&payload)?)
    .bind(&scheduled_at_rfc3339)
    .bind(reason)
    .bind(work_item_id)
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("requeue running InvokeAgent work item after provider capacity wait")?
    .rows_affected();

    if updated != 1 {
        return Ok(false);
    }

    let now = scheduled_at_rfc3339;
    sqlx::query(
        r#"UPDATE artifact_source_generation_claims
           SET claim_state = $1,
               superseding_work_item_id = $2,
               superseded_at = $3,
               updated_at = $3
           WHERE run_id = $4 AND owner_kind = $5 AND owner_id = $6 AND agent_execution_id = $7
             AND source_work_item_id = $8 AND claim_state = $9"#,
    )
    .bind(ArtifactSourceClaimState::SupersededPendingRetry.to_string())
    .bind(work_item_id)
    .bind(&now)
    .bind(claim_key.run_id.to_string())
    .bind(claim_key.owner_kind.to_string())
    .bind(&claim_key.owner_id)
    .bind(claim_key.agent_execution_id.to_string())
    .bind(&claim_key.source_work_item_id)
    .bind(ArtifactSourceClaimState::Active.to_string())
    .execute(&mut **tx)
    .await
    .context("mark active source-generation claim superseded for provider capacity retry")?;

    Ok(true)
}

pub async fn complete(
    pool: &PgPool,
    id: &str,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    let capacity = InvokeAgentCapacityConfig::default();
    complete_with_capacity(pool, id, &capacity).await
}

pub async fn complete_with_capacity(
    pool: &PgPool,
    id: &str,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    complete_attempt_with_capacity(pool, id, None, capacity).await
}

pub async fn complete_attempt_with_capacity(
    pool: &PgPool,
    id: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    if let Some(result) = scheduler::owner::complete(pool, id, expected_agent_execution_id, capacity).await? {
        return Ok(result);
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.complete",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.complete",
        ),
        "work_items.complete",
    )
    .await?;
    // A native settlement might have won between the lookup and exclusive
    // admission. End this reservation before reconciling its owner receipt.
    if tx.scheduler_store().is_some() && sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM work_items WHERE id=$1 AND kind='invoke_agent' AND status='completed')",
    ).bind(id).fetch_one(&mut **tx).await? {
        tx.commit().await?;
        return scheduler::owner::complete(pool, id, expected_agent_execution_id, capacity)
            .await?.context("completion_owner_diverged");
    }
    let refresh = complete_attempt_tx(&mut tx, id, expected_agent_execution_id, capacity).await?;
    tx.commit().await.context("commit complete work item")?;
    log_write_transaction("work_items.complete", tx_started);
    crate::session_store::flush_completions(pool).await?;
    Ok(refresh)
}

/// Settle the invocation and enqueue its normal, attempt-bound AdvanceRun in
/// the caller's receipt transaction. A crash cannot strand the next task.
pub async fn complete_attempt_tx(
    tx: &mut crate::writer::QueuedTransaction,
    id: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    let now = Utc::now().to_rfc3339();
    let status = WorkItemStatus::Completed.to_string();
    let mut refresh_scheduler = false;
    let existing =
        sqlx::query(r#"SELECT kind, run_id, status, payload_json FROM work_items WHERE id = $1"#)
            .bind(id)
            .fetch_optional(&mut ***tx)
            .await
            .context("select work item before complete")?;
    if let Some(row) = existing {
        let kind: String = row.get("kind");
        if kind == "advance_run" && !advance_mutation_allowed_tx(tx, id).await? {
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        let run_id: Option<String> = row.get("run_id");
        let previous_status: String = row.get("status");
        if !matches_work_item_attempt_tx(
            tx,
            &kind,
            &previous_status,
            row.get("payload_json"),
            expected_agent_execution_id,
        )
        .await?
        {
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        if !matches!(previous_status.as_str(), "pending" | "running") {
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        let payload_json: String = row.get("payload_json");
        if kind == WorkItemKind::InvokeAgent.to_string()
            && previous_status == WorkItemStatus::Running.to_string()
        {
            validate_running_invoke_completion_has_valid_outputs_tx(tx, id, &payload_json).await?;
        }
        sqlx::query(r#"UPDATE work_items SET status = $1, completed_at = $2 WHERE id = $3 AND status IN ($4, $5)"#)
            .bind(&status)
            .bind(&now)
            .bind(id)
            .bind(WorkItemStatus::Pending.to_string())
            .bind(WorkItemStatus::Running.to_string())
            .execute(&mut ***tx)
            .await
            .context("complete work item")?;
        if kind == WorkItemKind::InvokeAgent.to_string()
            && previous_status == WorkItemStatus::Running.to_string()
        {
            refresh_scheduler = true;
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(&payload_json) {
                if let Some(agent_execution_id) = payload
                    .pointer("/p058_claimed/agent_execution_id")
                    .and_then(|value| value.as_str())
                {
                    sqlx::query(
                        r#"UPDATE agent_executions
                           SET status = CASE
                               WHEN EXISTS (
                                   SELECT 1
                                   FROM agent_execution_runtime_facts facts
                                   WHERE facts.agent_execution_id = agent_executions.id
                                     AND facts.output_settlement IN ($1, $2)
                                     AND COALESCE(facts.valid_required_outputs, 0) > 0
                               )
                               THEN $3
                               ELSE $4
                           END,
                               completed_at = COALESCE(completed_at, $5)
                           WHERE id = $6 AND status = $7"#,
                    )
                    .bind("valid_outputs_from_completed_execution")
                    .bind("valid_outputs_from_failed_execution")
                    .bind(AgentStatus::Completed.to_string())
                    .bind(AgentStatus::Failed.to_string())
                    .bind(&now)
                    .bind(agent_execution_id)
                    .bind(AgentStatus::Running.to_string())
                    .execute(&mut ***tx)
                    .await
                    .context("settle preclaimed InvokeAgent execution on work item complete")?;
                    sqlx::query(
                        r#"UPDATE artifact_source_generation_claims
                           SET claim_state = $1,
                               closed_at = COALESCE(closed_at, $2),
                               updated_at = $2
                           WHERE source_work_item_id = $3
                             AND agent_execution_id = $4
                             AND claim_state = $5"#,
                    )
                    .bind("closed")
                    .bind(&now)
                    .bind(id)
                    .bind(agent_execution_id)
                    .bind("active")
                    .execute(&mut ***tx)
                    .await
                    .context("close active source-generation claim on work item complete")?;
                }
            }
            if let Some(run_id) = run_id {
                let advance_id = format!("advance-after-invoke:{id}");
                let (payload_json, target_stage_id) = build_post_invoke_advance_payload_tx(
                    tx,
                    &run_id,
                    "invoke_agent_completed",
                    "completed_invoke_work_item_id",
                    id,
                    &payload_json,
                )
                .await?;
                let at = now.parse()?;
                enqueue_coupled(
                    tx,
                    &WorkItem {
                        id: advance_id,
                        kind: WorkItemKind::AdvanceRun,
                        payload_json,
                        status: WorkItemStatus::Pending,
                        run_id: Some(run_id.parse()?),
                        stage_id: target_stage_id,
                        created_at: at,
                        scheduled_at: at,
                        attempt_count: 0,
                        last_error: None,
                    },
                )
                .await
                .context("enqueue post-completion AdvanceRun for InvokeAgent")?;
            }
        } else if kind == WorkItemKind::InvokeAgent.to_string()
            && previous_status == WorkItemStatus::Pending.to_string()
        {
            refresh_scheduler = true;
        }
    }
    let refresh = if refresh_scheduler {
        scheduler::refresh_queue_summaries_for_notification_tx(
            tx,
            capacity,
            Utc::now(),
            "work_items.complete",
            0,
        )
        .await?
    } else {
        scheduler::RefreshQueueSummariesResult::default()
    };
    Ok(refresh)
}

async fn validate_running_invoke_completion_has_valid_outputs_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    payload_json: &str,
) -> Result<()> {
    let payload = serde_json::from_str::<serde_json::Value>(payload_json).with_context(|| {
        format!("parse InvokeAgent work item payload before complete: {work_item_id}")
    })?;
    let agent_execution_id = payload
        .pointer("/p058_claimed/agent_execution_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to complete running InvokeAgent work item {work_item_id}: missing p058_claimed.agent_execution_id"
            )
        })?;
    let payload_run_id = payload
        .get("run_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to complete running InvokeAgent work item {work_item_id}: missing run_id"
            )
        })?;
    let payload_stage_execution_id = payload
        .get("stage_execution_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to complete running InvokeAgent work item {work_item_id}: missing stage_execution_id"
            )
        })?;
    let valid_outputs = sqlx::query_scalar::<_, i64>(
        r#"SELECT COUNT(*)
           FROM work_items wi
           JOIN stage_executions se
             ON se.id = $3
            AND se.run_id = wi.run_id
           JOIN agent_executions ae
             ON ae.id = $1
            AND ae.stage_execution_id = se.id
            AND ae.status IN ($9, $10, $11)
           JOIN artifact_source_generation_claims claim
             ON claim.run_id = wi.run_id
            AND claim.stage_execution_id = se.id
            AND claim.agent_execution_id = ae.id
            AND claim.source_work_item_id = wi.id
            AND claim.claim_state IN ($7, $8)
           JOIN agent_execution_runtime_facts facts
             ON facts.agent_execution_id = ae.id
           WHERE wi.id = $2
             AND wi.run_id = $4
             AND (
               (
                 facts.output_settlement IN ($5, $6, $12)
                 AND COALESCE(facts.valid_required_outputs, 0) > 0
               )
               OR EXISTS (
                 SELECT 1
                 FROM artifact_contract_generations gen
                 WHERE gen.run_id = wi.run_id
                   AND gen.source_stage_execution_id = se.id
                   AND gen.source_agent_execution_id = ae.id
                   AND gen.source_work_item_id = wi.id
                   AND gen.output_settlement IN ($5, $6, $12)
                   AND gen.valid = 1
                   AND gen.source_generation_verified = 1
               )
               OR EXISTS (
                 SELECT 1
                 FROM agent_execution_discovery_diagnostics diag
                 WHERE diag.agent_execution_id = ae.id
                   AND COALESCE(diag.missing_required_output_count, 0) = 0
                   AND COALESCE(diag.rejected_output_count, 0) = 0
                   AND COALESCE(diag.stale_output_count, 0) = 0
               )
             )"#,
    )
    .bind(agent_execution_id)
    .bind(work_item_id)
    .bind(payload_stage_execution_id)
    .bind(payload_run_id)
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromFailedExecution.to_string())
    .bind(ArtifactSourceClaimState::Active.to_string())
    .bind(ArtifactSourceClaimState::Closed.to_string())
    .bind(AgentStatus::Running.to_string())
    .bind(AgentStatus::Completed.to_string())
    .bind(AgentStatus::Failed.to_string())
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromRepair.to_string())
    .fetch_one(&mut **tx)
    .await
    .with_context(|| {
        format!("load runtime facts before completing running InvokeAgent work item {work_item_id}")
    })?;
    if valid_outputs == 0 {
        anyhow::bail!(
            "refusing to complete running InvokeAgent work item {work_item_id}: runtime facts, active-or-closed source claim, and agent execution do not prove the same run owner with valid required outputs"
        );
    }
    sqlx::query(
        r#"UPDATE agent_execution_runtime_facts
           SET valid_required_outputs = 1,
               updated_at = $2
           WHERE agent_execution_id = $1
             AND COALESCE(valid_required_outputs, 0) = 0
             AND EXISTS (
               SELECT 1
               FROM work_items wi
               JOIN stage_executions se
                 ON se.id = $4
                AND se.run_id = wi.run_id
               JOIN artifact_contract_generations gen
                 ON gen.run_id = wi.run_id
                AND gen.source_stage_execution_id = se.id
                AND gen.source_agent_execution_id = $1
                AND gen.source_work_item_id = wi.id
                AND gen.output_settlement IN ($5, $6, $8)
                AND gen.valid = 1
                AND gen.source_generation_verified = 1
               WHERE wi.id = $3
                 AND wi.run_id = $7
             )"#,
    )
    .bind(agent_execution_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(work_item_id)
    .bind(payload_stage_execution_id)
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromFailedExecution.to_string())
    .bind(payload_run_id)
    .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromRepair.to_string())
    .execute(&mut **tx)
    .await
    .with_context(|| {
        format!(
            "repair runtime valid_required_outputs from contract generations for InvokeAgent work item {work_item_id}"
        )
    })?;
    Ok(())
}

pub async fn fail(
    pool: &PgPool,
    id: &str,
    error: &str,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    let capacity = InvokeAgentCapacityConfig::default();
    fail_with_capacity(pool, id, error, &capacity).await
}

pub async fn fail_with_capacity(
    pool: &PgPool,
    id: &str,
    error: &str,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    fail_attempt_with_capacity(pool, id, error, None, capacity).await
}

pub async fn fail_attempt_with_capacity(
    pool: &PgPool,
    id: &str,
    error: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    fail_checked_attempt(pool, id, error, expected_agent_execution_id, capacity, None).await
}

async fn fail_checked_attempt(
    pool: &PgPool,
    id: &str,
    error: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
    capacity: &InvokeAgentCapacityConfig,
    unaccepted_attempt: Option<i64>,
) -> Result<scheduler::RefreshQueueSummariesResult> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.fail",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.fail",
        ),
        "work_items.fail",
    )
    .await?;
    if let Some(attempt) = unaccepted_attempt {
        // A replaced claim, a concurrent completion, or an incomplete or
        // corrupt acceptance must never be downgraded to an agent failure.
        // Recheck the closed owner and absence of published generations
        // under the same writer transaction that emits the failure.
        let expected = expected_agent_execution_id.context("missing_terminal_agent")?;
        let missing: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(
                 SELECT 1 FROM work_items w
                 JOIN agent_executions e ON e.id=$2 AND e.status IN ('completed','failed')
                 JOIN artifact_source_generation_claims c ON c.run_id=w.run_id
                   AND c.source_work_item_id=w.id AND c.agent_execution_id=e.id
                   AND c.stage_execution_id=e.stage_execution_id AND c.claim_state='closed'
                   AND c.closed_at IS NOT NULL AND c.superseded_at IS NULL
                   AND c.superseding_work_item_id IS NULL AND c.superseded_by_agent_execution_id IS NULL
                WHERE w.id=$1 AND w.status='running' AND w.kind='invoke_agent' AND w.attempt_count=$3
                  AND forge.field(w.payload_json,'$.workflow_data_plane')='forge_api_v1'
                  AND forge.field(w.payload_json,'$.workflow_output_execution')=e.id
                  AND forge.field(w.payload_json,'$.p058_claimed.agent_execution_id')=e.id
                  AND forge.field(w.payload_json,'$.stage_execution_id')=e.stage_execution_id
                  AND NOT EXISTS(SELECT 1 FROM workflow_output_generations g
                                 WHERE g.run_id=w.run_id AND g.agent_execution_id=e.id))"#,
        ).bind(id).bind(expected.to_string()).bind(attempt).fetch_one(&mut **tx).await?;
        if !missing {
            tx.rollback().await?;
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
    }
    let now = Utc::now().to_rfc3339();
    let status = WorkItemStatus::Failed.to_string();
    let existing =
        sqlx::query(r#"SELECT kind, run_id, status, payload_json FROM work_items WHERE id = $1"#)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .context("select work item before fail")?;
    let refresh = if let Some(row) = existing {
        let kind: String = row.get("kind");
        if kind == "advance_run" && !advance_mutation_allowed_tx(&mut tx, id).await? {
            tx.commit().await?;
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        let run_id: Option<String> = row.get("run_id");
        let previous_status: String = row.get("status");
        if !matches_work_item_attempt_tx(
            &mut tx,
            &kind,
            &previous_status,
            row.get("payload_json"),
            expected_agent_execution_id,
        )
        .await?
        {
            tx.commit()
                .await
                .context("commit stale-attempt fail no-op")?;
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        if !matches!(previous_status.as_str(), "pending" | "running") {
            tx.commit().await.context("commit terminal fail no-op")?;
            log_write_transaction("work_items.fail.terminal_noop", tx_started);
            return Ok(scheduler::RefreshQueueSummariesResult::default());
        }
        sqlx::query(
            r#"UPDATE work_items
               SET status = $1, failed_at = $2, last_error = $3
               WHERE id = $4 AND status IN ($5, $6)"#,
        )
        .bind(&status)
        .bind(&now)
        .bind(error)
        .bind(id)
        .bind(WorkItemStatus::Pending.to_string())
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("fail work item")?;
        if kind == WorkItemKind::InvokeAgent.to_string()
            && matches!(previous_status.as_str(), "pending" | "running")
        {
            if let Some(run_id) = run_id {
                let advance_id = format!("advance-after-invoke:{id}");
                let source_payload_json: String = row.get("payload_json");
                let (payload_json, target_stage_id) = build_post_invoke_advance_payload_tx(
                    &mut tx,
                    &run_id,
                    "invoke_agent_failed",
                    "failed_invoke_work_item_id",
                    id,
                    &source_payload_json,
                )
                .await?;
                let at = now.parse()?;
                enqueue_coupled(
                    &mut tx,
                    &WorkItem {
                        id: advance_id,
                        kind: WorkItemKind::AdvanceRun,
                        payload_json,
                        status: WorkItemStatus::Pending,
                        run_id: Some(run_id.parse()?),
                        stage_id: target_stage_id,
                        created_at: at,
                        scheduled_at: at,
                        attempt_count: 0,
                        last_error: None,
                    },
                )
                .await
                .context("enqueue post-failure AdvanceRun for InvokeAgent")?;
            }
            scheduler::refresh_queue_summaries_for_notification_tx(
                &mut tx,
                capacity,
                Utc::now(),
                "work_items.fail",
                0,
            )
            .await?
        } else {
            scheduler::RefreshQueueSummariesResult::default()
        }
    } else {
        scheduler::RefreshQueueSummariesResult::default()
    };
    tx.commit().await.context("commit fail work item")?;
    log_write_transaction("work_items.fail", tx_started);
    Ok(refresh)
}

pub(crate) fn post_invoke_advance_payload(
    run_id: &str,
    reason: &str,
    terminal_work_item_field: &str,
    invoke_work_item_id: &str,
) -> serde_json::Value {
    let enqueue_reason = match reason {
        "invoke_agent_completed" => "post_invoke_completion",
        "invoke_agent_failed" => "post_invoke_failure",
        other => other,
    };
    serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id,
        "reason": reason,
        "enqueue_reason": enqueue_reason,
        terminal_work_item_field: invoke_work_item_id,
    })
}

async fn build_post_invoke_advance_payload_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    reason: &str,
    terminal_work_item_field: &str,
    invoke_work_item_id: &str,
    source_payload_json: &str,
) -> Result<(String, Option<String>)> {
    let source_payload = serde_json::from_str::<serde_json::Value>(source_payload_json)
        .unwrap_or_else(|_| serde_json::json!({}));
    let mut payload = post_invoke_advance_payload(
        run_id,
        reason,
        terminal_work_item_field,
        invoke_work_item_id,
    );

    let explicit_target_stage_execution_id = source_payload
        .get("target_stage_execution_id")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let top_level_source_agent_execution_id = source_payload
        .get("source_agent_execution_id")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let targeted_source_agent_execution_id = source_payload
        .pointer("/targeted_retry/source_agent_execution_id")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let claimed_agent_execution_id = source_payload
        .pointer("/p058_claimed/agent_execution_id")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    let mut durable_source_agent_execution_id = claimed_agent_execution_id
        .clone()
        .or_else(|| targeted_source_agent_execution_id.clone())
        .or_else(|| top_level_source_agent_execution_id.clone());
    if let Some(claimed) = claimed_agent_execution_id.as_deref() {
        // targeted_retry.source_agent_execution_id is the PAST failed execution being
        // retried; p058_claimed is the CURRENT owner — they legitimately differ in retry.
        // Only validate the top-level source_agent_execution_id against the claim.
        if let Some(top) = top_level_source_agent_execution_id.as_deref() {
            if top != claimed {
                anyhow::bail!(
                    "advance_run_source_agent_mismatch: source invoke {invoke_work_item_id} source_agent_execution_id {top} does not match durable p058_claimed agent {claimed}"
                );
            }
        }
        durable_source_agent_execution_id = Some(claimed.to_string());
    } else if let (Some(top), Some(targeted)) = (
        top_level_source_agent_execution_id.as_deref(),
        targeted_source_agent_execution_id.as_deref(),
    ) {
        if top != targeted {
            anyhow::bail!(
                "advance_run_source_agent_mismatch: source invoke {invoke_work_item_id} source_agent_execution_id {top} does not match targeted_retry.source_agent_execution_id {targeted}"
            );
        }
    }
    let agent_execution_stage_id =
        if let Some(agent_execution_id) = durable_source_agent_execution_id.as_deref() {
            find_agent_execution_stage_id_tx(tx, agent_execution_id).await?
        } else {
            None
        };
    let source_stage_execution_id = explicit_target_stage_execution_id
        .clone()
        .or_else(|| {
            source_payload
                .get("stage_execution_id")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
        .or_else(|| agent_execution_stage_id.map(|id| id.to_string()));
    let source_retry_authority_id = source_payload
        .get("retry_authority_id")
        .and_then(|value| value.as_str())
        .or_else(|| {
            source_payload
                .pointer("/targeted_retry/retry_authority_id")
                .and_then(|value| value.as_str())
        })
        .map(str::to_owned);
    let has_targeted_hint = explicit_target_stage_execution_id.is_some()
        || source_retry_authority_id.is_some()
        || source_payload.get("targeted_retry").is_some();
    if has_targeted_hint
        && durable_source_agent_execution_id.is_some()
        && agent_execution_stage_id.is_none()
    {
        anyhow::bail!(
            "advance_run_source_agent_mismatch: targeted InvokeAgent {invoke_work_item_id} source agent has no durable stage"
        );
    }
    if has_targeted_hint && source_stage_execution_id.is_none() {
        anyhow::bail!(
            "advance_run_source_target_mismatch: targeted InvokeAgent {invoke_work_item_id} has no durable source stage"
        );
    }

    let active_by_target = if let Some(target_id) = source_stage_execution_id.as_deref() {
        find_active_retry_authority_by_target_tx(tx, run_id, target_id).await?
    } else {
        None
    };
    let active_by_id = if let Some(authority_id) = source_retry_authority_id.as_deref() {
        find_active_retry_authority_by_id_tx(tx, run_id, authority_id).await?
    } else {
        None
    };
    let mut active_authority = match (active_by_target, active_by_id) {
        (Some(target_row), Some(id_row)) => {
            let target_authority_id: String = target_row.get("id");
            let source_authority_id: String = id_row.get("id");
            if target_authority_id != source_authority_id {
                anyhow::bail!(
                    "advance_run_source_authority_mismatch: source invoke {invoke_work_item_id} target resolves {target_authority_id}, source resolves {source_authority_id}"
                );
            }
            Some(target_row)
        }
        (Some(row), None) | (None, Some(row)) => Some(row),
        (None, None) => None,
    };
    if has_targeted_hint && active_authority.is_none() {
        // A targeted retry authority can be terminalized or superseded while an
        // older invoke is still settling. That invoke still must reach a
        // terminal work-item state; otherwise scheduler capacity stays pinned
        // on obsolete work. Fall back to a run-scoped post-invoke advance so
        // the current workflow cursor can re-evaluate from durable truth.
        if source_retry_authority_id.is_some() {
            return Ok((payload.to_string(), None));
        }
        anyhow::bail!(
            "advance_run_source_authority_mismatch: targeted InvokeAgent {invoke_work_item_id} has no active retry authority"
        );
    }
    if let Some(active) = active_authority.as_ref() {
        let source_invoke_work_item_id: Option<String> = active.get("source_invoke_work_item_id");
        if let Some(source_invoke_work_item_id) = source_invoke_work_item_id {
            if source_invoke_work_item_id != invoke_work_item_id {
                if has_targeted_hint {
                    let active_authority_id: String = active.get("id");
                    let authority_target: String = active.get("target_stage_execution_id");
                    let payload_source_work_item_id = source_payload
                        .pointer("/targeted_retry/source_work_item_id")
                        .and_then(|value| value.as_str())
                        .or_else(|| {
                            source_payload
                                .get("source_work_item_id")
                                .and_then(|value| value.as_str())
                        });
                    let direct_authority_target_match = source_retry_authority_id.as_deref()
                        == Some(active_authority_id.as_str())
                        && source_stage_execution_id.as_deref() == Some(authority_target.as_str())
                        && claimed_agent_execution_id.is_some();
                    if payload_source_work_item_id != Some(source_invoke_work_item_id.as_str())
                        && !direct_authority_target_match
                    {
                        anyhow::bail!(
                            "advance_run_source_authority_mismatch: source invoke {invoke_work_item_id} does not match authority source invoke {source_invoke_work_item_id}"
                        );
                    }
                } else {
                    let retry_authority_id: String = active.get("id");
                    crate::repos::retry_stage_execution_authorities::mark_terminalized_tx(
                        tx,
                        &retry_authority_id,
                        Utc::now(),
                        "stale_targeted_authority_superseded_by_normal_invoke",
                    )
                    .await?;
                    active_authority = None;
                }
            }
        }
    }
    if let Some(active) = active_authority.as_ref() {
        if let Some(source_stage_execution_id) = source_stage_execution_id.as_deref() {
            let authority_target: String = active.get("target_stage_execution_id");
            if authority_target != source_stage_execution_id {
                anyhow::bail!(
                    "advance_run_source_target_mismatch: source invoke {invoke_work_item_id} stage {source_stage_execution_id} does not match authority target {authority_target}"
                );
            }
        }
    }

    let stage_id = active_authority
        .as_ref()
        .map(|row| row.get::<String, _>("stage_id"))
        .or_else(|| {
            source_payload
                .get("stage_id")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        });
    let retry_authority_id = active_authority
        .as_ref()
        .map(|row| row.get::<String, _>("id"));
    let target_stage_execution_id = active_authority
        .as_ref()
        .map(|row| row.get::<String, _>("target_stage_execution_id"))
        .or(source_stage_execution_id);

    if let (Some(stage_id), Some(target_id), Some(authority_id)) = (
        stage_id.as_deref(),
        target_stage_execution_id.as_deref(),
        retry_authority_id.as_deref(),
    ) {
        payload["stage_id"] = serde_json::json!(stage_id);
        payload["target_stage_execution_id"] = serde_json::json!(target_id);
        payload["retry_authority_id"] = serde_json::json!(authority_id);
        payload["source_work_item_id"] = serde_json::json!(invoke_work_item_id);
        payload["source_invoke_work_item_id"] = serde_json::json!(invoke_work_item_id);
        payload["source_stage_execution_id"] = serde_json::json!(target_id);
        if let Some(source_agent_execution_id) = durable_source_agent_execution_id.as_deref() {
            payload["source_agent_execution_id"] = serde_json::json!(source_agent_execution_id);
        }
        return Ok((payload.to_string(), Some(stage_id.to_string())));
    }

    Ok((payload.to_string(), None))
}

async fn find_agent_execution_stage_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    agent_execution_id: &str,
) -> Result<Option<StageExecutionId>> {
    if agent_execution_id.parse::<AgentExecutionId>().is_err() {
        return Ok(None);
    }
    let row = sqlx::query(
        r#"SELECT stage_execution_id
           FROM agent_executions
           WHERE id = $1"#,
    )
    .bind(agent_execution_id)
    .fetch_optional(&mut **tx)
    .await
    .context("find agent execution stage for post-invoke AdvanceRun")?;
    row.and_then(|row| row.get::<Option<String>, _>("stage_execution_id"))
        .map(|raw| {
            raw.parse::<StageExecutionId>()
                .context("parse agent execution stage id")
        })
        .transpose()
}

async fn find_active_retry_authority_by_target_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    target_id: &str,
) -> Result<Option<sqlx::postgres::PgRow>> {
    let rows = sqlx::query(
        r#"SELECT id, stage_id, target_stage_execution_id, source_invoke_work_item_id
           FROM retry_stage_execution_authorities
           WHERE target_stage_execution_id = $1
             AND run_id = $2
             AND authority_state = 'active'
           ORDER BY created_at DESC"#,
    )
    .bind(target_id)
    .bind(run_id)
    .fetch_all(&mut **tx)
    .await
    .context("find active retry authority by target for post-invoke AdvanceRun")?;
    if rows.len() > 1 {
        anyhow::bail!(
            "advance_run_authority_conflict: target stage {target_id} has duplicate active retry authorities"
        );
    }
    Ok(rows.into_iter().next())
}

async fn find_active_retry_authority_by_id_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    authority_id: &str,
) -> Result<Option<sqlx::postgres::PgRow>> {
    sqlx::query(
        r#"SELECT id, stage_id, target_stage_execution_id, source_invoke_work_item_id
           FROM retry_stage_execution_authorities
           WHERE id = $1
             AND run_id = $2
             AND authority_state = 'active'
           LIMIT 1"#,
    )
    .bind(authority_id)
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .context("find active retry authority by id for post-invoke AdvanceRun")
}

pub(crate) enum AdvancePayloadScope {
    LegacyRunScoped,
    Targeted,
    Malformed(&'static str),
}

enum AdvancePayloadAuthorityMatch {
    Match,
    NoMatch,
    Malformed(&'static str),
}

pub(crate) fn classify_advance_payload_scope(payload_json: &str) -> AdvancePayloadScope {
    match AdvanceRunPayloadV1::parse_json(payload_json) {
        Ok(payload) if payload.target_stage_execution_id.is_some() => AdvancePayloadScope::Targeted,
        Ok(_) => AdvancePayloadScope::LegacyRunScoped,
        Err(error) if payload_looks_targeted_or_typed(payload_json) => {
            AdvancePayloadScope::Malformed(error.code())
        }
        Err(_) => AdvancePayloadScope::LegacyRunScoped,
    }
}

fn advance_payload_matches_authority(
    payload_json: &str,
    retry_authority_id: &str,
    target_stage_execution_id: StageExecutionId,
) -> AdvancePayloadAuthorityMatch {
    if let Err(error) = AdvanceRunPayloadV1::parse_json(payload_json) {
        return if payload_looks_targeted_or_typed(payload_json) {
            AdvancePayloadAuthorityMatch::Malformed(error.code())
        } else {
            AdvancePayloadAuthorityMatch::NoMatch
        };
    }
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return AdvancePayloadAuthorityMatch::Malformed("advance_run_payload_malformed");
    };
    let target = target_stage_execution_id.to_string();
    if payload
        .get("retry_authority_id")
        .and_then(|value| value.as_str())
        == Some(retry_authority_id)
        && payload
            .get("target_stage_execution_id")
            .and_then(|value| value.as_str())
            == Some(target.as_str())
    {
        AdvancePayloadAuthorityMatch::Match
    } else {
        AdvancePayloadAuthorityMatch::NoMatch
    }
}

async fn parse_verified_targeted_advance_payload_tx(
    tx: &mut Transaction<'_, Postgres>,
    work_item_id: &str,
    payload_json: &str,
) -> Result<Option<AdvanceRunPayloadV1>> {
    match classify_advance_payload_scope(payload_json) {
        AdvancePayloadScope::LegacyRunScoped => return Ok(None),
        AdvancePayloadScope::Malformed(code) => {
            quarantine_advance_work_item_tx(tx, work_item_id, code).await?;
            return Ok(None);
        }
        AdvancePayloadScope::Targeted => {}
    }

    let payload = AdvanceRunPayloadV1::parse_json(payload_json)
        .context("parse targeted AdvanceRun payload")?;
    let Some(authority_id) = payload.retry_authority_id.as_deref() else {
        quarantine_advance_work_item_tx(
            tx,
            work_item_id,
            "advance_run_payload_missing_retry_authority",
        )
        .await?;
        return Ok(None);
    };
    let Some(target_stage_execution_id) = payload.target_stage_execution_id else {
        quarantine_advance_work_item_tx(
            tx,
            work_item_id,
            "advance_run_payload_missing_target_for_authority",
        )
        .await?;
        return Ok(None);
    };
    let payload_run_id = payload.run_id.to_string();
    let Some(active_authority) =
        find_active_retry_authority_by_id_tx(tx, &payload_run_id, authority_id).await?
    else {
        return Ok(None);
    };
    let authority_target: String = active_authority.get("target_stage_execution_id");
    if authority_target != target_stage_execution_id.to_string() {
        quarantine_advance_work_item_tx(
            tx,
            work_item_id,
            "advance_run_payload_target_authority_mismatch",
        )
        .await?;
        return Ok(None);
    }
    Ok(Some(payload))
}

async fn target_invoke_exists_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: &str,
    target_stage_execution_id: &StageExecutionId,
) -> Result<bool> {
    let target = target_stage_execution_id.to_string();
    let count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
	           FROM work_items
	           WHERE run_id = $1
	             AND kind = $2
	             AND status IN ($3, $4, $5, $6)
	             AND CASE
	               WHEN forge.valid_json(payload_json) THEN (
	                 forge.field(payload_json,'$.stage_execution_id') = $7
	                 OR forge.field(payload_json,'$.targeted_retry.target_stage_execution_id') = $7
	               )
	               ELSE false
	             END"#,
    )
    .bind(run_id)
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .bind(WorkItemStatus::Completed.to_string())
    .bind(WorkItemStatus::Failed.to_string())
    .bind(target)
    .fetch_one(&mut **tx)
    .await
    .context("count InvokeAgent work items for targeted AdvanceRun")?;
    Ok(count > 0)
}

fn payload_looks_targeted_or_typed(payload_json: &str) -> bool {
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return true;
    };
    payload.get("schema_version").is_some()
        || payload.get("target_stage_execution_id").is_some()
        || payload.get("retry_authority_id").is_some()
        || payload.get("source_stage_execution_id").is_some()
        || payload.get("source_work_item_id").is_some()
        || payload.get("source_invoke_work_item_id").is_some()
}

async fn quarantine_advance_work_item_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    error_code: &str,
) -> Result<u64> {
    if !advance_mutation_allowed_tx(tx,id).await? {return Ok(0);}

    let result = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               failed_at = $2,
               last_error = $3
           WHERE id = $4
             AND kind = $5
             AND status IN ($6, $7)"#,
    )
    .bind(WorkItemStatus::Failed.to_string())
    .bind(Utc::now().to_rfc3339())
    .bind(error_code)
    .bind(id)
    .bind(WorkItemKind::AdvanceRun.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("quarantine malformed targeted AdvanceRun payload")?;
    Ok(result.rows_affected())
}

pub async fn fail_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    error: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let status = WorkItemStatus::Failed.to_string();
    sqlx::query(
        r#"UPDATE work_items
           SET status = $1, failed_at = $2, last_error = $3
           WHERE id = $4 AND status IN ($5, $6)"#,
    )
    .bind(status)
    .bind(now.to_rfc3339())
    .bind(error)
    .bind(id)
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("fail work item")?;
    Ok(())
}

pub async fn requeue_running_after_transient_persistence_contention(
    pool: &PgPool,
    id: &str,
    now: DateTime<Utc>,
    error: &str,
) -> Result<bool> {
    requeue_attempt_after_transient_persistence_contention(pool, id, now, error, None).await
}

pub async fn requeue_attempt_after_transient_persistence_contention(
    pool: &PgPool,
    id: &str,
    now: DateTime<Utc>,
    error: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
) -> Result<bool> {
    if let Some(execution) = expected_agent_execution_id {
        if let Some(tx) = crate::session_store::authority::native::begin(pool).await? {
            return crate::session_store::authority::native::retry::invoke(
                tx, id, now, error, execution, true,
            ).await;
        }
    }
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.requeue_transient_persistence_contention",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.requeue_transient_persistence_contention",
        ),
        "work_items.requeue_transient_persistence_contention",
    )
    .await?;
    let row = sqlx::query(
        r#"SELECT attempt_count, kind, payload_json FROM work_items WHERE id = $1 AND status = $2"#,
    )
    .bind(id)
    .bind(WorkItemStatus::Running.to_string())
    .fetch_optional(&mut **tx)
    .await
    .context("load running work item for transient persistence requeue")?;

    let Some(row) = row else {
        tx.commit()
            .await
            .context("commit transient persistence requeue no-op")?;
        log_write_transaction(
            "work_items.requeue_transient_persistence_contention.noop",
            tx_started,
        );
        return Ok(false);
    };

    if !matches_work_item_attempt_tx(
        &mut tx,
        row.get("kind"),
        "running",
        row.get("payload_json"),
        expected_agent_execution_id,
    )
    .await?
    {
        tx.commit()
            .await
            .context("commit stale-attempt transient requeue no-op")?;
        return Ok(false);
    }
    if row.get::<String,_>("kind") == "advance_run" && !advance_mutation_allowed_tx(&mut tx,id).await? {
        tx.commit().await?; return Ok(false);
    }
    let attempt_count: i64 = row.get("attempt_count");
    let backoff_seconds = (1_i64 << attempt_count.clamp(0, 6)).min(60);
    let scheduled_at = now + chrono::Duration::seconds(backoff_seconds);
    let last_error = format!("transient_persistence_contention: {error}");
    let updated = sqlx::query(
        r#"UPDATE work_items
           SET status = $1,
               scheduled_at = $2,
               started_at = NULL,
               failed_at = NULL,
               last_error = $3
           WHERE id = $4 AND status = $5"#,
    )
    .bind(WorkItemStatus::Pending.to_string())
    .bind(scheduled_at.to_rfc3339())
    .bind(last_error)
    .bind(id)
    .bind(WorkItemStatus::Running.to_string())
    .execute(&mut **tx)
    .await
    .context("requeue work item after transient persistence contention")?
    .rows_affected();

    tx.commit()
        .await
        .context("commit transient persistence requeue")?;
    log_write_transaction(
        "work_items.requeue_transient_persistence_contention",
        tx_started,
    );
    Ok(updated == 1)
}

async fn matches_work_item_attempt_tx(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    status: &str,
    payload_json: &str,
    expected_agent_execution_id: Option<AgentExecutionId>,
) -> Result<bool> {
    let Some(expected) = expected_agent_execution_id else {
        return Ok(true);
    };
    let matches = kind == "invoke_agent"
        && status == "running"
        && serde_json::from_str::<serde_json::Value>(payload_json)
            .ok()
            .and_then(|payload| {
                payload
                    .pointer("/p058_claimed/agent_execution_id")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
            .as_deref()
            == Some(expected.to_string().as_str());
    if !matches {
        return Ok(false);
    }
    // Failed cleanup can retain the running preclaim, but host cancellation
    // still revokes this worker's authority to settle or retry that attempt.
    let cancelled: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agent_executions WHERE id = $1 AND status = 'cancelled')",
    )
    .bind(expected.to_string())
    .fetch_one(&mut **tx)
    .await?;
    if cancelled {
        return Ok(false);
    }
    Ok(!host_interruption_cleanup_holds_attempt_tx(tx, expected).await?)
}

pub async fn is_current_invoke_agent_attempt_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    agent_execution_id: AgentExecutionId,
) -> Result<bool> {
    let row = sqlx::query("SELECT kind, status, payload_json FROM work_items WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    matches_work_item_attempt_tx(
        tx,
        row.get("kind"),
        row.get("status"),
        row.get("payload_json"),
        Some(agent_execution_id),
    )
    .await
}

pub async fn cancel_running_by_run(pool: &PgPool, run_id: RunId) -> Result<()> {
    let tx_started = Instant::now();
    let mut tx = begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            "work_items.cancel_running_by_run",
            crate::write_class::WriteLane::CriticalBarrier,
            "work_items.cancel_running_by_run",
        ),
        "work_items.cancel_running_by_run",
    )
    .await?;
    let at = Utc::now();
    tx.stage_advance_action(crate::session_store::AdvanceAction::CancelRunning {
        run: run_id,
        at,
    });
    cancel_running_by_run_tx(&mut tx, run_id, at).await?;
    tx.commit()
        .await
        .context("commit cancel running work items by run")?;
    log_write_transaction("work_items.cancel_running_by_run", tx_started);
    Ok(())
}

pub async fn cancel_running_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    completed_at: DateTime<Utc>,
) -> Result<u64> {
    let cancelled = WorkItemStatus::Cancelled.to_string();
    let running = WorkItemStatus::Running.to_string();
    let result = sqlx::query(
        r#"UPDATE work_items
           SET status = $1, completed_at = $2
           WHERE run_id = $3 AND status = $4"#,
    )
    .bind(cancelled)
    .bind(completed_at.to_rfc3339())
    .bind(run_id.to_string())
    .bind(running)
    .execute(&mut **tx)
    .await
    .context("cancel running work items by run")?;
    Ok(result.rows_affected())
}

pub async fn cancel_pending_or_running_by_stage_tx(
    tx: &mut crate::writer::QueuedTransaction,
    run_id: RunId,
    stage_id: &str,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    tx.stage_advance_action(crate::session_store::AdvanceAction::CancelStage {
        run: run_id,
        stage: stage_id.to_owned(),
        at: completed_at,
        reason: reason.to_owned(),
    });
    let cancelled = WorkItemStatus::Cancelled.to_string();
    let pending = WorkItemStatus::Pending.to_string();
    let running = WorkItemStatus::Running.to_string();
    let result = sqlx::query(
        r#"UPDATE work_items
           SET status = $1, completed_at = $2, last_error = $3
           WHERE run_id = $4
             AND stage_id = $5
             AND status IN ($6, $7)"#,
    )
    .bind(cancelled)
    .bind(completed_at.to_rfc3339())
    .bind(reason)
    .bind(run_id.to_string())
    .bind(stage_id)
    .bind(pending)
    .bind(running)
    .execute(&mut ***tx)
    .await
    .context("cancel pending/running work items by stage")?;
    Ok(result.rows_affected())
}

pub async fn cancel_pending_or_running_invoke_by_stage_execution_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
    stage_execution_id: &str,
    completed_at: DateTime<Utc>,
    reason: &str,
) -> Result<u64> {
    let rows = sqlx::query(
        r#"SELECT id, payload_json
           FROM work_items
           WHERE run_id = $1
             AND kind = $2
             AND status IN ($3, $4)
           ORDER BY scheduled_at ASC, rowid ASC"#,
    )
    .bind(run_id.to_string())
    .bind(WorkItemKind::InvokeAgent.to_string())
    .bind(WorkItemStatus::Pending.to_string())
    .bind(WorkItemStatus::Running.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("load pending/running InvokeAgent work items for stage execution")?;

    let mut cancelled = 0_u64;
    for row in rows {
        let payload_json: String = row.get("payload_json");
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
            continue;
        };
        if payload
            .get("stage_execution_id")
            .and_then(|value| value.as_str())
            != Some(stage_execution_id)
        {
            continue;
        }
        let result = sqlx::query(
            r#"UPDATE work_items
               SET status = $1, completed_at = $2, last_error = $3
               WHERE id = $4 AND status IN ($5, $6)"#,
        )
        .bind(WorkItemStatus::Cancelled.to_string())
        .bind(completed_at.to_rfc3339())
        .bind(reason)
        .bind(row.get::<String, _>("id"))
        .bind(WorkItemStatus::Pending.to_string())
        .bind(WorkItemStatus::Running.to_string())
        .execute(&mut **tx)
        .await
        .context("cancel pending/running InvokeAgent work item by stage execution")?;
        cancelled += result.rows_affected();
    }

    Ok(cancelled)
}

pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<WorkItem>> {
    if let Some(store) = crate::session_store::get(pool) {
        return Ok(advance::read(&store,Some(id),None,None).await?.pop());
    }
    let row = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items WHERE id = $1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("find work item by id")?;

    row.map(|r| {
        parse_work_item_row(
            r.get("id"),
            r.get("kind"),
            r.get("payload_json"),
            r.get("status"),
            r.get("run_id"),
            r.get("stage_id"),
            r.get("created_at"),
            r.get("scheduled_at"),
            r.get("attempt_count"),
            r.get("last_error"),
        )
    })
    .transpose()
}

pub async fn list_by_run(pool: &PgPool, run_id: RunId) -> Result<Vec<WorkItem>> {
    if let Some(store) = crate::session_store::get(pool) {
        return advance::read(&store,None,Some(run_id.to_string()),None).await;
    }
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items WHERE run_id = $1 ORDER BY created_at ASC"#,
    )
    .bind(run_id_str)
    .fetch_all(pool)
    .await
    .context("list work items by run")?;

    rows.into_iter()
        .map(|r| {
            parse_work_item_row(
                r.get("id"),
                r.get("kind"),
                r.get("payload_json"),
                r.get("status"),
                r.get("run_id"),
                r.get("stage_id"),
                r.get("created_at"),
                r.get("scheduled_at"),
                r.get("attempt_count"),
                r.get("last_error"),
            )
        })
        .collect()
}

pub async fn list_by_run_tx(
    tx: &mut Transaction<'_, Postgres>,
    run_id: RunId,
) -> Result<Vec<WorkItem>> {
    let rows = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items WHERE run_id = $1 ORDER BY created_at ASC"#,
    )
    .bind(run_id.to_string())
    .fetch_all(&mut **tx)
    .await
    .context("list work items by run in transaction")?;

    rows.into_iter()
        .map(|row| {
            parse_work_item_row(
                row.get("id"),
                row.get("kind"),
                row.get("payload_json"),
                row.get("status"),
                row.get("run_id"),
                row.get("stage_id"),
                row.get("created_at"),
                row.get("scheduled_at"),
                row.get("attempt_count"),
                row.get("last_error"),
            )
        })
        .collect()
}

pub async fn list_by_status(pool: &PgPool, status: WorkItemStatus) -> Result<Vec<WorkItem>> {
    if let Some(store) = crate::session_store::get(pool) {
        return advance::read(&store,None,None,Some(status.to_string())).await;
    }
    let rows = sqlx::query(
        r#"SELECT id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, attempt_count, last_error
           FROM work_items WHERE status = $1 ORDER BY created_at ASC"#,
    )
    .bind(status.to_string())
    .fetch_all(pool)
    .await
    .context("list work items by status")?;

    rows.into_iter()
        .map(|r| {
            parse_work_item_row(
                r.get("id"),
                r.get("kind"),
                r.get("payload_json"),
                r.get("status"),
                r.get("run_id"),
                r.get("stage_id"),
                r.get("created_at"),
                r.get("scheduled_at"),
                r.get("attempt_count"),
                r.get("last_error"),
            )
        })
        .collect()
}

pub(crate) fn parse_work_item_row(
    id: String,
    kind: String,
    payload_json: String,
    status: String,
    run_id: Option<String>,
    stage_id: Option<String>,
    created_at: String,
    scheduled_at: String,
    attempt_count: i64,
    last_error: Option<String>,
) -> Result<WorkItem> {
    let kind_val: WorkItemKind = kind.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    let status_val: WorkItemStatus = status.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    let run_id_val: Option<RunId> = run_id
        .map(|s| {
            s.parse::<uuid::Uuid>()
                .context("parse work item run_id")
                .map(|u| u.into())
        })
        .transpose()?;
    let created_at_dt: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_at)
        .context("parse work item created_at")?
        .with_timezone(&Utc);
    let scheduled_at_dt: DateTime<Utc> = DateTime::parse_from_rfc3339(&scheduled_at)
        .context("parse work item scheduled_at")?
        .with_timezone(&Utc);

    Ok(WorkItem {
        id,
        kind: kind_val,
        payload_json,
        status: status_val,
        run_id: run_id_val,
        stage_id,
        created_at: created_at_dt,
        scheduled_at: scheduled_at_dt,
        attempt_count,
        last_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    async fn test_pool() -> PgPool {
        let pool = crate::pg_fixture::open("")
            .await
            .expect("in-memory pool");
        crate::writer::register_shared_writer(
            &pool,
            std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone())),
        )
        .await
        .expect("register shared writer");
        pool
    }

    #[tokio::test]
    async fn terminal_invoke_recovery_short_circuits_without_running_invoke_items() {
        let pool = test_pool().await;

        let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
            &pool,
            "test_empty_running_invoke_recovery",
        )
        .await
        .expect("empty running-invoke recovery should succeed");

        assert_eq!(completed, 0);
    }

    #[tokio::test]
    async fn terminal_preclaim_settlement_short_circuits_without_running_agent_execution() {
        let pool = test_pool().await;

        let settled = settle_terminal_preclaimed_invoke_agent_executions(&pool, Utc::now())
            .await
            .expect("empty terminal preclaim settlement should succeed");

        assert_eq!(settled, 0);
    }

    #[tokio::test]
    async fn pending_invoke_selection_keeps_fractional_due_items_and_defers_future_items() {
        let pool = test_pool().await;
        let now = DateTime::parse_from_rfc3339("2026-08-10T06:30:10.500Z")
            .expect("fixed timestamp")
            .with_timezone(&Utc);
        let items = [
            ("due-fractional", now - Duration::milliseconds(1_100)),
            ("future-fractional", now + Duration::milliseconds(500)),
        ];

        for (id, scheduled_at) in items {
            enqueue(
                &pool,
                &WorkItem {
                    id: id.to_string(),
                    kind: WorkItemKind::InvokeAgent,
                    payload_json: "{}".to_string(),
                    status: WorkItemStatus::Pending,
                    run_id: None,
                    stage_id: None,
                    created_at: now,
                    scheduled_at,
                    attempt_count: 0,
                    last_error: None,
                },
            )
            .await
            .expect("enqueue pending invoke item");
        }

        let selected = select_pending_invoke_agents_for_start(&pool, now, 16)
            .await
            .expect("select due InvokeAgent work items");
        assert_eq!(
            selected
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["due-fractional"]
        );
    }

    #[tokio::test]
    async fn invoke_agent_failure_enqueues_advance_run_for_fan_in() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let now = Utc::now();
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-startup-failed".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "review",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running invoke work item");

        fail(&pool, "invoke-startup-failed", "xcode_target_not_found")
            .await
            .expect("fail invoke work item");

        let items = list_by_run(&pool, run_id).await.expect("list by run");
        let failed = items
            .iter()
            .find(|item| item.id == "invoke-startup-failed")
            .expect("failed invoke item");
        assert_eq!(failed.status, WorkItemStatus::Failed);
        assert_eq!(failed.last_error.as_deref(), Some("xcode_target_not_found"));

        let advance = items
            .iter()
            .find(|item| item.id == "advance-after-invoke:invoke-startup-failed")
            .expect("post-failure advance");
        assert_eq!(advance.kind, WorkItemKind::AdvanceRun);
        assert_eq!(advance.status, WorkItemStatus::Pending);
        assert_eq!(advance.stage_id, None);

        let payload: serde_json::Value =
            serde_json::from_str(&advance.payload_json).expect("advance payload");
        assert_eq!(payload["run_id"], run_id.to_string());
        assert_eq!(payload["reason"], "invoke_agent_failed");
        assert_eq!(
            payload["failed_invoke_work_item_id"],
            "invoke-startup-failed"
        );
    }

    #[tokio::test]
    async fn complete_running_invoke_requires_valid_runtime_facts_before_mutation() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-complete-guard")
        .bind("complete guard")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-complete-guard")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("implement")
        .bind("Implement")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("code_writer")
        .bind("codex")
        .bind(AgentStatus::Running.to_string())
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert running agent execution");

        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: "invoke-no-valid-facts".to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key.clone(),
                current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
                claim_state: ArtifactSourceClaimState::Active,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert active source claim");
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-no-valid-facts".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": uuid::Uuid::new_v4().to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running invoke work item");

        let error = complete(&pool, "invoke-no-valid-facts").await.unwrap_err();
        assert!(error
            .to_string()
            .contains("do not prove the same run owner with valid required outputs"));

        let item = find_by_id(&pool, "invoke-no-valid-facts")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Running);
        assert!(
            find_by_id(&pool, "advance-after-invoke:invoke-no-valid-facts")
                .await
                .unwrap()
                .is_none()
        );
        let agent_status: String =
            sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = $1")
                .bind(agent_execution_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(agent_status, AgentStatus::Running.to_string());
        let claim =
            crate::repos::artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(claim.claim_state, ArtifactSourceClaimState::Active);
        assert!(claim.closed_at.is_none());
    }

    #[tokio::test]
    async fn complete_running_invoke_accepts_valid_runtime_facts_with_closed_source_claim() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-complete-closed-claim")
        .bind("complete closed claim")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-complete-closed-claim")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("implement")
        .bind("Implement")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("code_writer")
        .bind("codex")
        .bind(AgentStatus::Running.to_string())
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert running agent execution");

        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        facts.valid_required_outputs = true;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert runtime facts");

        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: "invoke-valid-closed-claim".to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key.clone(),
                current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim");
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-valid-closed-claim".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": uuid::Uuid::new_v4().to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running invoke work item");

        complete(&pool, "invoke-valid-closed-claim")
            .await
            .expect("closed same-owner source claim with valid facts completes");

        let item = find_by_id(&pool, "invoke-valid-closed-claim")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        assert!(
            find_by_id(&pool, "advance-after-invoke:invoke-valid-closed-claim")
                .await
                .unwrap()
                .is_some()
        );
        let agent_status: String =
            sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = $1")
                .bind(agent_execution_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(agent_status, AgentStatus::Completed.to_string());
        let claim =
            crate::repos::artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);
        assert!(claim.closed_at.is_some());
    }

    #[tokio::test]
    async fn complete_running_invoke_repairs_valid_required_outputs_from_verified_generation() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let artifact_id = domain::ids::ArtifactId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let work_item_id = "invoke-valid-generation-repairs-facts";

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-valid-generation-repair")
        .bind("valid generation repair")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-valid-generation-repair")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("implementation_review")
        .bind("Implementation Review")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("lead_orchestrator")
        .bind("codex")
        .bind(AgentStatus::Completed.to_string())
        .bind(&now_str)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert completed agent execution");

        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert contradictory runtime facts");

        sqlx::query(
            r#"INSERT INTO artifacts
               (id, run_id, stage_id, agent_id, name, contract_id, format, file_path,
                provider, created_at, report_kind, report_version, agent_execution_id)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#,
        )
        .bind(artifact_id.to_string())
        .bind(run_id.to_string())
        .bind("implementation_review")
        .bind("lead_orchestrator")
        .bind("implementation_review_summary")
        .bind("implementation_review_summary_v1")
        .bind("json")
        .bind("/tmp/artifacts/review/implementation-summary.json")
        .bind("codex")
        .bind(&now_str)
        .bind("implementation_review_summary")
        .bind(1_i64)
        .bind(agent_execution_id.to_string())
        .execute(&pool)
        .await
        .expect("insert artifact");
        sqlx::query(
            r#"INSERT INTO artifact_contract_generations
               (generation_id, run_id, artifact_id, contract_id, canonical_path, raw_path,
                raw_status, canonical_status, source_agent_execution_id, source_stage_execution_id,
                source_session_generation_id, source_work_item_id, output_settlement,
                source_generation_verified, valid, partial, warnings_json,
                validation_errors_json, canonical_dimensions_json, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)"#,
        )
        .bind(format!("{agent_execution_id}:{artifact_id}"))
        .bind(run_id.to_string())
        .bind(artifact_id.to_string())
        .bind("implementation_review_summary_v1")
        .bind("implementation_review_summary")
        .bind("/tmp/artifacts/review/implementation-summary.json")
        .bind("release_evidence_blocked")
        .bind("release_evidence_blocked")
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("session-generation")
        .bind(work_item_id)
        .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
        .bind(1_i64)
        .bind(1_i64)
        .bind(0_i64)
        .bind("[]")
        .bind("[]")
        .bind("{}")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert verified contract generation");

        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: work_item_id.to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key,
                current_session_generation_id: Some("session-generation".to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim");
        enqueue(
            &pool,
            &WorkItem {
                id: work_item_id.to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": "session-generation"
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running invoke work item");

        complete(&pool, work_item_id)
            .await
            .expect("verified generation repairs facts and completes work item");

        let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        let valid_required_outputs: i64 = sqlx::query_scalar(
            "SELECT valid_required_outputs FROM agent_execution_runtime_facts WHERE agent_execution_id = $1",
        )
        .bind(agent_execution_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(valid_required_outputs, 1);
    }

    #[tokio::test]
    async fn p082_complete_running_invoke_rejects_valid_facts_from_foreign_run_owner() {
        let pool = test_pool().await;
        let foreign_run_id = RunId::new();
        let local_run_id = RunId::new();
        let foreign_stage_execution_id = StageExecutionId::new();
        let local_stage_execution_id = StageExecutionId::new();
        let foreign_agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        for (idea_id, run_id) in [
            ("idea-foreign-owner", foreign_run_id),
            ("idea-local-owner", local_run_id),
        ] {
            sqlx::query(
                r#"INSERT INTO ideas (id, title, body, status, created_at)
                   VALUES ($1, $2, $3, $4, $5)"#,
            )
            .bind(idea_id)
            .bind(idea_id)
            .bind("body")
            .bind("active")
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert idea");
            sqlx::query(
                r#"INSERT INTO runs
                   (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            )
            .bind(run_id.to_string())
            .bind(idea_id)
            .bind("running")
            .bind("wf")
            .bind("Workflow")
            .bind("/tmp/ws")
            .bind("/tmp/artifacts")
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert run");
        }

        for (stage_execution_id, run_id) in [
            (foreign_stage_execution_id, foreign_run_id),
            (local_stage_execution_id, local_run_id),
        ] {
            sqlx::query(
                r#"INSERT INTO stage_executions
                   (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            )
            .bind(stage_execution_id.to_string())
            .bind(run_id.to_string())
            .bind("implement")
            .bind("Implement")
            .bind("running")
            .bind(1_i64)
            .bind(1_i64)
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert stage execution");
        }

        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        )
        .bind(foreign_agent_execution_id.to_string())
        .bind(foreign_stage_execution_id.to_string())
        .bind("code_writer")
        .bind("codex")
        .bind(AgentStatus::Completed.to_string())
        .bind(&now_str)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert foreign completed agent execution");

        let mut facts = domain::agent::AgentExecutionRuntimeFacts::defaults_for(
            foreign_agent_execution_id,
            now,
        );
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        facts.valid_required_outputs = true;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert foreign runtime facts");

        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-foreign-owner-spoof".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": local_run_id.to_string(),
                    "stage_id": "implement",
                    "stage_execution_id": local_stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": foreign_agent_execution_id.to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(local_run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert local running invoke item");

        let err = complete(&pool, "invoke-foreign-owner-spoof")
            .await
            .expect_err("foreign execution facts must not complete local work item");
        assert!(
            err.to_string().contains("same run owner"),
            "completion guard must name owner mismatch; got: {err}"
        );
        let item = find_by_id(&pool, "invoke-foreign-owner-spoof")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Running);
    }

    #[tokio::test]
    async fn p082_startup_failure_recovery_rejects_terminal_failed_foreign_run_owner() {
        let pool = test_pool().await;
        let foreign_run_id = RunId::new();
        let local_run_id = RunId::new();
        let foreign_stage_execution_id = StageExecutionId::new();
        let local_stage_execution_id = StageExecutionId::new();
        let foreign_agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        for (idea_id, run_id) in [
            ("idea-foreign-failed-owner", foreign_run_id),
            ("idea-local-failed-owner", local_run_id),
        ] {
            sqlx::query(
                r#"INSERT INTO ideas (id, title, body, status, created_at)
                   VALUES ($1, $2, $3, $4, $5)"#,
            )
            .bind(idea_id)
            .bind(idea_id)
            .bind("body")
            .bind("active")
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert idea");
            sqlx::query(
                r#"INSERT INTO runs
                   (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            )
            .bind(run_id.to_string())
            .bind(idea_id)
            .bind("running")
            .bind("wf")
            .bind("Workflow")
            .bind("/tmp/ws")
            .bind("/tmp/artifacts")
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert run");
        }

        for (stage_execution_id, run_id) in [
            (foreign_stage_execution_id, foreign_run_id),
            (local_stage_execution_id, local_run_id),
        ] {
            sqlx::query(
                r#"INSERT INTO stage_executions
                   (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            )
            .bind(stage_execution_id.to_string())
            .bind(run_id.to_string())
            .bind("implement")
            .bind("Implement")
            .bind("running")
            .bind(1_i64)
            .bind(1_i64)
            .bind(&now_str)
            .execute(&pool)
            .await
            .expect("insert stage execution");
        }

        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        )
        .bind(foreign_agent_execution_id.to_string())
        .bind(foreign_stage_execution_id.to_string())
        .bind("code_writer")
        .bind("codex")
        .bind(AgentStatus::Failed.to_string())
        .bind(&now_str)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert foreign failed agent execution");

        let mut facts = domain::agent::AgentExecutionRuntimeFacts::defaults_for(
            foreign_agent_execution_id,
            now,
        );
        facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert foreign runtime facts");

        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-foreign-failed-owner-spoof".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": local_run_id.to_string(),
                    "stage_id": "implement",
                    "stage_execution_id": local_stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": foreign_agent_execution_id.to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(local_run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert local running invoke item");

        let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
            &pool,
            "startup_repair_terminal_agent_missing_outputs",
        )
        .await
        .expect("startup failure recovery should ignore foreign owner");
        assert_eq!(
            failed, 0,
            "P082: foreign failed agent execution must not fail local running InvokeAgent work"
        );
        assert!(
            !running_invoke_agent_has_terminal_failed_outputs(
                &pool,
                "invoke-foreign-failed-owner-spoof"
            )
            .await
            .expect("check terminal failed foreign owner"),
            "P082: single-item terminal failed check must also reject foreign owner evidence"
        );

        let item = find_by_id(&pool, "invoke-foreign-failed-owner-spoof")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Running);
        assert!(
            find_by_id(
                &pool,
                "advance-after-invoke:invoke-foreign-failed-owner-spoof"
            )
            .await
            .unwrap()
            .is_none(),
            "P082: ignored foreign owner evidence must not enqueue AdvanceRun"
        );
    }

    #[tokio::test]
    async fn superseded_targeted_retry_invoke_falls_back_to_run_scoped_advance_payload() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let retry_authority_id = format!("p091-retry-authority:{stage_execution_id}");
        let now = Utc::now();

        let idea_id = format!("idea-superseded-targeted-{run_id}");
        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind(&idea_id)
        .bind("Superseded targeted retry")
        .bind("Regression fixture")
        .bind("active")
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind(&idea_id)
        .bind("running")
        .bind("wf-superseded-targeted")
        .bind("Superseded Targeted")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, 1, 1, $6)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("proposal_review")
        .bind("Proposal Review")
        .bind("running")
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, model, status, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("proposal_reviewer_macos")
        .bind("claude_acp")
        .bind("opus")
        .bind(AgentStatus::Failed.to_string())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert agent execution");
        sqlx::query(
            r#"INSERT INTO retry_stage_execution_authorities
               (id, run_id, stage_id, target_stage_execution_id, entry_kind,
                source_invoke_work_item_id, source_agent_execution_id, authority_state,
                created_at, updated_at, terminal_reason)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
        )
        .bind(&retry_authority_id)
        .bind(run_id.to_string())
        .bind("proposal_review")
        .bind(stage_execution_id.to_string())
        .bind("targeted_agent_retry")
        .bind("source-invoke")
        .bind(agent_execution_id.to_string())
        .bind("superseded")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .bind("superseded_by_new_targeted_retry")
        .execute(&pool)
        .await
        .expect("insert superseded retry authority");

        let source_payload = serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": "proposal_review",
            "stage_execution_id": stage_execution_id.to_string(),
            "retry_authority_id": retry_authority_id,
            "targeted_retry": {
                "retry_authority_id": retry_authority_id,
                "target_stage_execution_id": stage_execution_id.to_string()
            },
            "p058_claimed": {
                "agent_execution_id": agent_execution_id.to_string(),
                "artifact_claim_key": {
                    "stage_execution_id": stage_execution_id.to_string()
                }
            }
        });
        let mut tx = crate::pool::begin_immediate_with_retry(
            &pool,
            "test.superseded_targeted_retry_fallback",
        )
        .await
        .unwrap();
        let (payload_json, target_stage_id) = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_failed",
            "failed_invoke_work_item_id",
            "obsolete-targeted-invoke",
            &source_payload.to_string(),
        )
        .await
        .expect("build post-invoke advance payload");
        tx.commit().await.unwrap();

        assert_eq!(target_stage_id, None);
        let payload: serde_json::Value =
            serde_json::from_str(&payload_json).expect("advance payload");
        assert_eq!(payload["run_id"], run_id.to_string());
        assert_eq!(payload["reason"], "invoke_agent_failed");
        assert!(payload.get("retry_authority_id").is_none());
        assert!(payload.get("target_stage_execution_id").is_none());
        assert_eq!(
            payload["failed_invoke_work_item_id"],
            "obsolete-targeted-invoke"
        );

        enqueue(
            &pool,
            &WorkItem {
                id: "obsolete-targeted-invoke".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: source_payload.to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("proposal_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert obsolete running invoke");

        let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
            &pool,
            "startup_repair_terminal_agent_missing_outputs",
        )
        .await
        .expect("fail obsolete running invoke");

        assert_eq!(failed, 1);
        let item = find_by_id(&pool, "obsolete-targeted-invoke")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Failed);
        let advance = find_by_id(&pool, "advance-after-invoke:obsolete-targeted-invoke")
            .await
            .unwrap()
            .expect("post-failure advance");
        assert_eq!(advance.status, WorkItemStatus::Pending);
        assert_eq!(advance.stage_id, None);
    }

    #[tokio::test]
    async fn p091_authority_scoped_advance_cancel_does_not_touch_siblings() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let sibling_target = StageExecutionId::new();
        let now = Utc::now();
        for (id, authority, stage_execution_id) in [
            ("advance-target", "auth-target", target),
            ("advance-sibling", "auth-sibling", sibling_target),
        ] {
            enqueue(
                &pool,
                &WorkItem {
                    id: id.to_string(),
                    kind: WorkItemKind::AdvanceRun,
                    payload_json: serde_json::json!({
                        "schema_version": "advance_run_payload.v1",
                        "run_id": run_id.to_string(),
                        "stage_id": "implement",
                        "target_stage_execution_id": stage_execution_id.to_string(),
                        "retry_authority_id": authority,
                        "enqueue_reason": "retry_stage",
                        "reason": "operator_full_stage_retry",
                    })
                    .to_string(),
                    status: WorkItemStatus::Running,
                    run_id: Some(run_id),
                    stage_id: Some("implement".to_string()),
                    created_at: now,
                    scheduled_at: now,
                    attempt_count: 0,
                    last_error: None,
                },
            )
            .await
            .expect("insert advance");
        }
        enqueue(
            &pool,
            &WorkItem {
                id: "advance-malformed-targeted".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                    "reason": "operator_full_stage_retry",
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .expect("insert malformed targeted advance");

        let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-test-cancel")
            .await
            .unwrap();
        let cancelled = cancel_pending_or_running_advance_by_retry_authority_tx(
            &mut tx,
            run_id,
            "auth-target",
            target,
            now,
            "targeted_cancel",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(cancelled, 1);
        assert_eq!(
            find_by_id(&pool, "advance-target")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Cancelled
        );
        assert_eq!(
            find_by_id(&pool, "advance-sibling")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Running
        );
        let malformed = find_by_id(&pool, "advance-malformed-targeted")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(malformed.status, WorkItemStatus::Failed);
        assert_eq!(
            malformed.last_error.as_deref(),
            Some("advance_run_payload_missing_target_for_authority")
        );
    }

    #[tokio::test]
    async fn p091_claim_next_quarantines_malformed_typed_advance_and_claims_next() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        // Both items must already be past claim_next's whole-second due cutoff.
        let now = Utc::now() - Duration::seconds(3);
        enqueue(
            &pool,
            &WorkItem {
                id: "advance-malformed-first".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();
        enqueue(
            &pool,
            &WorkItem {
                id: "advance-valid-next".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: None,
                created_at: now + Duration::milliseconds(1),
                scheduled_at: now + Duration::milliseconds(1),
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();

        let claimed = claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(claimed.id, "advance-valid-next");
        assert_eq!(claimed.status, WorkItemStatus::Running);
        let malformed = find_by_id(&pool, "advance-malformed-first")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(malformed.status, WorkItemStatus::Failed);
        assert_eq!(
            malformed.last_error.as_deref(),
            Some("advance_run_payload_missing_target_for_authority")
        );
    }

    #[tokio::test]
    async fn p091_claim_next_quarantines_source_work_item_only_retry_advance() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        // Both items must already be past claim_next's whole-second due cutoff.
        let now = Utc::now() - Duration::seconds(3);
        enqueue(
            &pool,
            &WorkItem {
                id: "advance-source-only-first".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "source_work_item_id": "advance-source-only-first",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();
        enqueue(
            &pool,
            &WorkItem {
                id: "advance-legacy-after-source-only".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: None,
                created_at: now + Duration::milliseconds(1),
                scheduled_at: now + Duration::milliseconds(1),
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();

        let claimed = claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(claimed.id, "advance-legacy-after-source-only");
        let malformed = find_by_id(&pool, "advance-source-only-first")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(malformed.status, WorkItemStatus::Failed);
        assert_eq!(
            malformed.last_error.as_deref(),
            Some("advance_run_payload_target_required")
        );
    }

    #[tokio::test]
    async fn p091_run_scoped_requeue_skips_targeted_and_quarantines_malformed() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let now = Utc::now();
        for item in [
            WorkItem {
                id: "advance-legacy".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: None,
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
            WorkItem {
                id: "advance-targeted".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
            WorkItem {
                id: "advance-malformed".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "retry_authority_id": "auth-target",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        ] {
            enqueue(&pool, &item).await.unwrap();
        }

        let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-test-requeue")
            .await
            .unwrap();
        let requeued = requeue_running_advance_by_run_tx(
            &mut tx,
            run_id,
            now + Duration::seconds(1),
            "startup_repair_abandoned_advance_run",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(requeued, 1);
        assert_eq!(
            find_by_id(&pool, "advance-legacy")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Pending
        );
        assert_eq!(
            find_by_id(&pool, "advance-targeted")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Running
        );
        let malformed = find_by_id(&pool, "advance-malformed")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(malformed.status, WorkItemStatus::Failed);
        assert_eq!(
            malformed.last_error.as_deref(),
            Some("advance_run_payload_missing_target_for_authority")
        );
    }

    #[tokio::test]
    async fn watchdog_requeues_stale_legacy_and_targeted_advance_items() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let stale = Utc::now() - Duration::minutes(10);
        let fresh = Utc::now();
        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-watchdog-advance")
        .bind("Watchdog advance")
        .bind("Watchdog")
        .bind("active")
        .bind(stale.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-watchdog-advance")
        .bind("running")
        .bind("wf-watchdog")
        .bind("Watchdog")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(stale.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(target.to_string())
        .bind(run_id.to_string())
        .bind("implement")
        .bind("Implement")
        .bind("running")
        .bind(0_i64)
        .bind(1_i64)
        .bind(stale.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO retry_stage_execution_authorities
               (id, run_id, stage_id, target_stage_execution_id, entry_kind,
                source_invoke_work_item_id, authority_state, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
        )
        .bind("auth-watchdog-targeted")
        .bind(run_id.to_string())
        .bind("implement")
        .bind(target.to_string())
        .bind("targeted_agent_retry")
        .bind("invoke-watchdog-targeted")
        .bind("active")
        .bind(stale.to_rfc3339())
        .bind(stale.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();

        for item in [
            WorkItem {
                id: "advance-watchdog-legacy".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "startup_catchup",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: None,
                created_at: stale,
                scheduled_at: stale,
                attempt_count: 0,
                last_error: None,
            },
            WorkItem {
                id: "advance-watchdog-targeted".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: stale,
                scheduled_at: stale,
                attempt_count: 2,
                last_error: None,
            },
            WorkItem {
                id: "advance-watchdog-fresh".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "fresh",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: None,
                created_at: fresh,
                scheduled_at: fresh,
                attempt_count: 0,
                last_error: None,
            },
        ] {
            enqueue(&pool, &item).await.unwrap();
            sqlx::query("UPDATE work_items SET started_at = $1 WHERE id = $2")
                .bind(item.scheduled_at.to_rfc3339())
                .bind(&item.id)
                .execute(&pool)
                .await
                .unwrap();
        }

        let requeued = requeue_stale_running_advance_items(
            &pool,
            Utc::now() - Duration::minutes(5),
            Utc::now(),
            "watchdog_stale_advance_run",
        )
        .await
        .unwrap();

        assert_eq!(requeued, 2);
        let legacy = find_by_id(&pool, "advance-watchdog-legacy")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(legacy.status, WorkItemStatus::Pending);
        assert_eq!(legacy.attempt_count, 1);
        assert_eq!(
            legacy.last_error.as_deref(),
            Some("watchdog_stale_advance_run")
        );
        let targeted = find_by_id(&pool, "advance-watchdog-targeted")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(targeted.status, WorkItemStatus::Pending);
        assert_eq!(targeted.attempt_count, 3);
        assert_eq!(
            targeted.last_error.as_deref(),
            Some("watchdog_stale_advance_run")
        );
        assert_eq!(
            find_by_id(&pool, "advance-watchdog-fresh")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Running
        );
    }

    #[tokio::test]
    async fn p091_targeted_advance_with_existing_invoke_completes_instead_of_requeue() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let now = Utc::now();
        seed_watchdog_targeted_retry_run(&pool, run_id, target, now).await;

        enqueue(
            &pool,
            &WorkItem {
                id: "advance-existing-invoke".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now - Duration::minutes(5),
                scheduled_at: now - Duration::minutes(5),
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .unwrap();
        enqueue(
            &pool,
            &WorkItem {
                id: "p058-invoke-existing-target:0".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "stage_execution_id": target.to_string(),
                })
                .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await
        .unwrap();

        let wrong_target = StageExecutionId::new();
        for (id, reason, payload_target, row_run_id) in [
            (
                "post-invoke-completed",
                "post_invoke_completion",
                target,
                Some(run_id),
            ),
            (
                "post-invoke-failed",
                "post_invoke_failure",
                target,
                Some(run_id),
            ),
            (
                "post-invoke-wrong-target",
                "post_invoke_completion",
                wrong_target,
                Some(run_id),
            ),
            (
                "post-invoke-wrong-owner",
                "post_invoke_failure",
                target,
                None,
            ),
        ] {
            enqueue(
                &pool,
                &WorkItem {
                    id: id.into(),
                    kind: WorkItemKind::AdvanceRun,
                    payload_json: serde_json::json!({
                        "schema_version": "advance_run_payload.v1",
                        "run_id": run_id,
                        "stage_id": "implement",
                        "target_stage_execution_id": payload_target,
                        "retry_authority_id": "auth-watchdog-targeted",
                        "enqueue_reason": reason,
                        "source_stage_execution_id": payload_target,
                        "source_invoke_work_item_id": "p058-invoke-existing-target:0",
                    })
                    .to_string(),
                    status: WorkItemStatus::Pending,
                    run_id: row_run_id,
                    stage_id: Some("implement".into()),
                    created_at: now,
                    scheduled_at: now,
                    attempt_count: 0,
                    last_error: None,
                },
            )
            .await
            .unwrap();
        }

        let completed = complete_targeted_advance_runs_with_existing_invokes(
            &pool,
            now,
            "targeted_advance_existing_invoke",
        )
        .await
        .unwrap();

        assert_eq!(completed, 1);
        for id in ["post-invoke-completed", "post-invoke-failed"] {
            let post = find_by_id(&pool, id).await.unwrap().unwrap();
            assert_eq!(post.status, WorkItemStatus::Pending);
            assert!(post.last_error.is_none());
            assert_eq!(post.attempt_count, 0);
        }
        for (id, code) in [
            (
                "post-invoke-wrong-target",
                "advance_run_payload_target_authority_mismatch",
            ),
            (
                "post-invoke-wrong-owner",
                "advance_run_payload_run_id_mismatch",
            ),
        ] {
            let invalid = find_by_id(&pool, id).await.unwrap().unwrap();
            assert_eq!(invalid.status, WorkItemStatus::Failed);
            assert_eq!(invalid.last_error.as_deref(), Some(code));
        }
        let advance = find_by_id(&pool, "advance-existing-invoke")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(advance.status, WorkItemStatus::Completed);
        assert_eq!(
            advance.last_error.as_deref(),
            Some("targeted_advance_existing_invoke")
        );
    }

    #[tokio::test]
    async fn p091_short_watchdog_requeues_only_stale_targeted_advance_items() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let now = Utc::now();
        let stale = now - Duration::seconds(90);
        let fresh = now - Duration::seconds(10);
        seed_watchdog_targeted_retry_run(&pool, run_id, target, now).await;

        for item in [
            WorkItem {
                id: "advance-short-targeted".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: stale,
                scheduled_at: stale,
                attempt_count: 1,
                last_error: None,
            },
            WorkItem {
                id: "advance-short-legacy".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "reason": "legacy",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: None,
                created_at: stale,
                scheduled_at: stale,
                attempt_count: 1,
                last_error: None,
            },
            WorkItem {
                id: "advance-short-fresh-targeted".to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({
                    "schema_version": "advance_run_payload.v1",
                    "run_id": run_id.to_string(),
                    "stage_id": "implement",
                    "target_stage_execution_id": target.to_string(),
                    "retry_authority_id": "auth-watchdog-targeted",
                    "enqueue_reason": "retry_stage",
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implement".to_string()),
                created_at: fresh,
                scheduled_at: fresh,
                attempt_count: 1,
                last_error: None,
            },
        ] {
            enqueue(&pool, &item).await.unwrap();
            sqlx::query("UPDATE work_items SET started_at = $1 WHERE id = $2")
                .bind(item.scheduled_at.to_rfc3339())
                .bind(&item.id)
                .execute(&pool)
                .await
                .unwrap();
        }

        let requeued = requeue_stale_running_targeted_advance_items(
            &pool,
            now - Duration::seconds(60),
            now,
            "watchdog_stale_targeted_advance_run",
        )
        .await
        .unwrap();

        assert_eq!(requeued, 1);
        assert_eq!(
            find_by_id(&pool, "advance-short-targeted")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Pending
        );
        assert_eq!(
            find_by_id(&pool, "advance-short-legacy")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Running
        );
        assert_eq!(
            find_by_id(&pool, "advance-short-fresh-targeted")
                .await
                .unwrap()
                .unwrap()
                .status,
            WorkItemStatus::Running
        );
    }

    async fn seed_watchdog_targeted_retry_run(
        pool: &PgPool,
        run_id: RunId,
        target: StageExecutionId,
        now: DateTime<Utc>,
    ) {
        let idea_id = format!("idea-watchdog-targeted-{run_id}");
        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind(&idea_id)
        .bind("Watchdog targeted")
        .bind("Watchdog")
        .bind("active")
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind(&idea_id)
        .bind("running")
        .bind("wf-watchdog")
        .bind("Watchdog")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(target.to_string())
        .bind(run_id.to_string())
        .bind("implement")
        .bind("Implement")
        .bind("running")
        .bind(0_i64)
        .bind(2_i64)
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO retry_stage_execution_authorities
               (id, run_id, stage_id, target_stage_execution_id, entry_kind,
                source_invoke_work_item_id, authority_state, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
        )
        .bind("auth-watchdog-targeted")
        .bind(run_id.to_string())
        .bind("implement")
        .bind(target.to_string())
        .bind("full_stage_retry")
        .bind("invoke-watchdog-targeted")
        .bind("active")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_p091_post_invoke_rows(
        pool: &PgPool,
        run_id: RunId,
        target: StageExecutionId,
        agent_execution_id: AgentExecutionId,
        source_invoke_work_item_id: &str,
    ) {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-p091-post-invoke")
        .bind("P091 post invoke")
        .bind("P091")
        .bind("active")
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-p091-post-invoke")
        .bind("running")
        .bind("wf-p091")
        .bind("P091")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(target.to_string())
        .bind(run_id.to_string())
        .bind("implement")
        .bind("Implement")
        .bind("running")
        .bind(0_i64)
        .bind(2_i64)
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO retry_stage_execution_authorities
               (id, run_id, stage_id, target_stage_execution_id, entry_kind,
                source_invoke_work_item_id, authority_state, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
        )
        .bind("auth-post-invoke")
        .bind(run_id.to_string())
        .bind("implement")
        .bind(target.to_string())
        .bind("targeted_agent_retry")
        .bind(source_invoke_work_item_id)
        .bind("active")
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(target.to_string())
        .bind("code_writer")
        .bind("junie")
        .bind("completed")
        .bind(&now)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn p091_post_invoke_advance_preserves_target_from_agent_execution_stage() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        seed_p091_post_invoke_rows(
            &pool,
            run_id,
            target,
            agent_execution_id,
            "invoke-post-invoke",
        )
        .await;

        let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke")
            .await
            .unwrap();
        let (payload_json, stage_id) = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_completed",
            "completed_invoke_work_item_id",
            "invoke-post-invoke",
            &serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "targeted_retry": {
                    "retry_authority_id": "auth-post-invoke",
                    "source_agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let payload = AdvanceRunPayloadV1::parse_json(&payload_json).unwrap();
        assert_eq!(stage_id.as_deref(), Some("implement"));
        assert_eq!(
            payload.target_stage_execution_id.map(|id| id.to_string()),
            Some(target.to_string())
        );
        assert_eq!(
            payload.retry_authority_id.as_deref(),
            Some("auth-post-invoke")
        );
        assert_eq!(
            payload.source_work_item_id.as_deref(),
            Some("invoke-post-invoke")
        );
        assert_eq!(
            payload.source_stage_execution_id.map(|id| id.to_string()),
            Some(target.to_string())
        );
    }

    #[tokio::test]
    async fn p091_normal_post_invoke_terminalizes_stale_targeted_authority_from_prior_retry() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        seed_p091_post_invoke_rows(
            &pool,
            run_id,
            target,
            agent_execution_id,
            "auto-contract-output-retry:old-source",
        )
        .await;

        let mut tx = crate::pool::begin_immediate_with_retry(
            &pool,
            "p091-post-invoke-stale-targeted-authority",
        )
        .await
        .unwrap();
        let (payload_json, stage_id) = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_completed",
            "completed_invoke_work_item_id",
            "p058-invoke:normal-fanout",
            &serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "stage_execution_id": target.to_string(),
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(stage_id, None);
        let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(
            payload["completed_invoke_work_item_id"],
            serde_json::json!("p058-invoke:normal-fanout")
        );
        assert!(payload.get("retry_authority_id").is_none());
        assert!(payload.get("target_stage_execution_id").is_none());

        let authority =
            crate::repos::retry_stage_execution_authorities::find_by_id(&pool, "auth-post-invoke")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            authority.authority_state,
            domain::retry_authority::RetryAuthorityState::Terminalized
        );
        assert_eq!(
            authority.terminal_reason.as_deref(),
            Some("stale_targeted_authority_superseded_by_normal_invoke")
        );
    }

    #[tokio::test]
    async fn p091_post_invoke_authority_hint_without_source_stage_fails_closed() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        seed_p091_post_invoke_rows(
            &pool,
            run_id,
            target,
            AgentExecutionId::new(),
            "invoke-post-invoke",
        )
        .await;

        let mut tx =
            crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke-missing-stage")
                .await
                .unwrap();
        let error = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_completed",
            "completed_invoke_work_item_id",
            "invoke-post-invoke",
            &serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "retry_authority_id": "auth-post-invoke"
            })
            .to_string(),
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("advance_run_source_target_mismatch"));
    }

    #[tokio::test]
    async fn p091_post_invoke_authority_target_mismatch_fails_closed() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let wrong_target = StageExecutionId::new();
        seed_p091_post_invoke_rows(
            &pool,
            run_id,
            target,
            AgentExecutionId::new(),
            "invoke-post-invoke",
        )
        .await;

        let mut tx = crate::pool::begin_immediate_with_retry(&pool, "p091-post-invoke-mismatch")
            .await
            .unwrap();
        let error = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_failed",
            "failed_invoke_work_item_id",
            "invoke-post-invoke",
            &serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "target_stage_execution_id": wrong_target.to_string(),
                "retry_authority_id": "auth-post-invoke"
            })
            .to_string(),
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("advance_run_source_target_mismatch"));
    }

    #[tokio::test]
    async fn p058_post_invoke_rejects_spoofed_source_agent_when_claimed_agent_is_durable_truth() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let target = StageExecutionId::new();
        let claimed_agent_execution_id = AgentExecutionId::new();
        seed_p091_post_invoke_rows(
            &pool,
            run_id,
            target,
            claimed_agent_execution_id,
            "invoke-post-invoke",
        )
        .await;

        let mut tx =
            crate::pool::begin_immediate_with_retry(&pool, "p058-post-invoke-spoofed-source-agent")
                .await
                .unwrap();
        let error = build_post_invoke_advance_payload_tx(
            &mut tx,
            &run_id.to_string(),
            "invoke_agent_completed",
            "completed_invoke_work_item_id",
            "invoke-post-invoke",
            &serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implement",
                "target_stage_execution_id": target.to_string(),
                "retry_authority_id": "auth-post-invoke",
                "source_agent_execution_id": AgentExecutionId::new().to_string(),
                "p058_claimed": {
                    "agent_execution_id": claimed_agent_execution_id.to_string()
                }
            })
            .to_string(),
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("advance_run_source_agent_mismatch"));
    }

    #[tokio::test]
    async fn proposal_061_host_interruption_requeue_strips_preclaim_and_reschedules() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let now = Utc::now();
        let retry_at = now + Duration::seconds(17);
        let item = WorkItem {
            id: "invoke-host-retry".to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "code",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": domain::ids::AgentExecutionId::new().to_string()
                }
            })
            .to_string(),
            status: WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("code".to_string()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: Some("stale transport".to_string()),
        };
        enqueue(&pool, &item)
            .await
            .expect("insert running work item");

        let requeued = requeue_running_invoke_agent_by_stage_for_host_interruption(
            &pool,
            run_id,
            "code",
            stage_execution_id,
            retry_at,
        )
        .await
        .expect("requeue host interruption work");

        assert_eq!(requeued, vec!["invoke-host-retry".to_string()]);
        let items = list_by_run(&pool, run_id).await.expect("list by run");
        let requeued_item = items
            .iter()
            .find(|item| item.id == "invoke-host-retry")
            .expect("requeued item");
        assert_eq!(requeued_item.status, WorkItemStatus::Pending);
        assert_eq!(requeued_item.scheduled_at, retry_at);
        assert_eq!(requeued_item.last_error, None);
        let payload: serde_json::Value =
            serde_json::from_str(&requeued_item.payload_json).expect("payload json");
        assert!(payload.get("p058_claimed").is_none());
        assert_eq!(
            payload
                .pointer("/host_interruption_retry/stage_execution_id")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            Some(stage_execution_id.to_string())
        );
    }

    #[tokio::test]
    async fn attempt_finalizers_preserve_replaced_invoke_owner() {
        let pool = test_pool().await;
        let writer = std::sync::Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer.clone())
            .await
            .unwrap();
        let capacity = InvokeAgentCapacityConfig::default();
        let old_execution = AgentExecutionId::new();
        let replacement = AgentExecutionId::new();
        for status in [
            WorkItemStatus::Pending,
            WorkItemStatus::Running,
            WorkItemStatus::Completed,
        ] {
            let item = WorkItem {
                id: format!("replaced-attempt-{status}"),
                kind: WorkItemKind::InvokeAgent,
                payload_json:
                    serde_json::json!({ "p058_claimed": { "agent_execution_id": replacement } })
                        .to_string(),
                status: status.clone(),
                run_id: None,
                stage_id: None,
                created_at: Utc::now(),
                scheduled_at: Utc::now(),
                attempt_count: 2,
                last_error: None,
            };
            enqueue(&pool, &item).await.unwrap();
            fail_attempt_with_capacity(
                &pool,
                &item.id,
                "stale close",
                Some(old_execution),
                &capacity,
            )
            .await
            .unwrap();
            assert_eq!(
                writer.heartbeat.snapshot().total_queued,
                0,
                "fail no-op must explicitly finish its writer transaction"
            );
            complete_attempt_with_capacity(&pool, &item.id, Some(old_execution), &capacity)
                .await
                .unwrap();
            assert_eq!(
                writer.heartbeat.snapshot().total_queued,
                0,
                "complete no-op must explicitly finish its writer transaction"
            );
            assert!(!requeue_attempt_after_transient_persistence_contention(
                &pool,
                &item.id,
                Utc::now(),
                "database is locked",
                Some(old_execution)
            )
            .await
            .unwrap());
            assert_eq!(
                writer.heartbeat.snapshot().total_queued,
                0,
                "requeue no-op must explicitly finish its writer transaction"
            );
            let after = find_by_id(&pool, &item.id).await.unwrap().unwrap();
            assert_eq!(after.status, status);
            assert_eq!(after.payload_json, item.payload_json);
            assert_eq!(after.scheduled_at, item.scheduled_at);
            assert_eq!(after.attempt_count, 2);
            assert!(after.last_error.is_none());
            if status == WorkItemStatus::Running {
                fail_attempt_with_capacity(
                    &pool,
                    &item.id,
                    "current failure",
                    Some(replacement),
                    &capacity,
                )
                .await
                .unwrap();
                assert_eq!(
                    find_by_id(&pool, &item.id).await.unwrap().unwrap().status,
                    WorkItemStatus::Failed
                );
            } else if status == WorkItemStatus::Pending {
                // General pending failure remains an intentional, separate API.
                fail_with_capacity(&pool, &item.id, "operator failure", &capacity)
                    .await
                    .unwrap();
                assert_eq!(
                    find_by_id(&pool, &item.id).await.unwrap().unwrap().status,
                    WorkItemStatus::Failed
                );
            }
        }
    }

    #[tokio::test]
    async fn startup_requeue_strips_preclaim_so_retry_gets_new_execution() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let now = Utc::now();
        let item = WorkItem {
            id: "invoke-startup-retry".to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": stage_execution_id.to_string(),
                "p058_claimed": {
                    "agent_execution_id": domain::ids::AgentExecutionId::new().to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string()
                }
            })
            .to_string(),
            status: WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("review".to_string()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: Some("old runtime vanished".to_string()),
        };
        enqueue(&pool, &item)
            .await
            .expect("insert running work item");

        let requeued = {
            let mut tx = crate::pool::begin_immediate_with_retry(
                &pool,
                "test.startup_requeue_strips_preclaim",
            )
            .await
            .unwrap();
            let count = requeue_running_invoke_agent_on_startup_tx(
                &mut tx,
                now + Duration::seconds(5),
                "startup_repair_abandoned_invoke_agent",
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            count
        };

        assert_eq!(requeued, 1);
        let items = list_by_run(&pool, run_id).await.expect("list by run");
        let requeued_item = items
            .iter()
            .find(|item| item.id == "invoke-startup-retry")
            .expect("requeued item");
        assert_eq!(requeued_item.status, WorkItemStatus::Pending);
        assert_eq!(
            requeued_item.last_error.as_deref(),
            Some("startup_repair_abandoned_invoke_agent")
        );
        let payload: serde_json::Value =
            serde_json::from_str(&requeued_item.payload_json).expect("payload json");
        assert!(payload.get("p058_claimed").is_none());
        assert_eq!(
            payload
                .pointer("/p061_startup_recovery/reason")
                .and_then(|value| value.as_str()),
            Some("startup_repair_abandoned_invoke_agent")
        );
    }

    #[tokio::test]
    async fn startup_recovery_completes_running_invoke_when_agent_already_has_valid_outputs() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let artifact_id = domain::ids::ArtifactId::new();
        let now = Utc::now();

        let idea_id = domain::ids::IdeaId::new();
        crate::repos::ideas::insert(
            &pool,
            &domain::idea::Idea {
                id: idea_id,
                title: "stale close recovery".to_string(),
                body: "agent output already settled".to_string(),
                workspace_root_path: Some("/tmp/chainworks-test".to_string()),
                project_key: None,
                status: domain::idea::IdeaStatus::Active,
                created_at: now,
                archived_at: None,
            },
        )
        .await
        .expect("insert idea");
        crate::repos::runs::insert(
            &pool,
            &domain::run::Run {
                id: run_id,
                idea_id,
                status: domain::run::RunStatus::Running,
                workflow_id: "test-workflow".to_string(),
                workflow_title: "Test Workflow".to_string(),
                workspace_root: "/tmp/chainworks-test".to_string(),
                artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
                started_at: now,
                completed_at: None,
                cancellation_requested_at: None,
                cancellation_settled_at: None,
                cancellation_settlement_log: None,
                current_state: Some("implementation_review".to_string()),
                workflow_yaml_path: None,
                agent_catalog_yaml_path: None,
                worktree_root: None,
                base_branch: None,
                base_revision: None,
                target_branch: None,
                delivery_configuration_json: None,
                delivery_preflight_json: None,
                workflow_family: None,
                project_key: None,
                risk_class: None,
                stack: None,
                workflow_snapshot_hash: None,
                catalog_snapshot_hash: None,
                workflow_snapshot_json: None,
                catalog_snapshot_json: None,
                drift_detected_at: None,
                drift_details_json: None,
                chainworks_meta_root: None,
                review_routing_json: None,
                closeout_readiness_mode: None,
            },
        )
        .await
        .expect("insert run");
        crate::repos::stages::insert(
            &pool,
            &domain::stage::StageExecution {
                id: stage_execution_id,
                run_id,
                stage_id: "implementation_review".to_string(),
                label: "Implementation Review".to_string(),
                status: domain::stage::StageStatus::Running,
                iteration: 1,
                attempt_number: 1,
                settlement_kind: None,
                started_at: now,
                completed_at: None,
                owner_agent: Some("proposal_implementation_auditor".to_string()),
                provider: Some("codex".to_string()),
                model: Some("gpt-5.6".to_string()),
                stage_type: None,
                validation_failure_json: None,
                evidence_packet_json: None,
                recovery_snapshot_json: None,
                retry_reason: None,
            },
        )
        .await
        .expect("insert stage execution");
        crate::repos::agent_executions::insert(
            &pool,
            &domain::agent::AgentExecution {
                id: agent_execution_id,
                stage_execution_id: Some(stage_execution_id),
                agent_id: "proposal_implementation_auditor".to_string(),
                provider: "codex".to_string(),
                model: Some("gpt-5.6".to_string()),
                started_at: now - Duration::minutes(30),
                completed_at: Some(now - Duration::minutes(1)),
                status: AgentStatus::Completed,
                owner_execution_lineage_id: None,
                session_lineage_id: None,
                session_generation_id: None,
                rehydrated_from_checkpoint_artifact_id: None,
                invocation_owner_key: None,
                session_reuse_scope: Some("none".to_string()),
                session_family_id: None,
                session_reuse_disposition: None,
                session_reset_reason: None,
                backend_profile_id: None,
                requested_mcp_extensions_json: None,
                predicted_mcp_extensions_json: None,
                predicted_mcp_runtime_ids_json: None,
                actual_mcp_extensions_json: None,
                actual_mcp_runtime_ids_json: None,
                denied_mcp_extensions_json: None,
                mcp_blocking_issues_json: None,
                actual_mcp_observation_json: None,
                actual_xcode_runtime_observation_json: None,
                mcp_session_startup_latency_ms: None,
                owner_kind: None,
                owner_id: None,
                lead_mediation_record_id: None,
                origin_stage_execution_id: None,
                total_cost_cents: None,
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                transcript_artifact_id: None,
                actual_toolchain_mapping_diagnostics_json: None,
                escalation_policy_id: None,
                escalation_policy_hash: None,
                escalation_tier_id: None,
                escalation_tier_kind_raw: None,
                escalation_trigger_raw: None,
                escalation_digest_version: None,
                escalation_ledger_id: None,
            },
        )
        .await
        .expect("insert completed agent execution");
        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert runtime facts");
        sqlx::query(
            r#"INSERT INTO artifact_contract_generations
               (generation_id, run_id, artifact_id, contract_id, canonical_path, raw_path,
                raw_status, canonical_status, source_agent_execution_id, source_stage_execution_id,
                source_session_generation_id, source_work_item_id, output_settlement,
                source_generation_verified, valid, partial, warnings_json,
                validation_errors_json, canonical_dimensions_json, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)"#,
        )
        .bind(format!("{agent_execution_id}:{artifact_id}"))
        .bind(run_id.to_string())
        .bind(artifact_id.to_string())
        .bind("audit_report_v1")
        .bind("audit_report")
        .bind("/tmp/artifacts/audit/proposal-vs-implementation.json")
        .bind("implemented")
        .bind("implemented")
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("session-generation")
        .bind("invoke-close-hung-after-output")
        .bind(domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution.to_string())
        .bind(1_i64)
        .bind(1_i64)
        .bind(0_i64)
        .bind("[]")
        .bind("[]")
        .bind("{}")
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert verified contract generation");
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-close-hung-after-output".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": uuid::Uuid::new_v4().to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert targeted running work item");
        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: "invoke-close-hung-after-output".to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key,
                current_session_generation_id: Some("session-generation".to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim");

        let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
            &pool,
            "startup_repair_completed_agent_valid_outputs",
        )
        .await
        .expect("complete stale running invoke");

        assert_eq!(completed, 1);
        let item = find_by_id(&pool, "invoke-close-hung-after-output")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        let advance = find_by_id(&pool, "advance-after-invoke:invoke-close-hung-after-output")
            .await
            .unwrap()
            .expect("post-invoke advance");
        assert_eq!(advance.status, WorkItemStatus::Pending);
    }

    #[tokio::test]
    async fn startup_recovery_completes_failed_invoke_when_failed_execution_has_valid_outputs() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let work_item_id = "invoke-failed-with-valid-outputs";

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-failed-valid-output")
        .bind("failed valid output recovery")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-failed-valid-output")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("implementation_review")
        .bind("Implementation Review")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("prepush_code_reviewer")
        .bind("codex")
        .bind(AgentStatus::Failed.to_string())
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert failed agent execution");

        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromFailedExecution;
        facts.valid_required_outputs = true;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert valid failed-output facts");

        enqueue(
            &pool,
            &WorkItem {
                id: work_item_id.to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": "generation-failed-valid-output"
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running failed-valid InvokeAgent work item");

        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: work_item_id.to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key,
                current_session_generation_id: Some("generation-failed-valid-output".to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim for failed-valid execution");

        let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
            &pool,
            "startup_repair_failed_agent_valid_outputs",
        )
        .await
        .expect("complete failed execution with valid outputs");
        assert_eq!(
            completed, 1,
            "P082: failed terminal execution with valid outputs must complete its source work item"
        );

        let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
            &pool,
            "startup_repair_terminal_agent_missing_outputs",
        )
        .await
        .expect("failed-output recovery should have nothing left to fail");
        assert_eq!(failed, 0);
        let requeued = requeue_running_invoke_agent_on_startup(
            &pool,
            now,
            "startup_repair_abandoned_invoke_agent",
        )
        .await
        .expect("abandoned recovery should not duplicate valid failed output work");
        assert_eq!(requeued, 0);

        let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        assert!(
            find_by_id(
                &pool,
                "advance-after-invoke:invoke-failed-with-valid-outputs"
            )
            .await
            .unwrap()
            .is_some(),
            "P082: completion recovery must enqueue exactly the normal post-invoke AdvanceRun"
        );
    }

    #[tokio::test]
    async fn startup_recovery_completes_failed_invoke_when_discovery_accepted_outputs() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let work_item_id = "invoke-failed-with-accepted-discovery";

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-failed-accepted-discovery")
        .bind("failed accepted discovery recovery")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-failed-accepted-discovery")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("proposal_refinement")
        .bind("Proposal Refinement")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("proposal_writer")
        .bind("codex")
        .bind(AgentStatus::Failed.to_string())
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert failed agent execution");

        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement = domain::agent::AgentOutputSettlement::InvalidRequiredOutputs;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert invalid-output runtime facts");
        sqlx::query(
            r#"INSERT INTO agent_execution_discovery_diagnostics
               (agent_execution_id, discovery_diagnostics_json, discovery_schema_version,
                legacy_broad_discovery_used, missing_required_output_count, rejected_output_count,
                stale_output_count, meta_discovery_truncated, git_manifest_status,
                resume_warning_count, created_at, updated_at)
               VALUES ($1, $2, $3, 0, 0, 0, 0, 0, $4, 0, $5, $5)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(
            serde_json::json!({
                "schema_version": "discovery_diagnostics_v1",
                "agent_execution_id": agent_execution_id.to_string(),
                "decisions": [],
                "legacy_broad_discovery_used": false,
                "generated_at": now,
            })
            .to_string(),
        )
        .bind("discovery_diagnostics_v1")
        .bind("clean")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert accepted discovery diagnostics");

        enqueue(
            &pool,
            &WorkItem {
                id: work_item_id.to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "proposal_refinement",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": "generation-accepted-discovery"
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("proposal_refinement".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running accepted-discovery InvokeAgent work item");

        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: work_item_id.to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key,
                current_session_generation_id: Some("generation-accepted-discovery".to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim for accepted discovery execution");

        let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
            &pool,
            "startup_repair_failed_agent_accepted_discovery",
        )
        .await
        .expect("complete failed execution with accepted discovery outputs");
        assert_eq!(
            completed, 1,
            "accepted discovery diagnostics should recover the stale source work item"
        );
        let failed = fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
            &pool,
            "startup_repair_terminal_agent_missing_outputs",
        )
        .await
        .expect("failed-output recovery should ignore accepted-discovery execution");
        assert_eq!(failed, 0);
        assert!(
            !running_invoke_agent_has_terminal_failed_outputs(&pool, work_item_id)
                .await
                .expect("accepted discovery should not look like terminal failed outputs")
        );

        let item = find_by_id(&pool, work_item_id).await.unwrap().unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        assert!(
            find_by_id(
                &pool,
                "advance-after-invoke:invoke-failed-with-accepted-discovery"
            )
            .await
            .unwrap()
            .is_some(),
            "accepted-discovery recovery must enqueue normal post-invoke AdvanceRun"
        );
    }

    #[tokio::test]
    async fn complete_running_invoke_rejects_missing_output_execution_without_mutation() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();

        let idea_id = domain::ids::IdeaId::new();
        crate::repos::ideas::insert(
            &pool,
            &domain::idea::Idea {
                id: idea_id,
                title: "missing output completion backstop".to_string(),
                body: "work item complete must not publish incomplete execution".to_string(),
                workspace_root_path: Some("/tmp/chainworks-test".to_string()),
                project_key: None,
                status: domain::idea::IdeaStatus::Active,
                created_at: now,
                archived_at: None,
            },
        )
        .await
        .expect("insert idea");
        crate::repos::runs::insert(
            &pool,
            &domain::run::Run {
                id: run_id,
                idea_id,
                status: domain::run::RunStatus::Running,
                workflow_id: "test-workflow".to_string(),
                workflow_title: "Test Workflow".to_string(),
                workspace_root: "/tmp/chainworks-test".to_string(),
                artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
                started_at: now,
                completed_at: None,
                cancellation_requested_at: None,
                cancellation_settled_at: None,
                cancellation_settlement_log: None,
                current_state: Some("implementation_review".to_string()),
                workflow_yaml_path: None,
                agent_catalog_yaml_path: None,
                worktree_root: None,
                base_branch: None,
                base_revision: None,
                target_branch: None,
                delivery_configuration_json: None,
                delivery_preflight_json: None,
                workflow_family: None,
                project_key: None,
                risk_class: None,
                stack: None,
                workflow_snapshot_hash: None,
                catalog_snapshot_hash: None,
                workflow_snapshot_json: None,
                catalog_snapshot_json: None,
                drift_detected_at: None,
                drift_details_json: None,
                chainworks_meta_root: None,
                review_routing_json: None,
                closeout_readiness_mode: None,
            },
        )
        .await
        .expect("insert run");
        crate::repos::stages::insert(
            &pool,
            &domain::stage::StageExecution {
                id: stage_execution_id,
                run_id,
                stage_id: "implementation_review".to_string(),
                label: "Implementation Review".to_string(),
                status: domain::stage::StageStatus::Running,
                iteration: 1,
                attempt_number: 1,
                settlement_kind: None,
                started_at: now,
                completed_at: None,
                owner_agent: Some("code_writer".to_string()),
                provider: Some("claude".to_string()),
                model: Some("sonnet".to_string()),
                stage_type: None,
                validation_failure_json: None,
                evidence_packet_json: None,
                recovery_snapshot_json: None,
                retry_reason: None,
            },
        )
        .await
        .expect("insert stage execution");
        crate::repos::agent_executions::insert(
            &pool,
            &domain::agent::AgentExecution {
                id: agent_execution_id,
                stage_execution_id: Some(stage_execution_id),
                agent_id: "code_writer".to_string(),
                provider: "claude".to_string(),
                model: Some("sonnet".to_string()),
                started_at: now - Duration::minutes(30),
                completed_at: None,
                status: AgentStatus::Running,
                owner_execution_lineage_id: None,
                session_lineage_id: None,
                session_generation_id: Some("generation-missing-output".to_string()),
                rehydrated_from_checkpoint_artifact_id: None,
                invocation_owner_key: None,
                session_reuse_scope: Some("same_agent_family_within_run".to_string()),
                session_family_id: None,
                session_reuse_disposition: Some("reused".to_string()),
                session_reset_reason: None,
                backend_profile_id: None,
                requested_mcp_extensions_json: None,
                predicted_mcp_extensions_json: None,
                predicted_mcp_runtime_ids_json: None,
                actual_mcp_extensions_json: None,
                actual_mcp_runtime_ids_json: None,
                denied_mcp_extensions_json: None,
                mcp_blocking_issues_json: None,
                actual_mcp_observation_json: None,
                actual_xcode_runtime_observation_json: None,
                mcp_session_startup_latency_ms: None,
                owner_kind: None,
                owner_id: None,
                lead_mediation_record_id: None,
                origin_stage_execution_id: None,
                total_cost_cents: None,
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                transcript_artifact_id: None,
                actual_toolchain_mapping_diagnostics_json: None,
                escalation_policy_id: None,
                escalation_policy_hash: None,
                escalation_tier_id: None,
                escalation_tier_kind_raw: None,
                escalation_trigger_raw: None,
                escalation_digest_version: None,
                escalation_ledger_id: None,
            },
        )
        .await
        .expect("insert running agent execution");
        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert runtime facts");
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-missing-output".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": "generation-missing-output"
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running work item");

        let error = complete(&pool, "invoke-missing-output")
            .await
            .expect_err("missing output facts must not complete work item");
        assert!(
            error
                .to_string()
                .contains("do not prove the same run owner with valid required outputs"),
            "completion guard must reject missing outputs before mutation; got: {error}"
        );

        let item = find_by_id(&pool, "invoke-missing-output")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Running);

        let execution = crate::repos::agent_executions::find_by_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(execution.status, AgentStatus::Running);
    }

    #[tokio::test]
    async fn terminal_failed_invoke_without_valid_outputs_can_fail_settle_work_item() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        sqlx::query(
            r#"INSERT INTO ideas (id, title, body, status, created_at)
               VALUES ($1, $2, $3, $4, $5)"#,
        )
        .bind("idea-terminal-failed-invoke")
        .bind("terminal failed invoke")
        .bind("body")
        .bind("active")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert idea");
        sqlx::query(
            r#"INSERT INTO runs
               (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(run_id.to_string())
        .bind("idea-terminal-failed-invoke")
        .bind("running")
        .bind("wf")
        .bind("Workflow")
        .bind("/tmp/ws")
        .bind("/tmp/artifacts")
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert run");
        sqlx::query(
            r#"INSERT INTO stage_executions
               (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
        )
        .bind(stage_execution_id.to_string())
        .bind(run_id.to_string())
        .bind("implementation_review")
        .bind("Implementation Review")
        .bind("running")
        .bind(1_i64)
        .bind(1_i64)
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert stage execution");
        sqlx::query(
            r#"INSERT INTO agent_executions
               (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
               VALUES ($1, $2, $3, $4, $5, $6, $6)"#,
        )
        .bind(agent_execution_id.to_string())
        .bind(stage_execution_id.to_string())
        .bind("prepush_code_reviewer")
        .bind("codex")
        .bind(AgentStatus::Failed.to_string())
        .bind(&now_str)
        .execute(&pool)
        .await
        .expect("insert failed agent execution");

        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement = domain::agent::AgentOutputSettlement::MissingRequiredOutputs;
        facts.valid_required_outputs = false;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert runtime facts");
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-terminal-failed-no-outputs".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": "generation-terminal-failed"
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running work item");

        assert!(running_invoke_agent_has_terminal_failed_outputs(
            &pool,
            "invoke-terminal-failed-no-outputs"
        )
        .await
        .expect("detect terminal failed invoke"));
        fail(
            &pool,
            "invoke-terminal-failed-no-outputs",
            "terminal_failed_without_valid_outputs",
        )
        .await
        .expect("fail terminal failed invoke work item");

        let item = find_by_id(&pool, "invoke-terminal-failed-no-outputs")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Failed);
        assert_eq!(
            item.last_error.as_deref(),
            Some("terminal_failed_without_valid_outputs")
        );
        let advance = find_by_id(
            &pool,
            "advance-after-invoke:invoke-terminal-failed-no-outputs",
        )
        .await
        .unwrap()
        .expect("post-failure advance");
        assert_eq!(advance.kind, WorkItemKind::AdvanceRun);
        assert_eq!(advance.status, WorkItemStatus::Pending);
    }

    #[tokio::test]
    async fn startup_recovery_completes_targeted_retry_invoke_when_identity_matches_and_outputs_valid(
    ) {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let agent_execution_id = AgentExecutionId::new();
        let retry_authority_id = format!("p091-retry-authority:{stage_execution_id}");
        let now = Utc::now();

        let idea_id = domain::ids::IdeaId::new();
        crate::repos::ideas::insert(
            &pool,
            &domain::idea::Idea {
                id: idea_id,
                title: "targeted stale close recovery".to_string(),
                body: "targeted retry output already settled".to_string(),
                workspace_root_path: Some("/tmp/chainworks-test".to_string()),
                project_key: None,
                status: domain::idea::IdeaStatus::Active,
                created_at: now,
                archived_at: None,
            },
        )
        .await
        .expect("insert idea");
        crate::repos::runs::insert(
            &pool,
            &domain::run::Run {
                id: run_id,
                idea_id,
                status: domain::run::RunStatus::Running,
                workflow_id: "test-workflow".to_string(),
                workflow_title: "Test Workflow".to_string(),
                workspace_root: "/tmp/chainworks-test".to_string(),
                artifact_root: "/tmp/chainworks-test/.chainworks".to_string(),
                started_at: now,
                completed_at: None,
                cancellation_requested_at: None,
                cancellation_settled_at: None,
                cancellation_settlement_log: None,
                current_state: Some("implementation_review".to_string()),
                workflow_yaml_path: None,
                agent_catalog_yaml_path: None,
                worktree_root: None,
                base_branch: None,
                base_revision: None,
                target_branch: None,
                delivery_configuration_json: None,
                delivery_preflight_json: None,
                workflow_family: None,
                project_key: None,
                risk_class: None,
                stack: None,
                workflow_snapshot_hash: None,
                catalog_snapshot_hash: None,
                workflow_snapshot_json: None,
                catalog_snapshot_json: None,
                drift_detected_at: None,
                drift_details_json: None,
                chainworks_meta_root: None,
                review_routing_json: None,
                closeout_readiness_mode: None,
            },
        )
        .await
        .expect("insert run");
        crate::repos::stages::insert(
            &pool,
            &domain::stage::StageExecution {
                id: stage_execution_id,
                run_id,
                stage_id: "implementation_review".to_string(),
                label: "Implementation Review".to_string(),
                status: domain::stage::StageStatus::Running,
                iteration: 1,
                attempt_number: 2,
                settlement_kind: None,
                started_at: now,
                completed_at: None,
                owner_agent: Some("prepush_code_reviewer".to_string()),
                provider: Some("codex".to_string()),
                model: Some("gpt-5.6".to_string()),
                stage_type: None,
                validation_failure_json: None,
                evidence_packet_json: None,
                recovery_snapshot_json: None,
                retry_reason: Some("operator_targeted_retry:prepush_code_reviewer".to_string()),
            },
        )
        .await
        .expect("insert stage execution");
        crate::repos::agent_executions::insert(
            &pool,
            &domain::agent::AgentExecution {
                id: agent_execution_id,
                stage_execution_id: Some(stage_execution_id),
                agent_id: "prepush_code_reviewer".to_string(),
                provider: "codex".to_string(),
                model: Some("gpt-5.6".to_string()),
                started_at: now - Duration::minutes(30),
                completed_at: Some(now - Duration::minutes(1)),
                status: AgentStatus::Completed,
                owner_execution_lineage_id: None,
                session_lineage_id: None,
                session_generation_id: None,
                rehydrated_from_checkpoint_artifact_id: None,
                invocation_owner_key: None,
                session_reuse_scope: Some("none".to_string()),
                session_family_id: None,
                session_reuse_disposition: None,
                session_reset_reason: None,
                backend_profile_id: None,
                requested_mcp_extensions_json: None,
                predicted_mcp_extensions_json: None,
                predicted_mcp_runtime_ids_json: None,
                actual_mcp_extensions_json: None,
                actual_mcp_runtime_ids_json: None,
                denied_mcp_extensions_json: None,
                mcp_blocking_issues_json: None,
                actual_mcp_observation_json: None,
                actual_xcode_runtime_observation_json: None,
                mcp_session_startup_latency_ms: None,
                owner_kind: None,
                owner_id: None,
                lead_mediation_record_id: None,
                origin_stage_execution_id: None,
                total_cost_cents: None,
                input_tokens: None,
                output_tokens: None,
                cached_input_tokens: None,
                transcript_artifact_id: None,
                actual_toolchain_mapping_diagnostics_json: None,
                escalation_policy_id: None,
                escalation_policy_hash: None,
                escalation_tier_id: None,
                escalation_tier_kind_raw: None,
                escalation_trigger_raw: None,
                escalation_digest_version: None,
                escalation_ledger_id: None,
            },
        )
        .await
        .expect("insert completed agent execution");
        let mut facts =
            domain::agent::AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
        facts.output_settlement =
            domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution;
        facts.valid_required_outputs = true;
        crate::repos::agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .expect("insert runtime facts");
        sqlx::query(
            r#"INSERT INTO retry_stage_execution_authorities
               (id, run_id, stage_id, target_stage_execution_id, entry_kind,
                source_invoke_work_item_id, source_agent_execution_id, authority_state, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"#,
        )
        .bind(&retry_authority_id)
        .bind(run_id.to_string())
        .bind("implementation_review")
        .bind(stage_execution_id.to_string())
        .bind("targeted_agent_retry")
        .bind("p058-targeted-retry:source-invoke")
        .bind(agent_execution_id.to_string())
        .bind("active")
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .expect("insert active retry authority");
        enqueue(
            &pool,
            &WorkItem {
                id: "targeted-invoke-close-hung-after-output".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": "implementation_review",
                    "stage_execution_id": stage_execution_id.to_string(),
                    "target_stage_execution_id": stage_execution_id.to_string(),
                    "retry_authority_id": retry_authority_id,
                    "targeted_retry": {
                        "retry_authority_id": retry_authority_id,
                        "target_stage_execution_id": stage_execution_id.to_string(),
                        "reason": "operator_targeted_retry",
                        "source_stage_execution_id": StageExecutionId::new().to_string(),
                        "source_agent_execution_id": AgentExecutionId::new().to_string(),
                        "source_work_item_id": "p060-dynamic:source-stage:plan:4",
                        "provider_fallback": {
                            "from_backend_profile_id": "claude_design_medium",
                            "from_provider": "claude_acp",
                            "reason": "current_catalog_binding_changed",
                            "to_backend_profile_id": "gemini_review_pro",
                            "to_provider": "gemini_acp"
                        }
                    },
                    "p058_claimed": {
                        "agent_execution_id": agent_execution_id.to_string(),
                        "session_generation_id": uuid::Uuid::new_v4().to_string(),
                        "artifact_claim_key": {
                            "agent_execution_id": agent_execution_id.to_string(),
                            "owner_id": stage_execution_id.to_string(),
                            "owner_kind": "stage_execution",
                            "run_id": run_id.to_string(),
                            "source_work_item_id": "targeted-invoke-close-hung-after-output",
                            "stage_execution_id": stage_execution_id.to_string()
                        }
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("implementation_review".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert running targeted work item");
        let claim_key = domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
            run_id,
            owner_kind: domain::mediation::OwnerKind::StageExecution,
            owner_id: stage_execution_id.to_string(),
            stage_execution_id: Some(stage_execution_id),
            agent_execution_id,
            source_work_item_id: "targeted-invoke-close-hung-after-output".to_string(),
        };
        crate::repos::artifact_contracts::insert_source_generation_claim(
            &pool,
            domain::artifact_contracts::ArtifactSourceGenerationClaim {
                key: claim_key,
                current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
                claim_state: ArtifactSourceClaimState::Closed,
                superseding_work_item_id: None,
                superseded_by_agent_execution_id: None,
                supersession_journal_id: None,
                superseded_at: None,
                closed_at: Some(now),
                created_at: now,
                updated_at: now,
            },
        )
        .await
        .expect("insert closed source claim");

        let completed = complete_running_invoke_agents_with_terminal_valid_outputs_on_startup(
            &pool,
            "startup_repair_completed_agent_valid_outputs",
        )
        .await
        .expect("complete stale running targeted invoke");

        assert_eq!(completed, 1);
        let item = find_by_id(&pool, "targeted-invoke-close-hung-after-output")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, WorkItemStatus::Completed);
        let advance = find_by_id(
            &pool,
            "advance-after-invoke:targeted-invoke-close-hung-after-output",
        )
        .await
        .unwrap()
        .expect("post-invoke advance");
        assert_eq!(advance.status, WorkItemStatus::Pending);
    }

    #[tokio::test]
    async fn proposal_061_host_interruption_requeue_ignores_other_stage_attempts() {
        let pool = test_pool().await;
        let run_id = RunId::new();
        let stage_execution_id = StageExecutionId::new();
        let other_stage_execution_id = StageExecutionId::new();
        let now = Utc::now();
        enqueue(
            &pool,
            &WorkItem {
                id: "invoke-other-attempt".to_string(),
                kind: WorkItemKind::InvokeAgent,
                payload_json: serde_json::json!({
                    "stage_id": "code",
                    "stage_execution_id": other_stage_execution_id.to_string(),
                    "p058_claimed": {
                        "agent_execution_id": domain::ids::AgentExecutionId::new().to_string()
                    }
                })
                .to_string(),
                status: WorkItemStatus::Running,
                run_id: Some(run_id),
                stage_id: Some("code".to_string()),
                created_at: now,
                scheduled_at: now,
                attempt_count: 1,
                last_error: None,
            },
        )
        .await
        .expect("insert other attempt");

        let requeued = requeue_running_invoke_agent_by_stage_for_host_interruption(
            &pool,
            run_id,
            "code",
            stage_execution_id,
            now + Duration::seconds(5),
        )
        .await
        .expect("requeue host interruption work");

        assert!(requeued.is_empty());
        let items = list_by_run(&pool, run_id).await.expect("list by run");
        assert_eq!(items[0].status, WorkItemStatus::Running);
    }
}

async fn advance_mutation_allowed_tx(tx: &mut Transaction<'_,Postgres>, id:&str)->Result<bool> {
    let attempt:Option<i64>=sqlx::query_scalar("SELECT attempt_count FROM work_items WHERE id=$1")
        .bind(id).fetch_optional(&mut **tx).await?;
    let store=crate::writer::owner::connection_store(&mut **tx).await?;
    Ok(attempt.is_none_or(|attempt|crate::writer::owner::may_mutate(store.as_deref(),id,attempt)))
}

pub enum AdvanceAttemptFinish {
    Completed,
    Failed(String),
    Retry(String),
    DeferFileExport,
}

impl AdvanceAttemptFinish {
    pub(crate) fn fields(self, attempt: i64) -> (&'static str, &'static str, Option<String>, Option<String>) {
        match self {
            AdvanceAttemptFinish::Completed => ("work_items.complete", "completed", None, None),
            AdvanceAttemptFinish::Failed(error) => ("work_items.fail", "failed", Some(error), None),
            AdvanceAttemptFinish::Retry(error) => {
                let delay = (1_i64 << attempt.clamp(0, 6)).min(60);
                (
                    "work_items.requeue_transient_persistence_contention",
                    "pending",
                    Some(error),
                    Some((Utc::now() + chrono::Duration::seconds(delay)).to_rfc3339()),
                )
            }
            AdvanceAttemptFinish::DeferFileExport => (
                "p114.file_export_defer",
                "pending",
                Some("p114_file_export_pending".to_owned()),
                Some((Utc::now() + chrono::Duration::seconds(1)).to_rfc3339()),
            ),
        }
    }
}

/// Only this exact claimed attempt may settle native coordination bookkeeping.
pub async fn finish_advance_attempt(
    pool: &PgPool,
    id: &str,
    attempt: i64,
    finish: AdvanceAttemptFinish,
) -> Result<bool> {
    let (operation, status, error, scheduled) = finish.fields(attempt);
    if let Some(changed) = advance_lifecycle::finish(
        pool,
        id,
        attempt,
        status,
        error.as_deref(),
        scheduled.as_deref(),
    )
    .await?
    {
        return Ok(changed);
    }
    let mut tx=begin_registered_immediate_transaction(pool,crate::writer::class_a_operation(operation,crate::write_class::WriteLane::CriticalBarrier,format!("{id}:{attempt}")),operation).await?;
    if !advance_mutation_allowed_tx(&mut tx,id).await? {tx.commit().await?;return Ok(false);}
    let now=Utc::now().to_rfc3339();
    let changed=sqlx::query("UPDATE work_items SET status=$1,last_error=$2,scheduled_at=COALESCE($3,scheduled_at),completed_at=CASE WHEN $1='completed' THEN $4 ELSE completed_at END,failed_at=CASE WHEN $1='failed' THEN $4 ELSE failed_at END,started_at=CASE WHEN $1='pending' THEN NULL ELSE started_at END WHERE id=$5 AND kind='advance_run' AND status='running' AND attempt_count=$6")
        .bind(status).bind(error).bind(scheduled).bind(now).bind(id).bind(attempt).execute(&mut **tx).await?.rows_affected();
    tx.commit().await?;
    if status == "completed" && changed == 1 {
        crate::session_store::flush_completions(pool).await?;
    }
    Ok(changed==1)
}

#[cfg(test)]
pub(crate) mod advance_prefix_tests;
