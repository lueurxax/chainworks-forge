//! The queue receives the same frozen provider and task fields from both
//! orchestration and the PostgreSQL dispatcher. Scoped handoff extensions are
//! appended by the engine only after their separate admission checks.
use domain::{ids::RunId, stage::StageExecution};
use serde_json::Value;
use workflow::plan::{CompiledTask, ResolvedAgent, RunPlan};

pub struct Invocation<'a> {
    pub stage: &'a StageExecution,
    pub task: &'a CompiledTask,
    pub agent: &'a ResolvedAgent,
    pub prompt: &'a str,
    pub task_index: usize,
    pub total_tasks: usize,
    pub worktree_strategy: Option<String>,
    pub declared_outputs: Value,
    pub provider_health_fallback: Value,
    pub plan: &'a RunPlan,
}

impl Invocation<'_> {
    pub fn payload(self, run_id: RunId) -> Value {
        let Self {
            stage,
            task,
            agent,
            prompt,
            task_index,
            total_tasks,
            worktree_strategy,
            declared_outputs,
            provider_health_fallback,
            plan,
        } = self;
        serde_json::json!({
            "run_id": run_id.to_string(),
            "stage_id": stage.stage_id,
            "stage_execution_id": stage.id.to_string(),
            "task_name": task.task_name,
            "task_inputs": task.inputs,
            "task_outputs": task.outputs,
            "agent_id": agent.agent_id,
            "backend_profile_id": agent.backend_profile_id,
            "provider": agent.provider,
            "model": agent.model,
            "effort": agent.effort,
            "max_turns": agent.max_turns,
            "temperature": agent.temperature,
            "permission_profile": agent.permission_profile,
            "skill_ref": agent.skill_ref,
            "skill_role": agent.skill_role,
            "skill_snapshot_hash": agent.skill_snapshot_hash,
            "requested_mcp_server_ids": agent.requested_mcp_server_ids,
            "xcode_broker_required": agent.xcode_broker_required,
            "xcode_shim_injection_signal": agent.xcode_shim_injection_signal,
            "requires_xcode_host_execution": agent.requires_xcode_host_execution,
            "output_contract": agent.output_contract,
            "prompt": prompt,
            "task_index": task_index,
            "total_tasks": total_tasks,
            "worktree_write_enabled": agent.worktree_write_enabled,
            "worktree_strategy": worktree_strategy,
            "legacy_broad_discovery_policy": plan.legacy_broad_discovery_policy,
            "session_reuse_scope": agent.session_reuse_scope,
            "session_family_id": agent.session_family_id,
            "declared_outputs": declared_outputs,
            "provider_health_fallback": provider_health_fallback,
            "stage_degraded_output_policy": plan
                .states
                .get(&stage.stage_id)
                .map(|state| state.degraded_output_policy.clone())
                .unwrap_or_default(),})
    }
}
