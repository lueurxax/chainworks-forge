//! AdvanceRun ownership is fenced by the store's dispatch lock and the exact
//! claim attempt. Recovery takes the same lock as admission. It must not move
//! a claim while a worker (including a detached child) can still write.
//! Explicit operator cancellation revokes the durable claim immediately, but
//! the live-owner barrier still prevents a successor until the worker drains.
use super::{advance, get, Store};
use crate::work_item::WorkItem;
use crate::writer::owner;
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use domain::ids::RunId;
use domain::retry_authority::{AdvanceRunEnqueueReason, AdvanceRunPayloadV1};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;

/// Ordered operations coupled to a control transaction. Stage cancellation
/// precedes the replacement dispatch even if both share a logical stage.
#[derive(Clone, Debug)]
pub enum AdvanceAction {
    Enqueue(WorkItem),
    CancelRunning {
        run: RunId,
        at: DateTime<Utc>,
    },
    CancelRun {
        run: RunId,
        at: DateTime<Utc>,
        reason: String,
    },
    CancelStage {
        run: RunId,
        stage: String,
        at: DateTime<Utc>,
        reason: String,
    },
    RecoverTerminal(Terminal),
}

/// Constructed only from a failed post-invoke claim and revalidated against
/// the exact terminalized retry authority in the committing transaction.
#[derive(Clone, Debug)]
pub struct Terminal {
    run: RunId,
    item: String,
    attempt: i64,
    payload: String,
    at: DateTime<Utc>,
}

pub(super) async fn apply(
    conn: &mut PgConnection,
    store_id: &str,
    action: &AdvanceAction,
) -> Result<()> {
    match action {
        AdvanceAction::Enqueue(item) => advance::insert(conn, store_id, item).await?,
        AdvanceAction::CancelRunning { run, at } => {
            sqlx::query(
                "UPDATE public.work_items SET status='cancelled', completed_at=$3
                WHERE store_id=$1 AND run_id=$2 AND kind='advance_run'
                  AND queue_rowid >= 4611686018427387904 AND status='running'",
            )
            .bind(store_id)
            .bind(run.to_string())
            .bind(at.to_rfc3339())
            .execute(conn)
            .await?;
        }
        AdvanceAction::CancelRun { run, at, reason } => {
            sqlx::query(
                "UPDATE public.work_items SET status='cancelled',
                     completed_at=COALESCE(completed_at,$3),last_error=COALESCE(last_error,$4)
                WHERE store_id=$1 AND run_id=$2 AND kind='advance_run'
                  AND queue_rowid >= 4611686018427387904 AND status IN ('pending','running')",
            )
            .bind(store_id)
            .bind(run.to_string())
            .bind(at.to_rfc3339())
            .bind(reason)
            .execute(conn)
            .await?;
        }
        AdvanceAction::CancelStage {
            run,
            stage,
            at,
            reason,
        } => {
            sqlx::query(
                "UPDATE public.work_items SET status='cancelled',completed_at=$4,last_error=$5
                WHERE store_id=$1 AND run_id=$2 AND stage_id=$3 AND kind='advance_run'
                  AND queue_rowid >= 4611686018427387904 AND status IN ('pending','running')",
            )
            .bind(store_id)
            .bind(run.to_string())
            .bind(stage)
            .bind(at.to_rfc3339())
            .bind(reason)
            .execute(conn)
            .await?;
        }
        AdvanceAction::RecoverTerminal(t) => {
            let verified: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.work_items w
                 JOIN public.publication_guards a ON a.store_id=w.store_id
                   AND a.relation='control_retry_stage_execution_authorities'
                   AND a.identity=w.payload_json::jsonb->>'retry_authority_id'
                   AND a.facts->>'run_id'=w.run_id AND a.facts->>'authority_state'='terminalized'
                   AND a.facts->>'terminal_reason'='target_stage_terminal'
                   AND a.facts->>'updated_at'=$6
                 JOIN public.publication_guards s ON s.store_id=w.store_id
                   AND s.relation='control_stage_executions'
                   AND s.identity=w.payload_json::jsonb->>'target_stage_execution_id'
                   AND s.identity=a.facts->>'target_stage_execution_id'
                   AND s.facts->>'run_id'=w.run_id AND s.facts->>'stage_id'=a.facts->>'stage_id'
                   AND s.facts->>'stage_id'=w.payload_json::jsonb->>'stage_id'
                   AND s.facts->>'status' IN ('completed','failed','blocked','skipped')
                 WHERE w.store_id=$1 AND w.run_id=$2 AND w.id=$3 AND w.attempt_count=$4
                   AND w.status='failed' AND w.payload_json=$5 AND w.kind='advance_run'
                   AND w.queue_rowid >= 4611686018427387904
                   AND starts_with(w.last_error,'advance_run_target_unexpected_terminal:'))",
            )
            .bind(store_id)
            .bind(t.run.to_string())
            .bind(&t.item)
            .bind(t.attempt)
            .bind(&t.payload)
            .bind(t.at.to_rfc3339())
            .fetch_one(&mut *conn)
            .await?;
            ensure!(verified, "advance_terminal_authority_changed");
            ensure!(
                complete(
                    conn,
                    store_id,
                    &t.item,
                    t.attempt,
                    "failed",
                    &t.at.to_rfc3339(),
                    None
                )
                .await?,
                "advance_terminal_attempt_changed"
            );
        }
    }
    Ok(())
}

async fn attached(pool: &PgPool) -> Result<Option<Arc<Store>>> {
    let store = get(pool);
    if store.is_none() {
        ensure!(
            !crate::session_store::bound(pool).await?,
            "execution_queue_requires_postgres"
        );
    }
    Ok(store)
}

/// There is no local completion intent or reference. A duplicate receipt is
/// an error and rolls back the state change, even if its key looks familiar.
pub(super) async fn complete(
    conn: &mut PgConnection,
    store_id: &str,
    item: &str,
    attempt: i64,
    prior: &str,
    at: &str,
    reason: Option<&str>,
) -> Result<bool> {
    let result = sqlx::query(
        "WITH finished AS (
            UPDATE public.work_items SET status='completed', completed_at=NULL, last_error=$6
            WHERE store_id=$1 AND id=$2 AND kind='advance_run'
              AND queue_rowid >= 4611686018427387904 AND attempt_count=$3 AND status=$4
              AND ($6::text IS NOT NULL OR id NOT LIKE 'advance-after-start:%' OR EXISTS (
                 SELECT 1 FROM public.publication_guards r
                 JOIN public.publication_guards g ON g.store_id=r.store_id AND g.identity=r.identity
                   AND g.relation='runs' AND g.facts->>'status'=r.facts->>'status'
                 WHERE r.store_id=$1 AND r.identity=work_items.run_id AND r.relation='control_runs'
                   AND (r.facts->>'status' IN ('completed','cancelled','failed') OR EXISTS (
                      SELECT 1 FROM public.publication_guards s
                      JOIN public.publication_guards c USING(store_id,identity)
                      WHERE s.store_id=r.store_id AND s.relation='control_stage_executions'
                        AND c.relation='stage_executions' AND c.facts->>'run_id'=r.identity
                        AND s.facts->>'run_id'=r.identity AND s.facts->>'status'=c.facts->>'status'))))
              AND ($6::text IS NOT NULL OR NOT EXISTS (
                 SELECT 1 FROM public.publication_guards r
                 LEFT JOIN public.publication_guards s ON s.store_id=r.store_id
                   AND s.relation='control_stage_executions'
                   AND s.identity=r.facts->>'target_stage_execution_id'
                 WHERE r.store_id=$1 AND r.relation='control_retry_stage_execution_authorities'
                   AND r.identity='p091-retry-authority:'||$2 AND r.facts->>'authority_state'='active'
                   AND r.facts->>'entry_kind'='full_stage_retry'
                   AND (s.identity IS NULL OR (s.facts->>'stage_type'='manual_gate'
                      AND s.facts->>'status' IN ('pending','running')))))
            RETURNING store_id,id,attempt_count,kind,run_id,stage_id
         )
         INSERT INTO public.work_item_completions
            (store_id,work_item_id,attempt_count,kind,run_id,stage_id,completed_at,receipt_id)
         SELECT store_id,id,attempt_count,kind,run_id,stage_id,$5,$7 FROM finished",
    )
    .bind(store_id)
    .bind(item)
    .bind(attempt)
    .bind(prior)
    .bind(at)
    .bind(reason)
    .bind(advance::receipts::key(item, attempt, at)?)
    .execute(conn)
    .await
    .context("commit native AdvanceRun receipt")?;
    Ok(result.rows_affected() == 1)
}

pub(crate) async fn finish(
    pool: &PgPool,
    id: &str,
    attempt: i64,
    status: &str,
    error: Option<&str>,
    scheduled: Option<&str>,
) -> Result<Option<bool>> {
    let Some(store) = attached(pool).await? else {
        return Ok(None);
    };
    let outcome = finish_owned(&store, owner::pool_store_identity(pool).as_deref(),
        Lease::Key(id, attempt), status, error, scheduled).await;
    if let Err(failure) = &outcome {
        // A timeout can race either lock acquisition or COMMIT. Reconcile
        // only successful processing, while the very same owner is live.
        // Never repeat the handler, its provider, or its external effects.
        let interrupted = failure.is::<tokio::time::error::Elapsed>()
            || matches!(failure.downcast_ref::<crate::review_storage::StorageError>(),
                        Some(crate::review_storage::StorageError::Unavailable))
            || matches!(failure.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::Database(e))
                if matches!(e.code().as_deref(), Some("57014" | "55P03")));
        if status == "completed" && interrupted && owner::active_advance(pool)?.is_some() {
            tracing::warn!(attempt, "AdvanceRun settlement interrupted, reconciling its durable receipt");
            return reconcile_completion(pool, &store, id, attempt).await.map(Some);
        }
    }
    outcome.map(Some)
}

/// Reacquiring the dispatch lock orders this read after the first transaction,
/// including a COMMIT whose reply was lost. Keep the original deadline on each
/// operation. A second failure retains the running fence for normal recovery.
pub(super) async fn reconcile_completion(
    pool: &PgPool, store: &Store, id: &str, attempt: i64,
) -> Result<bool> {
    tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, async {
        let live = owner::active_advance(pool)?.context("missing_advance_owner")?;
        ensure!(live.key().item_id == id && live.key().attempt == attempt && attempt > 0
            && live.key().store == store.id, "advance_owner_changed");
        super::native::wait_confirmed(store).await?;
        let mut tx = advance::begin(store).await?;
        let row: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT to_jsonb(w) FROM public.work_items w
             WHERE store_id=$1 AND id=$2 AND kind='advance_run'
               AND queue_rowid >= 4611686018427387904 AND attempt_count=$3 FOR UPDATE")
            .bind(&store.id).bind(id).bind(attempt).fetch_optional(&mut *tx).await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(false);
        };
        let receipts = sqlx::query_as::<_, crate::session_store::completion::Receipt>(
            "SELECT work_item_id,attempt_count,kind,run_id,stage_id,agent_execution_id,completed_at,receipt_id
             FROM public.work_item_completions WHERE store_id=$1 AND work_item_id=$2")
            .bind(&store.id).bind(id).fetch_all(&mut *tx).await?;
        advance::receipts::verify(std::slice::from_ref(&row), &receipts)?;
        if row["status"] != "running" {
            tx.rollback().await?;
            return Ok(false);
        }
        super::native::require_confirmed(store)?;
        ensure!(!live.cancelled() && !live.drained()
            && owner::may_mutate(Some(&store.id), id, attempt), "inactive_advance_owner");
        let changed = complete(&mut tx, &store.id, id, attempt, "running",
                               &Utc::now().to_rfc3339(), None).await?;
        tx.commit().await?;
        Ok(changed)
    }).await.context("advance_settlement_outcome_unknown")?
}

pub(crate) enum Lease<'a> {
    Key(&'a str, i64),
    Claimed(&'a WorkItem),
}

pub(crate) async fn finish_owned(
    store: &Store, identity: Option<&str>, lease: Lease<'_>, status: &str,
    error: Option<&str>, scheduled: Option<&str>,
) -> Result<bool> {
    tokio::time::timeout(crate::review_storage::REMOTE_DEADLINE, async {
        let mut tx = advance::begin(store).await?;
        let (id, attempt) = match lease {
            Lease::Key(id, attempt) => (id, attempt),
            Lease::Claimed(item) => (item.id.as_str(), item.attempt_count),
        };
        if attempt <= 0
            || !owner::may_mutate(identity, id, attempt)
        {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Lease::Claimed(item) = lease {
            use crate::work_item::{WorkItemKind, WorkItemStatus};
            if item.kind != WorkItemKind::AdvanceRun
                || item.status != WorkItemStatus::Running
                || item.run_id.is_none()
                || sqlx::query(
                    "SELECT 1 FROM public.work_items w
                     WHERE store_id=$1 AND id=$2 AND kind='advance_run' AND status='running'
                       AND attempt_count=$3 AND run_id=$4 AND payload_json=$5
                       AND stage_id IS NOT DISTINCT FROM $6
                       -- Standalone transitions complete in the transaction which
                       -- makes the selected cursor or terminal checkpoint visible.
                       AND ($7 <> 'completed' OR (
                            (w.payload_json::jsonb->>'reason') IS DISTINCT FROM 'state_transition'
                            AND (NOT starts_with(w.id,'advance-after-invoke:') OR EXISTS (
                                SELECT 1 FROM public.work_items source
                                JOIN public.publication_guards s ON s.store_id=source.store_id
                                  AND s.relation='control_stage_executions'
                                  AND s.identity=source.payload_json::jsonb->>'stage_execution_id'
                                  AND s.facts->>'run_id'=source.run_id
                                JOIN public.publication_guards g ON g.store_id=s.store_id
                                  AND g.relation='stage_executions' AND g.identity=s.identity
                                  AND g.facts->>'status'=s.facts->>'status'
                                WHERE source.store_id=w.store_id AND source.run_id=w.run_id
                                  AND 'advance-after-invoke:'||source.id=w.id
                                  AND source.kind='invoke_agent' AND source.status='completed'
                                  AND (s.facts->>'status' IN ('completed','skipped','failed')
                                    -- An isolated legacy receipt may have no frozen plan
                                    -- or StartRun command. It acknowledges the invoke
                                    -- only. A real plan must first settle its stage.
                                    OR (EXISTS (SELECT 1 FROM public.publication_guards b
                                          JOIN public.publication_guards r USING(store_id,identity)
                                          JOIN public.publication_guards j USING(store_id,identity)
                                          WHERE b.store_id=w.store_id AND b.identity=w.run_id
                                            AND b.relation='control_run_snapshots'
                                            AND b.facts @> '{\"workflow_snapshot_json\":null,\"catalog_snapshot_json\":null,\"versioned_api\":0}'::jsonb
                                            AND r.relation='runs' AND j.relation='control_runs'
                                            AND b.facts @> '{\"workflow_snapshot_hash\":null,\"catalog_snapshot_hash\":null}'::jsonb
                                            AND r.facts @> '{\"workflow_snapshot_hash\":null,\"catalog_snapshot_hash\":null}'::jsonb
                                            AND j.facts @> '{\"workflow_snapshot_hash\":null,\"catalog_snapshot_hash\":null}'::jsonb)
                                        AND NOT EXISTS (SELECT 1 FROM public.publication_guards b
                                          WHERE b.store_id=w.store_id AND b.relation='control_command_journal'
                                            AND b.facts->>'run_id'=w.run_id AND b.facts->>'command_type'='StartRun')
                                        AND NOT EXISTS (SELECT 1 FROM public.work_items first
                                          WHERE first.store_id=w.store_id AND first.run_id=w.run_id
                                            AND starts_with(first.id,'advance-after-start:'))))))
                            AND NOT EXISTS (
                               SELECT 1 FROM public.publication_guards l
                                WHERE l.store_id=w.store_id AND l.relation='control_command_idempotency'
                                  AND l.facts->>'command'='approvals.resolve'
                                  AND (l.facts->>'outcome_json')::jsonb->>'advance_work_item_id'=w.id)))
                     FOR UPDATE OF w",
                )
                .bind(&store.id)
                .bind(id)
                .bind(attempt)
                .bind(item.run_id.map(|run| run.to_string()))
                .bind(&item.payload_json)
                .bind(&item.stage_id)
                .bind(status)
                .fetch_optional(&mut *tx)
                .await?
                .is_none()
            {
                tx.rollback().await?;
                return Ok(false);
            }
        }
        let now = Utc::now().to_rfc3339();
        let changed = if status == "completed" {
            complete(&mut tx, &store.id, id, attempt, "running", &now, None).await?
        } else {
            ensure!(
                matches!(status, "failed" | "pending"),
                "invalid_advance_finish"
            );
            let exported = if status == "failed" {
                owner::transition_export(identity, id, attempt)
            } else {
                None
            };
            sqlx::query(
                "UPDATE public.work_items SET status=$4,last_error=$5,
                       transition_export_sha256=$8,
                       scheduled_at=COALESCE($6,scheduled_at),
                       failed_at=CASE WHEN $4='failed' THEN $7 END,
                       started_at=CASE WHEN $4='pending' THEN NULL ELSE started_at END
                    WHERE store_id=$1 AND id=$2 AND kind='advance_run' AND status='running'
                      AND queue_rowid >= 4611686018427387904 AND attempt_count=$3
                      AND ($8::text IS NULL OR $8=encode(sha256(convert_to(
                           store_id||'/'||id||'/'||run_id||'/'||attempt_count::text||'/'||payload_json,
                           'UTF8')),'hex'))
                      AND NOT EXISTS(SELECT 1 FROM public.work_item_completions c
                          WHERE c.store_id=$1 AND c.work_item_id=$2)",
            )
            .bind(&store.id)
            .bind(id)
            .bind(attempt)
            .bind(status)
            .bind(error)
            .bind(scheduled)
            .bind(now)
            .bind(exported)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1
        };
        tx.commit().await?;
        Ok(changed)
    })
    .await
    .context("advance_settlement_outcome_unknown")?
}

#[derive(Clone, Copy)]
pub(crate) enum Sweep<'a> {
    Restart {
        run: RunId,
        targeted: bool,
    },
    Watchdog {
        before: DateTime<Utc>,
        targeted_only: bool,
    },
    Abandoned(&'a str),
    ExistingInvoke,
    TerminalRuns,
    Parked(RunId),
}

#[derive(sqlx::FromRow)]
struct Candidate {
    id: String,
    run_id: Option<String>,
    payload_json: String,
    attempt_count: i64,
    status: String,
    lease_time: String,
    has_receipt: bool,
}

async fn quarantine(
    conn: &mut PgConnection,
    store: &str,
    item: &Candidate,
    code: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE public.work_items SET status='failed',failed_at=$5,last_error=$6
           WHERE store_id=$1 AND id=$2 AND attempt_count=$3 AND status=$4
             AND kind='advance_run' AND queue_rowid >= 4611686018427387904",
    )
    .bind(store)
    .bind(&item.id)
    .bind(item.attempt_count)
    .bind(&item.status)
    .bind(Utc::now().to_rfc3339())
    .bind(code)
    .execute(conn)
    .await?;
    Ok(())
}

fn is_post_invoke(payload: &AdvanceRunPayloadV1) -> bool {
    matches!(
        payload.enqueue_reason,
        Some(
            AdvanceRunEnqueueReason::PostInvokeCompletion
                | AdvanceRunEnqueueReason::PostInvokeFailure
        )
    )
}

async fn target_invoke_exists(
    conn: &mut PgConnection,
    store: &str,
    run: &str,
    target: &str,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
        SELECT 1 FROM public.work_items
        WHERE store_id=$1 AND run_id=$2 AND kind='invoke_agent'
          AND status IN ('pending','running','completed','failed')
          AND CASE WHEN pg_input_is_valid(payload_json,'jsonb') THEN
               payload_json::jsonb->>'stage_execution_id'=$3 OR
               payload_json::jsonb#>>'{targeted_retry,target_stage_execution_id}'=$3
              ELSE FALSE END)",
    )
    .bind(store)
    .bind(run)
    .bind(target)
    .fetch_one(conn)
    .await?)
}

async fn settled_target(
    conn: &mut PgConnection,
    store: &str,
    state: &str,
    run: &str,
    target: &str,
    stage: &str,
) -> Result<bool> {
    let durable: Option<String> = sqlx::query_scalar(
        "SELECT facts->>'status' FROM public.publication_guards WHERE store_id=$1
         AND relation='control_stage_executions' AND identity=$2
         AND facts->>'run_id'=$3 AND facts->>'stage_id'=$4 FOR SHARE",
    )
    .bind(store)
    .bind(target)
    .bind(run)
    .bind(stage)
    .fetch_optional(conn)
    .await?;
    let Some(status) = durable else {
        return Ok(false);
    };
    Ok(match state {
        "superseded" | "invalid" => true,
        "terminalized" | "recovered_orphan" => matches!(
            status.as_str(),
            "completed" | "failed" | "blocked" | "skipped"
        ),
        _ => false,
    })
}

/// The normal startup pass only visits active runs. A crash after a run
/// finished but before the last worker returned must not consume a global
/// coordinator slot indefinitely.
pub async fn recover_terminal_run_advances(pool: &PgPool, at: DateTime<Utc>) -> Result<u64> {
    Ok(sweep(
        pool,
        Sweep::TerminalRuns,
        at,
        "startup_repair_abandoned_advance_run",
    )
    .await?
    .unwrap_or_default())
}

/// Reclaim only a precise, currently unowned lease. Targeted continuations are
/// never downgraded to run-scoped work, even after authority loss or damage.
pub(crate) async fn sweep(
    pool: &PgPool,
    mode: Sweep<'_>,
    at: DateTime<Utc>,
    reason: &str,
) -> Result<Option<u64>> {
    let Some(store) = attached(pool).await? else {
        return Ok(None);
    };
    sweep_owned(&store, owner::pool_store_identity(pool).as_deref(), mode, at, reason).await.map(Some)
}

pub(crate) async fn sweep_owned(
    store: &Store, identity: Option<&str>, mode: Sweep<'_>, at: DateTime<Utc>, reason: &str,
) -> Result<u64> {
    let run = match mode {
        Sweep::Parked(run) | Sweep::Restart { run, .. } => Some(run.to_string()),
        _ => None,
    };
    let id = if let Sweep::Abandoned(id) = mode {
        Some(id)
    } else {
        None
    };
    let mut tx = advance::begin(store).await?;
    let rows = sqlx::query_as::<_,Candidate>(
        "SELECT id,run_id,payload_json,attempt_count,status,COALESCE(started_at,scheduled_at) AS lease_time,
           EXISTS(SELECT 1 FROM public.work_item_completions c
              WHERE c.store_id=$1 AND c.work_item_id=w.id) AS has_receipt
         FROM public.work_items w
         WHERE store_id=$1 AND kind='advance_run' AND queue_rowid >= 4611686018427387904
           AND (status='running' OR ($2 AND status='pending'))
           AND ($3::text IS NULL OR run_id=$3) AND ($4::text IS NULL OR id=$4)
           AND (NOT $5 OR EXISTS(SELECT 1 FROM public.publication_guards g
              WHERE g.store_id=$1 AND g.relation='runs' AND g.identity=w.run_id
                AND g.facts->>'status' IN ('completed','failed')))
         ORDER BY queue_rowid FOR UPDATE OF w")
        .bind(&store.id).bind(matches!(mode, Sweep::ExistingInvoke|Sweep::Parked(_)))
        .bind(run).bind(id).bind(matches!(mode, Sweep::TerminalRuns)).fetch_all(&mut *tx).await?;
    let at = at.to_rfc3339();
    let mut changed = 0;
    for row in rows {
        ensure!(!row.has_receipt, "advance_active_receipt_conflict");
        if !owner::may_mutate(identity, &row.id, row.attempt_count) {
            continue;
        }
        if let Sweep::Watchdog { before, .. } = mode {
            let lease = DateTime::parse_from_rfc3339(&row.lease_time)
                .context("invalid AdvanceRun lease time")?;
            if lease.with_timezone(&Utc) > before {
                continue;
            }
        }
        let payload = match AdvanceRunPayloadV1::parse_json(&row.payload_json) {
            Ok(p) => p,
            Err(error) => {
                quarantine(&mut tx, &store.id, &row, error.code()).await?;
                continue;
            }
        };
        let run = payload.run_id.to_string();
        if row.run_id.as_deref() != Some(run.as_str()) {
            quarantine(
                &mut tx,
                &store.id,
                &row,
                "advance_run_payload_run_id_mismatch",
            )
            .await?;
            continue;
        }
        if let Some(target) = payload.target_stage_execution_id {
            if matches!(
                mode,
                Sweep::Restart {
                    targeted: false,
                    ..
                } | Sweep::Parked(_)
            ) {
                continue;
            }
            let authority = payload
                .retry_authority_id
                .as_deref()
                .context("missing_retry_authority")?;
            let authority_row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT facts->>'target_stage_execution_id',facts->>'stage_id',facts->>'authority_state'
                 FROM public.publication_guards WHERE store_id=$1
                   AND relation='control_retry_stage_execution_authorities'
                   AND identity=$2 AND facts->>'run_id'=$3 FOR SHARE",
            )
            .bind(&store.id)
            .bind(authority)
            .bind(&run)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((active_target, stage, state)) = authority_row else {
                continue;
            };
            let target = target.to_string();
            if active_target != target || payload.stage_id.as_deref() != Some(stage.as_str()) {
                quarantine(
                    &mut tx,
                    &store.id,
                    &row,
                    "advance_run_payload_target_authority_mismatch",
                )
                .await?;
                continue;
            }
            if state != "active" {
                // The stage and retry transition may already be durable while
                // the worker's final receipt was lost. Reproduce only the
                // exact no-op accepted by advance_run_from_payload.
                if row.status == "running"
                    && !matches!(mode, Sweep::ExistingInvoke)
                    && settled_target(&mut tx, &store.id, &state, &run, &target, &stage).await?
                    && complete(
                        &mut tx,
                        &store.id,
                        &row.id,
                        row.attempt_count,
                        &row.status,
                        &at,
                        Some("recovered_terminal_retry_authority"),
                    )
                    .await?
                {
                    changed += 1;
                }
                continue;
            }
            if matches!(mode, Sweep::ExistingInvoke) {
                // A materialized Invoke proves the entry dispatch, never the
                // subsequent settlement of that Invoke's output.
                if !is_post_invoke(&payload)
                    && target_invoke_exists(&mut tx, &store.id, &run, &target).await?
                    && complete(
                        &mut tx,
                        &store.id,
                        &row.id,
                        row.attempt_count,
                        &row.status,
                        &at,
                        Some(reason),
                    )
                    .await?
                {
                    changed += 1;
                }
                continue;
            }
        } else if matches!(
            mode,
            Sweep::Restart { targeted: true, .. }
                | Sweep::Watchdog {
                    targeted_only: true,
                    ..
                }
                | Sweep::ExistingInvoke
        ) {
            continue;
        }
        let statement = if matches!(mode, Sweep::Parked(_)) {
            "UPDATE public.work_items SET status='cancelled',completed_at=$5,last_error=$6
              WHERE store_id=$1 AND id=$2 AND attempt_count=$3 AND status=$4
                AND kind='advance_run' AND queue_rowid >= 4611686018427387904"
        } else {
            "UPDATE public.work_items SET status='pending',scheduled_at=$5,started_at=NULL,failed_at=NULL,
                attempt_count=attempt_count+1,last_error=$6
              WHERE store_id=$1 AND id=$2 AND attempt_count=$3 AND status=$4
                AND kind='advance_run' AND queue_rowid >= 4611686018427387904"
        };
        changed += sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(&store.id)
            .bind(&row.id)
            .bind(row.attempt_count)
            .bind(&row.status)
            .bind(&at)
            .bind(reason)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(changed)
}

/// Supply native queue membership to the startup cancellation invariant pass.
/// Only run identities cross this boundary, never work rows or receipts.
pub async fn native_active_advance_runs(pool: &PgPool) -> Result<Vec<String>> {
    let Some(store) = attached(pool).await? else {
        return Ok(Vec::new());
    };
    let mut tx = advance::begin(&store).await?;
    let runs = sqlx::query_scalar(
        "SELECT DISTINCT run_id FROM public.work_items
        WHERE store_id=$1 AND kind='advance_run' AND queue_rowid >= 4611686018427387904
          AND run_id IS NOT NULL AND status IN ('pending','running')",
    )
    .bind(&store.id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(runs)
}

/// In the paired control adapter only the retry authority is projected. The
/// failed task and its success receipt are always read and written in PG.
/// Release the dispatch lock before entering the control writer. The control
/// commit rechecks the payload, attempt, stage and terminalized authority.
pub async fn recover_native_terminal_advances(
    pool: &PgPool,
    run: RunId,
) -> Result<Option<usize>> {
    let Some(store) = attached(pool).await? else {
        return Ok(None);
    };
    let mut tx = advance::begin(&store).await?;
    let rows: Vec<(String,i64,String,String,String)>=sqlx::query_as(
        "SELECT w.id,w.attempt_count,w.payload_json,a.identity,s.identity
         FROM public.work_items w
         JOIN public.publication_guards a ON a.store_id=w.store_id
           AND a.relation='control_retry_stage_execution_authorities'
           AND a.identity=CASE WHEN pg_input_is_valid(w.payload_json,'jsonb') THEN
               w.payload_json::jsonb->>'retry_authority_id' END
           AND a.facts->>'run_id'=w.run_id AND a.facts->>'authority_state'='active'
         JOIN public.publication_guards s ON s.store_id=w.store_id AND s.relation='control_stage_executions'
           AND s.identity=a.facts->>'target_stage_execution_id'
           AND s.facts->>'run_id'=w.run_id AND s.facts->>'stage_id'=a.facts->>'stage_id'
           AND s.facts->>'status' IN ('completed','failed','blocked','skipped')
         WHERE w.store_id=$1 AND w.run_id=$2 AND w.kind='advance_run' AND w.status='failed'
           AND w.queue_rowid >= 4611686018427387904 AND starts_with(w.id,'advance-after-invoke:')
           AND starts_with(w.last_error,'advance_run_target_unexpected_terminal:')
         ORDER BY w.id")
        .bind(&store.id).bind(run.to_string()).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    if rows.is_empty() {
        return Ok(Some(0));
    }
    let owner_store = owner::pool_store_identity(pool);
    let at = Utc::now();
    let mut pending = Vec::new();
    let mut authorities = std::collections::BTreeSet::new();
    for (item, attempt, payload, authority, target) in rows {
        ensure!(
            owner::may_mutate(owner_store.as_deref(), &item, attempt),
            "advance_owner_live"
        );
        let p = AdvanceRunPayloadV1::parse_json(&payload)?;
        ensure!(
            p.run_id == run
                && is_post_invoke(&p)
                && p.source_invoke_work_item_id.as_deref()
                    == item.strip_prefix("advance-after-invoke:")
                && p.retry_authority_id.as_deref() == Some(authority.as_str())
                && p.target_stage_execution_id
                    .is_some_and(|id| id.to_string() == target),
            "advance_terminal_identity_changed"
        );
        authorities.insert(authority);
        pending.push(AdvanceAction::RecoverTerminal(Terminal {
            run,
            item,
            attempt,
            payload,
            at,
        }));
    }
    const OP: &str = "recovery.terminal_targeted_advance_authority";
    let mut control = crate::writer::begin_registered_immediate_transaction(
        pool,
        crate::writer::class_a_operation(
            OP,
            crate::write_class::WriteLane::CriticalBarrier,
            format!("{OP}:{run}"),
        ),
        OP,
    )
    .await?;
    for authority in authorities {
        let n = crate::repos::retry_stage_execution_authorities::mark_terminalized_tx(
            &mut control,
            &authority,
            at,
            "target_stage_terminal",
        )
        .await?;
        ensure!(n == 1, "advance_terminal_authority_changed");
    }
    let count = pending.len();
    for action in pending {
        ensure!(
            control.stage_advance_action(action),
            "advance_owner_missing"
        );
    }
    control.commit().await?;
    Ok(Some(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        repos::work_items::{self, AdvanceAttemptFinish as Finish, NoninvokeClaimPrefix},
        session_store,
        work_item::{WorkItemKind, WorkItemStatus as Status},
        writer,
    };
    use domain::ids::StageExecutionId;
    use serde_json::json;
    use sqlx::PgPool;

    struct Fixture {
        _dir: tempfile::TempDir,
        url: String,
        db: PgPool,
        pg: PgPool,
        id: String,
    }

    async fn connect(url: &str, pg: &PgPool) -> Result<PgPool> {
        let db = crate::pg_fixture::registered(url).await?;
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        Ok(db)
    }

    impl Fixture {
        async fn new() -> Result<Self> {
            let pg = crate::pg_fixture::server().await?;
            crate::review_storage::verify_backend(&pg).await?;
            let dir = tempfile::tempdir()?;
            let url = format!(
                "{}",
                dir.path().join("control.sqlite").display()
            );
            let db = connect(&url, &pg).await?;
            let id = get(&db).unwrap().id.clone();
            Ok(Self {
                _dir: dir,
                url,
                db,
                pg,
                id,
            })
        }

        async fn close(&self) {
            if let Some(writer) = writer::shared_writer_for(&self.db).await {
                writer.shutdown().await;
            }
            self.db.close().await;
        }

        async fn restart(&mut self) -> Result<()> {
            self.close().await;
            if self.pg.is_closed() {
                self.pg =
                    crate::pg_fixture::server().await?;
            }
            self.db = connect(&self.url, &self.pg).await?;
            assert_eq!(get(&self.db).unwrap().id, self.id);
            Ok(())
        }

        async fn finish(self) -> Result<()> {
            self.close().await;
            sqlx::query("DELETE FROM public.work_item_completions WHERE store_id=$1")
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
                .bind(&self.id)
                .execute(&self.pg)
                .await?;
            Ok(())
        }

        async fn task(
            &self,
            run: RunId,
            id: &str,
            stage: Option<&str>,
            payload: serde_json::Value,
        ) -> Result<()> {
            let at = Utc::now();
            let item = WorkItem {
                id: id.to_owned(),
                kind: WorkItemKind::AdvanceRun,
                status: Status::Pending,
                run_id: Some(run),
                payload_json: payload.to_string(),
                stage_id: stage.map(str::to_owned),
                created_at: at,
                scheduled_at: at,
                attempt_count: 0,
                last_error: None,
            };
            work_items::enqueue(&self.db, &item).await
        }

        async fn state(&self, id: &str) -> Result<(String, i64, i64)> {
            Ok(sqlx::query_as(
                "SELECT w.status,w.attempt_count,
                (SELECT COUNT(*) FROM public.work_item_completions c
                    WHERE c.store_id=w.store_id AND c.work_item_id=w.id)
                FROM public.work_items w WHERE w.store_id=$1 AND w.id=$2",
            )
            .bind(&self.id)
            .bind(id)
            .fetch_one(&self.pg)
            .await?)
        }
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn outage_then_restart_reclaims_only_abandoned_attempt_and_keeps_receipt() -> Result<()> {
        let mut f = Fixture::new().await?;
        let run = RunId::new();
        let mut tx = writer::begin_repository_transaction(&f.db, "work_items.enqueue").await?;
        crate::session_store::authority::bind_scheduler_run(&mut **tx, &run.to_string()).await?;
        tx.commit().await?;
        f.task(run, "resume", None, json!({"run_id":run})).await?;
        let claim = work_items::claim_next_non_invoke(&f.db).await?.unwrap();
        assert_eq!(claim.attempt_count, 1);
        get(&f.db).unwrap().pg.close().await;
        assert!(
            work_items::finish_advance_attempt(&f.db, "resume", 1, Finish::Completed)
                .await
                .is_err()
        );
        assert!(
            work_items::requeue_running_advance_by_run(&f.db, run, Utc::now(), "restart")
                .await
                .is_err()
        );
        f.restart().await?;
        assert_eq!(f.state("resume").await?, ("running".into(), 1, 0));
        for expected in [1, 0] {
            assert_eq!(
                work_items::requeue_running_advance_by_run(&f.db, run, Utc::now(), "restart")
                    .await?,
                expected
            );
        }
        let next = work_items::claim_next_non_invoke(&f.db).await?.unwrap();
        assert_eq!(next.attempt_count, 3);
        assert!(!work_items::finish_advance_attempt(&f.db, "resume", 1, Finish::Completed).await?);
        assert!(work_items::finish_advance_attempt(&f.db, "resume", 3, Finish::Completed).await?);
        let receipt: String = sqlx::query_scalar(
            "SELECT receipt_id FROM public.work_item_completions
            WHERE store_id=$1 AND work_item_id='resume' AND attempt_count=3",
        )
        .bind(&f.id)
        .fetch_one(&f.pg)
        .await?;
        f.restart().await?;
        assert_eq!(f.state("resume").await?, ("completed".into(), 3, 1));
        assert!(
            !work_items::finish_advance_attempt(&f.db, "resume", 3, Finish::Failed("late".into()))
                .await?
        );
        let retained: String = sqlx::query_scalar(
            "SELECT receipt_id FROM public.work_item_completions
            WHERE store_id=$1 AND work_item_id='resume' AND attempt_count=3",
        )
        .bind(&f.id)
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(retained, receipt);
    let shared:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items
        WHERE id=$1 AND kind='advance_run' AND status='completed' AND completed_at IS NULL)
        AND to_regclass('forge.work_completion_refs') IS NULL
        AND to_regclass('forge.work_completion_outbox') IS NULL")
        .bind("resume").fetch_one(&f.db).await?;
    assert!(shared);
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn watchdog_respects_live_owner_through_child_drain() -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        f.task(run, "watchdog", None, json!({"run_id":run})).await?;
        let claims = owner::AdvanceClaims::default();
        let NoninvokeClaimPrefix::Advance(mut items) =
            work_items::claim_noninvoke_prefix(&f.db, &claims, || false).await?
        else {
            anyhow::bail!("missing native claim")
        };
        let (_, claim, permit) = items.remove(0).into_parts();
        let child = claim.owner.permit();
        claim.owner.cancel();
        drop(permit);
        let now = Utc::now();
        assert_eq!(
            work_items::requeue_stale_running_advance_items(&f.db, now, now, "stale").await?,
            0
        );
        assert!(
            !work_items::finish_advance_attempt(&f.db, "watchdog", 1, Finish::Completed).await?
        );
        assert_eq!(f.state("watchdog").await?, ("running".into(), 1, 0));
        drop(child);
        assert_eq!(
            work_items::requeue_stale_running_advance_items(&f.db, now, now, "stale").await?,
            1
        );
        assert_eq!(f.state("watchdog").await?, ("pending".into(), 2, 0));
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn conflicting_receipt_rolls_back_completion_and_late_failure_cannot_replace_it(
    ) -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        f.task(run, "conflict", None, json!({"run_id":run})).await?;
        work_items::claim_next_non_invoke(&f.db)
            .await?
            .context("missing task")?;
        sqlx::query(
            "INSERT INTO public.work_item_completions
           (store_id,work_item_id,attempt_count,kind,run_id,completed_at,receipt_id)
           VALUES ($1,'conflict',1,'advance_run',$2,$3,'prior-conflict')",
        )
        .bind(&f.id)
        .bind(RunId::new().to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(&f.pg)
        .await?;
        assert!(
            work_items::finish_advance_attempt(&f.db, "conflict", 1, Finish::Completed)
                .await
                .is_err()
        );
        assert!(
            !work_items::finish_advance_attempt(
                &f.db,
                "conflict",
                1,
                Finish::Failed("late".into())
            )
            .await?
        );
        assert_eq!(f.state("conflict").await?, ("running".into(), 1, 1));
        let receipt: String = sqlx::query_scalar(
            "SELECT receipt_id FROM public.work_item_completions
            WHERE store_id=$1 AND work_item_id='conflict'",
        )
        .bind(&f.id)
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(receipt, "prior-conflict");
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn stage_cancel_rollback_scope_and_late_settlement() -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        let other = RunId::new();
        f.task(run, "old", Some("review"), json!({"run_id":run}))
            .await?;
        let first = work_items::claim_next_non_invoke(&f.db)
            .await?
            .context("missing task")?;
        f.task(run, "next", Some("release"), json!({"run_id":run}))
            .await?;
        f.task(other, "other", Some("review"), json!({"run_id":other}))
            .await?;
        for rollback in [true, false] {
            let mut tx = writer::begin_repository_transaction(&f.db, "command.RetryStage").await?;
            work_items::cancel_pending_or_running_by_stage_tx(
                &mut tx,
                run,
                "review",
                Utc::now(),
                "superseded_by_retry",
            )
            .await?;
            if rollback {
                tx.rollback().await?;
                assert_eq!(f.state("old").await?, ("running".into(), 1, 0));
            } else {
                tx.commit().await?;
            }
        }
        assert_eq!(f.state("old").await?, ("cancelled".into(), 1, 0));
        assert!(
            !work_items::finish_advance_attempt(
                &f.db,
                &first.id,
                first.attempt_count,
                Finish::Completed
            )
            .await?
        );
        assert_eq!(f.state("next").await?, ("pending".into(), 0, 0));
        let mut tx = writer::begin_repository_transaction(&f.db, "command.CancelRun").await?;
        assert!(tx.stage_advance_action(AdvanceAction::CancelRun {
            run,
            at: Utc::now(),
            reason: "run_cancelled".into()
        }));
        tx.commit().await?;
        assert_eq!(f.state("next").await?, ("cancelled".into(), 0, 0));
        assert_eq!(f.state("other").await?, ("pending".into(), 0, 0));
        assert_eq!(
            native_active_advance_runs(&f.db).await?,
            vec![other.to_string()]
        );
        f.finish().await
    }

    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn existing_invoke_settles_only_entry_and_rejects_mismatched_target() -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        let target = StageExecutionId::new();
        let auth = format!("p091-retry-authority:{target}");
        let at = Utc::now();
        let facts = json!({"id":auth,"run_id":run,"stage_id":"review","target_stage_execution_id":target,"authority_state":"active"});
        sqlx::query(
            "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
          VALUES ($1,'control_retry_stage_execution_authorities',$2,$3::jsonb)",
        )
        .bind(&f.id)
        .bind(&auth)
        .bind(facts.to_string())
        .execute(&f.pg)
        .await?;
        sqlx::query(
            "INSERT INTO public.work_items(store_id,id,kind,payload_json,status,run_id,
               created_at,scheduled_at,attempt_count,queue_rowid)
            VALUES($1,'invoke','invoke_agent',$2,'pending',$3,$4,$4,0,1)",
        )
        .bind(&f.id)
        .bind(json!({"run_id":run,"stage_execution_id":target}).to_string())
        .bind(run.to_string())
        .bind(at.to_rfc3339())
        .execute(&f.pg)
        .await?;
        let mut payload = json!({"schema_version":"advance_run_payload.v1","run_id":run,
            "stage_id":"review","target_stage_execution_id":target,"retry_authority_id":auth,
            "enqueue_reason":"retry_stage"});
        f.task(run, "entry", Some("review"), payload.clone())
            .await?;
        payload["target_stage_execution_id"] = json!(StageExecutionId::new());
        f.task(run, "mismatch", Some("review"), payload.clone())
            .await?;
        payload["target_stage_execution_id"] = json!(target);
        payload["source_stage_execution_id"] = json!(target);
        payload["source_invoke_work_item_id"] = json!("invoke");
        payload["enqueue_reason"] = json!("post_invoke_completion");
        f.task(run, "advance-after-invoke:invoke", Some("review"), payload)
            .await?;
        for expected in [1, 0] {
            assert_eq!(
                work_items::complete_targeted_advance_runs_with_existing_invokes(
                    &f.db, at, "existing"
                )
                .await?,
                expected
            );
        }
        assert_eq!(f.state("entry").await?, ("completed".into(), 0, 1));
        assert_eq!(f.state("mismatch").await?, ("failed".into(), 0, 0));
        assert_eq!(
            f.state("advance-after-invoke:invoke").await?,
            ("pending".into(), 0, 0)
        );
        assert_eq!(
            work_items::cancel_pending_or_running_advance_by_run(&f.db, run, at, "parked").await?,
            0
        );
        f.finish().await
    }
    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn file_export_waits_one_second_without_consuming_another_attempt() -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        f.task(run, "defer", None, json!({"run_id":run})).await?;
        let item = work_items::claim_next_non_invoke(&f.db)
            .await?
            .context("missing task")?;
        let delay = chrono::Duration::seconds(1);
        let earliest = Utc::now() + delay;
        assert!(
            work_items::finish_advance_attempt(
                &f.db,
                &item.id,
                item.attempt_count,
                Finish::DeferFileExport
            )
            .await?
        );
        let latest = Utc::now() + delay;
        let (scheduled,started,reason):(String,Option<String>,String)=sqlx::query_as(
            "SELECT scheduled_at,started_at,last_error FROM public.work_items WHERE store_id=$1 AND id='defer'")
            .bind(&f.id).fetch_one(&f.pg).await?;
        let due = DateTime::parse_from_rfc3339(&scheduled)?.with_timezone(&Utc);
        assert!(due >= earliest && due <= latest);
        assert!(started.is_none());
        assert_eq!(reason, "p114_file_export_pending");
        assert_eq!(f.state("defer").await?, ("pending".into(), 1, 0));
        f.finish().await
    }

    /// The retry authority and receipt are one commit. A second crashed
    /// worker may only finalize as a no-op after that commit is visible.
    #[tokio::test]
    #[ignore = "isolated PostgreSQL"]
    async fn recovery_closes_exact_terminal_retry_and_receipt_as_one_commit() -> Result<()> {
        let f = Fixture::new().await?;
        let run = RunId::new();
        let target = StageExecutionId::new();
        let auth = format!("p091-retry-authority:{target}");
        let at = Utc::now().to_rfc3339();
        let mut tx = writer::begin_repository_transaction(&f.db, "command.RetryStage").await?;
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at)
            VALUES('51edc008-4770-4043-8852-3d30a9e33e20','title','test',$1)",
        )
        .bind(&at)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                workspace_root,artifact_root,started_at,current_state)
              VALUES($1,'51edc008-4770-4043-8852-3d30a9e33e20','blocked','test','test',
                '/fixture','/fixture/objects',$2,'review')",
        )
        .bind(run.to_string())
        .bind(&at)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at)
             VALUES($1,$2,'review','review','blocked',$3)",
        )
        .bind(target.to_string())
        .bind(run.to_string())
        .bind(&at)
        .execute(&mut **tx)
        .await?;
        sqlx::query("INSERT INTO retry_stage_execution_authorities
            (id,run_id,stage_id,target_stage_execution_id,entry_kind,authority_state,created_at,updated_at)
            VALUES($1,$2,'review',$3,'full_stage_retry','active',$4,$5)")
            .bind(&auth).bind(run.to_string()).bind(target.to_string()).bind(&at).bind(&at)
            .execute(&mut **tx).await?;
        tx.commit().await?;
        let item = "advance-after-invoke:original";
        f.task(
            run,
            item,
            Some("review"),
            json!({"run_id":run,"stage_id":"review",
             "target_stage_execution_id":target,"source_stage_execution_id":target,
             "source_invoke_work_item_id":"original","source_work_item_id":"original",
             "retry_authority_id":auth,"enqueue_reason":"post_invoke_completion",
             "schema_version":"advance_run_payload.v1"}),
        )
        .await?;
        let first = work_items::claim_next_non_invoke(&f.db)
            .await?
            .context("missing task")?;
        assert!(
            work_items::finish_advance_attempt(
                &f.db,
                &first.id,
                first.attempt_count,
                Finish::Failed("advance_run_target_unexpected_terminal: blocked".into())
            )
            .await?
        );
        f.task(
            run,
            "retry",
            Some("review"),
            json!({"run_id":run,"stage_id":"review",
             "target_stage_execution_id":target,"retry_authority_id":auth,
             "enqueue_reason":"retry_stage","schema_version":"advance_run_payload.v1"}),
        )
        .await?;
        let stale = work_items::claim_next_non_invoke(&f.db)
            .await?
            .context("missing retry")?;
        assert_eq!(stale.id, "retry");
        for expected in [1, 0] {
            assert_eq!(
                recover_native_terminal_advances(&f.db, run).await?,
                Some(expected)
            );
        }
        let atomic: bool = sqlx::query_scalar(
            "SELECT a.xmin=c.xmin AND a.facts->>'authority_state'='terminalized'
                  AND a.facts->>'terminal_reason'='target_stage_terminal'
             FROM public.publication_guards a JOIN public.work_item_completions c USING(store_id)
             WHERE a.store_id=$1 AND a.relation='control_retry_stage_execution_authorities'
               AND a.identity=$2 AND c.work_item_id=$3 AND c.attempt_count=1",
        )
        .bind(&f.id)
        .bind(&auth)
        .bind(item)
        .fetch_one(&f.pg)
        .await?;
        assert!(atomic);
        assert_eq!(f.state(item).await?, ("completed".into(), 1, 1));
        assert_eq!(
            work_items::requeue_native_targeted_advances(&f.db, run, Utc::now()).await?,
            Some(1)
        );
        assert_eq!(f.state("retry").await?, ("completed".into(), 1, 1));
        f.finish().await
    }
}
