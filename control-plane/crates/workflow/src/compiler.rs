//! Workflow compiler: resolves a workflow definition + agent catalog into
//! a ready-to-execute `RunPlan`.
//!
//! Mirrors the Swift `RunPlanCompiler.previewCompile()` flow:
//! 1. Parse both YAML files
//! 2. Build agent→(provider, model) lookup
//! 3. Resolve each state's owner and task agents
//! 4. Resolve loop max values from variables
//! 5. Return a `RunPlan`

use anyhow::{Context, Result};
use domain::codex_model_variant_policy::{
    load_pinned_policy_v1, CodexModelVariantPolicyV1, AUTHORED_CODEX_PROVIDER,
    CANONICAL_CODEX_PROVIDER, CODEX_MODEL_VARIANT_POLICY_BYTES_V1,
    CODEX_MODEL_VARIANT_POLICY_FILE_V1,
};
use domain::provider::ProviderFamily;
use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::thread;
use tracing::{info, warn};

use crate::catalog;
use crate::definition;
use crate::direct_command::DirectCommandScan;
use crate::plan::*;

const WORKFLOW_COMPILE_STACK_BYTES: usize = 16 * 1024 * 1024;
const MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1: usize = 4 * 1024 * 1024;
const MAX_NEW_RUN_CATALOG_YAML_BYTES_V1: usize = 8 * 1024 * 1024;
const MAX_NEW_RUN_YAML_DEPTH_V1: usize = 64;
const MAX_NEW_RUN_YAML_NODES_V1: usize = 100_000;

/// Compile a workflow YAML + agent catalog YAML into a `RunPlan`.
///
/// Both paths must be readable files. The compiler validates that every
/// agent referenced by the workflow exists in the catalog and has a
/// resolvable backend profile.
pub fn compile(workflow_path: &str, catalog_path: &str) -> Result<RunPlan> {
    let workflow_path = workflow_path.to_string();
    let catalog_path = catalog_path.to_string();
    compile_on_dedicated_stack(move || compile_on_current_thread(&workflow_path, &catalog_path))
}

#[derive(Debug)]
pub struct NewRunAdmissionV1 {
    plan: RunPlan,
}

impl NewRunAdmissionV1 {
    pub fn plan(&self) -> &RunPlan {
        &self.plan
    }

    pub fn into_plan(self) -> RunPlan {
        self.plan
    }
}

/// Compile the only plan shape admitted for a newly created production Run.
/// Workflow and catalog sources are each read once, duplicate-checked, and
/// typed-decoded from the same owned YAML value before compilation.
pub fn compile_for_new_run_v1(
    workflow_path: &str,
    catalog_path: &str,
) -> Result<NewRunAdmissionV1> {
    let workflow_path = workflow_path.to_string();
    let catalog_path = catalog_path.to_string();
    let plan = compile_on_dedicated_stack(move || {
        compile_for_new_run_v1_on_current_thread(&workflow_path, &catalog_path)
    })?;
    Ok(NewRunAdmissionV1 { plan })
}

fn compile_for_new_run_v1_on_current_thread(
    workflow_path: &str,
    catalog_path: &str,
) -> Result<RunPlan> {
    compile_for_new_run_v1_with_reader_on_current_thread(
        workflow_path,
        catalog_path,
        |path, limit, source_name| read_bounded_new_run_yaml_v1(path, limit, source_name),
    )
}

fn compile_for_new_run_v1_with_reader_on_current_thread<F>(
    workflow_path: &str,
    catalog_path: &str,
    mut read_source: F,
) -> Result<RunPlan>
where
    F: FnMut(&Path, usize, &'static str) -> Result<Vec<u8>>,
{
    let workflow_bytes = read_source(
        Path::new(workflow_path),
        MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1,
        "workflow",
    )
    .with_context(|| format!("reading workflow YAML at '{workflow_path}'"))?;
    let catalog_bytes = read_source(
        Path::new(catalog_path),
        MAX_NEW_RUN_CATALOG_YAML_BYTES_V1,
        "agent catalog",
    )
    .with_context(|| format!("reading agent catalog YAML at '{catalog_path}'"))?;

    let workflow_raw = parse_bounded_admission_yaml_v1(&workflow_bytes).map_err(|error| {
        anyhow::anyhow!("parsing workflow YAML at '{workflow_path}': {error:#}")
    })?;
    let catalog_raw = parse_bounded_admission_yaml_v1(&catalog_bytes).map_err(|error| {
        anyhow::anyhow!("parsing agent catalog YAML at '{catalog_path}': {error:#}")
    })?;
    let wf: definition::WorkflowFile = serde_yaml::from_value(workflow_raw.clone())
        .with_context(|| format!("decoding workflow YAML at '{workflow_path}'"))?;
    let cat: catalog::AgentCatalogFile = serde_yaml::from_value(catalog_raw.clone())
        .with_context(|| format!("decoding agent catalog YAML at '{catalog_path}'"))?;

    let catalog_base = Path::new(catalog_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let policy_path = catalog_base.join(CODEX_MODEL_VARIANT_POLICY_FILE_V1);
    let policy_bytes = read_bounded_codex_policy_v1(&policy_path).with_context(|| {
        format!(
            "reading codex model variant policy at '{}'",
            policy_path.display()
        )
    })?;
    let policy = load_pinned_policy_v1(&policy_bytes)
        .map_err(|error| anyhow::anyhow!("loading codex model variant policy: {error}"))?;
    validate_authored_codex_matrix(&cat, &policy)?;

    let (catalog_snapshot_json, embedded_skill_bundles) =
        prepare_initial_catalog_snapshot(&cat, &catalog_raw, &catalog_base)?;
    let plan = compile_loaded(
        wf,
        &cat,
        workflow_raw,
        catalog_raw,
        &catalog_base,
        None,
        Some(catalog_snapshot_json),
        Some(embedded_skill_bundles),
        Some("agent_mission_context_v1".to_string()),
    )?;
    validate_resolved_codex_matrix(&plan, &policy)?;
    validate_new_run_providers(&plan, &cat)?;
    Ok(plan)
}

fn read_bounded_new_run_yaml_v1(
    path: &Path,
    limit: usize,
    source_name: &'static str,
) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        anyhow::bail!("new_run_yaml_size_exceeded: {source_name} YAML exceeds {limit} bytes");
    }
    Ok(bytes)
}

fn read_bounded_codex_policy_v1(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(CODEX_MODEL_VARIANT_POLICY_BYTES_V1);
    file.take(CODEX_MODEL_VARIANT_POLICY_BYTES_V1 as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > CODEX_MODEL_VARIANT_POLICY_BYTES_V1 {
        anyhow::bail!(
            "policy_bytes_mismatch: policy exceeds {} bytes",
            CODEX_MODEL_VARIANT_POLICY_BYTES_V1
        );
    }
    Ok(bytes)
}

fn parse_bounded_admission_yaml_v1(bytes: &[u8]) -> Result<serde_yaml::Value> {
    parse_duplicate_aware_yaml_with_budget_v1(
        bytes,
        MAX_NEW_RUN_YAML_DEPTH_V1,
        MAX_NEW_RUN_YAML_NODES_V1,
    )
}

fn compile_on_current_thread(workflow_path: &str, catalog_path: &str) -> Result<RunPlan> {
    let wf = definition::load(workflow_path).context("loading workflow definition")?;
    let cat = catalog::load(catalog_path).context("loading agent catalog")?;
    let workflow_raw =
        load_raw_yaml_value(workflow_path).context("loading raw workflow YAML for P051 lint")?;
    let catalog_raw =
        load_raw_yaml_value(catalog_path).context("loading raw catalog YAML for P051 lint")?;
    let catalog_base = Path::new(catalog_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let (catalog_snapshot_json, embedded_skill_bundles) =
        prepare_initial_catalog_snapshot(&cat, &catalog_raw, &catalog_base)?;

    compile_loaded(
        wf,
        &cat,
        workflow_raw,
        catalog_raw,
        &catalog_base,
        None,
        Some(catalog_snapshot_json),
        Some(embedded_skill_bundles),
        Some("agent_mission_context_v1".to_string()),
    )
}

/// Compile a run plan from the immutable workflow/catalog snapshots captured
/// when the run was created.
pub fn compile_from_snapshot_json(
    workflow_snapshot_json: &str,
    catalog_snapshot_json: &str,
    catalog_path: &str,
) -> Result<RunPlan> {
    let workflow_snapshot_json = workflow_snapshot_json.to_string();
    let catalog_snapshot_json = catalog_snapshot_json.to_string();
    let catalog_path = catalog_path.to_string();
    compile_on_dedicated_stack(move || {
        compile_from_snapshot_json_on_current_thread(
            &workflow_snapshot_json,
            &catalog_snapshot_json,
            &catalog_path,
        )
    })
}

fn compile_from_snapshot_json_on_current_thread(
    workflow_snapshot_json: &str,
    catalog_snapshot_json: &str,
    catalog_path: &str,
) -> Result<RunPlan> {
    let catalog_value: serde_json::Value =
        serde_json::from_str(catalog_snapshot_json).context("parsing catalog snapshot JSON")?;
    let wf: definition::WorkflowFile =
        serde_json::from_str(workflow_snapshot_json).context("parsing workflow snapshot JSON")?;
    let cat: catalog::AgentCatalogFile =
        serde_json::from_str(catalog_snapshot_json).context("parsing catalog snapshot JSON")?;
    let snapshot_contract = validate_frozen_catalog_contract(&cat, &catalog_value)?;
    let workflow_raw =
        serde_yaml::to_value(&wf).context("building workflow snapshot value for P051 lint")?;
    let catalog_raw =
        serde_yaml::to_value(&cat).context("building catalog snapshot value for P051 lint")?;
    let catalog_base = Path::new(catalog_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let snapshots = SnapshotJson {
        workflow_json: workflow_snapshot_json.to_string(),
        catalog_json: catalog_snapshot_json.to_string(),
    };

    compile_loaded(
        wf,
        &cat,
        workflow_raw,
        catalog_raw,
        &catalog_base,
        Some(snapshots),
        None,
        snapshot_contract.skill_bundles,
        snapshot_contract.mission_context_version,
    )
}

fn compile_on_dedicated_stack<F>(compile: F) -> Result<RunPlan>
where
    F: FnOnce() -> Result<RunPlan> + Send + 'static,
{
    thread::Builder::new()
        .name("workflow-compile".to_string())
        .stack_size(WORKFLOW_COMPILE_STACK_BYTES)
        .spawn(compile)
        .context("spawning workflow compile thread")?
        .join()
        .map_err(|panic| {
            if let Some(message) = panic.downcast_ref::<&str>() {
                anyhow::anyhow!("workflow compile thread panicked: {message}")
            } else if let Some(message) = panic.downcast_ref::<String>() {
                anyhow::anyhow!("workflow compile thread panicked: {message}")
            } else {
                anyhow::anyhow!("workflow compile thread panicked")
            }
        })?
}

struct SnapshotJson {
    workflow_json: String,
    catalog_json: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChainworksCompiledSnapshot {
    schema_version: u32,
    mission_context_version: String,
    skill_bundles: BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>,
}

struct CatalogSnapshotContract {
    skill_bundles: Option<BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>>,
    mission_context_version: Option<String>,
}

fn prepare_initial_catalog_snapshot(
    catalog: &catalog::AgentCatalogFile,
    catalog_raw: &serde_yaml::Value,
    catalog_base: &Path,
) -> Result<(
    String,
    BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>,
)> {
    let raw_mapping = catalog_raw
        .as_mapping()
        .ok_or_else(|| anyhow::anyhow!("agent catalog root must be a mapping"))?;
    for compiler_owned_key in ["catalog_snapshot_format_version", "chainworks_compiled"] {
        if raw_mapping.contains_key(serde_yaml::Value::String(compiler_owned_key.to_string())) {
            anyhow::bail!(
                "author agent catalog must not provide compiler-owned field '{compiler_owned_key}'"
            );
        }
    }

    let referenced = referenced_external_skills(catalog)?;
    let mut skill_bundles = BTreeMap::new();
    for (skill_id, skill_def) in referenced {
        let relative_path = skill_def
            .path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("external_skill '{skill_id}' missing 'path'"))?;
        let loaded = crate::skill_bundle::load_skill_bundle(catalog_base, relative_path)
            .with_context(|| format!("loading external skill '{skill_id}'"))?;
        let _ = loaded.body;
        skill_bundles.insert(skill_id, loaded.embedded);
    }

    let extension = ChainworksCompiledSnapshot {
        schema_version: 1,
        mission_context_version: "agent_mission_context_v1".to_string(),
        skill_bundles: skill_bundles.clone(),
    };
    let mut enriched = serde_json::to_value(catalog)
        .context("converting agent catalog to compiler-owned snapshot value")?;
    let object = enriched
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("agent catalog snapshot must be an object"))?;
    object.insert(
        "catalog_snapshot_format_version".to_string(),
        serde_json::json!(2),
    );
    object.insert(
        "chainworks_compiled".to_string(),
        serde_json::to_value(extension).context("serializing chainworks_compiled")?,
    );
    let snapshot =
        canonical_json_string(&enriched).context("serializing enriched agent catalog snapshot")?;
    Ok((snapshot, skill_bundles))
}

fn validate_frozen_catalog_contract(
    catalog: &catalog::AgentCatalogFile,
    catalog_value: &serde_json::Value,
) -> Result<CatalogSnapshotContract> {
    let object = catalog_value.as_object().ok_or_else(|| {
        anyhow::anyhow!("frozen_snapshot_contract_incompatible: catalog snapshot is not an object")
    })?;
    let extension_value = object.get("chainworks_compiled");

    match catalog.catalog_snapshot_format_version {
        None | Some(1) => {
            if extension_value.is_some() {
                anyhow::bail!(
                    "frozen_snapshot_contract_incompatible: legacy catalog snapshot may not contain chainworks_compiled"
                );
            }
            catalog::validate_catalog_snapshot_format_version(catalog)?;
            if let Some(skill_id) = referenced_external_skills(catalog)?.keys().next() {
                anyhow::bail!(
                    "frozen_snapshot_contract_incompatible: legacy frozen catalog cannot reference external skill '{skill_id}' without authenticated embedded bytes"
                );
            }
            Ok(CatalogSnapshotContract {
                skill_bundles: None,
                mission_context_version: None,
            })
        }
        Some(2) => {
            let extension_value = extension_value.ok_or_else(|| {
                anyhow::anyhow!(
                    "frozen_snapshot_contract_incompatible: catalog format 2 requires chainworks_compiled"
                )
            })?;
            let extension: ChainworksCompiledSnapshot =
                serde_json::from_value(extension_value.clone()).map_err(|error| {
                    anyhow::anyhow!(
                        "frozen_snapshot_contract_incompatible: invalid chainworks_compiled: {error}"
                    )
                })?;
            if extension.schema_version != 1
                || extension.mission_context_version != "agent_mission_context_v1"
            {
                anyhow::bail!(
                    "frozen_snapshot_contract_incompatible: unsupported chainworks_compiled contract"
                );
            }

            let referenced = referenced_external_skills(catalog)?;
            let expected: Vec<_> = referenced.keys().cloned().collect();
            let actual: Vec<_> = extension.skill_bundles.keys().cloned().collect();
            if actual != expected {
                anyhow::bail!(
                    "frozen_snapshot_contract_incompatible: embedded skill cardinality mismatch; expected {expected:?}, got {actual:?}"
                );
            }
            for (skill_id, skill_def) in referenced {
                let relative_path = skill_def.path.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "frozen_snapshot_contract_incompatible: external_skill '{skill_id}' missing path"
                    )
                })?;
                let bundle = extension.skill_bundles.get(&skill_id).ok_or_else(|| {
                    anyhow::anyhow!(
                        "frozen_snapshot_contract_incompatible: embedded skill '{skill_id}' missing"
                    )
                })?;
                crate::skill_bundle::validate_embedded_skill_bundle(bundle, relative_path)
                    .with_context(|| {
                        format!(
                            "frozen_snapshot_contract_incompatible: validating embedded skill '{skill_id}'"
                        )
                    })?;
            }

            Ok(CatalogSnapshotContract {
                skill_bundles: Some(extension.skill_bundles),
                mission_context_version: Some(extension.mission_context_version),
            })
        }
        Some(version) => anyhow::bail!(
            "frozen_snapshot_contract_incompatible: unsupported catalog snapshot format version {version}"
        ),
    }
}

fn referenced_external_skills(
    catalog: &catalog::AgentCatalogFile,
) -> Result<BTreeMap<String, catalog::SkillDef>> {
    let skills = catalog.skills.as_ref();
    let mut referenced = BTreeMap::new();
    for agent in catalog.agents.as_deref().unwrap_or_default() {
        let Some(skill_ref) = agent.skill_ref.as_ref() else {
            continue;
        };
        let skill = skills
            .and_then(|skills| skills.get(skill_ref))
            .ok_or_else(|| anyhow::anyhow!("skill_ref '{skill_ref}' not found in catalog"))?;
        if skill.skill_type == "external_skill" {
            referenced.insert(skill_ref.clone(), skill.clone());
        }
    }
    Ok(referenced)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct ProposalRepairBudget {
    max_attempts_per_defect: u8,
    max_total_attempts: u8,
}

impl ProposalRepairBudget {
    fn default_for_new_run() -> Self {
        Self {
            max_attempts_per_defect: 2,
            max_total_attempts: 2,
        }
    }

    fn from_execution(declared: Option<&serde_yaml::Value>) -> Result<Self> {
        let budget = match declared {
            Some(value) => serde_yaml::from_value(value.clone())
                .context("invalid workflow.execution.proposal_repair_budget")?,
            None => Self::default_for_new_run(),
        };
        anyhow::ensure!(
            budget.max_attempts_per_defect == 2 && (1..=64).contains(&budget.max_total_attempts),
            "proposal_repair_budget requires two attempts per defect and a total from one through 64"
        );
        Ok(budget)
    }
}

fn compile_loaded(
    mut wf: definition::WorkflowFile,
    cat: &catalog::AgentCatalogFile,
    workflow_raw: serde_yaml::Value,
    catalog_raw: serde_yaml::Value,
    catalog_base: &Path,
    snapshots: Option<SnapshotJson>,
    catalog_snapshot_override: Option<String>,
    embedded_skill_bundles: Option<BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>>,
    mission_context_version: Option<String>,
) -> Result<RunPlan> {
    catalog::validate_catalog_has_exactly_one_system_lead(cat)?;
    catalog::validate_toolchain_cache_policies(cat)?;
    let direct_command_scan =
        crate::direct_command::scan_catalog(cat, &wf, &workflow_raw, &catalog_raw);
    direct_command_scan.ensure_no_errors()?;
    let workflow_family = wf
        .workflow
        .as_ref()
        .and_then(|m| m.family.clone())
        .or_else(|| wf.workflow.as_ref().and_then(|m| m.id.clone()))
        .ok_or_else(|| anyhow::anyhow!("workflow.family or workflow.id is required"))?;
    let risk_class = wf
        .workflow
        .as_ref()
        .and_then(|m| m.risk_class.clone())
        .or_else(|| Some("standard".to_string()));
    let stack = wf
        .workflow
        .as_ref()
        .and_then(|m| m.stack.clone())
        .or_else(|| Some("unknown".to_string()));
    let legacy_broad_discovery_policy = wf
        .discovery
        .as_ref()
        .and_then(|discovery| discovery.legacy_broad_discovery_policy)
        .map(|policy| match policy {
            definition::LegacyBroadDiscoveryPolicyDef::Disabled => {
                LegacyBroadDiscoveryPolicy::Disabled
            }
            definition::LegacyBroadDiscoveryPolicyDef::WorkflowOptIn => {
                LegacyBroadDiscoveryPolicy::WorkflowOptIn
            }
        })
        .unwrap_or_default();
    // P077: Extract closeout_readiness_mode from workflow metadata.
    // Accepted values: "advisory" | "enforcement". Absent means advisory.
    let closeout_readiness_mode = wf
        .workflow
        .as_ref()
        .and_then(|m| m.closeout_readiness_mode.clone());
    let review_context_contract_version = wf.workflow.as_ref()
        .and_then(|meta| meta.review_context_contract_version.clone());
    anyhow::ensure!(review_context_contract_version.as_deref().is_none_or(|v| v == "v1"),
        "unsupported review_context_contract_version");
    let transport = wf
        .workflow
        .as_ref()
        .and_then(|meta| meta.execution.as_ref())
        .and_then(|execution| execution.get("artifact_transport"));
    let versioned_outputs = match transport.map(serde_yaml::Value::as_str) {
        None | Some(Some("files")) => false,
        Some(Some("versioned_api")) => true,
        Some(_) => {
            anyhow::bail!("workflow.execution.artifact_transport must be files or versioned_api")
        }
    };
    let proposal_repair = wf
        .workflow
        .as_ref()
        .and_then(|meta| meta.execution.as_ref())
        .and_then(|execution| execution.get("proposal_repair"));
    let targeted_proposal_repair = match proposal_repair.map(serde_yaml::Value::as_str) {
        None => false,
        Some(Some("targeted_v1")) => true,
        Some(_) => anyhow::bail!("workflow.execution.proposal_repair must be targeted_v1 when set"),
    };
    if targeted_proposal_repair && !versioned_outputs {
        anyhow::bail!(
            "workflow.execution.proposal_repair targeted_v1 requires artifact_transport versioned_api"
        );
    }
    let execution = wf.workflow.as_ref().and_then(|meta| meta.execution.as_ref());
    let file_control = match execution.and_then(|settings| settings.get("proposal_file_control")) {
        None => false,
        Some(value) if value.as_str() == Some("atomic_v1") => true,
        Some(_) => anyhow::bail!("workflow.execution.proposal_file_control must be atomic_v1"),
    };
    let declared_budget = execution.and_then(|settings| settings.get("proposal_repair_budget"));
    let repair_backend_profile = execution.and_then(|settings| settings.get("proposal_repair_backend_profile"))
        .map(|value| -> Result<String> {
            let id = value.as_str().filter(|id| !id.is_empty() && id.len() <= 128)
                .context("proposal_repair_backend_profile must name a catalog backend profile")?;
            Ok(id.to_owned())
        }).transpose()?;
    anyhow::ensure!(
        targeted_proposal_repair || (!file_control && declared_budget.is_none() && repair_backend_profile.is_none()),
        "proposal_file_control, proposal_repair_budget and proposal_repair_backend_profile require targeted_v1"
    );
    let budget = ProposalRepairBudget::from_execution(declared_budget)?;
    if targeted_proposal_repair && snapshots.is_none() {
        let execution = wf.workflow.as_mut()
            .and_then(|meta| meta.execution.as_mut())
            .and_then(serde_yaml::Value::as_mapping_mut)
            .context("targeted repair requires execution settings")?;
        execution.insert("proposal_repair_budget".into(), serde_yaml::to_value(&budget)?);
    }
    let review_obligation_schema_version = if let Some(meta) = wf.workflow.as_mut() {
        let v1 = review_context_contract_version.as_deref() == Some("v1");
        let current = domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION;
        anyhow::ensure!(meta.review_obligation_schema_version.is_none_or(|version| v1 && version == current),
            "unsupported review_obligation_schema_version");
        if v1 && snapshots.is_none() {
            meta.review_obligation_schema_version = Some(current);
        }
        meta.review_obligation_schema_version
    } else {
        None
    };
    let workflow_snapshot_json = match snapshots.as_ref() {
        Some(snapshot) => snapshot.workflow_json.clone(),
        None => canonical_json_string(&wf).context("serializing canonical workflow snapshot")?,
    };
    let catalog_snapshot_json = match snapshots.as_ref() {
        Some(snapshot) => snapshot.catalog_json.clone(),
        None => catalog_snapshot_override.unwrap_or(
            canonical_json_string(cat).context("serializing canonical agent catalog snapshot")?,
        ),
    };
    let workflow_snapshot_hash = sha256_string(&workflow_snapshot_json);
    let catalog_snapshot_hash = sha256_string(&catalog_snapshot_json);

    let agent_lookup = build_agent_lookup(
        cat,
        catalog_base,
        &direct_command_scan,
        embedded_skill_bundles.as_ref(),
    )?;
    let contract_lookup = build_contract_lookup(cat);

    // Convert variables from serde_yaml::Value to serde_json::Value.
    let mut variables: HashMap<String, serde_json::Value> = wf
        .variables
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| {
            let json = yaml_to_json(&v);
            (k, json)
        })
        .collect();
    // P114 is selected only by the frozen execution declaration. An authored
    // variable cannot opt a legacy workflow into a different permission model.
    variables.remove("p114_targeted_repair");
    variables.remove("p114_proposal_file_control");
    variables.remove("p114_repair_budget");
    if targeted_proposal_repair {
        variables.insert("p114_targeted_repair".to_owned(), serde_json::Value::Bool(true));
        variables.insert("p114_repair_budget".to_owned(), serde_json::to_value(&budget)?);
    }
    if file_control {
        variables.insert("p114_proposal_file_control".to_owned(), serde_json::Value::Bool(true));
    }

    let mut states = HashMap::new();
    for (state_id, state_def) in &wf.states {
        let compiled = compile_state(
            state_id,
            state_def,
            &agent_lookup,
            &contract_lookup,
            &variables,
        )?;
        states.insert(state_id.clone(), compiled);
    }
    if targeted_proposal_repair {
        for state in states.values_mut() {
            for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
                if task.agent.agent_id == "proposal_writer" && task.task_name == "refine_proposal" {
                    if let Some(id) = repair_backend_profile.as_deref() {
                        let profile = cat.backend_profiles.as_ref().and_then(|profiles| profiles.get(id))
                            .with_context(|| format!("unknown proposal_repair_backend_profile: {id}"))?;
                        validate_bounded_text_profile(profile)?;
                        task.agent.backend_profile_id = Some(id.to_owned());
                        task.agent.provider = ProviderFamily::canonicalize_alias(&profile.provider)?;
                        task.agent.model = profile.model.clone();
                        task.agent.effort = profile.effort.clone();
                        task.agent.max_turns = profile.max_turns;
                        task.agent.temperature = profile.temperature;
                    }
                    task.agent.worktree_write_enabled = false;
                    task.agent.worktree_strategy = None;
                    task.agent.requested_mcp_server_ids.clear();
                    task.agent.xcode_broker_required = false;
                    task.agent.xcode_shim_injection_signal = false;
                    task.agent.requires_xcode_host_execution = false;
                }
            }
        }
    }

    // P060: Compile dynamic candidate bindings from routing metadata.
    let dynamic_candidate_bindings = compile_dynamic_candidate_bindings_with_resolved_agents(
        cat,
        &catalog_snapshot_hash,
        &agent_lookup,
    )?;

    // Build the set of unsafe stage IDs for compile validation (SEC-P058-001).
    // is_unsafe_for_escalation() catches manual gates AND any non-compute stage types
    // (release, side_effect, publish, etc.) fail-closed before they exist in YAML.
    let unsafe_stage_ids: std::collections::HashSet<String> = wf
        .states
        .iter()
        .filter(|(_, state_def)| state_def.is_unsafe_for_escalation())
        .map(|(state_id, _)| state_id.clone())
        .collect();

    // SEC-001: also collect agent IDs that own or run tasks in unsafe stages, and the
    // backend_profile_ids of those agents, so agent_id/backend_profile_id bindings can
    // be validated fail-closed against side-effect stages.
    let mut unsafe_agent_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (_, state_def) in wf
        .states
        .iter()
        .filter(|(_, sd)| sd.is_unsafe_for_escalation())
    {
        unsafe_agent_ids.insert(state_def.owner.clone());
        let collect_tasks = |block: &crate::definition::RunBlock| {
            let mut ids = Vec::new();
            for task in block
                .sequence
                .iter()
                .flatten()
                .chain(block.parallel.iter().flatten())
                .chain(block.then.iter().flatten())
            {
                ids.push(task.agent.clone());
            }
            ids
        };
        if let Some(ref run_block) = state_def.run {
            unsafe_agent_ids.extend(collect_tasks(run_block));
        }
        if let Some(ref run_block) = state_def.run_after_approval {
            unsafe_agent_ids.extend(collect_tasks(run_block));
        }
    }
    // Map agent_id → backend_profile_id from catalog for the profile check.
    let unsafe_backend_profile_ids: std::collections::HashSet<String> = cat
        .agents
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|a| unsafe_agent_ids.contains(a.id.as_str()))
        .map(|a| a.backend_profile.clone())
        .collect();

    let all_stage_ids: std::collections::HashSet<String> = wf.states.keys().cloned().collect();
    let escalation_policies = compile_escalation_policies(
        cat,
        &unsafe_stage_ids,
        &unsafe_agent_ids,
        &unsafe_backend_profile_ids,
        &all_stage_ids,
    )?;

    // Artifact name → path template from the catalog's `artifacts:` section.
    let artifact_paths = cat.artifacts.clone().unwrap_or_default();

    // P066: Set run_plan_snapshot_format_version when any compiled agent carries
    // a toolchain_cache_policy.
    let has_toolchain_policy = states.values().any(|s| {
        s.owner.toolchain_cache_policy.is_some()
            || s.tasks
                .iter()
                .any(|t| t.agent.toolchain_cache_policy.is_some())
    });
    let run_plan_snapshot_format_version = if has_toolchain_policy {
        Some(crate::catalog::CATALOG_SNAPSHOT_FORMAT_VERSION)
    } else {
        None
    };

    if versioned_outputs {
        for state in states.values_mut() {
            for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
                for name in ["approved_proposal", "delivery_receipt"] {
                    if name == "delivery_receipt" && !state.is_end { continue; }
                    if task.outputs.iter().any(|output| output == name) {
                        task.outputs.retain(|output| output != name);
                        task.output_schemas.remove(name);
                        if !task.inputs.iter().any(|input| input == name) {
                            task.inputs.push(name.to_owned());
                        }
                    }
                }
            }
        }
    }
    if review_context_contract_version.as_deref() == Some("v1") {
        validate_review_context_contract(&states)?;
        for state in states.values_mut() {
            for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
                task.outputs.retain(|name| name != "review_corpus_bundle_v2");
                task.output_schemas.remove("review_corpus_bundle_v2");
                task.output_policies.remove("review_corpus_bundle_v2");
                if review_obligation_schema_version.is_some() && task.task_name == "aggregate_proposal_reviews" {
                    // Freeze the v1 envelope fields for both transports.
                    for name in ["score_lift_backlog", "proposal_review_summary"] {
                        if let Some(schema) = task.output_schemas.get_mut(name) {
                            for field in ["review_pass_id", "review_corpus_ref"] {
                                if !schema.required_fields.iter().any(|key| key == field) {
                                    schema.required_fields.push(field.into());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(RunPlan {
        review_context_contract_version,
        review_obligation_schema_version,
        versioned_outputs,
        initial_state: wf.initial_state,
        states,
        variables,
        artifact_paths,
        workflow_family: Some(workflow_family),
        risk_class,
        stack,
        legacy_broad_discovery_policy,
        workflow_snapshot_hash,
        catalog_snapshot_hash,
        workflow_snapshot_json,
        catalog_snapshot_json,
        mission_context_version,
        dynamic_candidate_bindings,
        run_plan_snapshot_format_version,
        closeout_readiness_mode,
        escalation_policies,
    })
}

// ---------------------------------------------------------------------------
// Agent lookup
// ---------------------------------------------------------------------------

struct AgentBinding {
    backend_profile_id: String,
    provider: String,
    model: Option<String>,
    effort: Option<String>,
    max_turns: Option<u32>,
    temperature: Option<f64>,
    prompt: Option<String>,
    permission_profile: Option<String>,
    skill_ref: Option<String>,
    skill_role: Option<String>,
    skill_snapshot_hash: Option<String>,
    requested_mcp_server_ids: Vec<String>,
    output_contract: Option<String>,
    resolved_skill: Option<ResolvedSkill>,
    worktree_write_enabled: bool,
    worktree_strategy: Option<String>,
    session_reuse_scope: Option<String>,
    session_family_id: Option<String>,
    xcode_broker_required: bool,
    xcode_shim_injection_signal: bool,
    requires_xcode_host_execution: bool,
    xcode_prompt_lint_warnings: Vec<String>,
    /// P066: Toolchain cache policy from the catalog entry.
    toolchain_cache_policy: Option<crate::plan::ToolchainCachePolicySnapshot>,
}

/// Lookup from output artifact name or explicit contract ID → resolved schema.
/// Built once per compile from the catalog's `contracts:` section by indexing
/// the contract ID, normalized/raw artifact names, and versionless stem aliases.
struct ContractLookup {
    by_contract_id: HashMap<String, OutputSchema>,
    by_output: HashMap<String, OutputSchema>,
}

impl ContractLookup {
    fn resolve(
        &self,
        output_name: &str,
        explicit_contract: Option<&str>,
        output_count: usize,
    ) -> Option<OutputSchema> {
        if let Some(contract_id) = explicit_contract {
            if output_count == 1 || self.output_matches_contract(output_name, contract_id) {
                return self.by_contract_id.get(contract_id).cloned();
            }
        }

        self.by_output.get(output_name).cloned().or_else(|| {
            strip_version_suffix(output_name).and_then(|stem| self.by_output.get(&stem).cloned())
        })
    }

    fn output_matches_contract(&self, output_name: &str, contract_id: &str) -> bool {
        let Some(schema) = self.by_contract_id.get(contract_id) else {
            return false;
        };

        let output_stem = strip_version_suffix(output_name);
        let mut aliases = vec![contract_id];
        if let Some(alias) = schema.normalized_artifact_name.as_deref() {
            aliases.push(alias);
        }
        if let Some(alias) = schema.raw_artifact_name.as_deref() {
            aliases.push(alias);
        }

        aliases.into_iter().any(|alias| {
            output_name == alias
                || strip_version_suffix(alias).as_deref() == Some(output_name)
                || output_stem.as_deref() == Some(alias)
                || output_stem.as_deref() == strip_version_suffix(alias).as_deref()
        })
    }
}

fn build_contract_lookup(cat: &catalog::AgentCatalogFile) -> ContractLookup {
    let mut by_contract_id = HashMap::new();
    let mut by_output = HashMap::new();
    let Some(contracts) = cat.contracts.as_ref() else {
        return ContractLookup {
            by_contract_id,
            by_output,
        };
    };
    for (contract_id, def) in contracts.iter() {
        let schema = OutputSchema {
            contract_id: contract_id.clone(),
            format: def.format.clone().unwrap_or_else(|| "json".to_string()),
            human_format: def.human_format.clone().or_else(|| {
                (def.validation_mode.as_deref() == Some("structured_with_human_companion"))
                    .then_some("markdown".to_string())
            }),
            machine_format: def.machine_format.clone(),
            validation_mode: def.validation_mode.clone(),
            normalized_artifact_name: def.normalized_artifact_name.clone(),
            raw_artifact_name: def.raw_artifact_name.clone(),
            required_fields: def.required_fields.clone(),
        };
        by_contract_id.insert(contract_id.clone(), schema.clone());
        register_contract_alias(&mut by_output, contract_id, &schema);

        // Primary keys: normalized/raw artifact names (stable, machine-readable).
        if let Some(name) = &def.normalized_artifact_name {
            register_contract_alias(&mut by_output, name, &schema);
        }
        if let Some(name) = &def.raw_artifact_name {
            register_contract_alias(&mut by_output, name, &schema);
        }
    }
    ContractLookup {
        by_contract_id,
        by_output,
    }
}

fn register_contract_alias(
    lookup: &mut HashMap<String, OutputSchema>,
    alias: &str,
    schema: &OutputSchema,
) {
    lookup
        .entry(alias.to_string())
        .or_insert_with(|| schema.clone());
    if let Some(stem) = strip_version_suffix(alias) {
        lookup.entry(stem).or_insert_with(|| schema.clone());
    }
}

/// Strip a trailing version suffix from a contract identifier.
///
/// Accepted suffix families intentionally mirror the common stable forms used
/// in the proposal contract: `_vN`, `-vN`, `_VN`, `-VN`.
fn strip_version_suffix(id: &str) -> Option<String> {
    for marker in ["_v", "-v", "_V", "-V"] {
        let Some(idx) = id.rfind(marker) else {
            continue;
        };
        let tail = &id[idx + marker.len()..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return Some(id[..idx].to_string());
        }
    }
    None
}

fn sha256_string(content: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(content.as_bytes());
    format!("{digest:x}")
}

fn canonical_json_string<T: serde::Serialize>(value: &T) -> Result<String> {
    let value = serde_json::to_value(value).context("convert to canonical json value")?;
    serde_json::to_string(&sort_json_value(value)).context("serialize canonical json value")
}

fn load_raw_yaml_value(path: &str) -> Result<serde_yaml::Value> {
    let content =
        std::fs::read_to_string(path).with_context(|| format!("reading YAML at '{path}'"))?;
    serde_yaml::from_str(&content).with_context(|| format!("parsing YAML at '{path}'"))
}

struct DuplicateAwareYamlValue(serde_yaml::Value);

struct YamlDecodeBudgetV1 {
    nodes: Cell<usize>,
    max_depth: usize,
    max_nodes: usize,
}

impl YamlDecodeBudgetV1 {
    fn enter<E: de::Error>(&self, depth: usize) -> std::result::Result<(), E> {
        let next_nodes = self.nodes.get().saturating_add(1);
        if depth > self.max_depth || next_nodes > self.max_nodes {
            return Err(E::custom(format!(
                "new_run_yaml_complexity_exceeded: YAML reached depth {depth}/{} and node {next_nodes}/{}",
                self.max_depth, self.max_nodes
            )));
        }
        self.nodes.set(next_nodes);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DuplicateAwareYamlSeed<'budget> {
    budget: &'budget YamlDecodeBudgetV1,
    depth: usize,
}

impl<'budget> DuplicateAwareYamlSeed<'budget> {
    fn child(self) -> Self {
        Self {
            budget: self.budget,
            depth: self.depth.saturating_add(1),
        }
    }
}

impl<'de> DeserializeSeed<'de> for DuplicateAwareYamlSeed<'_> {
    type Value = DuplicateAwareYamlValue;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        self.budget.enter::<D::Error>(self.depth)?;
        deserializer.deserialize_any(DuplicateAwareYamlVisitor { seed: self })
    }
}

struct DuplicateAwareYamlVisitor<'budget> {
    seed: DuplicateAwareYamlSeed<'budget>,
}

impl<'de> Visitor<'de> for DuplicateAwareYamlVisitor<'_> {
    type Value = DuplicateAwareYamlValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded YAML value without duplicate mapping keys")
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Bool(value)))
    }

    fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Number(
            value.into(),
        )))
    }

    fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Number(
            value.into(),
        )))
    }

    fn visit_f64<E>(self, value: f64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Number(
            value.into(),
        )))
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::String(
            value.to_string(),
        )))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::String(value)))
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Null))
    }

    fn visit_none<E>(self) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visit_unit()
    }

    fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(DuplicateAwareYamlVisitor { seed: self.seed })
    }

    fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(self.seed.child())? {
            values.push(value.0);
        }
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Sequence(values)))
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = serde_yaml::Mapping::new();
        while let Some(key) = map.next_key_seed(self.seed.child())? {
            let value = map.next_value_seed(self.seed.child())?;
            if values.contains_key(&key.0) {
                return Err(de::Error::custom("duplicate YAML mapping key"));
            }
            values.insert(key.0, value.0);
        }
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Mapping(values)))
    }

    fn visit_enum<A>(self, data: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: EnumAccess<'de>,
    {
        let (tag, value) = data.variant::<String>()?;
        let value = value.newtype_variant_seed(self.seed.child())?;
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Tagged(
            Box::new(serde_yaml::value::TaggedValue {
                tag: serde_yaml::value::Tag::new(tag),
                value: value.0,
            }),
        )))
    }
}

fn parse_duplicate_aware_yaml_with_budget_v1(
    bytes: &[u8],
    max_depth: usize,
    max_nodes: usize,
) -> Result<serde_yaml::Value> {
    let mut documents = serde_yaml::Deserializer::from_slice(bytes);
    let Some(document) = documents.next() else {
        anyhow::bail!("YAML document is empty");
    };
    let budget = YamlDecodeBudgetV1 {
        nodes: Cell::new(0),
        max_depth,
        max_nodes,
    };
    let value = DuplicateAwareYamlSeed {
        budget: &budget,
        depth: 1,
    }
    .deserialize(document)
    .context("duplicate-aware YAML decoding")?;
    if documents.next().is_some() {
        anyhow::bail!("multiple YAML documents are not supported");
    }
    Ok(value.0)
}

fn validate_authored_codex_matrix(
    catalog: &catalog::AgentCatalogFile,
    policy: &CodexModelVariantPolicyV1,
) -> Result<()> {
    let profiles = catalog.backend_profiles.as_ref().ok_or_else(|| {
        anyhow::anyhow!("codex_model_variant_matrix_v1: backend_profiles missing")
    })?;
    let expected_ids: HashSet<&str> = policy
        .production_profiles
        .iter()
        .map(|profile| profile.backend_profile_id.as_str())
        .collect();
    let actual_codex_ids: HashSet<&str> = profiles
        .iter()
        .filter_map(|(profile_id, profile)| {
            (ProviderFamily::resolve(&profile.provider).ok() == Some(ProviderFamily::Codex))
                .then_some(profile_id.as_str())
        })
        .collect();
    if actual_codex_ids != expected_ids {
        anyhow::bail!(
            "codex_model_variant_matrix_v1: production catalog must exactly match the reserved Codex profiles in the pinned policy"
        );
    }

    for expected in &policy.production_profiles {
        let profile = profiles.get(&expected.backend_profile_id).ok_or_else(|| {
            anyhow::anyhow!(
                "codex_model_variant_matrix_v1: missing reserved profile '{}'",
                expected.backend_profile_id
            )
        })?;
        if profile.provider != AUTHORED_CODEX_PROVIDER
            || profile.model.as_deref() != Some(expected.model_id.as_str())
            || profile.effort.as_deref() != Some(expected.effort.as_str())
        {
            anyhow::bail!(
                "codex_model_variant_matrix_v1: profile '{}' must use authored provider '{}', model '{}', effort '{}'",
                expected.backend_profile_id,
                AUTHORED_CODEX_PROVIDER,
                expected.model_id,
                expected.effort
            );
        }
    }
    Ok(())
}

fn validate_resolved_codex_matrix(
    plan: &RunPlan,
    policy: &CodexModelVariantPolicyV1,
) -> Result<()> {
    for state in plan.states.values() {
        for agent in std::iter::once(&state.owner)
            .chain(state.tasks.iter().map(|task| &task.agent))
            .chain(state.post_approval_tasks.iter().map(|task| &task.agent))
        {
            let Some(profile_id) = agent.backend_profile_id.as_deref() else {
                continue;
            };
            let Some(expected) = policy.production_profile(profile_id) else {
                continue;
            };
            if agent.provider != CANONICAL_CODEX_PROVIDER
                || agent.model.as_deref() != Some(expected.model_id.as_str())
                || agent.effort.as_deref() != Some(expected.effort.as_str())
            {
                anyhow::bail!(
                    "codex_model_variant_matrix_v1: resolved profile '{profile_id}' does not preserve canonical provider/model/effort"
                );
            }
        }
    }
    Ok(())
}

fn validate_new_run_providers(plan: &RunPlan, catalog: &catalog::AgentCatalogFile) -> Result<()> {
    let mut states: Vec<_> = plan.states.values().collect();
    states.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    for state in states {
        for agent in std::iter::once(&state.owner)
            .chain(state.tasks.iter().map(|task| &task.agent))
            .chain(state.post_approval_tasks.iter().map(|task| &task.agent))
        {
            validate_new_run_provider(
                &agent.provider,
                format_args!("agent {:?} in stage {:?}", agent.agent_id, state.id),
            )?;
        }
    }

    if plan
        .states
        .values()
        .any(|state| state.dynamic_parallel.is_some())
    {
        // Materialization consumes a persisted selector and can look up every frozen candidate.
        for binding in &plan.dynamic_candidate_bindings {
            let agent: ResolvedAgent = serde_json::from_str(&binding.resolved_agent_snapshot_json)?;
            validate_new_run_provider(
                &agent.provider,
                format_args!("dynamic reviewer {:?}", binding.agent_id),
            )?;
        }
    }

    for policy in plan
        .escalation_policies
        .iter()
        .filter(|policy| policy.enabled_default)
    {
        for tier in &policy.tiers {
            let Some(profile_id) = tier.backend_profile_id.as_deref() else {
                continue;
            };
            let profile = catalog
                .backend_profiles
                .as_ref()
                .and_then(|profiles| profiles.get(profile_id))
                .with_context(|| format!("missing escalation backend profile {profile_id:?}"))?;
            validate_new_run_provider(
                &profile.provider,
                format_args!(
                    "escalation policy {:?} tier {:?}",
                    policy.policy_id, tier.tier_id
                ),
            )?;
        }
    }
    Ok(())
}

fn validate_new_run_provider(provider: &str, binding: fmt::Arguments<'_>) -> Result<()> {
    let family = ProviderFamily::resolve(provider).with_context(|| format!("{binding}"))?;
    anyhow::ensure!(
        family.is_admitted_for_new_runs(),
        "new_run_provider_unavailable: {binding} selects {family}"
    );
    Ok(())
}

fn sort_json_value(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sort_json_value).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, sort_json_value(value)))
                .collect(),
        ),
        scalar => scalar,
    }
}

fn validate_bounded_text_profile(profile: &catalog::BackendProfile) -> Result<()> {
    if ProviderFamily::resolve(&profile.provider).ok() == Some(ProviderFamily::OllamaText) {
        anyhow::ensure!(profile.effort.is_none()
            && profile.temperature.is_none_or(|value| value == 0.0)
            && profile.max_turns.is_none_or(|value| value == 1)
            && profile.structured_output.as_deref().is_none_or(|value| value == "json")
            && profile.runtime_profile.is_none(),
            "ollama_text supports fixed temperature 0, one text turn, JSON output and no effort/runtime override");
    }
    Ok(())
}

fn build_agent_lookup(
    cat: &catalog::AgentCatalogFile,
    catalog_base: &Path,
    direct_command_scan: &DirectCommandScan,
    embedded_skill_bundles: Option<&BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>>,
) -> Result<HashMap<String, AgentBinding>> {
    let empty_profiles = HashMap::new();
    let profiles = cat.backend_profiles.as_ref().unwrap_or(&empty_profiles);
    let agents = cat.agents.as_ref().map(|v| v.as_slice()).unwrap_or(&[]);
    let empty_skills = HashMap::new();
    let skills = cat.skills.as_ref().unwrap_or(&empty_skills);

    let mut lookup = HashMap::new();
    for agent in agents {
        let profile = profiles.get(&agent.backend_profile).ok_or_else(|| {
            anyhow::anyhow!(
                "Agent '{}' references unknown backend_profile '{}'",
                agent.id,
                agent.backend_profile
            )
        })?;
        validate_bounded_text_profile(profile)?;

        let provider = normalize_provider(&profile.provider).with_context(|| {
            format!(
                "Agent '{}' backend_profile '{}' has unknown provider '{}'",
                agent.id, agent.backend_profile, profile.provider
            )
        })?;
        let model = profile.model.clone();
        let effort = profile.effort.clone();
        let max_turns = profile.max_turns;
        let temperature = profile.temperature;
        let prompt = agent.prompt.clone();
        let output_contract = agent.output_contract.clone();
        let session_reuse_scope = agent.session_reuse_scope.clone();
        let session_family_id = agent.session_family_id.clone();
        let permission_profile = agent.permission_profile.clone();
        let skill_ref = agent.skill_ref.clone();
        let skill_role = agent.skill_role.clone();
        let mut requested_mcp_server_ids = profile.mcp.clone().unwrap_or_default();
        let xcode_signals =
            direct_command_scan.signals_for_agent(&agent.id, permission_profile.as_deref());
        let suppress_interactive_review_xcode_mcp =
            suppress_interactive_review_xcode_mcp(agent.mode.as_deref());
        if suppress_interactive_review_xcode_mcp {
            requested_mcp_server_ids.retain(|id| id != "xcode");
        }
        let xcode_mcp_requested = requested_mcp_server_ids.iter().any(|id| id == "xcode");

        // Resolve skill if referenced.
        let resolved_skill = if let Some(skill_ref) = &agent.skill_ref {
            let skill_def = skills.get(skill_ref).ok_or_else(|| {
                anyhow::anyhow!(
                    "Agent '{}' skill_ref '{}' not found in catalog skills section",
                    agent.id,
                    skill_ref
                )
            })?;
            let resolved = resolve_skill(
                skill_ref,
                skill_def,
                agent.skill_role.as_deref(),
                catalog_base,
                embedded_skill_bundles,
            )
            .with_context(|| {
                format!(
                    "Agent '{}' failed to resolve skill_ref '{}'",
                    agent.id, skill_ref
                )
            })?;
            info!(
                agent_id = %agent.id,
                skill_id = %resolved.id,
                skill_type = %resolved.skill_type,
                role = ?resolved.role,
                content_len = resolved.injected_content.len(),
                "Skill resolved"
            );
            Some(resolved)
        } else {
            None
        };
        let skill_snapshot_hash = resolved_skill
            .as_ref()
            .map(|skill| sha256_string(&skill.injected_content));

        // Extract worktree policy fields (matching Swift RunPlanCompiler).
        let (wt_write, wt_strategy) = agent
            .worktree_policy
            .as_ref()
            .map(|wp| (wp.write_enabled, Some(wp.strategy.clone())))
            .unwrap_or((false, None));

        lookup.insert(
            agent.id.clone(),
            AgentBinding {
                backend_profile_id: agent.backend_profile.clone(),
                provider,
                model,
                effort,
                max_turns,
                temperature,
                prompt,
                permission_profile,
                skill_ref,
                skill_role,
                skill_snapshot_hash,
                requested_mcp_server_ids,
                output_contract,
                resolved_skill,
                worktree_write_enabled: wt_write,
                worktree_strategy: wt_strategy,
                session_reuse_scope,
                session_family_id,
                xcode_broker_required: !suppress_interactive_review_xcode_mcp
                    && (agent.xcode_broker_required.unwrap_or(false) || xcode_mcp_requested),
                xcode_shim_injection_signal: agent.xcode_shim_injection_signal.unwrap_or(false)
                    || xcode_signals.xcode_shim_injection_signal,
                requires_xcode_host_execution: agent.requires_xcode_host_execution.unwrap_or(false)
                    || xcode_signals.requires_xcode_host_execution,
                xcode_prompt_lint_warnings: xcode_signals.xcode_prompt_lint_warnings,
                // P066: Copy catalog toolchain_cache_policy to snapshot.
                toolchain_cache_policy: agent.toolchain_cache_policy.as_ref().map(|p| {
                    crate::plan::ToolchainCachePolicySnapshot {
                        version: p.version,
                        enabled: p.enabled,
                        xcode_scope: p.xcode_scope.map(|s| match s {
                            crate::catalog::ToolchainCacheScope::Run => {
                                crate::plan::ToolchainCacheScopeSnapshot::Run
                            }
                            crate::catalog::ToolchainCacheScope::Session => {
                                crate::plan::ToolchainCacheScopeSnapshot::Session
                            }
                        }),
                        go_scope: p.go_scope.map(|s| match s {
                            crate::catalog::ToolchainCacheScope::Run => {
                                crate::plan::ToolchainCacheScopeSnapshot::Run
                            }
                            crate::catalog::ToolchainCacheScope::Session => {
                                crate::plan::ToolchainCacheScopeSnapshot::Session
                            }
                        }),
                    }
                }),
            },
        );
    }
    Ok(lookup)
}

fn suppress_interactive_review_xcode_mcp(mode: Option<&str>) -> bool {
    matches!(
        mode,
        Some("audit" | "prepush_review" | "proposal_authoring")
    )
}

/// Normalize YAML provider names to canonical provider families.
///
/// P061 requires catalog/workflow compilation to reuse the shared provider
/// resolver so unknown aliases fail before they can bypass scheduler caps.
fn normalize_provider(
    yaml_provider: &str,
) -> Result<String, domain::provider::UnknownProviderFamily> {
    ProviderFamily::canonicalize_alias(yaml_provider)
}

// ---------------------------------------------------------------------------
// State compilation
// ---------------------------------------------------------------------------

fn compile_state(
    state_id: &str,
    state: &definition::WorkflowState,
    agents: &HashMap<String, AgentBinding>,
    contracts: &ContractLookup,
    variables: &HashMap<String, serde_json::Value>,
) -> Result<CompiledState> {
    let owner = resolve_agent(&state.owner, agents)?;

    let tasks = state
        .run
        .as_ref()
        .map(|rb| compile_run_block(rb, agents, contracts))
        .transpose()?
        .unwrap_or_default();

    let post_approval_tasks = state
        .run_after_approval
        .as_ref()
        .map(|rb| compile_run_block(rb, agents, contracts))
        .transpose()?
        .unwrap_or_default();

    let transitions: Vec<CompiledTransition> = state
        .transitions
        .as_ref()
        .map(|ts| {
            ts.iter()
                .map(|t| CompiledTransition {
                    to: t.to.clone(),
                    condition: t.when.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    let loop_config = state
        .loop_config
        .as_ref()
        .map(|lc| compile_loop(lc, variables));
    let degraded_output_policy =
        compile_degraded_output_policy(state.degraded_output_policy.as_ref(), contracts)?;

    // P060: Compile dynamic_parallel and system_task definitions.
    let dynamic_parallel = state
        .run
        .as_ref()
        .and_then(|rb| rb.dynamic_parallel.as_ref())
        .map(|dp| CompiledDynamicParallel {
            selector_artifact: dp.selector_artifact.clone(),
            output_contract: dp.output_contract.clone(),
            inputs: dp.inputs.clone(),
        });

    let system_task = state
        .run
        .as_ref()
        .and_then(|rb| rb.system_task.as_ref())
        .map(|st| CompiledSystemTask {
            task_type: st.task_type.clone(),
            executor_mode: st.executor_mode.clone(),
        });

    Ok(CompiledState {
        id: state_id.to_string(),
        label: state.label.clone(),
        state_type: state.state_type.clone(),
        owner,
        is_manual_gate: state.is_manual_gate(),
        is_end: state.is_end(),
        tasks,
        post_approval_tasks,
        transitions,
        loop_config,
        degraded_output_policy,
        dynamic_parallel,
        system_task,
    })
}

fn compile_degraded_output_policy(
    policy: Option<&definition::DegradedOutputPolicyDef>,
    contracts: &ContractLookup,
) -> Result<DegradedOutputPolicy> {
    let Some(policy) = policy else {
        return Ok(DegradedOutputPolicy::default());
    };
    match policy.mode.as_str() {
        "deny" => Ok(DegradedOutputPolicy::default()),
        "allow_valid_contract_outputs" => {
            let contract_ids = policy.contracts.clone().unwrap_or_default();
            if contract_ids.is_empty() {
                anyhow::bail!(
                    "degraded_output_policy allow_valid_contract_outputs requires contracts"
                );
            }
            for contract_id in &contract_ids {
                if !contracts.by_contract_id.contains_key(contract_id) {
                    anyhow::bail!("unknown degraded_output_policy contract_id: {contract_id}");
                }
            }
            let failure_kinds = policy.failure_kinds.clone().unwrap_or_default();
            for failure_kind in &failure_kinds {
                if !matches!(
                    failure_kind.as_str(),
                    "provider_failure"
                        | "provider_quota"
                        | "provider_timeout"
                        | "transport_interrupted"
                ) {
                    anyhow::bail!("unknown degraded_output_policy failure_kind: {failure_kind}");
                }
            }
            let max_settlement = policy
                .max_settlement
                .clone()
                .unwrap_or_else(|| "valid_outputs_from_failed_execution".to_string());
            if max_settlement != "valid_outputs_from_failed_execution" {
                anyhow::bail!("unknown degraded_output_policy max_settlement: {max_settlement}");
            }
            Ok(DegradedOutputPolicy {
                mode: "allow_valid_contract_outputs".to_string(),
                contracts: contract_ids,
                failure_kinds,
                max_settlement,
            })
        }
        other => anyhow::bail!("unknown degraded_output_policy mode: {other}"),
    }
}

fn resolve_agent(agent_id: &str, agents: &HashMap<String, AgentBinding>) -> Result<ResolvedAgent> {
    match agents.get(agent_id) {
        Some(binding) => Ok(ResolvedAgent {
            agent_id: agent_id.to_string(),
            backend_profile_id: Some(binding.backend_profile_id.clone()),
            provider: binding.provider.clone(),
            model: binding.model.clone(),
            effort: binding.effort.clone(),
            max_turns: binding.max_turns,
            temperature: binding.temperature,
            prompt: binding.prompt.clone(),
            permission_profile: binding.permission_profile.clone(),
            skill_ref: binding.skill_ref.clone(),
            skill_role: binding.skill_role.clone(),
            skill_snapshot_hash: binding.skill_snapshot_hash.clone(),
            requested_mcp_server_ids: binding.requested_mcp_server_ids.clone(),
            resolved_skill: binding.resolved_skill.clone(),
            output_contract: binding.output_contract.clone(),
            worktree_write_enabled: binding.worktree_write_enabled,
            worktree_strategy: binding.worktree_strategy.clone(),
            session_reuse_scope: binding.session_reuse_scope.clone(),
            session_family_id: binding.session_family_id.clone(),
            xcode_broker_required: binding.xcode_broker_required,
            xcode_shim_injection_signal: binding.xcode_shim_injection_signal,
            requires_xcode_host_execution: binding.requires_xcode_host_execution,
            xcode_prompt_lint_warnings: binding.xcode_prompt_lint_warnings.clone(),
            toolchain_cache_policy: binding.toolchain_cache_policy.clone(),
        }),
        None => {
            // SEC-HIGH-002: unknown agent references must fail the compile rather than
            // silently resolving to a placeholder. A typo or injected agent_id must not
            // bypass catalog bindings (provider, model, permissions, output_contract, etc.).
            anyhow::bail!(
                "agent '{}' not found in catalog; workflow compile failed. \
                 Add the agent to the catalog or correct the reference.",
                agent_id
            )
        }
    }
}

fn compile_run_block(
    rb: &definition::RunBlock,
    agents: &HashMap<String, AgentBinding>,
    contracts: &ContractLookup,
) -> Result<Vec<CompiledTask>> {
    let mut tasks = Vec::new();

    // Sequential tasks — each gets its own phase for strict ordering (P044 §3a)
    if let Some(seq) = &rb.sequence {
        for (idx, at) in seq.iter().enumerate() {
            let mut t = compile_agent_task(at, agents, contracts, false)?;
            t.phase = idx as u32;
            tasks.push(t);
        }
    }

    // Parallel tasks (phase 0 — run concurrently)
    if let Some(par) = &rb.parallel {
        for at in par {
            let mut t = compile_agent_task(at, agents, contracts, true)?;
            t.phase = 0;
            tasks.push(t);
        }
    }

    // Then tasks — each gets its own incrementing phase after the max existing
    // phase, enforcing strict ordering (P044 §3a: auditor→prepush→aggregation)
    if let Some(then) = &rb.then {
        let mut next_phase = tasks.iter().map(|t| t.phase).max().unwrap_or(0) + 1;
        for at in then {
            let mut t = compile_agent_task(at, agents, contracts, false)?;
            t.phase = next_phase;
            next_phase += 1;
            tasks.push(t);
        }
    }

    Ok(tasks)
}

fn compile_agent_task(
    at: &definition::AgentTask,
    agents: &HashMap<String, AgentBinding>,
    contracts: &ContractLookup,
    parallel: bool,
) -> Result<CompiledTask> {
    let agent = resolve_agent(&at.agent, agents)?;
    let outputs = at.outputs.clone().unwrap_or_default();
    let explicit_contract = agent.output_contract.as_deref();
    let output_policies = compile_output_policies(&outputs, at.output_policies.as_ref())?;

    // Resolve output schemas. For single-output agents, an explicit
    // output_contract is authoritative. For multi-output agents, the explicit
    // contract only binds outputs whose alias/stem matches that contract; other
    // outputs resolve through their own artifact aliases.
    let mut output_schemas = HashMap::new();
    let output_count = outputs.len();
    for output_name in &outputs {
        if let Some(schema) = contracts.resolve(output_name, explicit_contract, output_count) {
            output_schemas.insert(output_name.clone(), schema);
        } else if let Some(contract_id) = explicit_contract.filter(|_| output_count == 1) {
            warn!(
                output_name = %output_name,
                contract_id = %contract_id,
                "explicit output_contract did not resolve to a contract"
            );
        }
    }

    // P060: propagate selected_outputs_from from DSL definition.
    let selected_outputs_from =
        at.selected_outputs_from
            .as_ref()
            .map(|sof| CompiledSelectedOutputsFrom {
                source_plan: sof.source_plan.clone(),
                output_contract: sof.output_contract.clone(),
            });

    Ok(CompiledTask {
        conditional_inputs: at.conditional_inputs.clone(),
        agent,
        task_name: at.task.clone(),
        inputs: at.inputs.clone().unwrap_or_default(),
        outputs,
        output_policies,
        output_schemas,
        parallel,
        phase: 0, // caller overrides for then-tasks
        selected_outputs_from,
    })
}

fn compile_output_policies(
    outputs: &[String],
    policies: Option<&HashMap<String, definition::OutputPolicyDef>>,
) -> Result<HashMap<String, OutputPolicy>> {
    let Some(policies) = policies else {
        return Ok(HashMap::new());
    };

    let output_names: HashSet<&str> = outputs.iter().map(String::as_str).collect();
    for output_name in policies.keys() {
        if !output_names.contains(output_name.as_str()) {
            anyhow::bail!(
                "output_policies key '{output_name}' does not match any declared task output"
            );
        }
    }

    Ok(policies
        .iter()
        .map(|(output_name, policy)| {
            let reuse_policy = match policy
                .reuse_policy
                .unwrap_or(definition::OutputReusePolicyDef::MustProduce)
            {
                definition::OutputReusePolicyDef::MustProduce => OutputReusePolicy::MustProduce,
                definition::OutputReusePolicyDef::AllowUnchangedExisting => {
                    OutputReusePolicy::AllowUnchangedExisting
                }
            };
            (output_name.clone(), OutputPolicy { reuse_policy })
        })
        .collect())
}

fn compile_loop(
    lc: &definition::LoopConfig,
    variables: &HashMap<String, serde_json::Value>,
) -> CompiledLoop {
    let max = resolve_loop_max(&lc.max, variables);
    CompiledLoop {
        counter: lc.counter.clone(),
        max,
    }
}

/// Resolve the loop `max` value which may be:
/// - A literal integer: `15`
/// - A variable reference: `vars.max_proposal_revision_cycles`
fn resolve_loop_max(
    val: &serde_yaml::Value,
    variables: &HashMap<String, serde_json::Value>,
) -> u64 {
    // Direct integer
    if let Some(n) = val.as_u64() {
        return n;
    }

    // String reference like "vars.max_proposal_revision_cycles"
    if let Some(s) = val.as_str() {
        if let Some(var_name) = s.strip_prefix("vars.") {
            if let Some(serde_json::Value::Number(n)) = variables.get(var_name) {
                if let Some(v) = n.as_u64() {
                    return v;
                }
            }
        }
    }

    // Fallback
    10
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Skill resolution (matches Swift SkillResolver + SkillRoleCustomizer + SkillInjector)
// ---------------------------------------------------------------------------

/// Resolve a skill definition into prompt-ready injected content.
///
/// Pipeline:
/// 1. Load base content (external → SKILL.md, inline → description, builtin → hardcoded)
/// SEC-002: Validate that a skill bundle relative path does not escape the catalog root.
/// Rejects absolute paths, `..` traversal components, null bytes, backslashes, and
/// URI-scheme prefixes. Works on the raw string before joining with catalog_base.
fn validate_skill_relative_path(skill_id: &str, field: &str, raw_path: &str) -> Result<()> {
    if raw_path.is_empty() {
        anyhow::bail!("skill '{skill_id}': field '{field}' is empty");
    }
    if raw_path.contains('\0') {
        anyhow::bail!("skill '{skill_id}': field '{field}' contains a null byte");
    }
    if raw_path.contains('\\') {
        anyhow::bail!("skill '{skill_id}': field '{field}' contains a backslash separator");
    }
    if raw_path.contains("://") {
        anyhow::bail!("skill '{skill_id}': field '{field}' contains a URI scheme separator");
    }
    // Reject absolute paths — all skill paths must be relative to catalog_base.
    if std::path::Path::new(raw_path).is_absolute() {
        anyhow::bail!(
            "skill '{skill_id}': field '{field}' must be a relative path, got '{raw_path}'"
        );
    }
    for component in raw_path.split('/') {
        if component == ".." {
            anyhow::bail!(
                "skill '{skill_id}': field '{field}' contains a path traversal component '..'"
            );
        }
    }
    Ok(())
}

/// SEC-002: Validate a role name so it cannot be used to escape the catalog via path separator
/// injection. Role names appear in `roles/{role}.md` joins and must be simple identifiers.
fn validate_skill_role_name(skill_id: &str, role: &str) -> Result<()> {
    if role.is_empty() {
        anyhow::bail!("skill '{skill_id}': role name is empty");
    }
    if role.contains('/')
        || role.contains('\\')
        || role.contains('\0')
        || role == ".."
        || role == "."
    {
        anyhow::bail!(
            "skill '{skill_id}': role name '{role}' contains unsafe characters or is a traversal token"
        );
    }
    Ok(())
}

/// 2. Apply role specialization (triad mode map, roles/{role}.md, or generic)
/// 3. Wrap with `## Skill: {id}\nType: {type}\n\n{content}` injection header
fn resolve_skill(
    skill_id: &str,
    skill_def: &catalog::SkillDef,
    skill_role: Option<&str>,
    catalog_base: &Path,
    embedded_skill_bundles: Option<&BTreeMap<String, crate::skill_bundle::EmbeddedSkillBundle>>,
) -> Result<ResolvedSkill> {
    let skill_type_str = &skill_def.skill_type;

    // SEC-002: Validate role name before it is used in any path join.
    if let Some(role) = skill_role {
        validate_skill_role_name(skill_id, role)?;
    }

    // Step 1: Load base content by type
    let (base_content, type_label) = match skill_type_str.as_str() {
        "external_skill" => {
            let raw_path = skill_def
                .path
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("external_skill '{skill_id}' missing 'path'"))?;
            validate_skill_relative_path(skill_id, "path", raw_path)?;
            let content = if let Some(bundles) = embedded_skill_bundles {
                let bundle = bundles.get(skill_id).ok_or_else(|| {
                    anyhow::anyhow!("embedded bundle missing for external skill '{skill_id}'")
                })?;
                crate::skill_bundle::validate_embedded_skill_bundle(bundle, raw_path)?
            } else {
                // Legacy frozen snapshots preserve their historical path-based prompt bytes.
                let skill_md = catalog_base.join(raw_path).join("SKILL.md");
                std::fs::read_to_string(&skill_md).with_context(|| {
                    format!(
                        "reading legacy SKILL.md for external skill '{skill_id}' at {}",
                        skill_md.display()
                    )
                })?
            };
            if content.trim().is_empty() {
                anyhow::bail!("SKILL.md is empty for external skill '{skill_id}'");
            }
            (content, "external")
        }
        "inline_skill" => {
            let desc = skill_def.description.as_deref().ok_or_else(|| {
                anyhow::anyhow!("inline_skill '{skill_id}' missing 'description'")
            })?;
            (desc.to_string(), "inline")
        }
        "builtin_agent" => {
            let name = skill_def
                .name
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("builtin_agent '{skill_id}' missing 'name'"))?;
            let content = builtin_skill_content(name).ok_or_else(|| {
                anyhow::anyhow!("unknown builtin skill '{name}' (skill_id='{skill_id}')")
            })?;
            (content.to_string(), "builtin")
        }
        other => {
            anyhow::bail!("unsupported skill type '{other}' for skill '{skill_id}'");
        }
    };

    // Step 2: Apply role specialization
    let specialized = apply_role_specialization(
        skill_id,
        &base_content,
        skill_role,
        skill_def,
        catalog_base,
        embedded_skill_bundles.is_none(),
    );

    // Step 3: Wrap with injection header (matches Swift SkillInjector)
    let injected_content = format!("## Skill: {skill_id}\nType: {type_label}\n\n{specialized}");

    Ok(ResolvedSkill {
        id: skill_id.to_string(),
        skill_type: type_label.to_string(),
        injected_content,
        role: skill_role.map(|s| s.to_string()),
    })
}

/// Apply role specialization to skill content.
/// Matches Swift `SkillRoleCustomizer.specialization()`.
fn apply_role_specialization(
    skill_id: &str,
    base_content: &str,
    skill_role: Option<&str>,
    skill_def: &catalog::SkillDef,
    catalog_base: &Path,
    allow_legacy_role_files: bool,
) -> String {
    let Some(role) = skill_role else {
        return base_content.to_string();
    };

    // Special case: proposal review skills have a hardcoded role→mode map.
    if skill_id == "proposal_review_triad" || skill_id == "proposal_review_router_skill" {
        if let Some((mode, instructions)) = proposal_review_role_mode(role) {
            return format!(
                "{base_content}\n\n## Active Role: {role}\n\nMode: {mode}\n\n{instructions}"
            );
        }
    }

    // Try loading roles/{role}.md from external bundle.
    if allow_legacy_role_files && skill_def.skill_type == "external_skill" {
        if let Some(raw_path) = &skill_def.path {
            let role_file = catalog_base
                .join(raw_path)
                .join("roles")
                .join(format!("{role}.md"));
            // Reject symlinks to prevent escape via role file indirection.
            #[cfg(unix)]
            if std::fs::symlink_metadata(&role_file)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                return base_content.to_string();
            }
            if let Ok(role_content) = std::fs::read_to_string(&role_file) {
                let trimmed = role_content.trim();
                if !trimmed.is_empty() {
                    return format!("{base_content}\n\n## Active Role: {role}\n\n{trimmed}");
                }
            }
        }
    }

    // Generic role block fallback.
    format!(
        "{base_content}\n\n## Active Role: {role}\n\n\
         You are operating in the \"{role}\" role for this skill. \
         Apply all skill instructions through the lens of this role."
    )
}

/// Hardcoded role→mode map for proposal review skills.
/// Matches Swift `SkillRoleCustomizer.proposalReviewModeMap`.
fn proposal_review_role_mode(role: &str) -> Option<(&'static str, &'static str)> {
    match role {
        "product_owner" => Some((
            "product-only",
            "As the Product Owner lens, focus on user problem clarity, business value, \
             scope discipline, acceptance criteria, rollout risk, metrics, and dependency realism.",
        )),
        "ux_designer" => Some((
            "ux-only",
            "As the UX lens, focus on information architecture, user flows, interaction patterns, \
             error handling, accessibility, and user mental model alignment.",
        )),
        "ui_designer" => Some((
            "ui-only",
            "As the UI lens, focus on visual hierarchy, component consistency, spacing, typography, \
             color, contrast, motion, responsive behavior, and design system compliance.",
        )),
        "architect" => Some((
            "architecture-only",
            "As the Architecture lens, focus on system boundaries, dependency management, data flow, \
             performance, scalability, security boundaries, and technical debt.",
        )),
        _ => None,
    }
}

/// Hardcoded builtin skill content registry.
/// Matches Swift `BuiltinSkillRegistry`.
fn builtin_skill_content(name: &str) -> Option<&'static str> {
    match name {
        "docs-quality-guardian" => Some(
            "You are the Docs Quality Guardian for Chainworks Forge.\n\
             Keep documentation aligned with approved behavior and implemented truth.\n\
             Prefer existing canonical reference and evidence lanes over duplicating proposal-era text.\n\
             Update only the documents that are genuinely affected, preserve source-of-truth boundaries, \
             and call out missing proof or stale references explicitly."
        ),
        _ => None,
    }
}

/// P060: Compile dynamic candidate bindings from a catalog for routing.
///
/// Extracts agents with `routing` metadata and builds frozen
/// `CompiledDynamicAgentBinding` entries for the proposal review router.
pub fn compile_dynamic_candidate_bindings(
    cat: &catalog::AgentCatalogFile,
    catalog_snapshot_hash: &str,
) -> Vec<domain::routing::CompiledDynamicAgentBinding> {
    let agents = cat.agents.as_ref().map(|v| v.as_slice()).unwrap_or(&[]);
    let empty_profiles = HashMap::new();
    let profiles = cat.backend_profiles.as_ref().unwrap_or(&empty_profiles);

    let mut bindings = Vec::new();
    for agent in agents {
        let Some(ref routing) = agent.routing else {
            continue;
        };

        // Build a minimal ResolvedAgent snapshot for the binding.
        let resolved_snapshot = serde_json::json!({
            "agent_id": agent.id,
            "backend_profile_id": agent.backend_profile,
            "provider": profiles.get(&agent.backend_profile).map(|p| &p.provider),
            "model": profiles.get(&agent.backend_profile).and_then(|p| p.model.as_ref()),
            "prompt": agent.prompt,
            "output_contract": agent.output_contract,
        });

        let resolved_agent_snapshot_json =
            serde_json::to_string(&resolved_snapshot).unwrap_or_else(|_| "{}".into());

        let output_contracts = agent
            .output_contract
            .as_ref()
            .map(|c| vec![c.clone()])
            .unwrap_or_default();

        let permission_hash =
            sha256_string(agent.permission_profile.as_deref().unwrap_or("default"));
        let worktree_hash = sha256_string(
            &agent
                .worktree_policy
                .as_ref()
                .map(|wp| wp.strategy.clone())
                .unwrap_or_default(),
        );
        let mcp_profile_hash = sha256_string(
            &profiles
                .get(&agent.backend_profile)
                .and_then(|p| p.mcp.as_ref())
                .map(|m| m.join(","))
                .unwrap_or_default(),
        );
        let skill_hash = sha256_string(agent.skill_ref.as_deref().unwrap_or("none"));
        let routing_metadata_json = serde_json::to_string(routing).unwrap_or_default();
        let routing_metadata_hash = sha256_string(&routing_metadata_json);

        let binding_id = format!("bind-{}", agent.id);

        bindings.push(domain::routing::CompiledDynamicAgentBinding {
            binding_id,
            agent_id: agent.id.clone(),
            resolved_agent_snapshot_json,
            output_contracts,
            permission_hash,
            worktree_hash,
            mcp_profile_hash,
            skill_hash,
            routing_metadata_hash,
            enabled_for_proposal_review: routing.enabled_for_proposal_review,
            rollout_wave: routing
                .rollout_wave
                .clone()
                .unwrap_or_else(|| "unknown".into()),
            catalog_snapshot_hash: catalog_snapshot_hash.into(),
            routing_metadata: domain::routing::RoutingMetadata {
                routing_id: routing.routing_id.clone(),
                family: routing.family.clone(),
                capabilities: routing.capabilities.clone(),
                stacks: routing.stacks.clone(),
                surfaces: routing.surfaces.clone(),
                risks: routing.risks.clone(),
                enabled_for_proposal_review: routing.enabled_for_proposal_review,
                rollout_wave: routing
                    .rollout_wave
                    .clone()
                    .unwrap_or_else(|| "unknown".into()),
                mandatory_when: routing.mandatory_when.clone(),
                usually_pair_with: routing.usually_pair_with.clone(),
                close_alternatives: routing.close_alternatives.clone(),
                strong_proposal_keywords: routing.strong_proposal_keywords.clone(),
                strong_repo_files: routing.strong_repo_files.clone(),
                strong_repo_symbols: routing.strong_repo_symbols.clone(),
                score_weights: routing.score_weights.clone(),
            },
        });
    }

    bindings
}

fn compile_dynamic_candidate_bindings_with_resolved_agents(
    cat: &catalog::AgentCatalogFile,
    catalog_snapshot_hash: &str,
    agents: &HashMap<String, AgentBinding>,
) -> Result<Vec<domain::routing::CompiledDynamicAgentBinding>> {
    let mut bindings = compile_dynamic_candidate_bindings(cat, catalog_snapshot_hash);
    for binding in &mut bindings {
        let resolved = resolve_agent(&binding.agent_id, agents)?;
        binding.resolved_agent_snapshot_json =
            serde_json::to_string(&resolved).with_context(|| {
                format!(
                    "serializing frozen dynamic agent binding for '{}'",
                    binding.agent_id
                )
            })?;
    }
    Ok(bindings)
}

/// P060: Compile dynamic candidate bindings from already-parsed YAML paths.
pub fn compile_dynamic_candidate_bindings_from_paths(
    catalog_path: &str,
) -> Result<Vec<domain::routing::CompiledDynamicAgentBinding>> {
    let cat = catalog::load(catalog_path).context("loading agent catalog for routing bindings")?;
    let catalog_snapshot_json =
        canonical_json_string(&cat).context("serializing catalog snapshot for bindings")?;
    let catalog_snapshot_hash = sha256_string(&catalog_snapshot_json);
    Ok(compile_dynamic_candidate_bindings(
        &cat,
        &catalog_snapshot_hash,
    ))
}

// ── P058: Escalation policy compilation ───────────────────────────────────────

/// Compile escalation policies from the agent catalog into frozen RunPlan snapshots.
///
/// Validates backend_profile references, ambiguous bindings, and unsafe side-effect stage
/// bindings (by stage_id, agent_id, and backend_profile_id). Returns `Err` for any diagnostic.
fn compile_escalation_policies(
    cat: &catalog::AgentCatalogFile,
    unsafe_stage_ids: &std::collections::HashSet<String>,
    unsafe_agent_ids: &std::collections::HashSet<String>,
    unsafe_backend_profile_ids: &std::collections::HashSet<String>,
    all_stage_ids: &std::collections::HashSet<String>,
) -> Result<Vec<EscalationPolicySnapshot>> {
    use crate::escalation_policy::{
        compute_policy_hash, validate_applies_to_stage_selectors,
        validate_policies_against_catalog, validate_policies_for_ambiguous_bindings,
        validate_policies_for_unsafe_stage_bindings,
    };
    use crate::plan::EscalationTierSnapshot;

    // SEC-003: run structural validation FIRST so that malformed policy/stage/agent/
    // backend_profile identifiers containing control characters cannot be interpolated into
    // diagnostic messages before the safe-identifier check fires.
    // Policies deserialized from AgentCatalogFile bypass parse_policy and therefore bypass
    // the validate_policy_structure call there; re-run it here before any catalog validators
    // build error strings from catalog-controlled identifiers.
    if let Some(early_policies) = cat.escalation_policies.as_deref() {
        for policy in early_policies {
            crate::escalation_policy::validate_policy_structure(policy).map_err(|e| {
                anyhow::anyhow!(
                    "escalation_policy compile failed: [escalation_policy_compile_failed] \
                     policy structural validation: {e}"
                )
            })?;
        }
    }

    let mut all_diagnostics = validate_policies_against_catalog(cat);

    // Build agent_id → backend_profile_id map for cross-axis ambiguity detection.
    let agent_to_profile: std::collections::HashMap<&str, &str> = cat
        .agents
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|a| (a.id.as_str(), a.backend_profile.as_str()))
        .collect();

    // Check for ambiguous bindings, unsafe side-effect stage bindings (all three axes),
    // and unknown applies_to.stage_id selectors (HIGH-002 fail-closed).
    if let Some(policies) = cat.escalation_policies.as_deref() {
        all_diagnostics.extend(validate_policies_for_ambiguous_bindings(
            policies,
            &agent_to_profile,
        ));
        all_diagnostics.extend(validate_policies_for_unsafe_stage_bindings(
            policies,
            unsafe_stage_ids,
            unsafe_agent_ids,
            unsafe_backend_profile_ids,
        ));
        all_diagnostics.extend(validate_applies_to_stage_selectors(policies, all_stage_ids));
    }

    if !all_diagnostics.is_empty() {
        let msgs: Vec<String> = all_diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.pause_reason_code, d.detail))
            .collect();
        return Err(anyhow::anyhow!(
            "escalation_policy compile failed:\n{}",
            msgs.join("\n")
        ));
    }

    let policies = match cat.escalation_policies.as_deref() {
        Some(p) => p,
        None => return Ok(Vec::new()),
    };

    policies
        .iter()
        .map(|policy| {
            let policy_hash = compute_policy_hash(policy)
                .map_err(|e| anyhow::anyhow!("policy '{}' hash failed: {e}", policy.policy_id))?;
            let tiers = policy
                .tiers
                .iter()
                .map(|t| EscalationTierSnapshot {
                    tier_id: t.tier_id.clone(),
                    kind: t.kind.clone(),
                    backend_profile_id: t.backend_profile_id.clone(),
                    max_attempts: t.max_attempts,
                })
                .collect();
            let triggers = policy
                .triggers
                .iter()
                .map(|t| t.as_raw_str().to_string())
                .collect();
            Ok(EscalationPolicySnapshot {
                policy_id: policy.policy_id.clone(),
                schema_version: policy.schema_version.clone(),
                enabled_default: policy.enabled_default,
                applies_to_agent_id: policy.applies_to.agent_id.clone(),
                applies_to_backend_profile_id: policy.applies_to.backend_profile_id.clone(),
                applies_to_stage_id: policy.applies_to.stage_id.clone(),
                max_chain_attempts: policy.max_chain_attempts,
                max_chain_wall_clock_seconds: policy.max_chain_wall_clock_seconds,
                triggers,
                tiers,
                policy_hash,
                // Frozen at compile time — Phase 2+ digest computation reads this from the
                // snapshot to ensure algorithm stability across daemon upgrades mid-run.
                digest_version: Some("escalation_blocker_digest_v1".to_string()),
                // Phase 2+ runtime overrides (kill-switch, in_flight_toggle_behavior) will
                // populate this field when active at plan compile time. None for Phase 0-1.
                rollout_override_state: None,
            })
        })
        .collect()
}

fn yaml_to_json(v: &serde_yaml::Value) -> serde_json::Value {
    match v {
        serde_yaml::Value::Null => serde_json::Value::Null,
        serde_yaml::Value::Bool(b) => serde_json::Value::Bool(*b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::Value::Number(i.into())
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null)
            } else {
                serde_json::Value::Null
            }
        }
        serde_yaml::Value::String(s) => serde_json::Value::String(s.clone()),
        serde_yaml::Value::Sequence(seq) => {
            serde_json::Value::Array(seq.iter().map(yaml_to_json).collect())
        }
        serde_yaml::Value::Mapping(map) => {
            let obj: serde_json::Map<String, serde_json::Value> = map
                .iter()
                .filter_map(|(k, v)| k.as_str().map(|s| (s.to_string(), yaml_to_json(v))))
                .collect();
            serde_json::Value::Object(obj)
        }
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

#[cfg(test)]
mod new_run_source_tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn repository_root() -> PathBuf {
        std::env::current_dir()
            .expect("test process should have a working directory")
            .ancestors()
            .find(|candidate| {
                candidate
                    .join("examples/workflows/full-mvp-live.yaml")
                    .is_file()
                    && candidate.join("control-plane/Cargo.toml").is_file()
            })
            .map(std::path::Path::to_path_buf)
            .expect("test working directory should be inside the Chainworks repository")
    }

    #[test]
    fn new_run_source_reader_reads_workflow_and_catalog_exactly_once() {
        let root = repository_root();
        let workflow = root.join("examples/workflows/full-mvp-live.yaml");
        let catalog = root.join("examples/agents/agents.yaml");
        let mut reads = HashMap::<PathBuf, usize>::new();

        let plan = compile_for_new_run_v1_with_reader_on_current_thread(
            workflow.to_str().unwrap(),
            catalog.to_str().unwrap(),
            |path, limit, source_name| {
                let count = reads.entry(path.to_path_buf()).or_default();
                *count += 1;
                anyhow::ensure!(*count == 1, "source reopened: {}", path.display());
                read_bounded_new_run_yaml_v1(path, limit, source_name)
            },
        )
        .expect("canonical sources should compile through a one-shot reader");

        assert_eq!(reads.get(&workflow), Some(&1));
        assert_eq!(reads.get(&catalog), Some(&1));
        assert_eq!(reads.len(), 2);
        assert!(!plan.states.is_empty());
    }

    #[test]
    fn new_run_source_reader_enforces_exact_byte_limits_before_parse() {
        let root = tempfile::tempdir().unwrap();
        for (name, limit) in [
            ("workflow", MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1),
            ("catalog", MAX_NEW_RUN_CATALOG_YAML_BYTES_V1),
        ] {
            let path = root.path().join(format!("{name}.yaml"));
            std::fs::write(&path, vec![b' '; limit]).unwrap();
            assert_eq!(
                read_bounded_new_run_yaml_v1(&path, limit, name)
                    .expect("exact-limit source should be readable")
                    .len(),
                limit
            );

            std::fs::write(&path, vec![b' '; limit + 1]).unwrap();
            let error = read_bounded_new_run_yaml_v1(&path, limit, name)
                .expect_err("plus-one source must fail before parsing")
                .to_string();
            assert!(error.contains("new_run_yaml_size_exceeded"), "{error}");
        }
    }

    #[test]
    fn new_run_source_reader_rejects_excessive_yaml_nesting() {
        let exact = format!(
            "{}0{}",
            "[".repeat(MAX_NEW_RUN_YAML_DEPTH_V1 - 1),
            "]".repeat(MAX_NEW_RUN_YAML_DEPTH_V1 - 1)
        );
        parse_bounded_admission_yaml_v1(exact.as_bytes())
            .unwrap_or_else(|error| panic!("exact depth failed: {error:#}"));

        let excessive = format!(
            "{}0{}",
            "[".repeat(MAX_NEW_RUN_YAML_DEPTH_V1),
            "]".repeat(MAX_NEW_RUN_YAML_DEPTH_V1)
        );
        let error = parse_bounded_admission_yaml_v1(excessive.as_bytes())
            .expect_err("one level beyond the maximum must fail");
        let error = format!("{error:#}");
        assert!(
            error.contains("new_run_yaml_complexity_exceeded"),
            "{error}"
        );
    }

    #[test]
    fn new_run_source_reader_enforces_node_budget_during_sequence_decode() {
        let exact = "- 0\n".repeat(MAX_NEW_RUN_YAML_NODES_V1 - 1);
        parse_duplicate_aware_yaml_with_budget_v1(
            exact.as_bytes(),
            MAX_NEW_RUN_YAML_DEPTH_V1,
            MAX_NEW_RUN_YAML_NODES_V1,
        )
        .unwrap_or_else(|error| panic!("exact sequence failed: {error:#}"));

        let plus_one = "- 0\n".repeat(MAX_NEW_RUN_YAML_NODES_V1);
        let error = parse_duplicate_aware_yaml_with_budget_v1(
            plus_one.as_bytes(),
            MAX_NEW_RUN_YAML_DEPTH_V1,
            MAX_NEW_RUN_YAML_NODES_V1,
        )
        .expect_err("the decoder must reject before allocating node 100,001");
        let error = format!("{error:#}");
        assert!(
            error.contains("new_run_yaml_complexity_exceeded"),
            "{error}"
        );
    }

    #[test]
    fn new_run_source_reader_enforces_node_budget_during_map_decode() {
        let mut exact = String::with_capacity(700_000);
        for index in 0..49_998 {
            exact.push_str(&format!("k{index}: 0\n"));
        }
        exact.push_str("tail: [0]\n");
        parse_duplicate_aware_yaml_with_budget_v1(
            exact.as_bytes(),
            MAX_NEW_RUN_YAML_DEPTH_V1,
            MAX_NEW_RUN_YAML_NODES_V1,
        )
        .unwrap_or_else(|error| panic!("exact map failed: {error:#}"));

        let plus_one = exact.replacen("tail: [0]", "tail: [0, 1]", 1);
        let error = parse_duplicate_aware_yaml_with_budget_v1(
            plus_one.as_bytes(),
            MAX_NEW_RUN_YAML_DEPTH_V1,
            MAX_NEW_RUN_YAML_NODES_V1,
        )
        .expect_err("the decoder must reject the first over-budget map child");
        let error = format!("{error:#}");
        assert!(
            error.contains("new_run_yaml_complexity_exceeded"),
            "{error}"
        );
    }

    #[test]
    fn new_run_source_reader_bounds_pinned_policy_before_loading() {
        let root = tempfile::tempdir().unwrap();
        let policy_path = root.path().join(CODEX_MODEL_VARIANT_POLICY_FILE_V1);
        std::fs::write(
            &policy_path,
            vec![b' '; CODEX_MODEL_VARIANT_POLICY_BYTES_V1],
        )
        .unwrap();
        assert_eq!(
            read_bounded_codex_policy_v1(&policy_path)
                .expect("the exact pinned length must be readable")
                .len(),
            CODEX_MODEL_VARIANT_POLICY_BYTES_V1
        );

        std::fs::write(
            &policy_path,
            vec![b' '; CODEX_MODEL_VARIANT_POLICY_BYTES_V1 + 1],
        )
        .unwrap();
        let error = read_bounded_codex_policy_v1(&policy_path)
            .expect_err("plus-one policy bytes must fail before an unbounded read")
            .to_string();
        assert!(error.contains("policy_bytes_mismatch"), "{error}");
    }
}

/// Check the exact writer contract against the frozen graph, including branch ownership.
fn validate_review_context_contract(states: &HashMap<String, CompiledState>) -> Result<()> {
    const INPUTS: [&str; 7] = ["idea_brief", "proposal_current", "proposal_review_summary",
        "review_corpus_bundle_v2", "score_lift_backlog", "proposal_fact_digest", "run_state"];
    for (state_id, state) in states {
        for task in state.tasks.iter().chain(&state.post_approval_tasks) {
            if task.task_name != "refine_proposal" { continue; }
            anyhow::ensure!(task.inputs.len() == INPUTS.len()
                && INPUTS.iter().all(|name| task.inputs.iter().filter(|v| v.as_str() == *name).count() == 1),
                "P113: refine_proposal requires all seven ordinary inputs exactly once");
            anyhow::ensure!(task.conditional_inputs.len() == 1,
                "P113: refine_proposal requires one branch-bound split input");
            let binding = &task.conditional_inputs[0];
            anyhow::ensure!(binding.name == "proposal_decomposition_plan"
                && binding.when == "proposal_decomposition_plan.requires_split == true",
                "P113: invalid split input binding");
            let source = states.get(&binding.from_state)
                .context("P113: split input source state is absent")?;
            anyhow::ensure!(source.tasks.iter().any(|t| t.outputs.contains(&binding.name))
                && source.transitions.iter().any(|transition|
                    transition.to == *state_id && transition.condition == binding.when),
                "P113: split input must bind to its producing state's exact transition");
        }
    }
    Ok(())
}
