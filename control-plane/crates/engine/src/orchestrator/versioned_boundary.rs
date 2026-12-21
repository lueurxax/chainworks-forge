//! P094 quality-gate evaluation and its human approval over accepted workflow records.
use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use db::repos::workflow_outputs::{self, CommitOutputs, OutputVersion};
use db::repos::{approvals, projections, runs, stages, work_items};
use db::work_item::{WorkItem, WorkItemKind, WorkItemStatus};
use domain::approval::{Approval, ApprovalDecision};
use domain::ids::{ApprovalId, RunId, StageExecutionId};
use domain::run::RunStatus;
use domain::stage::{StageExecution, StageSettlementKind, StageStatus};
use serde_json::{json, Value};
use sqlx::PgPool;

use super::Orchestrator;
use crate::quality_gate_boundary::BoundaryEvaluation;

const ASSESSMENT: &str = "quality_gate_blocker_assessment";
const STATUS: &str = "blocker_boundary_status";
const REQUEST: &str = "blocker_boundary_approval_request";

pub(super) async fn assessment_at(
    pool: &PgPool,
    run: RunId,
    frontier: i64,
) -> Result<Option<(String, Value)>> {
    let Some(record) = workflow_outputs::read_at(pool, run, ASSESSMENT, frontier).await? else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&record.content)?;
    ensure!(
        payload["schema_version"] == "quality_gate_blocker_assessment_v1"
            && record.agent_execution_id.is_some(),
        "P094: invalid accepted blocker assessment or producer"
    );
    Ok(Some((record.generation.to_string(), payload)))
}

pub(super) async fn system_output_at(
    pool: &PgPool,
    run: RunId,
    name: &str,
    frontier: i64,
) -> Result<Option<(OutputVersion, Value)>> {
    let Some(record) = workflow_outputs::read_at(pool, run, name, frontier).await? else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&record.content)?;
    ensure!(
        record.agent_execution_id.is_none() && payload["schema_version"] == format!("{name}_v1"),
        "P094: invalid {name} or non-system producer"
    );
    Ok(Some((record, payload)))
}

pub(super) fn approval_request(stage: &StageExecution, evaluation: &BoundaryEvaluation) -> Value {
    json!({
        "schema_version": "blocker_boundary_approval_request_v1", "status": "requested",
        "run_id": stage.run_id, "stage_execution_id": stage.id,
        "question": "Accept the server-evaluated quality-gate blocker boundary for this run?",
        "allowed_decisions": ["accept", "reject"], "label_to_approval_state": {"accept":"granted", "reject":"rejected"},
        "blocker_boundary_status": evaluation.payload,
        "summary": {
            "local_work_complete": evaluation.payload["local_work_complete"],
            "followup_proposal_required": evaluation.payload["followup_proposal_required"],
            "external_blocker_count": evaluation.payload["external_blocker_count"],
            "release_blocking_external_blocker_count": evaluation.payload["release_blocking_external_blocker_count"]
        },
        "workflow_route_hint": evaluation.workflow_route_hint,
    })
}

fn requires_approval(status: &str) -> bool {
    matches!(
        status,
        "blocked_no_progress" | "awaiting_human_boundary_approval"
    )
}

async fn require_current_stage(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    stage: &StageExecution,
) -> Result<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM runs r JOIN stage_executions s ON s.run_id=r.id
        WHERE r.id=$1 AND s.id=$2 AND s.stage_id=r.current_state AND r.cancellation_requested_at IS NULL
          AND s.id=(SELECT id FROM stage_executions WHERE run_id=r.id AND stage_id=r.current_state
                    ORDER BY iteration DESC,attempt_number DESC,started_at DESC,rowid DESC LIMIT 1))",
    )
    .bind(stage.run_id.to_string())
    .bind(stage.id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    ensure!(active, "P094: stage attempt is no longer current");
    Ok(())
}

pub(super) async fn settle(
    orchestrator: &Orchestrator,
    stage: &StageExecution,
    frontier: i64,
    evaluation: &BoundaryEvaluation,
) -> Result<()> {
    let id = stage.id.to_string();
    let key = format!("p094:{id}:evaluate");
    let body = serde_json::to_string(&evaluation.payload)?;
    let hash = db::evidence_spool::sha256_hex(body.as_bytes());
    // Both records share the same commit, so the immutable request identifies its
    // status by this producing stage, content hash and shared generation.
    let mut outputs = BTreeMap::from([(STATUS.to_owned(), body)]);
    if requires_approval(&evaluation.status) {
        let mut request = approval_request(stage, evaluation);
        request["evaluation_stage_execution_id"] = json!(stage.id);
        request["blocker_boundary_status_sha256"] = json!(hash);
        outputs.insert(REQUEST.to_owned(), serde_json::to_string(&request)?);
    }
    // On the first evaluation no previous status contributed to the decision.
    // On subsequent evaluations pin the status visible at this same frontier.
    let mut inputs = vec![ASSESSMENT.to_owned()];
    if workflow_outputs::read_at_metadata(&orchestrator.pool, stage.run_id, STATUS, frontier)
        .await?.is_some() {
        inputs.push(STATUS.to_owned());
    }
    let req = CommitOutputs {
        run_id: stage.run_id,
        stage_execution_id: &id,
        agent_execution_id: None,
        expected_generation: frontier,
        idempotency_key: &key,
        inputs: &inputs,
        outputs: &outputs,
    };
    let prepared = match workflow_outputs::prepare(&orchestrator.pool, &req).await {
        // A replay sees a later frontier and may build a different observation.
        // Only the serialized completed-stage guard below can recognize its
        // exact original publication; active-stage conflicts still fail.
        Err(error)
            if matches!(
                error.downcast_ref::<workflow_outputs::OutputError>(),
                Some(workflow_outputs::OutputError::IdempotencyConflict)
            ) =>
        {
            Err(error)
        }
        result => Ok(result?),
    };
    let mut tx = orchestrator
        .begin_orchestrator_transaction("orchestrator.PublishQualityGateBoundary", &key)
        .await?;
    let current = stages::find_by_id_tx(&mut tx, stage.id)
        .await?
        .context("P094: missing evaluating stage")?;
    if current.status == StageStatus::Completed {
        let accepted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workflow_output_generations g JOIN workflow_output_versions v
             ON v.run_id=g.run_id AND v.generation=g.generation WHERE g.run_id=$1 AND g.stage_execution_id=$2
             AND g.agent_execution_id IS NULL AND g.idempotency_key=$3 AND v.name=$4)",
        ).bind(stage.run_id.to_string()).bind(&id).bind(&key).bind(STATUS).fetch_one(&mut **tx).await?;
        ensure!(accepted, "P094: completed evaluator has no accepted status");
    } else {
        require_current_stage(&mut tx, stage).await?;
        ensure!(
            matches!(current.status, StageStatus::Pending | StageStatus::Running),
            "P094: evaluator is inactive"
        );
        let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared?).await?;
        let mut contracts = vec![(STATUS, "blocker_boundary_status_v1")];
        if outputs.contains_key(REQUEST) {
            contracts.push((REQUEST, "blocker_boundary_approval_request_v1"));
        }
        crate::workflow_records::index_system_json(&mut tx, &req, generation, &contracts).await?;
        let now = Utc::now();
        stages::settle_tx(&mut tx, stage.id, StageSettlementKind::Completed, now).await?;
        work_items::enqueue_coupled(
            &mut tx,
            &WorkItem {
                id: uuid::Uuid::new_v4().to_string(),
                kind: WorkItemKind::AdvanceRun,
                payload_json:
                    json!({"run_id": stage.run_id, "reason": "quality_gate_boundary_evaluated"})
                        .to_string(),
                status: WorkItemStatus::Pending,
                run_id: Some(stage.run_id),
                stage_id: None,
                created_at: now,
                scheduled_at: now,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) fn link_fields(payload: &mut Value, approval: &Approval, stage: StageExecutionId) {
    payload["status"] = json!("requested");
    payload["run_id"] = json!(approval.run_id);
    payload["approval_id"] = json!(approval.id);
    payload["approval_stage_id"] = json!(approval.stage_id);
    payload["approval_stage_execution_id"] = json!(stage);
    payload["stage_execution_id"] = json!(stage);
    payload["approval_requested_at"] = json!(approval.requested_at.to_rfc3339());
    payload["approval_link_state"] = json!("linked");
}

async fn linked_approval(
    pool: &PgPool,
    stage: &StageExecution,
    payload: &Value,
) -> Result<Approval> {
    ensure!(
        payload["approval_stage_execution_id"] == json!(stage.id),
        "P094: request is linked to another stage attempt"
    );
    let id: ApprovalId = serde_json::from_value(payload["approval_id"].clone())?;
    let existing = approvals::find_by_id(pool, id)
        .await?
        .context("P094: linked approval missing")?;
    ensure!(
        existing.run_id == stage.run_id
            && existing.stage_id == stage.stage_id
            && existing.decision == ApprovalDecision::Requested,
        "P094: linked approval is inactive or belongs to another gate"
    );
    Ok(existing)
}

pub(super) async fn enter_approval(
    orchestrator: &Orchestrator,
    stage: &StageExecution,
    approval: Approval,
) -> Result<Approval> {
    let pool = &orchestrator.pool;
    let head = workflow_outputs::current_generation(pool, stage.run_id).await?;
    let (status, boundary) = system_output_at(pool, stage.run_id, STATUS, head)
        .await?
        .context("P094: missing accepted boundary status")?;
    let (request, mut payload) = system_output_at(pool, stage.run_id, REQUEST, head)
        .await?
        .context("P094: missing accepted approval request")?;
    let evaluation_id = json!(status.stage_execution_id);
    let status_generation = status.generation.to_string();
    let origin_matches = if payload["approval_link_state"] == "linked" {
        payload["blocker_boundary_status_generation_id"] == status_generation
            && payload["approval_stage_execution_id"] == request.stage_execution_id
    } else {
        request.generation == status.generation
            && request.stage_execution_id == status.stage_execution_id
    };
    ensure!(
        requires_approval(boundary["status"].as_str().unwrap_or_default())
            && origin_matches
            && payload["evaluation_stage_execution_id"] == evaluation_id
            && payload["blocker_boundary_status_sha256"] == status.sha256,
        "P094: request does not match the current server-evaluated boundary"
    );
    if payload["approval_stage_execution_id"] == json!(stage.id) {
        return linked_approval(pool, stage, &payload).await;
    }
    // Elect the first random identity/time against this exact accepted source
    // basis before P115 durable preparation. A failed atomic publication leaves
    // only this private intent, which a retry or concurrent caller must reuse.
    let intent = workflow_outputs::approval_link::get_or_create(
        pool,
        &workflow_outputs::approval_link::ApprovalLinkBasis {
            run_id: stage.run_id,
            stage_execution_id: stage.id,
            stage_id: stage.stage_id.clone(),
            status: domain::review_context::SourceReference {
                run_id: stage.run_id,
                name: STATUS.into(),
                producing_generation: status.generation,
                source_sha256: status.sha256.clone(),
            },
            request: domain::review_context::SourceReference {
                run_id: stage.run_id,
                name: REQUEST.into(),
                producing_generation: request.generation,
                source_sha256: request.sha256.clone(),
            },
        },
        head,
        &approval,
    )
    .await?;
    let approval = intent.approval;
    link_fields(&mut payload, &approval, stage.id);
    payload["blocker_boundary_status_generation_id"] = json!(status_generation);
    payload["source_request_generation"] = json!(request.generation);
    let id = stage.id.to_string();
    let key = format!("p094:{id}:link");
    let req = CommitOutputs {
        run_id: stage.run_id,
        stage_execution_id: &id,
        agent_execution_id: None,
        expected_generation: intent.expected_generation,
        idempotency_key: &key,
        inputs: &[STATUS.into(), REQUEST.into()],
        outputs: &BTreeMap::from([(REQUEST.into(), serde_json::to_string(&payload)?)]),
    };
    let prepared = match workflow_outputs::prepare(pool, &req).await {
        Err(error)
            if matches!(
                error.downcast_ref::<workflow_outputs::OutputError>(),
                Some(workflow_outputs::OutputError::IdempotencyConflict)
            ) =>
        {
            Err(error)
        }
        result => Ok(result?),
    };
    let mut tx = orchestrator
        .begin_orchestrator_transaction("orchestrator.LinkQualityGateBoundary", &key)
        .await?;
    let current = stages::find_by_id_tx(&mut tx, stage.id)
        .await?
        .context("P094: missing approval stage")?;
    require_current_stage(&mut tx, stage).await?;
    if current.status == StageStatus::WaitingApproval {
        // A concurrent AdvanceRun may have won the writer barrier after this
        // caller observed the unlinked request. Read that exact publication,
        // never a newly built request with a different approval identity.
        let generation:i64=sqlx::query_scalar("SELECT v.generation FROM workflow_output_generations g JOIN workflow_output_versions v USING(run_id,generation) WHERE g.run_id=$1 AND g.stage_execution_id=$2 AND g.agent_execution_id IS NULL AND g.idempotency_key=$3 AND v.name=$4")
            .bind(stage.run_id.to_string()).bind(&id).bind(&key).bind(REQUEST)
            .fetch_optional(&mut **tx).await?.context("P094: waiting approval has no accepted linked request")?;
        let accepted = workflow_outputs::read_at_conn(&mut tx, stage.run_id, REQUEST, generation)
            .await?
            .context("P094: linked request missing")?;
        ensure!(
            accepted.generation == generation
                && accepted.stage_execution_id == id
                && accepted.agent_execution_id.is_none(),
            "P094: linked request producer mismatch"
        );
        let accepted: Value = serde_json::from_str(&accepted.content)?;
        ensure!(
            accepted["source_request_generation"] == request.generation
                && accepted["blocker_boundary_status_generation_id"] == status_generation
                && accepted["blocker_boundary_status_sha256"] == status.sha256
                && accepted["evaluation_stage_execution_id"] == evaluation_id,
            "P094: linked request differs from the original evaluated boundary"
        );
        tx.commit().await?;
        return linked_approval(pool, stage, &accepted).await;
    }
    ensure!(
        current.status == StageStatus::Pending && current.run_id == approval.run_id,
        "P094: approval stage is inactive"
    );
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared?).await?;
    approvals::insert_tx(&mut tx, &approval).await?;
    db::repos::human_files::register_output_tx(
        &mut tx, stage.run_id, generation, REQUEST, "Blocker boundary approval",
        "application/json", &format!("approval:{}:boundary", approval.id), Some(&approval.id.to_string()),
    ).await?;
    stages::update_status_tx(&mut tx, stage.id, StageStatus::WaitingApproval).await?;
    runs::update_status_tx(&mut tx, stage.run_id, RunStatus::WaitingApproval).await?;
    crate::workflow_records::index_system_json(
        &mut tx,
        &req,
        generation,
        &[(REQUEST, "blocker_boundary_approval_request_v1")],
    )
    .await?;
    projections::refresh_approval_resolution_tx(
        &mut tx,
        stage.run_id,
        &stage.stage_id,
        approval.requested_at,
    )
    .await?;
    tx.commit().await?;
    db::metrics::record_p094_boundary_approval("requested");
    Ok(approval)
}
