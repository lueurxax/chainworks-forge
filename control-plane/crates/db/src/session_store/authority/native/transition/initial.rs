//! The first manual stage has no predecessor to project. Bind it to the
//! original StartRun and to the exact plan compiled by the orchestrator.
use super::{gate::Boundary, owner, stage, Run, Store, WorkItem};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use domain::{
    approval::{Approval, ApprovalDecision},
    ids::ApprovalId,
    run::RunStatus,
    stage::{StageExecution, StageStatus},
};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;

const START: &str = "advance-after-start:";

pub(crate) async fn paired(
    pool: &PgPool,
    run: &Run,
    stage: &StageExecution,
) -> Result<Option<Approval>> {
    let Some(store) = super::get(pool) else {
        return Ok(None);
    };
    let Some(active) = owner::active_advance(pool)? else {
        return Ok(None);
    };
    let item = super::PARENT
        .try_with(Clone::clone)
        .context("stage_parent_required")?;
    if !item.id.starts_with(START) || super::gate::needs_proposal_pin(&store, run).await? {
        return Ok(None);
    }
    request(
        store,
        &item,
        active,
        run,
        stage,
        stage::Delivery::Export(pool),
    )
    .await
    .map(Some)
}

pub(crate) async fn request(
    store: Arc<Store>,
    item: &WorkItem,
    active: owner::WriteOwner,
    run: &Run,
    pending: &StageExecution,
    delivery: stage::Delivery<'_>,
) -> Result<Approval> {
    super::validate_claim(&active, item, run.id)?;
    let frozen: Value = serde_json::from_str(
        run.workflow_snapshot_json
            .as_deref()
            .context("missing_initial_workflow")?,
    )?;
    let state = &frozen["states"][&pending.stage_id];
    // Historical dispatch reserves the registered pool identity. A detached
    // execution reserves its PostgreSQL namespace directly. Never accept a
    // claim issued to either identity through the other entry point.
    match &delivery {
        stage::Delivery::Export(pool) => ensure!(
            owner::pool_store_identity(pool).as_ref() == Some(&active.key().store)
                && super::get(pool).is_some_and(|s| Arc::ptr_eq(&s, &store)),
            "initial_gate_projection_owner_changed"
        ),
        stage::Delivery::CompleteInitial => {
            ensure!(
                active.key().store == store.id,
                "initial_gate_execution_owner_changed"
            );
            let plan = super::compiled(run)?;
            let bound = plan.states.get(&plan.initial_state).context("missing_initial_state")?;
            ensure!(
                bound.id == pending.stage_id && bound.is_manual_gate
                    && bound.tasks.is_empty() && bound.post_approval_tasks.is_empty()
                    && bound.dynamic_parallel.is_none() && bound.system_task.is_none()
                    && pending.owner_agent.as_ref() == Some(&bound.owner.agent_id)
                    && pending.provider.as_ref() == Some(&bound.owner.provider)
                    && pending.model == bound.owner.model,
                "initial_gate_agent_changed"
            );
        }
        stage::Delivery::CompleteRetry | stage::Delivery::CompleteTerminal | stage::Delivery::CompleteTasks => {
            anyhow::bail!("initial_gate_invalid_delivery")
        }
    }
    ensure!(
        item.id.starts_with(START)
            && item.payload_json == json!({"run_id":run.id}).to_string()
            && item.stage_id.is_none()
            && run.status == RunStatus::Pending
            && run.current_state.as_ref() == Some(&pending.stage_id)
            && run.uses_versioned_outputs()
            && run.cancellation_requested_at.is_none()
            && frozen["initial_state"] == pending.stage_id
            && state["type"] == "manual_gate"
            && state["label"].as_str().unwrap_or(&pending.stage_id) == pending.label
            && state["owner"]
                .as_str()
                .is_some_and(|a| pending.owner_agent.as_deref() == Some(a))
            && pending.stage_type.as_deref() == Some("manual_gate")
            && pending.stage_id != "state_9_blocker_boundary_approval"
            && pending.run_id == run.id
            && pending.status == StageStatus::Pending
            && pending.iteration == 1
            && pending.attempt_number == 1
            && pending.completed_at.is_none()
            && pending.settlement_kind.is_none()
            && pending.retry_reason.is_none()
            && pending.validation_failure_json.is_none()
            && pending.evidence_packet_json.is_none()
            && pending.recovery_snapshot_json.is_none(),
        "initial_gate_claim_changed"
    );
    let approval = Approval {
        id: ApprovalId::new(),
        run_id: run.id,
        stage_id: pending.stage_id.clone(),
        decision: ApprovalDecision::Requested,
        requested_at: Utc::now(),
        decided_at: None,
        comment: None,
        expires_at: None,
    };
    let mut waiting = pending.clone();
    waiting.status = StageStatus::WaitingApproval;
    stage::write_claimed(
        store,
        item,
        active,
        stage::Edit::Insert(&waiting),
        Some(Boundary::Initial(run, &approval)),
        delivery,
    )
    .await?;
    Ok(approval)
}

/// Called under the parent lease, run, policy, and stage ordinal locks.
pub(super) async fn verify(
    pg: &mut PgConnection,
    store: &Store,
    item: &WorkItem,
    run: &Run,
) -> Result<()> {
    let journal = item.id.strip_prefix(START).context("unknown_start")?;
    let key = run.id.to_string();
    sqlx::query(include_str!("../grant/lock.sql"))
        .bind(&store.id)
        .bind(&key)
        .bind(&run.current_state)
        .bind(&run.workflow_snapshot_json)
        .bind(&run.catalog_snapshot_json)
        .bind(&run.agent_catalog_yaml_path)
        .bind(&run.workflow_snapshot_hash)
        .bind(&run.catalog_snapshot_hash)
        .bind("pending")
        .fetch_optional(&mut *pg)
        .await?
        .context("initial_gate_snapshot_changed")?;
    crate::repos::review_source_access::search_postgres::bound_policy(
        pg,
        store,
        store.execution_confirmed(),
        &key,
    )
    .await?;
    sqlx::query(
        "SELECT 1 FROM public.publication_guards j
         WHERE j.store_id=$1 AND j.relation='control_command_journal' AND j.identity=$2
           AND j.facts->>'id'=j.identity AND j.facts->>'run_id'=$3
           AND j.facts->>'command_type'='StartRun' AND j.facts->>'result_status'='completed'
           AND j.facts->>'caller_principal_class'='operator'
           AND j.facts->>'completed_at' IS NOT NULL AND j.facts->>'error' IS NULL
           AND (j.facts->>'payload_json')::jsonb->'StartRun'->>'idea_id'=$4
           AND NOT EXISTS (SELECT 1 FROM public.publication_guards g
               WHERE g.store_id=j.store_id AND g.facts->>'run_id'=$3
                 AND g.relation IN ('control_stage_executions','stage_executions','control_approvals',
                     'approvals','control_workflow_transition_cursors','control_retry_stage_execution_authorities',
                     'control_artifact_contract_overrides','control_agent_executions'))
         FOR SHARE OF j",
    )
    .bind(&store.id).bind(journal).bind(&key).bind(run.idea_id.to_string())
    .fetch_optional(pg).await?.context("initial_gate_predecessor_changed")?;
    Ok(())
}
