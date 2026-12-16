//! Serde types for agent catalog YAML files.

use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainCacheScope {
    Run,
    Session,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolchainCachePolicyYaml {
    pub version: u32,
    pub enabled: bool,
    pub xcode_scope: Option<ToolchainCacheScope>,
    pub go_scope: Option<ToolchainCacheScope>,
}

impl ToolchainCachePolicyYaml {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "toolchain_cache_policy.version={} is not supported; only version 1 is valid",
            self.version
        );
        Ok(())
    }
}

pub const CATALOG_SNAPSHOT_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentCatalogFile {
    pub schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_snapshot_format_version: Option<u32>,
    pub app: Option<serde_yaml::Value>,
    pub paths: Option<HashMap<String, String>>,
    pub artifacts: Option<HashMap<String, String>>,
    pub skills: Option<HashMap<String, SkillDef>>,
    pub contracts: Option<HashMap<String, ContractDef>>,
    pub runtime_profiles: Option<HashMap<String, RuntimeProfile>>,
    pub backend_profiles: Option<HashMap<String, BackendProfile>>,
    pub permission_profiles: Option<serde_yaml::Value>,
    pub agents: Option<Vec<AgentEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_policies: Option<Vec<crate::escalation_policy::EscalationPolicyYaml>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SkillDef {
    #[serde(rename = "type")]
    pub skill_type: String,
    pub path: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ContractDef {
    pub format: Option<String>,
    pub human_format: Option<String>,
    pub machine_format: Option<String>,
    pub validation_mode: Option<String>,
    pub normalized_artifact_name: Option<String>,
    pub raw_artifact_name: Option<String>,
    #[serde(default)]
    pub required_fields: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct BackendProfile {
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub temperature: Option<f64>,
    pub max_turns: Option<u32>,
    pub structured_output: Option<String>,
    pub mcp: Option<Vec<String>>,
    pub runtime_profile: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RuntimeProfile {
    pub capability_class: Option<String>,
    pub adapter_family: Option<String>,
    pub transport_kind: Option<String>,
    pub mcp_realization_path: Option<String>,
    pub requires: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorktreePolicy {
    pub strategy: String,
    pub path: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub write_enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ContinuationCapabilityYaml {
    pub enabled: bool,
    #[serde(default)]
    pub allowed_triggers: Vec<String>,
    #[serde(default)]
    pub allowed_session_scope: Vec<String>,
    #[serde(default)]
    pub forbidden_stage_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_handle_continuation: Option<LiveHandleContinuationYaml>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_resurrection: Option<ProviderSessionResurrectionYaml>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_only_recovery: Option<OutputOnlyRecoveryYaml>,
    #[serde(default)]
    pub require_same_worktree: bool,
    #[serde(default)]
    pub require_no_unresolved_side_effects: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LiveHandleContinuationYaml {
    pub enabled: bool,
    #[serde(default)]
    pub require_live_session: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OutputOnlyRecoveryYaml {
    pub enabled: bool,
    #[serde(default)]
    pub allowed_triggers: Vec<String>,
    #[serde(default)]
    pub require_live_session: bool,
    #[serde(default)]
    pub source_edit_allowance: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProviderSessionResurrectionYaml {
    pub enabled: bool,
    #[serde(default)]
    pub allowed_triggers: Vec<String>,
    #[serde(default)]
    pub require_recorded_provider_session_id: bool,
    #[serde(default)]
    pub fail_closed_when_unsupported: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemRole {
    Lead,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AgentEntry {
    pub id: String,
    pub title: Option<String>,
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_role: Option<SystemRole>,
    pub backend_profile: String,
    pub permission_profile: Option<String>,
    pub skill_ref: Option<String>,
    pub skill_role: Option<String>,
    pub session_reuse_scope: Option<String>,
    pub session_family_id: Option<String>,
    pub inputs: Option<Vec<String>>,
    pub outputs: Option<Vec<String>>,
    pub output_contract: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_resolution_contract: Option<String>,
    pub requires_human_approval: Option<bool>,
    pub prompt: Option<String>,
    pub notes: Option<String>,
    pub worktree_policy: Option<WorktreePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_capability: Option<ContinuationCapabilityYaml>,
    pub required_tools: Option<Vec<String>>,
    #[serde(default)]
    pub xcode_broker_required: Option<bool>,
    #[serde(default)]
    pub xcode_shim_injection_signal: Option<bool>,
    #[serde(default)]
    pub requires_xcode_host_execution: Option<bool>,
    #[serde(default)]
    pub routing: Option<RoutingMetadataYaml>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_cache_policy: Option<ToolchainCachePolicyYaml>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RoutingMetadataYaml {
    pub routing_id: String,
    pub family: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub stacks: Vec<String>,
    #[serde(default)]
    pub surfaces: Vec<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub enabled_for_proposal_review: bool,
    pub rollout_wave: Option<String>,
    #[serde(default)]
    pub mandatory_when: Vec<String>,
    #[serde(default)]
    pub usually_pair_with: Vec<String>,
    #[serde(default)]
    pub close_alternatives: Vec<String>,
    #[serde(default)]
    pub strong_proposal_keywords: Vec<String>,
    #[serde(default)]
    pub strong_repo_files: Vec<String>,
    #[serde(default)]
    pub strong_repo_symbols: Vec<String>,
    #[serde(default)]
    pub score_weights: domain::routing::ScoreWeights,
}

pub fn validate_catalog_has_exactly_one_system_lead(
    catalog: &AgentCatalogFile,
) -> Result<&AgentEntry> {
    let leads: Vec<_> = catalog
        .agents
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|a| a.system_role == Some(SystemRole::Lead))
        .collect();
    match leads.as_slice() {
        [lead] => {
            validate_system_lead_runtime_coverage(catalog, lead)?;
            Ok(*lead)
        }
        [] => bail!(
            "lead_missing: executable agent catalog must declare exactly one agents[].system_role=lead"
        ),
        _ => {
            let ids = leads.iter().map(|a| a.id.as_str()).collect::<Vec<_>>().join(", ");
            bail!("lead_ambiguous: executable agent catalog declares multiple system leads: {ids}")
        }
    }
}

fn validate_system_lead_runtime_coverage(
    catalog: &AgentCatalogFile,
    lead: &AgentEntry,
) -> Result<()> {
    let bps = catalog
        .backend_profiles
        .as_ref()
        .ok_or_else(|| anyhow!("lead_backend_profile_missing: backend_profiles is empty"))?;
    ensure!(
        bps.contains_key(&lead.backend_profile),
        "lead_backend_profile_missing: system lead '{}' references unknown backend_profile '{}'",
        lead.id,
        lead.backend_profile
    );
    let perm = lead.permission_profile.as_deref().ok_or_else(|| {
        anyhow!(
            "lead_permission_profile_missing: system lead '{}' must declare permission_profile",
            lead.id
        )
    })?;
    let has_perm = matches!(
        catalog.permission_profiles.as_ref(),
        Some(serde_yaml::Value::Mapping(m)) if m.contains_key(serde_yaml::Value::String(perm.into()))
    );
    ensure!(
        has_perm,
        "lead_permission_profile_missing: system lead '{}' references unknown permission_profile '{perm}'",
        lead.id
    );
    let cid = lead.lead_resolution_contract.as_deref().ok_or_else(|| {
        anyhow!(
            "lead_resolution_contract_missing: system lead '{}' must declare lead_resolution_contract",
            lead.id
        )
    })?;
    let contracts = catalog
        .contracts
        .as_ref()
        .ok_or_else(|| anyhow!("lead_resolution_contract_missing: contracts is empty"))?;
    ensure!(
        contracts.contains_key(cid),
        "lead_resolution_contract_missing: system lead '{}' references unknown lead_resolution_contract '{cid}'",
        lead.id
    );
    Ok(())
}

pub fn validate_catalog_snapshot_format_version(catalog: &AgentCatalogFile) -> Result<bool> {
    let has_policy = catalog
        .agents
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .any(|a| a.toolchain_cache_policy.is_some());
    match catalog.catalog_snapshot_format_version {
        None if !has_policy => Ok(false),
        None => bail!(
            "frozen_snapshot_contract_incompatible: catalog snapshot contains toolchain_cache_policy \
             entries but omits catalog_snapshot_format_version; mixed-version snapshot is not supported"
        ),
        Some(CATALOG_SNAPSHOT_FORMAT_VERSION) => Ok(true),
        Some(v) => bail!(
            "frozen_snapshot_contract_incompatible: catalog snapshot requires format version {v} \
             but this reader only supports version {CATALOG_SNAPSHOT_FORMAT_VERSION}"
        ),
    }
}

pub fn validate_toolchain_cache_policies(catalog: &AgentCatalogFile) -> Result<()> {
    for agent in catalog.agents.as_deref().unwrap_or(&[]) {
        if let Some(p) = &agent.toolchain_cache_policy {
            p.validate()
                .map_err(|e| anyhow!("agent '{}': {e}", agent.id))?;
        }
    }
    Ok(())
}

pub fn load(path: &str) -> Result<AgentCatalogFile> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow!("Failed to read agent catalog YAML at '{path}': {e}"))?;
    serde_yaml::from_str(&content)
        .map_err(|e| anyhow!("Failed to parse agent catalog YAML at '{path}': {e}"))
}
