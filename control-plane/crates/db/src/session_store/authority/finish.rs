//! Ordinary invoke settlement, its receipt and the next AdvanceRun have one
//! PostgreSQL commit. The replay event carries no work item or output bodies.
use super::native::Tx;
use crate::evidence_spool::sha256_hex;
use crate::repos::work_items::post_invoke_advance_payload;
use crate::session_store::completion::{self, Receipt};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Transaction};

/// Scan only running invocations. The two forms of a running agent must
/// agree before reporting a clean sweep. An unknown terminal is never empty.
pub(crate) async fn needs_reconciliation(store: &crate::session_store::Store) -> Result<bool> {
    use crate::review_storage::{bounded, REMOTE_DEADLINE};
    let _admission=tokio::time::timeout(REMOTE_DEADLINE,store.publication_read())
        .await.context("invoke_recovery_admission_timeout")?;
    super::native::require_confirmed(store)?;
    let (active,valid):(bool,bool)=bounded(sqlx::query_as(
        "WITH candidates AS (
            SELECT w.id, w.payload_json::jsonb AS task
            FROM public.work_items w WHERE w.store_id=$1 AND w.status='running'
              AND w.kind='invoke_agent' AND w.id NOT LIKE 'auto-contract-output-retry:%'
        ), attempts AS (
            SELECT c.id, a.identity, a.facts->>'lifecycle_status' AS state,
              (a.facts->>'id'=a.identity AND a.facts->>'stage_execution_id'=c.task->>'stage_execution_id'
               AND CASE WHEN a.facts->>'lifecycle_status'='running'
                 THEN r.facts->>'id'=a.identity AND r.facts->>'status'='running'
                     AND r.facts->'stage_execution_id'=a.facts->'stage_execution_id'
                 ELSE r.identity IS NULL END) IS TRUE AS valid
            FROM candidates c
            LEFT JOIN public.publication_guards a ON a.store_id=$1 AND a.relation='control_agent_executions'
               AND a.identity=c.task->'p058_claimed'->>'agent_execution_id'
            LEFT JOIN public.publication_guards r ON r.store_id=$1 AND r.identity=a.identity AND r.relation='agent_executions'
            WHERE c.task->'p058_claimed'->>'agent_execution_id' IS NOT NULL
        )
        SELECT EXISTS(SELECT 1 FROM attempts WHERE state IN ('completed','failed')),
          NOT EXISTS(SELECT 1 FROM attempts WHERE NOT valid OR state IS NULL)
        FROM public.session_stores s JOIN public.execution_frontiers f USING(store_id)
        WHERE s.store_id=$1 AND s.import_sha256=$2 AND f.applied_seq>=$3
          AND CURRENT_SETTING('synchronous_commit')='on'
          AND NOT EXISTS(SELECT 1 FROM public.publication_guards q
              WHERE q.store_id=$1 AND q.relation='review_source_quarantine')")
        .bind(&store.id).bind(&store.digest).bind(store.execution_confirmed())
        .fetch_one(&store.pg)).await?;
    ensure!(valid, "invoke_recovery_owner_missing");
    Ok(active)
}

/// Targeted retries may retire or reference a retry authority. They must use
/// the transaction that also checks and updates that authority.
pub(crate) async fn eligible(tx: &mut Tx, run: &str, stage: &str, payload: &str) -> Result<bool> {
    let source: Value = serde_json::from_str(payload)?;
    if source.get("targeted_retry").is_some()
        || source["retry_authority_id"].is_string()
        || source["target_stage_execution_id"].is_string()
    {
        return Ok(false);
    }
    ensure!(
        source["stage_execution_id"] == stage && source["run_id"] == run,
        "completion_source_scope_changed"
    );
    if let Some(top) = source["source_agent_execution_id"].as_str() {
        ensure!(
            source["p058_claimed"]["agent_execution_id"] == top,
            "advance_run_source_agent_mismatch"
        );
    }
    let ordinary: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (
            SELECT 1 FROM public.publication_guards
            WHERE store_id=$1 AND relation='retry_stage_execution_authorities'
              AND facts->>'run_id'=$2 AND facts->>'target_stage_execution_id'=$3
              AND facts->>'authority_state'='active')",
    )
    .bind(&tx.id)
    .bind(run)
    .bind(stage)
    .fetch_one(&mut *tx.pg)
    .await?;
    Ok(ordinary)
}

pub(crate) fn advance(run: &str, work: &str) -> String {
    post_invoke_advance_payload(
        run,
        "invoke_agent_completed",
        "completed_invoke_work_item_id",
        work,
    )
    .to_string()
}

pub(crate) struct StagedPublication<'a> {
    pub generation: i64,
    pub lease_until_ms: i64,
    pub candidate: &'a crate::review_storage::candidates::PreparedCandidate,
    pub attempt: i64,
    pub payload: &'a str,
}

/// The run is still locked and the candidate row was updated conditionally
/// by this transaction. Never expose a generation without the event,
/// completion receipt and exactly one continuation. Conflicts roll back all
/// staged rows. Replays are resolved under the run lock before staging.
pub(crate) async fn finish(
    tx: &mut Tx,
    work: &str,
    agent: &str,
    run: &str,
    staged: StagedPublication<'_>,
) -> Result<()> {
    let advance_payload = advance(run, work);
    let receipt_id = uuid::Uuid::new_v4().simple().to_string();
    // Both MAX queries need a new statement snapshot after waiting for
    // prior allocators to commit. Keep the same lock through COMMIT.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,2))")
        .bind(&tx.id)
        .execute(&mut *tx.pg)
        .await?;
    let now = chrono::Utc::now();
    ensure!(
        staged.lease_until_ms > now.timestamp_millis(),
        crate::review_storage::StorageError::CandidateExpired
    );
    sqlx::query(
        "WITH accepted AS (
            INSERT INTO public.publication_acceptances
                (store_id,event_id,run_id,generation,candidate_id,manifest_hash,
                 request_hash,receipt_json,route_epoch,accepted_at_ms)
            SELECT $1,(SELECT COALESCE(MAX(event_id),0)+1 FROM public.publication_acceptances WHERE store_id=$1),
                   $4,$8,$9,$10,$11,
                   JSONB_BUILD_OBJECT('schema_version',1,'run_id',$4::text,'generation',$8::bigint,
                       'candidate_id',$9::text,'manifest_hash',$10::text,'accepted_at_ms',$13::bigint)::text,
                   $12,$13
            RETURNING store_id,run_id,generation
        ), finished AS (
            UPDATE public.work_items w SET status='completed',completed_at=NULL
            FROM public.publication_settlements z JOIN accepted a USING(store_id,run_id,generation)
            WHERE w.store_id=$1 AND w.id=$2 AND w.run_id=$4 AND w.kind='invoke_agent'
              AND w.status='running' AND w.attempt_count>0
              AND w.attempt_count=$14 AND w.payload_json=$15
              AND w.payload_json::JSONB->'p058_claimed'->>'agent_execution_id'=$3
              AND w.payload_json::JSONB->>'workflow_output_execution'=$3
              AND w.payload_json::JSONB->>'run_id'=w.run_id
              AND z.store_id=w.store_id AND z.run_id=w.run_id AND z.agent_execution_id=$3
              AND z.terminal->'claim'->>'source_work_item_id'=w.id
              AND z.terminal->'claim'->>'run_id'=w.run_id
              AND z.terminal->'claim'->>'agent_execution_id'=z.agent_execution_id
              AND z.terminal->'claim'->>'owner_kind'='stage_execution'
              AND z.terminal->'claim'->>'owner_id'=w.payload_json::JSONB->>'stage_execution_id'
              AND z.terminal->'claim'->>'stage_execution_id'=w.payload_json::JSONB->>'stage_execution_id'
              AND z.terminal->'facts'->>'agent_execution_id'=z.agent_execution_id
              AND z.terminal->'facts'->'valid_required_outputs'='true'::JSONB
              AND z.terminal->'facts'->>'output_settlement' IN (
                  'valid_outputs_from_completed_execution','valid_outputs_from_failed_execution',
                  'valid_outputs_from_repair')
            RETURNING w.store_id,w.id,w.attempt_count,w.kind,w.run_id,w.stage_id,w.queue_rowid,w.payload_json
        ), receipt AS (
            INSERT INTO public.work_item_completions
                (store_id,work_item_id,attempt_count,kind,run_id,stage_id,agent_execution_id,completed_at,receipt_id)
            SELECT store_id,id,attempt_count,kind,run_id,stage_id,$3,$5,$6 FROM finished
            RETURNING work_item_id,attempt_count,kind,run_id,stage_id,agent_execution_id,completed_at,receipt_id
        ), continuation AS (
            INSERT INTO public.work_items
                (store_id,id,kind,payload_json,status,run_id,created_at,scheduled_at,attempt_count,worktree_access_mode,queue_rowid)
            SELECT $1,'advance-after-invoke:' || work_item_id,'advance_run',$7,'pending',run_id,
                   completed_at,completed_at,0,'none',
                   (SELECT GREATEST(4611686018427387904,COALESCE(MAX(queue_rowid),0)+1) FROM public.work_items WHERE store_id=$1)
            FROM receipt RETURNING queue_rowid
        )
        SELECT r.receipt_id
        FROM finished f CROSS JOIN receipt r CROSS JOIN continuation c"
    )
    .bind(&tx.id).bind(work).bind(agent).bind(run).bind(now.to_rfc3339())
    .bind(&receipt_id).bind(&advance_payload)
    .bind(staged.generation).bind(&staged.candidate.candidate_id)
    .bind(&staged.candidate.manifest_hash).bind(&staged.candidate.request_hash)
    .bind(staged.candidate.route_epoch).bind(now.timestamp_millis())
    .bind(staged.attempt).bind(staged.payload)
    .fetch_one(&mut *tx.pg).await.context("finish_publication_attempt")?;
    Ok(())
}
