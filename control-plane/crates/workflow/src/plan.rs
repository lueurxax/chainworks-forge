//! Compiled run plan — the output of the workflow compiler.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainCacheScopeSnapshot {
    Run,
    Session,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolchainCachePolicySnapshot {
    pub version: u32,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcode_scope: Option<ToolchainCacheScopeSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_scope: Option<ToolchainCacheScopeSnapshot>,
}

impl ToolchainCachePolicySnapshot {
    pub fn effective_xcode_scope(&self) -> Option<ToolchainCacheScopeSnapshot> {
        self.enabled
            .then(|| self.xcode_scope.unwrap_or(ToolchainCacheScopeSnapshot::Run))
    }

    pub fn effective_go_scope(&self) -> Option<ToolchainCacheScopeSnapshot> {
        self.enabled.then(|| {
            self.go_scope
                .unwrap_or(ToolchainCacheScopeSnapshot::Session)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_context_contract_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_obligation_schema_version: Option<u32>,
    pub initial_state: String,
    pub states: HashMap<String, CompiledState>,
    pub variables: HashMap<String, serde_json::Value>,
    pub artifact_paths: HashMap<String, String>,
    pub workflow_family: Option<String>,
    pub risk_class: Option<String>,
    pub stack: Option<String>,
    /// Nothing reads this value. Stored continuation manifests hash the serialized plan, so the key has to stay.
    #[serde(default)]
    pub legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy,
    pub workflow_snapshot_hash: String,
    pub catalog_snapshot_hash: String,
    pub workflow_snapshot_json: String,
    pub catalog_snapshot_json: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_context_version: Option<String>,
    #[serde(default)]
    pub dynamic_candidate_bindings: Vec<domain::routing::CompiledDynamicAgentBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_plan_snapshot_format_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closeout_readiness_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalation_policies: Vec<EscalationPolicySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EscalationTierSnapshot {
    pub tier_id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscalationPolicySnapshot {
    pub policy_id: String,
    pub schema_version: String,
    pub enabled_default: bool,
    pub applies_to_agent_id: Option<String>,
    pub applies_to_backend_profile_id: Option<String>,
    pub applies_to_stage_id: Option<String>,
    pub max_chain_attempts: u32,
    pub max_chain_wall_clock_seconds: u64,
    pub triggers: Vec<String>,
    pub tiers: Vec<EscalationTierSnapshot>,
    pub policy_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_override_state: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyBroadDiscoveryPolicy {
    #[default]
    Disabled,
    WorkflowOptIn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledState {
    pub id: String,
    pub label: String,
    pub state_type: Option<String>,
    pub owner: ResolvedAgent,
    pub is_manual_gate: bool,
    pub is_end: bool,
    pub tasks: Vec<CompiledTask>,
    pub post_approval_tasks: Vec<CompiledTask>,
    pub transitions: Vec<CompiledTransition>,
    pub loop_config: Option<CompiledLoop>,
    #[serde(default)]
    pub degraded_output_policy: DegradedOutputPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_parallel: Option<CompiledDynamicParallel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_task: Option<CompiledSystemTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledDynamicParallel {
    pub selector_artifact: String,
    pub output_contract: String,
    pub inputs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledSystemTask {
    pub task_type: String,
    pub executor_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedAgent {
    pub agent_id: String,
    pub backend_profile_id: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub max_turns: Option<u32>,
    pub temperature: Option<f64>,
    pub prompt: Option<String>,
    pub permission_profile: Option<String>,
    pub skill_ref: Option<String>,
    pub skill_role: Option<String>,
    pub skill_snapshot_hash: Option<String>,
    #[serde(default)]
    pub requested_mcp_server_ids: Vec<String>,
    pub resolved_skill: Option<ResolvedSkill>,
    pub output_contract: Option<String>,
    #[serde(default)]
    pub worktree_write_enabled: bool,
    pub worktree_strategy: Option<String>,
    pub session_reuse_scope: Option<String>,
    pub session_family_id: Option<String>,
    #[serde(default)]
    pub xcode_broker_required: bool,
    #[serde(default)]
    pub xcode_shim_injection_signal: bool,
    #[serde(default)]
    pub requires_xcode_host_execution: bool,
    #[serde(default)]
    pub xcode_prompt_lint_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_cache_policy: Option<ToolchainCachePolicySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSkill {
    pub id: String,
    pub skill_type: String,
    pub injected_content: String,
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConditionalInput {
    pub name: String,
    pub from_state: String,
    pub when: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledTask {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_inputs: Vec<ConditionalInput>,
    pub agent: ResolvedAgent,
    pub task_name: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_policies: HashMap<String, OutputPolicy>,
    #[serde(default)]
    pub output_schemas: HashMap<String, OutputSchema>,
    pub parallel: bool,
    #[serde(default)]
    pub phase: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_outputs_from: Option<CompiledSelectedOutputsFrom>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledSelectedOutputsFrom {
    pub source_plan: String,
    pub output_contract: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputReusePolicy {
    MustProduce,
    AllowUnchangedExisting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPolicy {
    pub reuse_policy: OutputReusePolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputSchema {
    pub contract_id: String,
    pub format: String,
    pub human_format: Option<String>,
    pub machine_format: Option<String>,
    pub validation_mode: Option<String>,
    pub normalized_artifact_name: Option<String>,
    pub raw_artifact_name: Option<String>,
    pub required_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledTransition {
    pub to: String,
    pub condition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledLoop {
    pub counter: String,
    pub max: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DegradedOutputPolicy {
    pub mode: String,
    pub contracts: Vec<String>,
    pub failure_kinds: Vec<String>,
    pub max_settlement: String,
}

impl Default for DegradedOutputPolicy {
    fn default() -> Self {
        Self {
            mode: "deny".into(),
            contracts: Vec::new(),
            failure_kinds: Vec::new(),
            max_settlement: "valid_outputs_from_failed_execution".into(),
        }
    }
}
