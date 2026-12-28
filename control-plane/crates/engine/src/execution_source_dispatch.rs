//! Selection and lifetime of the daemon's execution-scoped provider route.
mod cleanup;
pub use cleanup::run_source_cleanup;

use crate::{
    execution_broker::ExecutionBrokerScope,
    review_context_settlement as context,
    review_source_check::{undecided, SourceCheckUnavailable},
};
use acp::{
    source_confinement::SourceBridgeInstallation, AcpRuntimeManager, ExecutionRequest,
    ExecutionResult, ObservedSourceConfinement, SourceConfinementObserver,
};
use anyhow::{ensure, Context, Result};
use db::repos::{
    execution_source_scopes::{ActiveWorkflowExecution, ExecutionFacts, ScopeController},
    review_source_access,
};
use domain::review_context::SourceReference;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Mutex;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::sync::{watch, RwLock};
use workflow::plan::{CompiledTask, RunPlan};

/// Owned by one daemon with exclusive database ownership. Scope handles never
/// cross the command or API boundary.
pub struct SourceDispatch {
    controller: Arc<ScopeController>,
    bridge: Arc<SourceBridgeInstallation>,
    stopping: watch::Sender<bool>,
    running: RwLock<()>,
    scopes: Arc<Mutex<BTreeMap<String, Arc<ExecutionBrokerScope>>>>,
}

/// Distinguish an owner stop from provider or authorization failures.
/// A provider-supplied error string cannot select the recovery path.
#[derive(Debug, thiserror::Error)]
#[error("source_dispatch_stopping")]
pub(crate) struct DispatchStopping;

pub(crate) struct AuthorizedDispatch {
    active: ActiveWorkflowExecution,
    sources: Vec<SourceReference>,
    restore_only: bool,
}

impl AuthorizedDispatch {
    pub(crate) fn frozen_outputs_empty(&self) -> bool {
        self.active.facts().allowed_outputs.is_empty()
    }

    fn into_launch(self) -> Result<(ActiveWorkflowExecution, Vec<SourceReference>)> {
        ensure!(
            !self.restore_only,
            "source_retained_draft_requires_host_settlement"
        );
        Ok((self.active, self.sources))
    }
}

fn canonical_slot(item: &str) -> Option<(&str, usize)> {
    let (stage, slot) = item.strip_prefix("p058-invoke:")?.rsplit_once(':')?;
    Some((stage, slot.parse().ok()?))
}

pub(crate) async fn selected(
    pool: &PgPool,
    manager: &AcpRuntimeManager,
    plan: Option<&RunPlan>,
    provider: &str,
    item: &db::work_item::WorkItem,
    attempt: Option<domain::ids::StageExecutionId>,
    agent: &str,
    task: &str,
) -> Result<bool> {
    let Some(plan) = plan.filter(|plan| plan.versioned_outputs) else {
        return Ok(false);
    };
    let pinned = |provider: &str| manager.source_provider_installation(provider).is_some();
    if pinned(provider) {
        return Ok(true);
    }
    let Some(state) = item
        .stage_id
        .as_deref()
        .and_then(|stage| plan.states.get(stage))
    else {
        return Ok(false);
    };
    if !pinned(&state.owner.provider)
        && !state
            .tasks
            .iter()
            .chain(&state.post_approval_tasks)
            .any(|t| pinned(&t.agent.provider))
    {
        return Ok(false);
    }
    let slot = canonical_slot(&item.id);
    let attempt = match slot {
        Some((stage, _)) => Some(stage.parse()?),
        None => attempt,
    };
    let granted = if state.is_manual_gate {
        let run = item.run_id.context("source_run_missing")?;
        let attempt = attempt.context("source_stage_missing")?;
        db::repos::approvals::decision_for_stage(
            pool,
            run,
            &state.id,
            Some(attempt),
            false,
        )
        .await?
        .as_deref()
            == Some("granted")
    } else {
        false
    };
    let tasks = crate::orchestrator::effective_tasks(state, granted);
    let candidate = if tasks.is_empty() {
        slot.filter(|(_, index)| *index == 0)
            .map(|_| (state.id.as_str(), &state.owner))
    } else if let Some((_, index)) = slot {
        tasks.get(index).map(|t| (t.task_name.as_str(), &t.agent))
    } else {
        tasks
            .iter()
            .find(|t| t.task_name == task && t.agent.agent_id == agent)
            .map(|t| (t.task_name.as_str(), &t.agent))
    };
    if let Some((name, frozen)) = candidate {
        if pinned(&frozen.provider) {
            return Ok(true);
        }
        if name == task && frozen.agent_id == agent && frozen.provider == provider {
            return Ok(false);
        }
    }
    // A changed queue provider/slot cannot downgrade a pinned frozen role.
    // Failing its binding in the confined lane leaves the public lane unopened.
    Ok(
        (task == state.id && agent == state.owner.agent_id && pinned(&state.owner.provider))
            || state
                .tasks
                .iter()
                .chain(&state.post_approval_tasks)
                .any(|t| {
                    t.task_name == task && t.agent.agent_id == agent && pinned(&t.agent.provider)
                }),
    )
}

struct FrozenInvocation<'a> {
    agent: &'a workflow::plan::ResolvedAgent,
    inputs: &'a [String],
    outputs: &'a [String],
    task: Option<&'a CompiledTask>,
}

fn frozen_task<'a>(plan: &'a RunPlan, facts: &ExecutionFacts) -> Result<FrozenInvocation<'a>> {
    let state = plan
        .states
        .get(&facts.stage_id)
        .context("source_stage_not_frozen")?;
    let slot = if facts.work_item_id.starts_with("p058-invoke:") {
        let (owner, slot) =
            canonical_slot(&facts.work_item_id).context("source_task_slot_invalid")?;
        ensure!(
            owner == facts.stage_execution_id,
            "source_task_slot_invalid"
        );
        Some(slot)
    } else {
        None
    };
    let tasks =
        crate::orchestrator::effective_tasks(state, state.is_manual_gate && facts.approval_granted);
    if tasks.is_empty() {
        ensure!(
            slot == Some(0)
                && facts.task_name == state.id
                && facts.agent_id == state.owner.agent_id,
            "source_owner_not_frozen"
        );
        return Ok(FrozenInvocation {
            agent: &state.owner,
            inputs: &[],
            outputs: &[],
            task: None,
        });
    }
    let mut matches = tasks.iter().enumerate().filter(|(index, task)| {
        slot.is_none_or(|slot| slot == *index) && task.agent.agent_id == facts.agent_id
    });
    let (_, task) = matches.next().context("source_task_not_frozen")?;
    ensure!(
        matches.next().is_none() && task.task_name == facts.task_name,
        "source_task_ambiguous"
    );
    Ok(FrozenInvocation {
        agent: &task.agent,
        inputs: &task.inputs,
        outputs: &task.outputs,
        task: Some(task),
    })
}

fn validate_binding(
    plan: &RunPlan,
    facts: &ExecutionFacts,
    request: &ExecutionRequest,
) -> Result<()> {
    ensure!(
        plan.versioned_outputs
            && plan.workflow_snapshot_hash == facts.workflow_sha256
            && plan.catalog_snapshot_hash == facts.catalog_sha256,
        "source_plan_binding_mismatch"
    );
    let task = frozen_task(plan, facts)?;
    let agent = task.agent;
    ensure!(
        agent.provider == facts.provider
            && agent.provider == request.provider
            && agent.agent_id == request.agent_id
            && facts.run_id == request.run_id
            && facts.stage_id == request.stage_id
            && request.stage_execution_id.as_ref() == Some(&facts.stage_execution_id)
            && request
                .agent_execution_id
                .is_some_and(|id| id.to_string() == facts.agent_execution_id)
            && facts.session_generation_id.is_some()
            && facts.session_generation_id == request.session_generation_id
            && request.owner_kind == "stage_execution"
            && request.owner_id == request.stage_execution_id
            && request
                .origin_stage_id
                .as_ref()
                .is_none_or(|id| id == &facts.stage_id)
            && request
                .origin_stage_execution_id
                .as_ref()
                .is_none_or(|id| id == &facts.stage_execution_id)
            && agent.model == request.model
            && agent.effort == request.effort,
        "source_execution_binding_mismatch"
    );

    let catalog: Value = serde_json::from_str(&plan.catalog_snapshot_json)?;
    let mut roles = catalog["agents"]
        .as_array()
        .context("source_catalog_agents_missing")?
        .iter()
        .filter(|a| a["id"].as_str() == Some(&agent.agent_id));
    let role = roles.next().context("source_role_missing")?;
    ensure!(roles.next().is_none(), "source_role_ambiguous");
    if let Some(profile) = &agent.permission_profile {
        ensure!(
            profile == "LOCAL"
                && catalog["permission_profiles"].get(profile)
                    == Some(&serde_json::json!({"filesystem":{"read":[],"write":[]}})),
            "source_role_grants_unsupported"
        );
    }
    ensure!(
        role["permission_profile"].as_str() == agent.permission_profile.as_deref()
            && role["worktree_policy"].is_null()
            && role["required_tools"].as_array().is_none_or(Vec::is_empty)
            && role["continuation_capability"].is_null()
            && agent.worktree_strategy.is_none()
            && !agent.worktree_write_enabled
            && !agent.xcode_broker_required
            && !agent.xcode_shim_injection_signal
            && !agent.requires_xcode_host_execution
            && agent.toolchain_cache_policy.is_none()
            && agent.requested_mcp_server_ids.is_empty()
            && agent.session_reuse_scope.is_none()
            && agent.session_family_id.is_none()
            && plan.legacy_broad_discovery_policy
                == workflow::plan::LegacyBroadDiscoveryPolicy::Disabled,
        "source_role_grants_unsupported"
    );
    if let Some(profile) = agent.backend_profile_id.as_deref() {
        let runtime = &catalog["backend_profiles"][profile]["runtime_profile"];
        if let Some(id) = runtime.as_str() {
            let profile = catalog["runtime_profiles"]
                .get(id)
                .context("source_runtime_profile_missing")?;
            ensure!(
                profile["requires"].as_array().is_none_or(Vec::is_empty),
                "source_runtime_grants_unsupported"
            );
        }
    }
    ensure!(
        !request.reuse_existing_session
            && request.provider_session_id.is_none()
            && request.provider_runtime_home.is_none()
            && request.mediation_record_id.is_none()
            && request.p079_repair_canonical_paths.is_none()
            && !request.worktree_write_enabled
            && request.worktree_root.is_none()
            && request.worktree_strategy.is_none()
            && request.expected_output_paths.is_empty()
            && request.expected_outputs.is_empty()
            && request.mcp_servers.is_empty()
            && !request.requires_xcode_host_execution
            && !request.xcode_shim_injection_signal
            && request.toolchain_home.is_none()
            && !request.toolchain_go_scope_enabled
            && !request
                .legacy_broad_discovery_policy
                .allows_broad_discovery(),
        "source_request_outside_confined_contract"
    );
    ensure!(
        task.inputs == facts.task_inputs,
        "source_input_set_not_frozen"
    );
    let mut outputs = task.outputs.iter().cloned().collect::<BTreeSet<_>>();
    for schema in task
        .task
        .into_iter()
        .flat_map(|t| t.output_schemas.values())
    {
        if crate::contracts::validation_mode(schema) == "structured_with_human_companion" {
            outputs.extend(schema.raw_artifact_name.iter().cloned());
        }
    }
    ensure!(
        facts.allowed_outputs == outputs,
        "source_output_set_not_frozen"
    );
    let records = request
        .input_manifest
        .as_ref()
        .and_then(|m| m.workflow_records())
        .context("source_versioned_inputs_missing")?;
    let mut seen = BTreeSet::new();
    for r in records
        .iter()
        .filter(|r| !r.name.starts_with("retained_draft/"))
    {
        let source = facts
            .visible_inputs
            .get(&r.name)
            .context("source_input_not_declared")?;
        ensure!(
            source.producing_generation == r.generation
                && source.source_sha256 == r.sha256
                && source.run_id == request.run_id
                && seen.insert(&r.name)
                && db::evidence_spool::sha256_hex(r.content.as_bytes()) == r.sha256,
            "source_input_binding_mismatch"
        );
    }
    ensure!(
        seen.len() == facts.visible_inputs.len(),
        "source_input_set_changed"
    );
    Ok(())
}

pub(crate) async fn preauthorize(
    pool: &PgPool,
    plan: &RunPlan,
    item: &str,
    generation: i64,
    request: &ExecutionRequest,
    payload: &Value,
) -> Result<AuthorizedDispatch> {
    let stage = request
        .stage_execution_id
        .as_deref()
        .context("source_stage_missing")?;
    let agent = request
        .agent_execution_id
        .context("source_execution_missing")?;
    let active = ActiveWorkflowExecution::for_dispatch(
        pool,
        request.run_id,
        stage,
        &agent.to_string(),
        item,
        generation,
    )
    .await?;
    validate_binding(plan, active.facts(), request)?;
    let stored: Value = serde_json::from_str(active.task_payload_json())?;
    let task = frozen_task(plan, active.facts())?;
    ensure!(
        serde_json::from_value::<Vec<String>>(stored["task_outputs"].clone())? == task.outputs
            && [
                "task_name",
                "task_inputs",
                "task_outputs",
                "declared_outputs",
                "p113_review_context"
            ]
            .iter()
            .all(|field| payload[*field] == stored[*field]),
        "source_prompt_provenance_changed"
    );
    let start = Instant::now();
    let sources = context::dispatch_sources(pool, request, payload, start).await?;
    if let Err(error) =
        review_source_access::preauthorize_confined_sources(pool, &active, &sources).await
    {
        if let Some(undecided) = undecided(&error) {
            return Err(undecided);
        }
        denied(pool, request, payload, start).await?;
        return Err(error).context("input_context_review_source_access_denied");
    }
    let restore_only = request
        .input_manifest
        .as_ref()
        .and_then(|m| m.workflow_records())
        .context("source_versioned_inputs_missing")?
        .iter()
        .any(|r| r.name.starts_with("retained_draft/"));
    Ok(AuthorizedDispatch {
        active,
        sources,
        restore_only,
    })
}

async fn denied(
    pool: &PgPool,
    request: &ExecutionRequest,
    payload: &Value,
    start: Instant,
) -> Result<()> {
    let _ = crate::review_context_shadow::observe_delivery(pool, request, payload, false).await;
    context::record_release_observation(
        pool,
        request,
        start.elapsed().as_secs_f64() * 1000.,
        Some("required_source_access_denied"),
    )
    .await
}

struct DispatchObserver {
    scope: Arc<ExecutionBrokerScope>,
    pool: PgPool,
    payload: Value,
    review: bool,
    id: String,
    scopes: Arc<Mutex<BTreeMap<String, Arc<ExecutionBrokerScope>>>>,
    /// Set only before the first protected byte. ACP may wrap the error text.
    undecided: AtomicBool,
}

impl DispatchObserver {
    async fn admit_confined_dispatch_context(&self, request: &ExecutionRequest) -> Result<()> {
        let start = Instant::now();
        if self.review {
            let shadow = crate::review_context_shadow::observe_delivery(
                &self.pool,
                request,
                &self.payload,
                true,
            )
            .await;
            context::record_release_observation(
                &self.pool,
                request,
                start.elapsed().as_secs_f64() * 1000.,
                shadow
                    .as_ref()
                    .err()
                    .map(|_| "review_transition_parity_mismatch"),
            )
            .await?;
            shadow?;
        }
        // Record admission. The first protected stdin write rechecks it in the writer.
        if let Err(error) = self.scope.before_prompt(request).await {
            if let Some(undecided) = undecided(&error) {
                self.undecided.store(true, Ordering::Release);
                return Err(undecided);
            }
            denied(&self.pool, request, &self.payload, start).await?;
            return Err(error).context("input_context_review_source_access_denied");
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl SourceConfinementObserver for DispatchObserver {
    async fn observed(&self, proof: ObservedSourceConfinement) -> Result<()> {
        self.scope.observed(proof).await
    }
    async fn before_prompt(&self, request: &ExecutionRequest) -> Result<()> {
        self.admit_confined_dispatch_context(request).await
    }
    async fn handoff_prompt(
        &self,
        handoff: acp::source_confinement::PromptHandoff<'_>,
    ) -> Result<acp::source_confinement::PromptProgress> {
        self.scope.handoff_prompt(handoff).await
    }
    async fn revoked(&self, _reason: &str) {
        match self.scope.revoke().await {
            Ok(()) => {
                self.scopes.lock().unwrap().remove(&self.id);
            }
            Err(error) => {
                tracing::error!(scope_id = %self.id, %error, "source scope revocation pending")
            }
        }
    }
}

pub(crate) async fn plan_owned_runtime(
    controller: &ScopeController,
    id: &str,
) -> Result<acp::source_confinement::SourceRuntimePlan> {
    let plan = acp::source_confinement::SourceRuntimePlan::plan(id.to_owned()).await?;
    controller
        .plan_creation(
            plan.scope_id(),
            plan.lifetime_label(),
            &plan.root(),
            &crate::execution_broker::identity_receipt(plan.controller()),
            plan.custody_key(),
        )
        .await?;
    Ok(plan)
}

impl SourceDispatch {
    pub fn new(controller: Arc<ScopeController>, bridge: Arc<SourceBridgeInstallation>) -> Self {
        Self {
            controller,
            bridge,
            stopping: watch::channel(false).0,
            running: RwLock::new(()),
            scopes: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub(crate) async fn execute(
        &self,
        pool: &PgPool,
        acp: &AcpRuntimeManager,
        admission: AuthorizedDispatch,
        request: ExecutionRequest,
        payload: &Value,
        review: bool,
    ) -> Result<ExecutionResult> {
        let mut stop = self.stopping.subscribe();
        let _running = self.running.read().await;
        ensure!(!*stop.borrow(), DispatchStopping);
        self.controller.require_source_owner(pool)?;
        let (active, sources) = admission.into_launch()?;
        let id = uuid::Uuid::new_v4().to_string();
        let runtime = plan_owned_runtime(&self.controller, &id)
            .await?
            .create()
            .await?;
        let (scope, attachment) = ExecutionBrokerScope::prepare(
            &self.controller,
            active,
            runtime.clone(),
            &request,
            sources,
            self.bridge.clone(),
        )
        .await?;
        self.scopes
            .lock()
            .unwrap()
            .insert(id.clone(), scope.clone());
        let observer = Arc::new(DispatchObserver {
            scope: scope.clone(),
            pool: pool.clone(),
            payload: payload.clone(),
            review,
            id: id.clone(),
            scopes: self.scopes.clone(),
            undecided: AtomicBool::new(false),
        });
        let result = tokio::select! {
            biased;
            _ = stop.changed() => Err(DispatchStopping.into()),
            result = acp.execute_source_confined(request, runtime, attachment, observer.clone()) => result
        };
        let undecided = result.is_err() && observer.undecided.load(Ordering::Acquire);
        let pending = self.scopes.lock().unwrap().contains_key(&id);
        if pending {
            match scope.revoke().await {
                Ok(()) => {
                    self.scopes.lock().unwrap().remove(&id);
                }
                // The scope is closed in memory and stays listed for shutdown.
                // The same outage must not replace the reason of this attempt.
                Err(error) if undecided => {
                    tracing::error!(scope_id = %id, %error, "source scope revocation pending");
                }
                Err(error) => return Err(error),
            }
        }
        if undecided {
            return Err(SourceCheckUnavailable::error());
        }
        result
    }

    /// Prevent new preparation before revoking each live channel. DB admission
    /// stays open through revocation; ACP separately owns process-group drain.
    pub async fn shutdown(&self) -> Result<()> {
        self.stopping.send_replace(true);
        let _guard = self.running.write().await;
        acp::source_confinement::SourceRuntimePlan::drain_creation_workers().await?;
        let pending = self.scopes.lock().unwrap().clone();
        for (id, scope) in pending {
            scope.revoke().await?;
            self.scopes.lock().unwrap().remove(&id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
