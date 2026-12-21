//! Consume a P053 override on the authority that owns the pending retry.
//! An absent request has no side effects and never takes a writer slot.
use super::Tx;
use anyhow::{ensure, Result};
use chrono::Utc;
use domain::{
    discovery::{
        LegacyBroadDiscoveryPolicy, LegacyDiscoveryOverride, LegacyDiscoveryOverrideStatus,
    },
    ids::{RunId, StageExecutionId},
};
use serde_json::{json, Value};
use sqlx::PgConnection;

pub(crate) async fn consume(
    mut tx: Tx,
    run: RunId,
    stage: &str,
    execution: StageExecutionId,
    attempt: i64,
) -> Result<Option<LegacyDiscoveryOverride>> {
    let candidate:Option<(String,String)>=sqlx::query_as(
        "SELECT identity,facts::text FROM public.publication_guards
         WHERE store_id=$1 AND relation='control_legacy_discovery_overrides'
           AND facts->>'run_id'=$2 AND facts->>'stage_id'=$3
           AND facts->>'target_stage_execution_id'=$4 AND (facts->>'target_attempt_number')::bigint=$5
           AND facts->>'status'='pending' ORDER BY facts->>'created_at',identity LIMIT 1 FOR UPDATE")
        .bind(&tx.id).bind(run.to_string()).bind(stage).bind(execution.to_string()).bind(attempt)
        .fetch_optional(&mut *tx.pg).await?;
    let Some((id, before)) = candidate else {
        tx.pg.rollback().await?;
        return Ok(None);
    };
    let mut row: LegacyDiscoveryOverride = serde_json::from_str(&before)?;
    ensure!(
        row.override_id == id
            && row.consumed_at.is_none()
            && row.status == LegacyDiscoveryOverrideStatus::Pending
            && row.run_id == run
            && row.stage_id == stage
            && row.target_stage_execution_id == execution
            && row.target_attempt_number == attempt,
        "discovery_override_identity"
    );
    let status = if row.expires_at_attempt != attempt {
        "expired"
    } else if row.requested_policy != LegacyBroadDiscoveryPolicy::WorkflowOptIn {
        "rejected"
    } else {
        row.consumed_at = Some(Utc::now());
        row.status = LegacyDiscoveryOverrideStatus::Consumed;
        "consumed"
    };
    let at = row.consumed_at.map(|t| t.to_rfc3339());
    let updated=sqlx::query(
        "UPDATE public.publication_guards g SET facts=g.facts || jsonb_build_object('status',$4::text,'consumed_at',$5::text)
         WHERE g.store_id=$1 AND g.relation='control_legacy_discovery_overrides' AND g.identity=$2
           AND g.facts=$3::jsonb AND g.facts->>'status'='pending'
           AND EXISTS(SELECT 1 FROM public.publication_guards j
             WHERE j.store_id=$1 AND j.relation='control_command_journal' AND j.identity=g.facts->>'journal_id')
           AND EXISTS(SELECT 1 FROM public.publication_guards s
             WHERE s.store_id=$1 AND s.relation='control_stage_executions' AND s.identity=g.facts->>'target_stage_execution_id'
               AND s.facts->>'run_id'=g.facts->>'run_id' AND s.facts->>'stage_id'=g.facts->>'stage_id'
               AND s.facts->>'attempt_number'=g.facts->>'target_attempt_number')")
        .bind(&tx.id).bind(&id).bind(&before).bind(status).bind(&at)
        .execute(&mut *tx.pg).await?;
    ensure!(updated.rows_affected() == 1, "discovery_override_conflict");
    tx.commit(None).await?;
    Ok((status == "consumed").then_some(row))
}
