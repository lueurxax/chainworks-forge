//! A failed admission must not go back through the same saturated writer.
//! The caller classifies the operation before entering this transaction.
use super::Tx;
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use domain::ids::AgentExecutionId;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retry {
    item: String,
    run: String,
    execution: AgentExecutionId,
    attempt: i64,
    payload: String,
    scheduled: String,
    reason: String,
}

pub(crate) async fn invoke(
    mut tx: Tx,
    item: &str,
    now: DateTime<Utc>,
    error: &str,
    execution: AgentExecutionId,
    claimed_attempt: Option<i64>,
    project: bool,
) -> Result<bool> {
    let owned: Option<(String, i64, String)> = sqlx::query_as(
        "SELECT w.run_id,w.attempt_count,w.payload_json
         FROM public.work_items w
         JOIN public.publication_guards a ON a.store_id=w.store_id AND a.relation='agent_executions'
              AND a.identity=$3 AND a.facts->>'status'='running'
         JOIN public.publication_guards c ON c.store_id=w.store_id AND c.relation='artifact_source_generation_claims'
              AND c.facts->>'source_work_item_id'=w.id AND c.facts->>'agent_execution_id'=a.identity
              AND c.facts->>'owner_kind'=a.facts->>'owner_kind' AND c.facts->>'owner_id'=a.facts->>'owner_id'
              AND c.facts->>'stage_execution_id' IS NOT DISTINCT FROM a.facts->>'stage_execution_id'
              AND c.facts->>'run_id'=w.run_id AND c.facts->>'claim_state'='active'
              AND c.facts->>'closed_at' IS NULL AND c.facts->>'superseding_work_item_id' IS NULL
              AND c.facts->>'superseded_at' IS NULL AND c.facts->>'superseded_by_agent_execution_id' IS NULL
         WHERE w.store_id=$1 AND w.id=$2 AND w.kind='invoke_agent' AND w.status='running'
           AND w.payload_json::jsonb#>>'{p058_claimed,agent_execution_id}'=$3
           AND NOT EXISTS(SELECT 1 FROM public.publication_guards h WHERE h.store_id=$1
               AND (h.relation='review_source_quarantine'
                    OR (h.relation='host_interruption_affected_executions' AND h.facts->>'agent_execution_id'=$3)
                    OR (h.relation='control_agent_executions' AND h.identity=$3 AND h.facts->>'status'='cancelled')))
           AND NOT EXISTS(SELECT 1 FROM public.publication_settlements z
               WHERE z.store_id=$1 AND z.run_id=w.run_id AND z.agent_execution_id=$3)
         FOR UPDATE OF w FOR SHARE OF a,c")
        .bind(&tx.id).bind(item).bind(execution.to_string())
        .fetch_optional(&mut *tx.pg).await?;
    let Some((run, attempt, payload)) = owned else {
        return Ok(false);
    };
    if claimed_attempt.is_some_and(|claimed| claimed != attempt) {
        return Ok(false);
    }
    let delay = chrono::Duration::seconds((1_i64 << attempt.clamp(0, 6)).min(60));
    let scheduled = (now + delay).to_rfc3339();
    let reason = format!("transient_persistence_contention: {error}");
    let update = sqlx::query(
        "UPDATE public.work_items SET status='pending',scheduled_at=$6,started_at=NULL,failed_at=NULL,last_error=$7
         WHERE store_id=$1 AND id=$2 AND run_id=$3 AND kind='invoke_agent' AND status='running'
           AND attempt_count=$4 AND payload_json=$5")
        .bind(&tx.id).bind(item).bind(&run).bind(attempt).bind(&payload)
        .bind(&scheduled).bind(&reason).execute(&mut *tx.pg).await?;
    ensure!(update.rows_affected() == 1, "invoke_retry_conflict");
    tx.commit(None).await?;
    Ok(true)
}
