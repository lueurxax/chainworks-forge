//! Durable facts for targeted proposal repair admission and telemetry.

pub mod catalog;

use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use domain::ids::RunId;
use serde::Serialize;
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(Debug, FromRow)]
pub struct Policy {
    pub revision: i64,
    pub enabled: bool,
    pub gate_receipt: Option<String>,
    pub gate_sha256: Option<String>,
    pub trial_receipt: Option<String>,
    pub trial_sha256: Option<String>,
}

pub async fn policy(conn: &mut PgConnection) -> Result<Policy> {
    Ok(sqlx::query_as(
        "SELECT revision,enabled=1 AS enabled,gate_receipt,gate_sha256,trial_receipt,trial_sha256
         FROM p114_rollout_policies ORDER BY revision DESC LIMIT 1",
    )
    .fetch_one(conn)
    .await?)
}

pub struct AuthenticatedReceipts<'a> {
    pub gate: (&'a str, &'a str),
    pub trial: (&'a str, &'a str),
}

pub async fn append_policy_tx(
    conn: &mut PgConnection,
    expected: i64,
    actor: &str,
    now: DateTime<Utc>,
    receipts: Option<AuthenticatedReceipts<'_>>,
) -> Result<i64> {
    let (gate_receipt, gate_sha256, trial_receipt, trial_sha256) =
        receipts.as_ref().map_or((None, None, None, None), |r| {
            (
                Some(r.gate.0),
                Some(r.gate.1),
                Some(r.trial.0),
                Some(r.trial.1),
            )
        });
    let revision: Option<i64> = sqlx::query_scalar(
        "INSERT INTO p114_rollout_policies
            (revision,enabled,actor,changed_at,gate_receipt,gate_sha256,trial_receipt,trial_sha256)
         SELECT revision+1,$1,$2,$3,$4,$5,$6,$7 FROM p114_rollout_policies
         WHERE revision=(SELECT MAX(revision) FROM p114_rollout_policies) AND revision=$8
         RETURNING revision",
    )
    .bind(i64::from(receipts.is_some()))
    .bind(actor)
    .bind(now)
    .bind(gate_receipt)
    .bind(gate_sha256)
    .bind(trial_receipt)
    .bind(trial_sha256)
    .bind(expected)
    .fetch_optional(conn)
    .await?;
    revision.ok_or_else(|| anyhow::anyhow!("p114_admission_revision_conflict"))
}

#[derive(Clone, Debug, FromRow, serde::Deserialize, PartialEq, Eq)]
pub struct Admission {
    pub enable_revision: i64,
    pub mode: String,
    pub status: String,
    pub reasons_json: String,
    pub workflow_sha256: String,
    pub catalog_sha256: String,
}

impl Admission {
    pub fn released(&self) -> bool {
        self.mode == "targeted_v1" && self.status == "pass"
    }
}

pub async fn insert_admission_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    record: &Admission,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO p114_run_admissions
          (run_id,enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(run_id.to_string())
    .bind(record.enable_revision)
    .bind(&record.mode)
    .bind(&record.status)
    .bind(&record.reasons_json)
    .bind(&record.workflow_sha256)
    .bind(&record.catalog_sha256)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn admission(pool: &PgPool, run_id: RunId) -> Result<Option<Admission>> {
    if let Some(owner) = crate::session_store::operator_owner(pool).await? {
        crate::session_store::authority::native::wait_confirmed(&owner).await?;
        return super::command_journal::postgres::by_key(
            &owner, "control_p114_run_admissions", &run_id.to_string(),
        ).await;
    }
    Ok(sqlx::query_as(
        "SELECT enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256
         FROM p114_run_admissions WHERE run_id=$1",
    )
    .bind(run_id.to_string())
    .fetch_optional(pool)
    .await?)
}

pub async fn record_author_call_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    agent_execution_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT base.run_id::text AS run_id, base.agent_execution_id::text AS agent_execution_id, base.sent_at::text AS sent_at FROM (SELECT r.run_id,a.id,$3 FROM p114_run_admissions r
         JOIN stage_executions s ON s.run_id=r.run_id
         JOIN agent_executions a ON a.stage_execution_id=s.id AND a.agent_id='proposal_writer'
         WHERE r.run_id=$1 AND a.id=$2 AND r.mode='targeted_v1') AS base(run_id,agent_execution_id,sent_at)
)
INSERT INTO p114_author_calls (run_id,agent_execution_id,sent_at)
    SELECT excluded.run_id,excluded.agent_execution_id,excluded.sent_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM p114_author_calls WHERE (p114_author_calls.run_id=excluded.run_id AND p114_author_calls.agent_execution_id=excluded.agent_execution_id))",
    )
    .bind(run_id.to_string())
    .bind(agent_execution_id)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn record_hold_tx(
    conn: &mut PgConnection,
    run_id: RunId,
    operation_id: &str,
    reason: &'static str,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS run_id, ($2)::text AS operation_id, ($3)::text AS reason, ($4)::text AS recorded_at
)
INSERT INTO p114_runtime_holds (run_id,operation_id,reason,recorded_at)
    SELECT excluded.run_id,excluded.operation_id,excluded.reason,excluded.recorded_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM p114_runtime_holds WHERE (p114_runtime_holds.run_id=excluded.run_id AND p114_runtime_holds.operation_id=excluded.operation_id AND p114_runtime_holds.reason=excluded.reason))",
    )
    .bind(run_id.to_string())
    .bind(operation_id)
    .bind(reason)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(PartialEq, Eq, FromRow)]
pub struct CheckerCost {
    pub source_sha256: String,
    pub category: String,
    pub duration_ms: i64,
}

pub async fn record_checker_cost_tx(
    conn: &mut PgConnection,
    receipt_id: &str,
    cost: &CheckerCost,
    now: DateTime<Utc>,
    actor: &str,
) -> Result<()> {
    let inserted = sqlx::query(
        "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS receipt_id, ($2)::text AS source_sha256, ($3)::text AS category, ($4)::bigint AS duration_ms, ($5)::text AS recorded_at, ($6)::text AS actor
)
INSERT INTO p114_checker_costs (receipt_id,source_sha256,category,duration_ms,recorded_at,actor)
    SELECT excluded.receipt_id,excluded.source_sha256,excluded.category,excluded.duration_ms,excluded.recorded_at,excluded.actor FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM p114_checker_costs WHERE (p114_checker_costs.receipt_id=excluded.receipt_id))",
    )
    .bind(receipt_id)
    .bind(&cost.source_sha256)
    .bind(&cost.category)
    .bind(cost.duration_ms)
    .bind(now)
    .bind(actor)
    .execute(&mut *conn)
    .await?;
    if inserted.rows_affected() == 0 {
        let existing: CheckerCost = sqlx::query_as(
            "SELECT source_sha256,category,duration_ms FROM p114_checker_costs WHERE receipt_id=$1",
        )
        .bind(receipt_id)
        .fetch_one(conn)
        .await?;
        ensure!(existing == *cost, "p114_checker_cost_receipt_conflict");
    }
    Ok(())
}

#[derive(Debug, Serialize, FromRow, PartialEq, Eq)]
pub struct Metrics {
    pub p114_targeted_repair_admissions_total: i64,
    pub p114_author_calls_total: i64,
    pub p114_repair_attempts_total: i64,
    pub p114_recovery_reuses_total: i64,
    pub p114_bundle_publications_total: i64,
    pub p114_hold_total: i64,
    pub p114_end_to_end_duration_ms: i64,
    pub p114_checker_development_and_maintenance_duration_ms: i64,
}

/// Sum metrics over admitted history, or over one run. Engineering time is
/// collected separately and is only included in the global operator readback.
pub async fn metrics(pool: &PgPool, run_id: Option<RunId>) -> Result<Metrics> {
    Ok(sqlx::query_as(
        "WITH requested AS (
            SELECT run_id,mode FROM p114_run_admissions WHERE ($1::text IS NULL OR run_id=$1)
         ), targeted AS (
            SELECT run_id FROM requested WHERE mode='targeted_v1'
         ), published AS (
            SELECT v.run_id,v.generation,MAX(COALESCE(f.published_at,g.created_at)) AS published_at
            FROM workflow_output_versions v
            JOIN workflow_output_generations g USING(run_id,generation)
            JOIN targeted t USING(run_id)
            LEFT JOIN p114_native_file_bundles f USING(run_id,generation)
            WHERE v.name IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage')
              AND (f.run_id IS NULL OR f.published_at IS NOT NULL)
            AND g.agent_execution_id IS NOT NULL GROUP BY v.run_id,v.generation HAVING COUNT(*)=3
         ), completion AS (
            SELECT p.run_id,MAX(p.published_at) AS published_at FROM published p GROUP BY p.run_id
         )
         SELECT
            (SELECT COUNT(*) FROM targeted) AS p114_targeted_repair_admissions_total,
            (SELECT COUNT(*) FROM review_provider_calls c JOIN targeted USING(run_id)
               JOIN agent_executions author ON author.id=c.agent_execution_id
               WHERE author.agent_id='proposal_writer' AND c.send_state IN ('sent','unknown')) +
            (SELECT COUNT(*) FROM p114_author_calls legacy JOIN targeted USING(run_id)
               WHERE NOT EXISTS (SELECT 1 FROM review_provider_calls c
                 WHERE c.run_id=legacy.run_id AND c.agent_execution_id=legacy.agent_execution_id))
                AS p114_author_calls_total,
            (SELECT COUNT(*) FROM workflow_proposal_draft_attempts a JOIN targeted t USING(run_id)
             WHERE a.outcome<>'reserved' OR EXISTS (
                 SELECT 1 FROM workflow_proposal_draft_dispatches d WHERE d.grant_id=a.grant_id
             )) AS p114_repair_attempts_total,
            (SELECT COUNT(*) FROM (
                SELECT run_id,agent_execution_id
                FROM workflow_output_recovery_sources JOIN targeted USING(run_id)
                UNION SELECT run_id,agent_execution_id
                FROM workflow_proposal_draft_successors JOIN targeted USING(run_id)
             )) AS p114_recovery_reuses_total,
            (SELECT COUNT(*) FROM published) AS p114_bundle_publications_total,
            (SELECT COUNT(*) FROM requested WHERE mode='hold') +
            (SELECT COUNT(*) FROM p114_runtime_holds WHERE ($1::text IS NULL OR run_id=$1))
                AS p114_hold_total,
            (SELECT COALESCE(SUM(GREATEST(0,CAST(ROUND((extract(epoch FROM c.published_at::timestamptz)
                  - extract(epoch FROM r.started_at::timestamptz))*1000) AS BIGINT)))::bigint,0)
              FROM completion c JOIN runs r ON r.id=c.run_id)
                AS p114_end_to_end_duration_ms,
            (SELECT COALESCE(SUM(duration_ms)::bigint,0) FROM p114_checker_costs WHERE $1::text IS NULL)
                AS p114_checker_development_and_maintenance_duration_ms",
    )
    .bind(run_id.map(|id| id.to_string()))
    .fetch_one(pool)
    .await?)
}
