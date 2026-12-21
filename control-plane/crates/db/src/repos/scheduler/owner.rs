//! Scheduler reports are derived from the exact committed queue. The original
//! completion receipt makes reconciliation idempotent after a lost reply.
use super::*;
use crate::{
    review_storage::REMOTE_DEADLINE,
    session_store::{self, Store},
};
use anyhow::ensure;
use domain::ids::AgentExecutionId;
use sqlx::PgConnection;

pub(super) struct Baseline {
    pub revision: i64,
    pub previous: Option<SchedulerHealthSnapshot>,
    pub p95: Option<i64>,
}

async fn read_baseline(conn: &mut PgConnection, store: &Store, wait_ms: i64) -> Result<Baseline> {
    let (revision, previous, mut waits): (i64, Option<String>, Vec<i64>) = sqlx::query_as(
        "SELECT COALESCE(last.revision,0), last.snapshot::TEXT,
                ARRAY(SELECT wait_ms FROM public.scheduler_reports
                      WHERE store_id=$1 ORDER BY revision DESC LIMIT $3)
         FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN LATERAL (
           SELECT revision,snapshot FROM public.scheduler_reports
            WHERE store_id=s.store_id ORDER BY revision DESC LIMIT 1
         ) last ON TRUE
         WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$4 AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards
                           WHERE store_id=$1 AND relation='review_source_quarantine')",
    )
    .bind(&store.id)
    .bind(&store.digest)
    .bind(DB_WRITER_OBSERVATION_LIMIT - 1)
    .bind(store.execution_confirmed())
    .fetch_one(conn)
    .await?;
    waits.push(wait_ms.max(0));
    Ok(Baseline {
        revision: revision
            .checked_add(1)
            .context("scheduler_revision_overflow")?,
        previous: previous.as_deref().map(serde_json::from_str).transpose()?,
        p95: p95_ms(waits),
    })
}

/// The coupled command already holds exclusive control admission. Staging
/// only serializes its report. The execution commit performs the insert.
pub(super) async fn baseline(store: &Store, wait_ms: i64) -> Result<Baseline> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        let mut conn = store.pg.acquire().await?;
        read_baseline(&mut conn, store, wait_ms).await
    })
    .await
    .context("scheduler_baseline_unavailable")?
}

pub(super) fn encode(
    revision: i64,
    snapshot: &SchedulerHealthSnapshot,
    summaries: &[SchedulerQueueSummary],
    operation: &str,
    wait_ms: i64,
    state: Option<&SchedulerServiceState>,
) -> Result<String> {
    let mut report = serde_json::json!({
        "revision":revision, "snapshot":snapshot, "summaries":summaries,
        "operation":operation, "wait_ms":wait_ms.max(0),
    });
    if let Some(service) = state {
        report["service"] = serde_json::to_value(service)?;
    }
    Ok(serde_json::to_string(&report)?)
}

pub(crate) async fn insert(
    conn: &mut PgConnection,
    store: &str,
    report: &str,
    receipt: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO public.scheduler_reports(store_id,revision,receipt_id,snapshot,summaries,operation,wait_ms,service)
         SELECT $1,(s->>'revision')::BIGINT,$3,s->'snapshot',s->'summaries',s->>'operation',(s->>'wait_ms')::BIGINT,s->'service'
         FROM (SELECT $2::JSONB AS s) AS input",
    )
    .bind(store)
    .bind(report)
    .bind(receipt)
    .execute(conn)
    .await.context("insert refreshed scheduler health snapshot")?;
    Ok(())
}

pub(super) async fn current(
    store: &Store,
) -> Result<(Option<SchedulerHealthSnapshot>, Vec<SchedulerQueueSummary>)> {
    session_store::authority::native::wait_confirmed(store).await?;
    let row: (Option<String>, Option<String>) = crate::review_storage::bounded(
        sqlx::query_as(
            "SELECT r.snapshot::TEXT,r.summaries::TEXT FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
         LEFT JOIN LATERAL (
            SELECT snapshot,summaries FROM public.scheduler_reports
             WHERE store_id=s.store_id ORDER BY revision DESC LIMIT 1
         ) r ON TRUE WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
           AND current_setting('synchronous_commit')='on'
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards g
                            WHERE g.store_id=s.store_id AND g.relation='review_source_quarantine')",
        )
        .bind(&store.id)
        .bind(&store.digest)
        .bind(store.execution_confirmed())
        .fetch_one(&store.pg),
    )
    .await?;
    match row {
        (None, None) => Ok((None, Vec::new())),
        (Some(snapshot), Some(summaries)) => Ok((
            Some(serde_json::from_str(&snapshot)?),
            serde_json::from_str(&summaries)?,
        )),
        _ => anyhow::bail!("scheduler_report_incomplete"),
    }
}

// A concurrent native acceptance can win after an initial lookup. The
// caller rechecks under exclusive admission before any mixed settlement.
pub(crate) async fn complete(
    pool: &PgPool,
    work: &str,
    expected: Option<AgentExecutionId>,
    capacity: &InvokeAgentCapacityConfig,
) -> Result<Option<RefreshQueueSummariesResult>> {
    let Some(store) = session_store::get(pool) else {
        return Ok(None);
    };
    publish(pool, &store, capacity, Some((work, expected)), None).await
}

pub(super) async fn observations(
    store: &Store,
    now: DateTime<Utc>,
) -> Result<(
    Vec<PendingInvokeAgentWork>,
    ActiveCounts,
    Option<String>,
    Option<String>,
)> {
    tokio::time::timeout(REMOTE_DEADLINE, async {
        session_store::authority::native::wait_confirmed(store).await?;
        let mut tx = store.pg.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
        sqlx::query("SELECT 1 FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
          WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
            AND current_setting('synchronous_commit')='on'
            AND NOT EXISTS (SELECT 1 FROM public.publication_guards g
                            WHERE g.store_id=s.store_id AND g.relation='review_source_quarantine')")
          .bind(&store.id).bind(&store.digest).bind(store.execution_confirmed()).fetch_one(&mut *tx).await?;
        let result = inputs::load(&mut tx, &store.id, now).await?;
        tx.commit().await?;
        Ok(result)
    })
    .await
    .context("scheduler_observations_unavailable")?
}

pub(super) async fn refresh(
    pool: &PgPool,
    store: &Store,
    capacity: &InvokeAgentCapacityConfig,
    state: Option<&SchedulerServiceState>,
) -> Result<RefreshQueueSummariesResult> {
    publish(pool, store, capacity, None, state)
        .await?
        .context("scheduler_refresh_missing")
}

async fn publish(
    pool: &PgPool,
    store: &Store,
    capacity: &InvokeAgentCapacityConfig,
    completion: Option<(&str, Option<AgentExecutionId>)>,
    state: Option<&SchedulerServiceState>,
) -> Result<Option<RefreshQueueSummariesResult>> {
    tokio::time::timeout(
        REMOTE_DEADLINE,
        publish_once(pool, store, capacity, completion, state),
    )
    .await
    .context("scheduler_report_unavailable")?
}

async fn publish_once(
    pool: &PgPool,
    store: &Store,
    capacity: &InvokeAgentCapacityConfig,
    completion: Option<(&str, Option<AgentExecutionId>)>,
    state: Option<&SchedulerServiceState>,
) -> Result<Option<RefreshQueueSummariesResult>> {
    let started = Instant::now();
    // Acquire before shared admission. Other completions must not pin
    // the publication barrier while they wait for the reporting turn.
    let _turn = store.scheduler.write().await;
    let _guard = session_store::publication_read(pool)
        .await
        .context("scheduler_owner_missing")?;
    session_store::authority::native::require_confirmed(store)?;
    let mut tx = store
        .pg
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await?;
    store.lock_pg(&mut tx).await?;
    let wait_ms = elapsed_millis_i64(started);
    let receipt = if let Some((work, expected)) = completion {
        let completed: Option<(Option<String>, Option<String>, bool, bool)> = sqlx::query_as(
            "SELECT c.receipt_id,c.agent_execution_id,
                    EXISTS (SELECT 1 FROM public.scheduler_reports h
                             WHERE h.store_id=w.store_id AND h.receipt_id=c.receipt_id),
                    EXISTS (SELECT 1 FROM public.publication_settlements z
                             WHERE z.store_id=w.store_id AND z.run_id=w.run_id
                               AND z.agent_execution_id=c.agent_execution_id
                               AND z.terminal->'claim'->>'source_work_item_id'=w.id
                               AND z.terminal->'claim'->>'agent_execution_id'=c.agent_execution_id
                               AND z.terminal->'claim'->>'run_id'=w.run_id
                               AND w.payload_json::JSONB->'p058_claimed'->>'agent_execution_id'=c.agent_execution_id
                               AND w.payload_json::JSONB->>'workflow_output_execution'=c.agent_execution_id)
               FROM public.work_items w
               LEFT JOIN public.work_item_completions c ON c.store_id=w.store_id AND c.work_item_id=w.id
                AND c.attempt_count=w.attempt_count AND c.kind=w.kind AND c.run_id IS NOT DISTINCT FROM w.run_id
                AND c.stage_id IS NOT DISTINCT FROM w.stage_id
              WHERE w.store_id=$1 AND w.id=$2 AND w.kind='invoke_agent' AND w.status='completed'",
        ).bind(&store.id).bind(work).fetch_optional(&mut *tx).await?;
        let Some((receipt, agent, reported, native)) = completed else {
            tx.rollback().await?;
            return Ok(None);
        };
        let receipt = receipt.context("scheduler_completion_receipt_missing")?;
        if reported || !native || expected.is_some_and(|id| Some(id.to_string()) != agent) {
            tx.rollback().await?;
            return Ok(Some(RefreshQueueSummariesResult::default()));
        }
        ensure!(agent.is_some(), "scheduler_completion_agent_missing");
        Some(receipt)
    } else {
        None
    };
    let operation = if let Some(service) = state {
        service::check_claim(&mut tx, store, service).await?;
        "scheduler.commit_invoke_start"
    } else if receipt.is_some() {
        "work_items.complete"
    } else {
        "refresh_queue_summaries"
    };
    let now = Utc::now();
    let refresh = refresh_in(&mut tx, store, capacity, now, operation, wait_ms, state, receipt.as_deref()).await?;
    tx.commit().await?;
    Ok(Some(refresh))
}

pub(crate) async fn refresh_in(
    tx: &mut PgConnection,
    store: &Store,
    capacity: &InvokeAgentCapacityConfig,
    now: DateTime<Utc>,
    operation: &str,
    wait_ms: i64,
    state: Option<&SchedulerServiceState>,
    receipt: Option<&str>,
) -> Result<RefreshQueueSummariesResult> {
    let base = read_baseline(tx, store, wait_ms).await?;
    let (pending, active, commands, epoch) = inputs::load(tx, &store.id, now).await?;
    let (snapshot, summaries, refresh) = summarize(
        &pending,
        &active,
        capacity,
        now,
        base.previous,
        base.p95,
        commands,
        epoch,
    );
    let report = encode(
        base.revision,
        &snapshot,
        &summaries,
        operation,
        wait_ms,
        state,
    )?;
    insert(tx, &store.id, &report, receipt).await?;
    Ok(refresh)
}
