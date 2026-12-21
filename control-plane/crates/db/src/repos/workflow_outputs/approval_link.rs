//! Private identity election for the trusted quality-gate approval producer.
//! Keeping the first random identity/time makes preparation retryable without
//! treating a different output under an existing idempotency key as equivalent.
use anyhow::Result;
use domain::{
    approval::{Approval, ApprovalDecision},
    ids::{RunId, StageExecutionId},
    review_context::SourceReference,
};
use serde::Serialize;
use sqlx::{Row, PgConnection, PgPool};

use super::OutputError;
use crate::{evidence_spool::sha256_hex, writer::begin_repository_transaction};

const OPERATION: &str = "quality_gate_boundary_link_v1";
#[derive(Clone, Debug, Serialize)]
pub struct ApprovalLinkBasis {
    pub run_id: RunId,
    pub stage_execution_id: StageExecutionId,
    pub stage_id: String,
    pub status: SourceReference,
    pub request: SourceReference,
}
#[derive(Clone, Debug)]
pub struct ApprovalLinkIntent {
    pub approval: Approval,
    pub expected_generation: i64,
}
impl ApprovalLinkBasis {
    fn validate(&self, proposed: &Approval, expected_generation: i64) -> Result<()> {
        self.status.validate()?;
        self.request.validate()?;
        anyhow::ensure!(
            proposed.run_id == self.run_id
                && proposed.stage_id == self.stage_id
                && proposed.decision == ApprovalDecision::Requested
                && proposed.decided_at.is_none()
                && proposed.comment.is_none()
                && proposed.expires_at.is_none()
                && self.status.run_id == self.run_id
                && self.request.run_id == self.run_id
                && self.status.name == "blocker_boundary_status"
                && self.request.name == "blocker_boundary_approval_request"
                && expected_generation >= self.status.producing_generation
                && expected_generation >= self.request.producing_generation,
            OutputError::InvalidRequest
        );
        Ok(())
    }
}
async fn verify_exact_source(conn: &mut PgConnection, source: &SourceReference) -> Result<()> {
    let hash:Option<String>=sqlx::query_scalar("SELECT v.sha256 FROM workflow_output_versions v JOIN workflow_output_generations g USING(run_id,generation) WHERE v.run_id=$1 AND v.name=$2 AND v.generation=$3 AND g.agent_execution_id IS NULL")
        .bind(source.run_id.to_string()).bind(&source.name).bind(source.producing_generation).fetch_optional(conn).await?;
    anyhow::ensure!(
        hash.as_deref() == Some(source.source_sha256.as_str()),
        OutputError::GenerationConflict
    );
    Ok(())
}
async fn verify_current_source(
    conn: &mut PgConnection,
    source: &SourceReference,
    head: i64,
) -> Result<()> {
    let current:Option<(i64,String)>=sqlx::query_as("SELECT v.generation,v.sha256 FROM workflow_output_versions v WHERE v.run_id=$1 AND v.name=$2 AND v.generation<=$3 AND NOT EXISTS(SELECT 1 FROM workflow_output_absences a WHERE a.run_id=v.run_id AND a.name=v.name AND a.generation>v.generation AND a.generation<=$3) ORDER BY v.generation DESC LIMIT 1")
        .bind(source.run_id.to_string()).bind(&source.name).bind(head).fetch_optional(conn).await?;
    anyhow::ensure!(
        current == Some((source.producing_generation, source.source_sha256.clone())),
        OutputError::GenerationConflict
    );
    Ok(())
}

/// First-writer election is scoped to the exact run, stage attempt, operation
/// and accepted source basis. It stores metadata only, never an approval row.
pub async fn get_or_create(
    pool: &PgPool,
    basis: &ApprovalLinkBasis,
    expected_generation: i64,
    proposed: &Approval,
) -> Result<ApprovalLinkIntent> {
    basis.validate(proposed, expected_generation)?;
    let basis_json = serde_json::to_string(basis)?;
    let basis_sha256 = sha256_hex(basis_json.as_bytes());
    let key = format!("p094:{}:link", basis.stage_execution_id);
    let mut tx =
        begin_repository_transaction(pool, "workflow_outputs.approval_link_intent").await?;
    let prior=sqlx::query("SELECT basis_sha256,basis_json,expected_generation,approval_id,requested_at FROM workflow_output_approval_link_intents WHERE run_id=$1 AND stage_execution_id=$2 AND operation=$3")
        .bind(basis.run_id.to_string()).bind(basis.stage_execution_id.to_string()).bind(OPERATION).fetch_optional(&mut **tx).await?;
    if let Some(prior) = prior {
        anyhow::ensure!(
            prior.get::<String, _>("basis_sha256") == basis_sha256
                && prior.get::<String, _>("basis_json") == basis_json,
            OutputError::IdempotencyConflict
        );
        verify_exact_source(&mut tx, &basis.status).await?;
        verify_exact_source(&mut tx, &basis.request).await?;
        let mut approval = proposed.clone();
        approval.id = prior.get::<String, _>("approval_id").parse()?;
        approval.requested_at =
            chrono::DateTime::parse_from_rfc3339(&prior.get::<String, _>("requested_at"))?
                .with_timezone(&chrono::Utc);
        let intent = ApprovalLinkIntent {
            approval,
            expected_generation: prior.get("expected_generation"),
        };
        tx.commit().await?;
        super::publication::approval(pool, basis.run_id, &basis.stage_execution_id.to_string(),
            OPERATION, &intent.approval.id.to_string()).await?;
        return Ok(intent);
    }
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM runs r JOIN stage_executions s ON s.run_id=r.id WHERE r.id=$1 AND s.id=$2 AND s.stage_id=$3 AND s.stage_id=r.current_state AND s.status='pending' AND r.status IN ('running','waiting_approval') AND r.cancellation_requested_at IS NULL AND s.id=(SELECT id FROM stage_executions WHERE run_id=r.id AND stage_id=r.current_state ORDER BY iteration DESC,attempt_number DESC,started_at DESC,rowid DESC LIMIT 1))")
        .bind(basis.run_id.to_string()).bind(basis.stage_execution_id.to_string()).bind(&basis.stage_id).fetch_one(&mut **tx).await?;
    anyhow::ensure!(active, OutputError::Scope);
    let head: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(generation),0) FROM workflow_output_generations WHERE run_id=$1",
    )
    .bind(basis.run_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    anyhow::ensure!(expected_generation <= head, OutputError::GenerationConflict);
    verify_exact_source(&mut tx, &basis.status).await?;
    verify_exact_source(&mut tx, &basis.request).await?;
    verify_current_source(&mut tx, &basis.status, head).await?;
    verify_current_source(&mut tx, &basis.request, head).await?;
    sqlx::query("INSERT INTO workflow_output_approval_link_intents(run_id,stage_execution_id,operation,idempotency_key,basis_sha256,basis_json,expected_generation,approval_id,requested_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(basis.run_id.to_string()).bind(basis.stage_execution_id.to_string()).bind(OPERATION).bind(key)
        .bind(basis_sha256).bind(basis_json).bind(expected_generation).bind(proposed.id.to_string()).bind(proposed.requested_at.to_rfc3339())
        .execute(&mut **tx).await?;
    tx.commit().await?;
    Ok(ApprovalLinkIntent {
        approval: proposed.clone(),
        expected_generation,
    })
}
