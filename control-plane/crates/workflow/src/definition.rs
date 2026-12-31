//! Serde types for workflow YAML definitions.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Deserialize, Serialize)]
pub struct WorkflowFile {
    pub schema_version: Option<u32>,
    pub workflow: Option<WorkflowMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<DiscoveryDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_run_continuation: Option<serde_json::Value>,
    pub variables: Option<HashMap<String, serde_yaml::Value>>,
    pub initial_state: String,
    pub states: HashMap<String, WorkflowState>,
    pub scoring: Option<serde_yaml::Value>,
    pub failure_policy: Option<serde_yaml::Value>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct WorkflowMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_context_contract_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_obligation_schema_version: Option<u32>,
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub family: Option<String>,
    pub risk_class: Option<String>,
    pub stack: Option<String>,
    pub uses_agent_catalog: Option<String>,
    pub required_providers: Option<Vec<String>>,
    pub execution: Option<serde_yaml::Value>,
    pub idea_input: Option<serde_yaml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closeout_readiness_mode: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DiscoveryDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_broad_discovery_policy: Option<LegacyBroadDiscoveryPolicyDef>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LegacyBroadDiscoveryPolicyDef {
    Disabled,
    WorkflowOptIn,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct WorkflowState {
    pub label: String,
    #[serde(rename = "type")]
    pub state_type: Option<String>,
    pub owner: String,
    pub approval: Option<String>,
    pub approval_policy: Option<String>,
    /// Frozen human-decision contract. Absence preserves legacy approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation_contract: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    pub run: Option<RunBlock>,
    pub run_after_approval: Option<RunBlock>,
    #[serde(rename = "loop")]
    pub loop_config: Option<LoopConfig>,
    pub transitions: Option<Vec<Transition>>,
    pub degraded_output_policy: Option<DegradedOutputPolicyDef>,
}

impl WorkflowState {
    pub fn is_manual_gate(&self) -> bool {
        self.state_type.as_deref() == Some("manual_gate")
            || self.approval.as_deref() == Some("required")
    }

    pub fn is_unsafe_for_escalation(&self) -> bool {
        self.is_manual_gate()
            || matches!(
                self.state_type.as_deref(),
                Some(t) if !matches!(t, "start" | "end" | "manual_gate")
            )
    }

    pub fn is_end(&self) -> bool {
        self.state_type.as_deref() == Some("end")
    }

    pub fn is_start(&self) -> bool {
        self.state_type.as_deref() == Some("start")
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunBlock {
    pub sequence: Option<Vec<AgentTask>>,
    pub parallel: Option<Vec<AgentTask>>,
    pub then: Option<Vec<AgentTask>>,
    #[serde(default)]
    pub dynamic_parallel: Option<DynamicParallelDef>,
    #[serde(default)]
    pub system_task: Option<SystemTaskDef>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DynamicParallelDef {
    pub selector_artifact: String,
    pub output_contract: String,
    #[serde(default)]
    pub inputs: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SystemTaskDef {
    pub task_type: String,
    pub executor_mode: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentTask {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditional_inputs: Vec<crate::plan::ConditionalInput>,
    pub agent: String,
    pub task: String,
    pub inputs: Option<Vec<String>>,
    pub outputs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_policies: Option<HashMap<String, OutputPolicyDef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_outputs_from: Option<SelectedOutputsFromDef>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SelectedOutputsFromDef {
    pub source_plan: String,
    pub output_contract: String,
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct OutputPolicyDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_policy: Option<OutputReusePolicyDef>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputReusePolicyDef {
    MustProduce,
    AllowUnchangedExisting,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Transition {
    pub to: String,
    pub when: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DegradedOutputPolicyDef {
    pub mode: String,
    pub contracts: Option<Vec<String>>,
    pub failure_kinds: Option<Vec<String>>,
    pub max_settlement: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LoopConfig {
    pub counter: String,
    pub max: serde_yaml::Value,
}

pub fn load(path: &str) -> anyhow::Result<WorkflowFile> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read workflow YAML at '{path}': {e}"))?;
    serde_yaml::from_str(&content)
        .map_err(|e| anyhow::anyhow!("Failed to parse workflow YAML at '{path}': {e}"))
}
