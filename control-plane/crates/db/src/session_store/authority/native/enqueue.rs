//! An InvokeAgent is visible to the dispatcher at the PostgreSQL commit.
//! Its FIFO tie breaker is allocated before the publication is visible.
//! Recovery of the old control projection can run after a lost response.
use super::{begin, REMOTE_DEADLINE};
use crate::{
    session_store::authority::advance::FIRST,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    position: i64,
    item: WorkItem,
}

fn validate(item: &WorkItem) -> Result<()> {
    ensure!(
        item.kind == WorkItemKind::InvokeAgent
            && !item.id.is_empty()
            && item.status == WorkItemStatus::Pending
            && item.attempt_count == 0,
        "invalid_invoke_enqueue"
    );
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json)?;
    // A replay of an old inline assignment cannot become a fresh grant.
    // New assignments carry only the immutable reference. The claim and
    // release paths still check its run, pass, recipient and content.
    ensure!(
        payload.is_object() && payload.get("p113_reviewer_assignment").is_none(),
        "invoke_requires_normalized_assignment"
    );
    if let Some(run) = item.run_id {
        if let Some(value) = payload.get("run_id").filter(|v| !v.is_null()) {
            ensure!(value == &run.to_string(), "invoke_run_scope_mismatch");
        }
    }
    Ok(())
}

pub(crate) async fn invoke(pool: &PgPool, item: &WorkItem) -> Result<()> {
    validate(item)?;
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let tx = begin(pool).await?.context("invoke_owner_missing")?;
        commit(tx, item, true).await
    })
    .await
    .context("invoke_enqueue_unknown")?
}

pub(crate) async fn commit(mut tx: super::Tx, item: &WorkItem, project: bool) -> Result<()> {
    if !insert(&mut tx, item, project).await? {
        tx.pg.rollback().await?;
        return Ok(());
    }
    tx.commit(None).await
}

async fn lock_order(tx: &mut super::Tx) -> Result<()> {
    // The following statement must see the previous waiter's commit.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,2))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    Ok(())
}

/// Every task of a newly inserted stage has to be new. The first conflict
/// aborts the entire statement. The caller retains the queue lock through
/// the stage, checkpoint and acknowledgement commit.
pub(crate) async fn insert_stage(
    tx: &mut super::Tx,
    tasks: &[WorkItem],
    project: bool,
) -> Result<()> {
    let first = tasks.first().context("missing_dispatch_tasks")?;
    for task in tasks {
        validate(task)?;
        ensure!(
            task.run_id.is_some() && task.run_id == first.run_id
                && task.stage_id.is_some() && task.stage_id == first.stage_id
                && task.created_at == first.created_at
                && task.scheduled_at == first.scheduled_at
                && task.last_error.is_none(),
            "inconsistent_stage_tasks"
        );
    }
    let ids: Vec<_> = tasks.iter().map(|task| task.id.as_str()).collect();
    let payloads: Vec<_> = tasks.iter().map(|task| task.payload_json.as_str()).collect();
    lock_order(tx).await?;
    let inserted: Vec<(String, i64)> = sqlx::query_as(
        "WITH base AS (
            SELECT GREATEST(0, COALESCE(MAX(queue_rowid), 0)) AS prior
            FROM public.work_items WHERE store_id=$1 AND queue_rowid<$8
         ), added AS (
            INSERT INTO public.work_items
                (store_id,id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,
                 attempt_count,last_error,worktree_access_mode,queue_rowid)
            SELECT $1,t.id,'invoke_agent',t.payload,'pending',$4,$5,$6,$7,0,NULL,'none',
                   base.prior + t.n
            FROM base CROSS JOIN unnest($2::text[], $3::text[]) WITH ORDINALITY AS t(id,payload,n)
            WHERE base.prior < $8 - cardinality($2)
              AND NOT EXISTS (SELECT 1 FROM public.publication_guards
                              WHERE store_id=$1 AND relation='review_source_quarantine')
            ORDER BY t.n RETURNING id, queue_rowid
         )
         SELECT id, queue_rowid FROM added ORDER BY queue_rowid",
    )
    .bind(&tx.id)
    .bind(ids)
    .bind(payloads)
    .bind(first.run_id.map(|run| run.to_string()))
    .bind(&first.stage_id)
    .bind(first.created_at.to_rfc3339())
    .bind(first.scheduled_at.to_rfc3339())
    .bind(FIRST)
    .fetch_all(&mut *tx.pg)
    .await?;
    ensure!(inserted.len() == tasks.len(), "invoke_stage_enqueue_denied");
    for (item, (id, position)) in tasks.iter().zip(inserted) {
        ensure!(item.id == id && (1..FIRST).contains(&position), "invoke_order_changed");
    }
    Ok(())
}

pub(super) async fn insert(tx: &mut super::Tx, item: &WorkItem, project: bool) -> Result<bool> {
    validate(item)?;
    lock_order(tx).await?;
    let (position, created): (i64, bool) = sqlx::query_as(
        "WITH permitted AS MATERIALIZED (
                SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM public.publication_guards
                  WHERE store_id=$1 AND relation='review_source_quarantine')
             ), added AS (
             INSERT INTO public.work_items
              (store_id,id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at,
               attempt_count,last_error,worktree_access_mode,queue_rowid)
             SELECT $1,$2,'invoke_agent',$3,'pending',$4,$5,$6,$7,0,$8,'none',
                    GREATEST(0,COALESCE(MAX(queue_rowid),0))+1
             FROM public.work_items WHERE store_id=$1 AND queue_rowid<$9
             HAVING EXISTS (SELECT 1 FROM permitted)
             ON CONFLICT (store_id,id) DO NOTHING
             RETURNING queue_rowid)
             SELECT queue_rowid,TRUE FROM added
             UNION ALL
             SELECT queue_rowid,FALSE FROM public.work_items
              WHERE store_id=$1 AND id=$2 AND kind='invoke_agent' AND status='pending'
                AND EXISTS (SELECT 1 FROM permitted)
                AND attempt_count=0 AND payload_json=$3 AND run_id IS NOT DISTINCT FROM $4
                AND stage_id IS NOT DISTINCT FROM $5 AND created_at=$6 AND scheduled_at=$7
                AND last_error IS NOT DISTINCT FROM $8 AND worktree_access_mode='none'
                AND worktree_resource_key IS NULL AND started_at IS NULL
                AND completed_at IS NULL AND failed_at IS NULL",
    )
    .bind(&tx.id)
    .bind(&item.id)
    .bind(&item.payload_json)
    .bind(item.run_id.map(|run| run.to_string()))
    .bind(&item.stage_id)
    .bind(item.created_at.to_rfc3339())
    .bind(item.scheduled_at.to_rfc3339())
    .bind(&item.last_error)
    .bind(FIRST)
    .fetch_optional(&mut *tx.pg)
    .await?
    .context("invoke_enqueue_conflict")?;
    ensure!((1..FIRST).contains(&position), "invoke_order_exhausted");
    if !created {
        return Ok(false);
    }
    Ok(true)
}
