//! Independent, versioned tasks have no filesystem or approval predecessor.
//! Freeze their complete dispatch under the original StartRun claim. Close
//! only a verified final publication, after every sibling has settled.
use super::{gate::Boundary, stage, Run, RunStatus, Store, WorkItem, WorkItemKind, WorkItemStatus};
use crate::repos::{
    agent_executions::Attempts,
    work_items::{Invocation, PreparedAdvanceClaim},
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use domain::{
    ids::StageExecutionId,
    stage::{StageExecution, StageSettlementKind, StageStatus},
};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::sync::Arc;
use workflow::plan::{CompiledState, RunPlan};

fn state<'a>(
    plan: &'a RunPlan,
    run: &Run,
    store: &Store,
    claim: &PreparedAdvanceClaim,
) -> Result<&'a CompiledState> {
    let active = &claim.claim().owner;
    super::validate_claim(active, claim.item(), run.id)?;
    ensure!(
        active.key().store == store.id
            && run.current_state.as_ref() == Some(&plan.initial_state)
            && run.cancellation_requested_at.is_none()
            && run.completed_at.is_none()
            && plan.review_context_contract_version.is_none()
            && plan.mission_context_version.is_none()
            && plan.escalation_policies.is_empty()
            && plan.dynamic_candidate_bindings.is_empty(),
        "initial_task_owner_changed"
    );
    let state = plan
        .states
        .get(&plan.initial_state)
        .context("initial_tasks_missing")?;
    ensure!(
        independent_tasks(plan, state)
            && (state.transitions.is_empty() || stage::forward_target(plan,state)
                .and_then(|next| plan.states.get(next)).is_some_and(super::continuation::terminal)),
        "initial_task_requires_preparation"
    );
    Ok(state)
}

/// This subset has no dynamic selector, handoff, workspace preparation,
/// system action, derived artifact contract or deferred second phase.
pub fn independent_tasks(plan: &RunPlan, state: &CompiledState) -> bool {
    plan.versioned_outputs
        && plan.review_context_contract_version.is_none()
        && matches!(plan.mission_context_version.as_deref(),None|Some("agent_mission_context_v1"))
        && plan.escalation_policies.is_empty()
        && plan.dynamic_candidate_bindings.is_empty()
        && !state.owner.worktree_write_enabled
        && state.owner.worktree_strategy.is_none()
        && !state.is_manual_gate
        && state.dynamic_parallel.is_none()
        && state.loop_config.is_none()
        && state.system_task.is_none()
        && state.post_approval_tasks.is_empty()
        && !state.tasks.is_empty()
        && state.tasks.iter().all(|t| {
            t.phase == 0
                && t.inputs.is_empty()
                && !t.outputs.is_empty()
                && t.output_policies.is_empty()
                && t.output_schemas.is_empty()
                && t.conditional_inputs.is_empty()
                && t.selected_outputs_from.is_none()
                && !t.agent.worktree_write_enabled
                && t.agent.worktree_strategy.is_none()
                && t.agent.output_contract.is_none()
                && !t.agent.xcode_broker_required
                && !domain::execution_root::implicit_implementation_reader(&t.agent.agent_id)
        })
}

fn payload(
    plan: &RunPlan,
    stage: &StageExecution,
    state: &CompiledState,
    index: usize,
    prompt: &str,
) -> Value {
    let task = &state.tasks[index];
    let outputs = task
        .outputs
        .iter()
        .map(|name| {
            json!({"output_name":name,"target_path":name,
        "schema":null,"companion_output_name":null,"companion_path":null})
        })
        .collect();
    Invocation {
        stage,
        task,
        agent: &task.agent,
        prompt,
        task_index: index,
        total_tasks: state.tasks.len(),
        worktree_strategy: None,
        declared_outputs: Value::Array(outputs),
        provider_health_fallback: Value::Null,
        plan,
    }
    .payload(stage.run_id)
}

fn make_tasks(
    plan: &RunPlan,
    stage: &StageExecution,
    state: &CompiledState,
    prompts: &[String],
) -> Vec<WorkItem> {
    let now = Utc::now();
    prompts
        .iter()
        .enumerate()
        .map(|(index, prompt)| WorkItem {
            id: format!("p058-invoke:{}:{}", stage.id, index),
            kind: WorkItemKind::InvokeAgent,
            payload_json: payload(plan, stage, state, index, prompt).to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(stage.run_id),
            stage_id: Some(stage.stage_id.clone()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        })
        .collect()
}

/// The live orchestrator prepares prompts before exposing any of the
/// invocations. The issuer, plan and current phase are checked again under
/// the publication locks. The projection consumer is never on this path.
pub async fn dispatch_claimed(
    pool: &sqlx::PgPool,
    run: &Run,
    pending: &StageExecution,
    idea: &domain::idea::Idea,
    prompts: &[String],
    validate: fn(&RunPlan,&Run,&domain::idea::Idea,&Value)->Result<()>,
) -> Result<stage::StageCommit> {
    let Some(store) = super::get(pool) else {
        return Ok(stage::StageCommit::Unclaimed);
    };
    if super::owner::active_advance(pool)?.is_none() {
        return Ok(stage::StageCommit::Unclaimed);
    }
    let item = super::PARENT
        .try_with(Clone::clone)
        .context("missing_dispatch_parent")?;
    let body: Value = serde_json::from_str(&item.payload_json)?;
    let first = run.status == RunStatus::Pending
        && item.id.starts_with("advance-after-start:")
        && item.payload_json == json!({"run_id":run.id}).to_string();
    let forward = run.status == RunStatus::Running
        && body["reason"] == "state_transition"
        && body["effects"] == false;
    if !(first || forward) {
        return Ok(stage::StageCommit::Unclaimed);
    }
    let active = super::check_owner(pool, &item, run.id)?;
    let plan = super::compiled(run)?;
    let state = plan
        .states
        .get(&pending.stage_id)
        .context("unknown_dispatch_state")?;
    ensure!(
        active.key().store == store.id && item.stage_id.is_none()
            && (!first || state.id == plan.initial_state)
            && independent_tasks(&plan, state)
            && run.current_state.as_ref() == Some(&pending.stage_id)
            && pending.run_id == run.id
            && pending.iteration == 1
            && pending.attempt_number == 1
            && pending.retry_reason.is_none()
            && pending.evidence_packet_json.is_none()
            && pending.validation_failure_json.is_none()
            && pending.recovery_snapshot_json.is_none()
            && pending.status == StageStatus::Pending
            && pending.settlement_kind.is_none()
            && pending.completed_at.is_none()
            && pending.owner_agent.as_ref() == Some(&state.owner.agent_id)
            && pending.provider.as_ref() == Some(&state.owner.provider)
            && pending.model == state.owner.model
            && pending.label == state.label
            && pending.stage_type == state.state_type
            && prompts.len() == state.tasks.len()
            && prompts.iter().all(|p| !p.trim().is_empty()),
        "compute_dispatch_changed"
    );
    let mut stage = pending.clone();
    stage.status = StageStatus::Running;
    let tasks = make_tasks(&plan, &stage, state, prompts);
    ensure!(idea.id==run.idea_id,"dispatch_idea_changed");
    for task in &tasks {
        validate(&plan,run,idea,&serde_json::from_str(&task.payload_json)?)?;
    }
    stage::write_claimed(
        store,
        &item,
        active,
        stage::Edit::Insert(&stage),
        Some(Boundary::Dispatch(run, &tasks, Some(idea))),
        stage::Delivery::Export(pool),
    )
    .await
}


pub(crate) async fn dispatch(
    store: &Arc<Store>,
    claim: &PreparedAdvanceClaim,
    run: &Run,
    prompts: &[String],
) -> Result<Vec<WorkItem>> {
    let plan = super::compiled(run)?;
    let state = state(&plan, run, store, claim)?;
    let item = claim.item();
    ensure!(
        run.status == RunStatus::Pending
            && item.stage_id.is_none()
            && item.payload_json == json!({"run_id":run.id}).to_string()
            && item.id.starts_with("advance-after-start:")
            && prompts.len() == state.tasks.len()
            && prompts.iter().all(|p| !p.trim().is_empty()),
        "initial_task_claim_changed"
    );
    let now = Utc::now();
    let stage = StageExecution {
        id: StageExecutionId::new(),
        run_id: run.id,
        stage_id: state.id.clone(),
        label: state.label.clone(),
        status: StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        settlement_kind: None,
        started_at: now,
        completed_at: None,
        owner_agent: Some(state.owner.agent_id.clone()),
        provider: Some(state.owner.provider.clone()),
        model: state.owner.model.clone(),
        stage_type: state.state_type.clone(),
        validation_failure_json: None,
        evidence_packet_json: None,
        recovery_snapshot_json: None,
        retry_reason: None,
    };
    let tasks = make_tasks(&plan, &stage, state, prompts);
    stage::write_claimed(
        store.clone(),
        item,
        claim.claim().owner.clone(),
        stage::Edit::Insert(&stage),
        Some(Boundary::Dispatch(run, &tasks, None)),
        stage::Delivery::CompleteInitial,
    )
    .await?;
    Ok(tasks)
}

/// Match a static dispatch against its frozen task list before the SQL
/// receipt check. Counting only persisted rows cannot detect a lost sibling.
pub(super) fn check_membership(
    stage: &StageExecution,
    state: &CompiledState,
    invokes: &[WorkItem],
) -> Result<()> {
    let count = state.tasks.len();
    ensure!(count > 0 && invokes.len() == count, "terminal_task_count_changed");
    let mut seen = std::collections::HashSet::with_capacity(count);
    let mut agents = std::collections::HashSet::with_capacity(count);
    for work in invokes {
        let data: Value = serde_json::from_str(&work.payload_json)?;
        // Early single-task imports have no index. The only possible
        // position is zero and all other task fields still have to match.
        let index = match data.get("task_index") {
            None if count == 1 => 0,
            value => value.and_then(Value::as_u64).context("missing_task_index")? as usize,
        };
        let task = state.tasks.get(index).context("unexpected_task_index")?;
        let agent = data["p058_claimed"]["agent_execution_id"]
            .as_str()
            .context("missing_task_agent")?;
        ensure!(
            seen.insert(index)
                && agents.insert(agent.to_owned())
                && !agent.is_empty()
                && work.stage_id.as_ref() == Some(&stage.stage_id)
                && data["run_id"] == stage.run_id.to_string()
                && data["stage_id"] == state.id
                && data["stage_execution_id"] == stage.id.to_string()
                && data["total_tasks"].as_u64() == Some(count as u64)
                && data["agent_id"] == task.agent.agent_id
                && data["task_name"] == task.task_name
                && data["task_inputs"] == json!(task.inputs)
                && data["task_outputs"] == json!(task.outputs),
            "terminal_task_binding_changed"
        );
    }
    Ok(())
}

pub(crate) async fn finish(
    store: &Arc<Store>,
    claim: &PreparedAdvanceClaim,
    run: &Run,
    stage: &StageExecution,
    attempts: &Attempts,
    forward: bool,
) -> Result<Option<String>> {
    let plan = super::compiled(run)?;
    let state = state(&plan, run, store, claim)?;
    ensure!(forward != state.transitions.is_empty(), "published_task_destination_changed");
    let item = claim.item();
    let source = item
        .id
        .strip_prefix("advance-after-invoke:")
        .context("missing_publication_source")?;
    ensure!(
        item.payload_json
            == crate::session_store::authority::finish::advance(&run.id.to_string(), source)
            && run.status == RunStatus::Running
            && stage.run_id == run.id
            && stage.stage_id == state.id
            && stage.owner_agent.as_ref() == Some(&state.owner.agent_id)
            && stage.model == state.owner.model
            && stage.provider.as_ref() == Some(&state.owner.provider)
            && stage.stage_type == state.state_type
            && stage.status == StageStatus::Running
            && stage.iteration == 1
            && stage.attempt_number == 1
            && stage.completed_at.is_none()
            && stage.settlement_kind.is_none()
            && attempts.invokes.len() == state.tasks.len()
            && attempts.executions.len() == state.tasks.len()
            && attempts.facts.len() == state.tasks.len(),
        "published_stage_membership_changed"
    );
    let mut agents = std::collections::HashSet::new();
    for index in 0..state.tasks.len() {
        let id = format!("p058-invoke:{}:{}", stage.id, index);
        let work = attempts
            .invokes
            .iter()
            .find(|w| w.id == id)
            .context("missing_task_invoke")?;
        let data: Value = serde_json::from_str(&work.payload_json)?;
        let prompt = data["prompt"].as_str().context("missing_frozen_prompt")?;
        let expected = payload(&plan, stage, state, index, prompt);
        let agent = data["p058_claimed"]["agent_execution_id"]
            .as_str()
            .context("missing_task_agent")?;
        ensure!(
            work.status == WorkItemStatus::Completed
                && work.run_id == Some(run.id)
                && work.stage_id.as_ref() == Some(&state.id)
                && agents.insert(agent.to_owned())
                && expected
                    .as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| data.get(k) == Some(v))
                && attempts.executions.iter().any(|e| e.id.to_string() == agent
                    && e.status == domain::agent::AgentStatus::Completed
                    && e.stage_execution_id == Some(stage.id)
                    && e.agent_id == state.tasks[index].agent.agent_id)
                && attempts
                    .facts
                    .iter()
                    .any(|f| f.agent_execution_id.to_string() == agent && f.valid_required_outputs),
            "published_task_binding_changed"
        );
    }
    let now = Utc::now();
    if forward {
        let target = stage::forward_target(&plan, state).context("missing_task_successor")?;
        let cursor = super::continuation::single_match(run, &state.id, target);
        let tasks = stage::PublishedTasks {
            stage:stage.clone(), invokes:attempts.invokes.clone(), at:now, target:target.to_owned(),
        };
        let basis = super::capture(store, item.clone(), run, &state.id, None).await?
            .finishing(Some(tasks));
        let committed = basis.publish_claimed(
            store.clone(), claim.claim().owner.clone(), run, &cursor, super::ParentReceipt::Inline,
        ).await.map_err(super::transport)?;
        return Ok(Some(committed.id));
    }
    stage::write_claimed(
        store.clone(),
        item,
        claim.claim().owner.clone(),
        stage::Edit::Settle(stage.id, &StageSettlementKind::Completed, now),
        Some(Boundary::Tasks(run, now, stage, &attempts.invokes)),
        stage::Delivery::CompleteTasks,
    )
    .await?;
    Ok(None)
}

pub(super) async fn verify_terminal(
    pg: &mut PgConnection,
    store: &Store,
    run: &str,
    stage: &str,
) -> Result<()> {
    // Reject work that needs the separate Steward or enriched delivery handler.
    sqlx::query(
        "SELECT 1 WHERE NOT EXISTS(
        SELECT 1 FROM public.publication_guards g WHERE g.store_id=$1 AND g.facts->>'run_id'=$2
          AND ((g.relation IN ('control_stage_executions','stage_executions') AND g.identity<>$3)
            OR g.relation IN ('control_approvals','control_workflow_transition_cursors',
              'control_retry_stage_execution_authorities','control_artifact_contract_overrides')))
        AND NOT EXISTS(SELECT 1 FROM public.steward_runtime_state
            WHERE store_id=$1 AND state_key='post_run_hook_enabled' AND state_value='1')",
    )
    .bind(&store.id)
    .bind(run)
    .bind(stage)
    .fetch_optional(pg)
    .await?
    .context("published_task_needs_followup")?;
    Ok(())
}
