//! Native versioned Git push recovery. The remote is read before acquiring the
//! writer. The original task, grant, manifest and lease are checked again under
//! that writer before the two workflow outputs and the disposition can commit.
use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::repos::{agent_executions, side_effects, stages, work_items, workflow_outputs};
use domain::agent::AgentStatus;
use domain::ids::{RunId, StageExecutionId};
use domain::provider::InvokeAgentCapacityConfig;
use domain::side_effect::{EffectKind, SideEffect, SideEffectId, SideEffectStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

use super::git::{valid_oid, GitPushReceipt, PushReceiver, ReleaseManifest};
use super::record_evidence::{self, Evidence};
use crate::executor::BackgroundExecutor;

#[derive(Debug, thiserror::Error)]
#[error("requires_effect_reconciliation: verify the Git receiver and use effects.clear_after_manual_verification")]
pub struct GitReconciliationRequired;

#[derive(Serialize, Deserialize)]
pub(crate) struct PushIntent {
    pub root: String,
    pub branch: String,
    pub commit_sha: String,
    pub receiver_sha256: String,
    pub manifest_effect_id: SideEffectId,
    pub approval_id: Option<String>,
    pub generation: i64,
}

/// A manual release is bound to the latest grant for this exact current
/// stage attempt. Ordinary automatic stages have no human grant.
pub(crate) async fn approval(
    conn: &mut PgConnection,
    run: RunId,
    stage: StageExecutionId,
) -> Result<Option<String>> {
    let (manual, grant): (bool, Option<String>) = sqlx::query_as(
        "SELECT COALESCE(s.stage_type='manual_gate',false),
                (SELECT p.id FROM approvals p JOIN workflow_gate_approval_attempts g ON g.approval_id=p.id
                 WHERE g.stage_execution_id=s.id AND p.run_id=r.id AND p.stage_id=s.stage_id
                   AND p.decision='granted' AND p.decided_at IS NOT NULL AND p.rowid=(
                     SELECT MAX(n.rowid) FROM approvals n WHERE n.run_id=r.id AND n.stage_id=s.stage_id))
         FROM stage_executions s JOIN runs r ON r.id=s.run_id AND r.current_state=s.stage_id
         WHERE s.id=$1 AND s.run_id=$2 AND s.status='running' AND s.completed_at IS NULL
           AND r.cancellation_requested_at IS NULL AND r.status IN ('waiting_approval','running')
           AND s.rowid=(SELECT MAX(n.rowid) FROM stage_executions n WHERE n.run_id=r.id AND n.stage_id=s.stage_id)"
    ).bind(stage.to_string()).bind(run.to_string()).fetch_one(conn).await?;
    ensure!(
        !manual || grant.is_some(),
        "original release approval is unavailable"
    );
    Ok(grant)
}

#[derive(Deserialize)]
struct Task {
    task_inputs: Vec<String>,
    task_outputs: Vec<String>,
    task_index: usize,
    total_tasks: usize,
}

struct Basis {
    intent: PushIntent,
    manifest: Evidence,
    item: String,
    task: Task,
    attempt: String,
}

async fn basis(conn: &mut PgConnection, effect: &SideEffect) -> Result<Basis> {
    ensure!(
        effect.effect_kind == EffectKind::GitPush
            && effect.external_write_attempted
            && effect.external_write_started_at.is_some(),
        "push was never dispatched"
    );
    let expected: Value = serde_json::from_str(
        effect
            .expected_evidence_json
            .as_deref()
            .context("missing intent")?,
    )?;
    ensure!(
        expected["schema_version"] == record_evidence::SCHEMA
            && expected["output_name"] == "git_push_receipt",
        "invalid Git push intent"
    );
    let request = &expected["request"];
    let intent: PushIntent =
        serde_json::from_value(request.clone()).context("no frozen push receiver")?;
    let agent = effect
        .agent_execution_id
        .context("missing original execution")?;
    let (item, payload, stage): (String,String,String) = sqlx::query_as(
        "SELECT w.id,w.payload_json,s.stage_id FROM artifact_source_generation_claims c
         JOIN work_items w ON w.id=c.source_work_item_id AND w.run_id=c.run_id
         JOIN stage_executions s ON s.id=c.stage_execution_id AND s.run_id=c.run_id
         JOIN runs r ON r.id=c.run_id AND r.worktree_root=$1 AND COALESCE(r.target_branch,
             forge.field(r.delivery_configuration_json,'$.target_branch'))=$2
         WHERE c.run_id=$3 AND c.stage_execution_id=$4 AND c.agent_execution_id=$5
           AND c.owner_kind='stage_execution' AND c.owner_id=s.id AND c.claim_state='active'
           AND c.closed_at IS NULL AND c.superseding_work_item_id IS NULL
           AND w.kind='invoke_agent' AND w.status='running'
           AND forge.field(w.payload_json,'$.agent_id')='commit_and_push_to_github'
           AND forge.field(w.payload_json,'$.workflow_output_execution')=c.agent_execution_id
           AND forge.field(r.workflow_snapshot_json,'$.workflow.execution.artifact_transport')='versioned_api'"
    ).bind(&intent.root).bind(&intent.branch).bind(effect.run_id.to_string())
      .bind(effect.stage_execution_id.to_string()).bind(agent.to_string()).fetch_one(&mut *conn).await?;
    ensure!(
        valid_oid(&intent.commit_sha)
            && effect.target_key == format!("refs/heads/{}", intent.branch)
            && intent.receiver_sha256.len() == 64
            && intent
                .receiver_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
            && effect.idempotency_key
                == record_evidence::effect_key(
                    effect.run_id,
                    &stage,
                    &EffectKind::GitPush,
                    &effect.target_key
                )?
            && intent.approval_id
                == approval(conn, effect.run_id, effect.stage_execution_id).await?,
        "Git push target or grant changed"
    );
    let task: Task = serde_json::from_str(&payload)?;
    ensure!(
        task.task_index < task.total_tasks
            && task.task_outputs.iter().any(|s| s == "release_manifest")
            && task.task_outputs.iter().any(|s| s == "git_push_receipt"),
        "unknown original output declaration"
    );
    workflow_outputs::verify_dispatch_basis(
        conn,
        effect.run_id,
        &effect.stage_execution_id.to_string(),
        &agent.to_string(),
        intent.generation,
        &task.task_inputs,
    )
    .await?;
    let mut hashes = BTreeMap::new();
    for name in &task.task_inputs {
        let v = workflow_outputs::read_at_conn(conn, effect.run_id, name, intent.generation)
            .await?
            .context("missing original input")?;
        hashes.insert(name, v.sha256);
    }
    ensure!(
        effect.request_fingerprint
            == db::evidence_spool::sha256_hex(&serde_json::to_vec(&(request, &hashes))?),
        "push intent differs from frozen input fingerprints"
    );
    let first = side_effects::find_by_id_conn(conn, &intent.manifest_effect_id)
        .await?
        .context("missing private manifest")?;
    let same_execution = first.stage_execution_id == effect.stage_execution_id
        && first.agent_execution_id == effect.agent_execution_id;
    let bound_retry = if same_execution { false } else {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM native_release_effect_basis b
           JOIN stage_executions original ON original.id=$1 AND original.run_id=$2
           JOIN stage_executions retry ON retry.id=$3 AND retry.run_id=original.run_id AND retry.stage_id=original.stage_id
           WHERE b.effect_id=$4 AND b.first_effect_id=$5)")
           .bind(first.stage_execution_id.to_string()).bind(effect.run_id.to_string())
           .bind(effect.stage_execution_id.to_string()).bind(effect.id.as_ref()).bind(first.id.as_ref())
           .fetch_one(&mut *conn).await?
    };
    ensure!(
        first.status == SideEffectStatus::Settled && first.run_id == effect.run_id
            && (same_execution || bound_retry) && first.effect_kind == EffectKind::GitCommit,
        "private manifest is not bound to this push invocation"
    );
    let manifest = record_evidence::verified_conn(conn, &first).await?;
    let commit: ReleaseManifest = serde_json::from_str(&manifest.content)?;
    ensure!(
        commit.commit_sha == intent.commit_sha
            && commit.branch == intent.branch
            && commit.remote == "origin",
        "private manifest does not confirm the push target"
    );
    let attempt: String = sqlx::query_scalar(
        "SELECT MIN(id) FROM side_effect_attempts WHERE side_effect_id=$1
        HAVING COUNT(*)=1 AND MIN(attempt_kind)='initial' AND MIN(owner_instance_id)=$2",
    )
    .bind(effect.id.as_ref())
    .bind(effect.owner_instance_id.as_deref())
    .fetch_one(conn)
    .await?;
    Ok(Basis {
        intent,
        manifest,
        item,
        task,
        attempt,
    })
}

/// The proof can only be constructed by a read of the frozen push receiver.
pub struct ReceiverCheck {
    pub report: Value,
    verified_fingerprint: Option<String>,
}

pub async fn observe(pool: &PgPool, effect: &SideEffect) -> ReceiverCheck {
    let mut report = json!({"status":"unavailable","expected_ref":effect.target_key});
    let result: Result<bool> = async {
        let basis = basis(&mut *pool.acquire().await?, effect).await?;
        report["expected_commit"] = json!(basis.intent.commit_sha);
        let receiver = PushReceiver::resolve(&basis.intent.root).await?;
        if receiver.fingerprint() != basis.intent.receiver_sha256 {
            report["status"] = json!("mismatch");
            report["reason"] = json!("receiver_identity_changed");
            return Ok(false);
        }
        let oid = receiver
            .advertised(&basis.intent.root, &effect.target_key)
            .await?;
        let matched = oid.as_deref() == Some(&basis.intent.commit_sha);
        report["observed_ref"] = if oid.is_some() {
            json!(effect.target_key)
        } else {
            Value::Null
        };
        report["observed_commit"] = json!(oid);
        report["status"] = json!(if matched { "verified" } else { "mismatch" });
        Ok(matched)
    }
    .await;
    if result.is_err() {
        report["reason"] = json!("receiver_or_original_dispatch_unavailable");
    }
    ReceiverCheck {
        report,
        verified_fingerprint: matches!(result, Ok(true))
            .then(|| effect.request_fingerprint.clone()),
    }
}

/// A single write unit records the operator decision, the canonical receipt
/// and release manifest, and normal workflow continuation. Same-disposition
/// replay is handled before examining a potentially moved or offline receiver.
pub async fn clear_tx(
    tx: &mut db::writer::QueuedTransaction,
    effect_id: &SideEffectId,
    check: &ReceiverCheck,
    disposition: &str,
    decision_json: &str,
    hash: &str,
    principal: &str,
) -> Result<(bool, Value)> {
    let effect = side_effects::find_by_id_conn(tx, effect_id)
        .await?
        .context("missing Git push")?;
    if let Some((id,status,previous,previous_hash)) = sqlx::query_as::<_,(String,String,Option<String>,Option<String>)>(
        "SELECT side_effect_id,settlement_status,decision_json,decision_json_hash FROM side_effect_settlements WHERE disposition_id=$1"
    ).bind(disposition).fetch_optional(&mut ***tx).await? {
        ensure!(id==effect.id.as_ref() && status=="reconciled" && effect.status==SideEffectStatus::Reconciled
            && previous.as_deref()==Some(decision_json) && previous_hash.as_deref()==Some(hash),
            "disposition_payload_mismatch");
        return Ok((false, record_evidence::verified_conn(tx,&effect).await?.metadata()));
    }
    ensure!(
        check.verified_fingerprint.as_deref() == Some(&effect.request_fingerprint),
        "receiver did not verify original push"
    );
    let basis = basis(tx, &effect).await?;
    ensure!(
        work_items::is_current_invoke_agent_attempt_tx(
            tx,
            &basis.item,
            effect
                .agent_execution_id
                .context("missing original attempt")?
        )
        .await?,
        "original invocation authority is inactive"
    );
    let intent = &basis.intent;
    let decision: Value = serde_json::from_str(decision_json)?;
    ensure!(
        matches!(
            decision["decision"].as_str(),
            Some("manual_verified" | "reconciled" | "cleared")
        ) && decision["effect_id"] == effect.id.as_ref()
            && decision["verified_ref"] == effect.target_key
            && decision["verified_commit"] == intent.commit_sha,
        "operator decision does not bind verified ref and commit"
    );
    let now = Utc::now();
    // Fence a crashed executor even when startup ran before its lease expired. An
    // operator's conflict or unrecoverable is not final and is replaced below.
    let eligible = sqlx::query("UPDATE side_effects SET status='needs_reconciliation' WHERE id=$1 AND
        (status IN ('needs_reconciliation','conflict','unrecoverable') OR (status IN ('executing','externally_observed')
         AND (lease_expires_at::timestamptz)<=($2::timestamptz))) AND external_write_attempted=1 AND settlement_txn_id IS NULL
         AND NOT EXISTS(SELECT 1 FROM side_effect_settlements z WHERE z.side_effect_id=side_effects.id AND z.settlement_status NOT IN ('conflict','unrecoverable'))")
        .bind(effect.id.as_ref()).bind(now.to_rfc3339()).execute(&mut ***tx).await?.rows_affected();
    ensure!(eligible == 1, "Git push still owned or already disposed");
    let content = serde_json::to_string_pretty(&GitPushReceipt {
        commit_sha: intent.commit_sha.clone(),
        branch: intent.branch.clone(),
        remote: "origin".into(),
        status: "success".into(),
        failure_reason: None,
        timestamp: now,
    })?;
    let agent = effect
        .agent_execution_id
        .context("missing push execution")?;
    let mut receipt = Evidence {
        schema_version: record_evidence::SCHEMA.into(),
        run_id: effect.run_id,
        stage_execution_id: effect.stage_execution_id,
        agent_execution_id: agent,
        effect_id: effect.id.clone(),
        effect_kind: EffectKind::GitPush,
        fingerprint: effect.request_fingerprint.clone(),
        output_name: "git_push_receipt".into(),
        sha256: db::evidence_spool::sha256_hex(content.as_bytes()),
        content,
        accepted_generation: None,
    };
    let values = BTreeMap::from([
        (basis.manifest.output_name, basis.manifest.content),
        (receipt.output_name.clone(), receipt.content.clone()),
    ]);
    let req = workflow_outputs::CommitOutputs {
        run_id: effect.run_id,
        stage_execution_id: &effect.stage_execution_id.to_string(),
        agent_execution_id: Some(&agent.to_string()),
        expected_generation: intent.generation,
        idempotency_key: &format!("release:{}", effect.id),
        inputs: &basis.task.task_inputs,
        outputs: &values,
    };
    let generation = workflow_outputs::commit_tx(tx, &req).await?;
    record_evidence::index_release_outputs(tx, &req, generation).await?;
    receipt.accepted_generation = Some(generation);
    let meta = receipt.metadata();
    let artifact:String=sqlx::query_scalar("SELECT id FROM artifacts WHERE run_id=$1 AND agent_execution_id=$2 AND name='git_push_receipt' AND file_path=$3 AND checksum_sha256=$4")
        .bind(effect.run_id.to_string()).bind(agent.to_string()).bind(meta["resource"].as_str()).bind(&receipt.sha256).fetch_one(&mut ***tx).await?;
    finish_verified_tx(
        tx, &effect, agent, &basis.item, &basis.attempt,
        basis.task.task_index + 1 == basis.task.total_tasks, artifact, receipt,
        disposition, decision_json, hash, principal,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_verified_tx(
    tx: &mut db::writer::QueuedTransaction,
    effect: &SideEffect,
    agent: domain::ids::AgentExecutionId,
    item: &str,
    attempt: &str,
    last_task: bool,
    artifact: String,
    receipt: Evidence,
    disposition: &str,
    decision_json: &str,
    hash: &str,
    principal: &str,
) -> Result<(bool, Value)> {
    let now = Utc::now();
    let meta = receipt.metadata();
    let applied = side_effects::apply_operator_disposition_tx(
        tx,
        &effect.id,
        SideEffectStatus::Reconciled,
        "mcp_operator",
        disposition,
        decision_json,
        hash,
        principal,
        now,
    )
    .await?;
    ensure!(
        applied == side_effects::DispositionOutcome::Applied,
        "native release already disposed"
    );
    let summary = serde_json::to_string(&receipt)?;
    sqlx::query("UPDATE side_effects SET observed_evidence_summary_json=$1,settlement_txn_id=$2,last_error_kind=NULL,last_error=NULL WHERE id=$3")
        .bind(&summary).bind(uuid::Uuid::new_v4().to_string()).bind(effect.id.as_ref()).execute(&mut ***tx).await?;
    sqlx::query("UPDATE side_effect_settlements SET receipt_artifact_id=$1,settlement_attempt_id=$2 WHERE disposition_id=$3")
        .bind(artifact).bind(attempt).bind(disposition).execute(&mut ***tx).await?;
    // Preserve a previously recorded process failure if the receiver established
    // success later. The operator settlement describes the external outcome.
    sqlx::query("UPDATE side_effect_attempts SET completed_at=COALESCE(completed_at,$1),exit_status=COALESCE(exit_status,'unknown'),
        observed_evidence_summary_json=$2 WHERE id=$3 AND side_effect_id=$4")
        .bind(now.to_rfc3339()).bind(&summary).bind(attempt).bind(effect.id.as_ref()).execute(&mut ***tx).await?;
    agent_executions::update_completed_tx(tx, agent, AgentStatus::Completed, now).await?;
    BackgroundExecutor::mark_release_agent_outputs_valid_tx(tx, agent, now).await?;
    if last_task {
        stages::settle_tx(
            tx,
            effect.stage_execution_id,
            domain::stage::StageSettlementKind::Completed,
            now,
        )
        .await?;
    }
    work_items::complete_attempt_tx(tx, item, Some(agent), &InvokeAgentCapacityConfig::default())
        .await?;
    Ok((true, meta))
}
