//! Workflow compiler: resolves a workflow definition + agent catalog into a `RunPlan`.

use anyhow::{anyhow, bail, ensure, Context, Result};
use domain::codex_model_variant_policy::{
    load_pinned_policy_v1, CodexModelVariantPolicyV1, AUTHORED_CODEX_PROVIDER,
    CANONICAL_CODEX_PROVIDER, CODEX_MODEL_VARIANT_POLICY_BYTES_V1,
    CODEX_MODEL_VARIANT_POLICY_FILE_V1,
};
use domain::provider::ProviderFamily;
use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use tracing::{info, warn};

use crate::catalog::{self, AgentCatalogFile, SkillDef};
use crate::definition::{self, WorkflowFile};
use crate::direct_command::DirectCommandScan;
use crate::plan::*;
use crate::skill_bundle::{load_skill_bundle, validate_embedded_skill_bundle, EmbeddedSkillBundle};

const WORKFLOW_COMPILE_STACK_BYTES: usize = 16 * 1024 * 1024;
const MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1: usize = 4 * 1024 * 1024;
const MAX_NEW_RUN_CATALOG_YAML_BYTES_V1: usize = 8 * 1024 * 1024;
const MAX_NEW_RUN_YAML_DEPTH_V1: usize = 64;
const MAX_NEW_RUN_YAML_NODES_V1: usize = 100_000;

mod snapshot_cache;

#[cfg(test)]
thread_local! {
    static SNAPSHOT_COMPILER_SPAWNS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
#[path = "compiler/snapshot_plan_cache_tests.rs"]
mod snapshot_plan_cache_tests;

/// Compile a workflow YAML + agent catalog YAML into a `RunPlan`.
///
/// Both paths must be readable files. The compiler validates that every
/// agent referenced by the workflow exists in the catalog and has a
/// resolvable backend profile.
pub fn compile(workflow_path: &str, catalog_path: &str) -> Result<RunPlan> {
    compile_file_sources(workflow_path, catalog_path, false)
}

/// Runs predating frozen snapshots can load their historical graph by path,
/// but cannot acquire a newly authored transport or API-only repair policy.
pub fn compile_legacy_file_run(workflow_path: &str, catalog_path: &str) -> Result<RunPlan> {
    compile_file_sources(workflow_path, catalog_path, true)
}

fn compile_file_sources(
    workflow_path: &str,
    catalog_path: &str,
    legacy_files: bool,
) -> Result<RunPlan> {
    let workflow_path = workflow_path.to_string();
    let catalog_path = catalog_path.to_string();
    compile_on_dedicated_stack(move || {
        compile_on_current_thread(&workflow_path, &catalog_path, legacy_files)
    })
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

pub fn compile_for_new_run_v1(wf_path: &str, cat_path: &str) -> Result<NewRunAdmissionV1> {
    let (wf, cat) = (wf_path.to_string(), cat_path.to_string());
    let plan = compile_on_dedicated_stack(move || {
        compile_for_new_run_v1_with_reader_on_current_thread(
            &wf,
            &cat,
            read_bounded_new_run_yaml_v1,
        )
    })?;
    Ok(NewRunAdmissionV1 { plan })
}

fn compile_for_new_run_v1_with_reader_on_current_thread<F>(
    wf_path: &str,
    cat_path: &str,
    mut read_source: F,
) -> Result<RunPlan>
where
    F: FnMut(&Path, usize, &'static str) -> Result<Vec<u8>>,
{
    let wf_bytes = read_source(
        Path::new(wf_path),
        MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1,
        "workflow",
    )
    .with_context(|| format!("reading workflow YAML at '{wf_path}'"))?;
    let cat_bytes = read_source(
        Path::new(cat_path),
        MAX_NEW_RUN_CATALOG_YAML_BYTES_V1,
        "agent catalog",
    )
    .with_context(|| format!("reading agent catalog YAML at '{cat_path}'"))?;

    let wf_raw = parse_bounded_admission_yaml_v1(&wf_bytes)
        .map_err(|e| anyhow!("parsing workflow YAML at '{wf_path}': {e:#}"))?;
    let cat_raw = parse_bounded_admission_yaml_v1(&cat_bytes)
        .map_err(|e| anyhow!("parsing agent catalog YAML at '{cat_path}': {e:#}"))?;
    let wf: WorkflowFile = serde_yaml::from_value(wf_raw.clone())
        .with_context(|| format!("decoding workflow YAML at '{wf_path}'"))?;
    let cat: AgentCatalogFile = serde_yaml::from_value(cat_raw.clone())
        .with_context(|| format!("decoding agent catalog YAML at '{cat_path}'"))?;

    let cat_base = parent_dir(cat_path);
    let pol_path = cat_base.join(CODEX_MODEL_VARIANT_POLICY_FILE_V1);
    let pol_bytes = read_bounded_codex_policy_v1(&pol_path).with_context(|| {
        format!(
            "reading codex model variant policy at '{}'",
            pol_path.display()
        )
    })?;
    let policy = load_pinned_policy_v1(&pol_bytes)
        .map_err(|e| anyhow!("loading codex model variant policy: {e}"))?;
    validate_authored_codex_matrix(&cat, &policy)?;

    let (cat_snap, bundles) = prepare_initial_catalog_snapshot(&cat, &cat_raw, &cat_base)?;
    let opts = CompileOptions {
        snapshots: None,
        cat_snap_override: Some(cat_snap),
        bundles: Some(bundles),
        mission_ver: Some("agent_mission_context_v1".into()),
    };
    let plan = compile_loaded(wf, &cat, wf_raw, cat_raw, &cat_base, opts)?;
    validate_resolved_codex_matrix(&plan, &policy)?;
    validate_new_run_providers(&plan, &cat)?;
    if !plan.versioned_outputs {
        crate::versioned_admission::validate_new_file_profiles(&plan)?;
    }
    Ok(plan)
}

fn parent_dir(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn read_bounded_bytes(path: &Path, limit: usize, err: impl FnOnce() -> String) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    std::fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "{}", err());
    Ok(bytes)
}

fn read_bounded_new_run_yaml_v1(path: &Path, limit: usize, name: &'static str) -> Result<Vec<u8>> {
    read_bounded_bytes(path, limit, || {
        format!("new_run_yaml_size_exceeded: {name} YAML exceeds {limit} bytes")
    })
}

fn read_bounded_codex_policy_v1(path: &Path) -> Result<Vec<u8>> {
    let lim = CODEX_MODEL_VARIANT_POLICY_BYTES_V1;
    read_bounded_bytes(path, lim, || {
        format!("policy_bytes_mismatch: policy exceeds {lim} bytes")
    })
}

fn parse_bounded_admission_yaml_v1(bytes: &[u8]) -> Result<serde_yaml::Value> {
    parse_duplicate_aware_yaml_with_budget_v1(
        bytes,
        MAX_NEW_RUN_YAML_DEPTH_V1,
        MAX_NEW_RUN_YAML_NODES_V1,
    )
}

fn compile_on_current_thread(
    workflow_path: &str,
    catalog_path: &str,
    legacy_files: bool,
) -> Result<RunPlan> {
    let mut workflow_raw =
        load_raw_yaml_value(workflow_path).context("loading raw workflow YAML for P051 lint")?;
    if legacy_files {
        if let Some(execution) = workflow_raw
            .get_mut("workflow")
            .and_then(|workflow| workflow.get_mut("execution"))
            .and_then(serde_yaml::Value::as_mapping_mut)
        {
            execution.insert("artifact_transport".into(), "files".into());
            for key in [
                "proposal_repair",
                "proposal_file_control",
                "proposal_repair_budget",
                "proposal_repair_backend_profile",
            ] {
                execution.remove(key);
            }
        }
    }
    let wf = serde_yaml::from_value(workflow_raw.clone()).context("loading workflow definition")?;
    let cat = catalog::load(catalog_path).context("loading agent catalog")?;
    let catalog_raw =
        load_raw_yaml_value(catalog_path).context("loading raw catalog YAML for P051 lint")?;
    let catalog_base = Path::new(catalog_path)
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let (catalog_snapshot_json, embedded_skill_bundles) =
        prepare_initial_catalog_snapshot(&cat, &catalog_raw, &catalog_base)?;

    let opts = CompileOptions {
        snapshots: None,
        cat_snap_override: Some(catalog_snapshot_json),
        bundles: Some(embedded_skill_bundles),
        mission_ver: Some("agent_mission_context_v1".to_string()),
    };
    compile_loaded(wf, &cat, workflow_raw, catalog_raw, &catalog_base, opts)
}

pub fn compile_from_snapshot_json(wf_json: &str, cat_json: &str, cat_path: &str) -> Result<RunPlan> {
    snapshot_cache::compile(wf_json, cat_json, cat_path, || {
        compile_from_snapshot_json_uncached(wf_json, cat_json, cat_path)
    })
}

fn compile_from_snapshot_json_uncached(
    workflow_snapshot_json: &str,
    catalog_snapshot_json: &str,
    catalog_path: &str,
) -> Result<RunPlan> {
    #[cfg(test)]
    SNAPSHOT_COMPILER_SPAWNS.with(|count| count.set(count.get() + 1));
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
    wf_json: &str,
    cat_json: &str,
    cat_path: &str,
) -> Result<RunPlan> {
    let cat_val: serde_json::Value =
        serde_json::from_str(cat_json).context("parsing catalog snapshot JSON")?;
    let wf: WorkflowFile =
        serde_json::from_str(wf_json).context("parsing workflow snapshot JSON")?;
    let cat: AgentCatalogFile =
        serde_json::from_str(cat_json).context("parsing catalog snapshot JSON")?;
    let contract = validate_frozen_catalog_contract(&cat, &cat_val)?;
    let wf_raw =
        serde_yaml::to_value(&wf).context("building workflow snapshot value for P051 lint")?;
    let cat_raw =
        serde_yaml::to_value(&cat).context("building catalog snapshot value for P051 lint")?;
    let opts = CompileOptions {
        snapshots: Some(SnapshotJson {
            wf: wf_json.into(),
            cat: cat_json.into(),
        }),
        cat_snap_override: None,
        bundles: contract.skill_bundles,
        mission_ver: contract.mission_context_version,
    };
    compile_loaded(wf, &cat, wf_raw, cat_raw, &parent_dir(cat_path), opts)
}

fn compile_on_dedicated_stack<F>(compile: F) -> Result<RunPlan>
where
    F: FnOnce() -> Result<RunPlan> + Send + 'static,
{
    thread::Builder::new()
        .name("workflow-compile".into())
        .stack_size(WORKFLOW_COMPILE_STACK_BYTES)
        .spawn(compile)
        .context("spawning workflow compile thread")?
        .join()
        .map_err(|p| {
            let msg = p
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| p.downcast_ref::<String>().map(String::as_str));
            match msg {
                Some(m) => anyhow!("workflow compile thread panicked: {m}"),
                None => anyhow!("workflow compile thread panicked"),
            }
        })?
}

struct SnapshotJson {
    wf: String,
    cat: String,
}

struct CompileOptions {
    snapshots: Option<SnapshotJson>,
    cat_snap_override: Option<String>,
    bundles: Option<BTreeMap<String, EmbeddedSkillBundle>>,
    mission_ver: Option<String>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChainworksCompiledSnapshot {
    schema_version: u32,
    mission_context_version: String,
    skill_bundles: BTreeMap<String, EmbeddedSkillBundle>,
}

struct CatalogSnapshotContract {
    skill_bundles: Option<BTreeMap<String, EmbeddedSkillBundle>>,
    mission_context_version: Option<String>,
}

fn incompat(msg: impl fmt::Display) -> anyhow::Error {
    anyhow!("frozen_snapshot_contract_incompatible: {msg}")
}

fn prepare_initial_catalog_snapshot(
    catalog: &AgentCatalogFile,
    catalog_raw: &serde_yaml::Value,
    catalog_base: &Path,
) -> Result<(String, BTreeMap<String, EmbeddedSkillBundle>)> {
    let raw_map = catalog_raw
        .as_mapping()
        .ok_or_else(|| anyhow!("agent catalog root must be a mapping"))?;
    for key in ["catalog_snapshot_format_version", "chainworks_compiled"] {
        ensure!(
            !raw_map.contains_key(serde_yaml::Value::String(key.into())),
            "author agent catalog must not provide compiler-owned field '{key}'"
        );
    }

    let mut bundles = BTreeMap::new();
    for (id, def) in referenced_external_skills(catalog)? {
        let rel = def
            .path
            .as_deref()
            .ok_or_else(|| anyhow!("external_skill '{id}' missing 'path'"))?;
        let loaded = load_skill_bundle(catalog_base, rel)
            .with_context(|| format!("loading external skill '{id}'"))?;
        let _ = loaded.body;
        bundles.insert(id, loaded.embedded);
    }

    let ext = ChainworksCompiledSnapshot {
        schema_version: 1,
        mission_context_version: "agent_mission_context_v1".into(),
        skill_bundles: bundles.clone(),
    };
    let mut enriched = serde_json::to_value(catalog)
        .context("converting agent catalog to compiler-owned snapshot value")?;
    let obj = enriched
        .as_object_mut()
        .ok_or_else(|| anyhow!("agent catalog snapshot must be an object"))?;
    obj.insert(
        "catalog_snapshot_format_version".into(),
        serde_json::json!(2),
    );
    obj.insert(
        "chainworks_compiled".into(),
        serde_json::to_value(ext).context("serializing chainworks_compiled")?,
    );
    let snap =
        canonical_json_string(&enriched).context("serializing enriched agent catalog snapshot")?;
    Ok((snap, bundles))
}

fn validate_frozen_catalog_contract(
    catalog: &AgentCatalogFile,
    catalog_value: &serde_json::Value,
) -> Result<CatalogSnapshotContract> {
    let obj = catalog_value
        .as_object()
        .ok_or_else(|| incompat("catalog snapshot is not an object"))?;
    let ext_val = obj.get("chainworks_compiled");

    match catalog.catalog_snapshot_format_version {
        None | Some(1) => {
            if ext_val.is_some() {
                return Err(incompat(
                    "legacy catalog snapshot may not contain chainworks_compiled",
                ));
            }
            catalog::validate_catalog_snapshot_format_version(catalog)?;
            if let Some(id) = referenced_external_skills(catalog)?.keys().next() {
                return Err(incompat(format!(
                    "legacy frozen catalog cannot reference external skill '{id}' without authenticated embedded bytes"
                )));
            }
            Ok(CatalogSnapshotContract {
                skill_bundles: None,
                mission_context_version: None,
            })
        }
        Some(2) => {
            let ext_val =
                ext_val.ok_or_else(|| incompat("catalog format 2 requires chainworks_compiled"))?;
            let ext: ChainworksCompiledSnapshot = serde_json::from_value(ext_val.clone())
                .map_err(|e| incompat(format!("invalid chainworks_compiled: {e}")))?;
            if ext.schema_version != 1 || ext.mission_context_version != "agent_mission_context_v1"
            {
                return Err(incompat("unsupported chainworks_compiled contract"));
            }
            let referenced = referenced_external_skills(catalog)?;
            let expected: Vec<_> = referenced.keys().cloned().collect();
            let actual: Vec<_> = ext.skill_bundles.keys().cloned().collect();
            if actual != expected {
                return Err(incompat(format!(
                    "embedded skill cardinality mismatch; expected {expected:?}, got {actual:?}"
                )));
            }
            for (id, def) in referenced {
                let rel = def
                    .path
                    .as_deref()
                    .ok_or_else(|| incompat(format!("external_skill '{id}' missing path")))?;
                let b = ext
                    .skill_bundles
                    .get(&id)
                    .ok_or_else(|| incompat(format!("embedded skill '{id}' missing")))?;
                validate_embedded_skill_bundle(b, rel).with_context(|| {
                    format!(
                        "frozen_snapshot_contract_incompatible: validating embedded skill '{id}'"
                    )
                })?;
            }
            Ok(CatalogSnapshotContract {
                skill_bundles: Some(ext.skill_bundles),
                mission_context_version: Some(ext.mission_context_version),
            })
        }
        Some(v) => Err(incompat(format!(
            "unsupported catalog snapshot format version {v}"
        ))),
    }
}

fn referenced_external_skills(catalog: &AgentCatalogFile) -> Result<BTreeMap<String, SkillDef>> {
    let skills = catalog.skills.as_ref();
    let mut referenced = BTreeMap::new();
    for agent in catalog.agents.as_deref().unwrap_or_default() {
        let Some(sr) = agent.skill_ref.as_ref() else {
            continue;
        };
        let skill = skills
            .and_then(|s| s.get(sr))
            .ok_or_else(|| anyhow!("skill_ref '{sr}' not found in catalog"))?;
        if skill.skill_type == "external_skill" {
            referenced.insert(sr.clone(), skill.clone());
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
    fn from_execution(declared: Option<&serde_yaml::Value>) -> Result<Self> {
        let b = match declared {
            Some(v) => serde_yaml::from_value(v.clone())
                .context("invalid workflow.execution.proposal_repair_budget")?,
            None => Self {
                max_attempts_per_defect: 2,
                max_total_attempts: 2,
            },
        };
        ensure!(
            b.max_attempts_per_defect == 2 && (1..=64).contains(&b.max_total_attempts),
            "proposal_repair_budget requires two attempts per defect and a total from one through 64"
        );
        Ok(b)
    }
}

fn compile_loaded(
    mut wf: WorkflowFile,
    cat: &AgentCatalogFile,
    wf_raw: serde_yaml::Value,
    cat_raw: serde_yaml::Value,
    cat_base: &Path,
    opts: CompileOptions,
) -> Result<RunPlan> {
    catalog::validate_catalog_has_exactly_one_system_lead(cat)?;
    catalog::validate_toolchain_cache_policies(cat)?;
    let scan = crate::direct_command::scan_catalog(cat, &wf, &wf_raw, &cat_raw);
    scan.ensure_no_errors()?;

    let meta = wf.workflow.as_ref();
    let workflow_family = meta
        .and_then(|m| m.family.clone().or_else(|| m.id.clone()))
        .ok_or_else(|| anyhow!("workflow.family or workflow.id is required"))?;
    let risk_class = Some(
        meta.and_then(|m| m.risk_class.clone())
            .unwrap_or_else(|| "standard".into()),
    );
    let stack = Some(
        meta.and_then(|m| m.stack.clone())
            .unwrap_or_else(|| "unknown".into()),
    );
    let legacy_broad_discovery_policy = match wf
        .discovery
        .as_ref()
        .and_then(|d| d.legacy_broad_discovery_policy)
    {
        Some(definition::LegacyBroadDiscoveryPolicyDef::WorkflowOptIn) => {
            LegacyBroadDiscoveryPolicy::WorkflowOptIn
        }
        _ => LegacyBroadDiscoveryPolicy::Disabled,
    };
    let closeout_readiness_mode = meta.and_then(|m| m.closeout_readiness_mode.clone());
    let review_ctx_ver = meta.and_then(|m| m.review_context_contract_version.clone());
    ensure!(
        review_ctx_ver.as_deref().is_none_or(|v| v == "v1"),
        "unsupported review_context_contract_version"
    );

    let exec = meta.and_then(|m| m.execution.as_ref());
    let versioned_outputs = match exec
        .and_then(|e| e.get("artifact_transport"))
        .map(serde_yaml::Value::as_str)
    {
        None | Some(Some("files")) => false,
        Some(Some("versioned_api")) => true,
        Some(_) => bail!("workflow.execution.artifact_transport must be files or versioned_api"),
    };
    let targeted = match exec
        .and_then(|e| e.get("proposal_repair"))
        .map(serde_yaml::Value::as_str)
    {
        None => false,
        Some(Some("targeted_v1")) => true,
        Some(_) => bail!("workflow.execution.proposal_repair must be targeted_v1 when set"),
    };
    ensure!(
        !targeted || versioned_outputs,
        "workflow.execution.proposal_repair targeted_v1 requires artifact_transport versioned_api"
    );
    let file_control = match exec.and_then(|e| e.get("proposal_file_control")) {
        None => false,
        Some(v) if v.as_str() == Some("atomic_v1") => true,
        Some(_) => bail!("workflow.execution.proposal_file_control must be atomic_v1"),
    };
    let declared_budget = exec.and_then(|e| e.get("proposal_repair_budget"));
    let repair_bp = exec
        .and_then(|e| e.get("proposal_repair_backend_profile"))
        .map(|v| {
            v.as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .map(str::to_owned)
                .context("proposal_repair_backend_profile must name a catalog backend profile")
        })
        .transpose()?;
    ensure!(
        targeted || (!file_control && declared_budget.is_none() && repair_bp.is_none()),
        "proposal_file_control, proposal_repair_budget and proposal_repair_backend_profile require targeted_v1"
    );
    let budget = ProposalRepairBudget::from_execution(declared_budget)?;
    if targeted && opts.snapshots.is_none() {
        let m = wf
            .workflow
            .as_mut()
            .and_then(|m| m.execution.as_mut())
            .and_then(serde_yaml::Value::as_mapping_mut)
            .context("targeted repair requires execution settings")?;
        m.insert(
            "proposal_repair_budget".into(),
            serde_yaml::to_value(&budget)?,
        );
    }
    let review_ob_ver = if let Some(m) = wf.workflow.as_mut() {
        let v1 = review_ctx_ver.as_deref() == Some("v1");
        let cur = domain::review_context::REVIEW_OBLIGATION_SCHEMA_VERSION;
        ensure!(
            m.review_obligation_schema_version
                .is_none_or(|v| v1 && v == cur),
            "unsupported review_obligation_schema_version"
        );
        if v1 && opts.snapshots.is_none() {
            m.review_obligation_schema_version = Some(cur);
        }
        m.review_obligation_schema_version
    } else {
        None
    };

    let (workflow_snapshot_json, catalog_snapshot_json) = match opts.snapshots {
        Some(s) => (s.wf, s.cat),
        None => {
            let wj =
                canonical_json_string(&wf).context("serializing canonical workflow snapshot")?;
            let cj = match opts.cat_snap_override {
                Some(s) => s,
                None => canonical_json_string(cat)
                    .context("serializing canonical agent catalog snapshot")?,
            };
            (wj, cj)
        }
    };
    let workflow_snapshot_hash = sha256_string(&workflow_snapshot_json);
    let catalog_snapshot_hash = sha256_string(&catalog_snapshot_json);

    let agent_lookup = build_agent_lookup(cat, cat_base, &scan, opts.bundles.as_ref())?;
    let contract_lookup = build_contract_lookup(cat);
    let mut variables: HashMap<String, serde_json::Value> = wf
        .variables
        .take()
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, yaml_to_json(&v)))
        .collect();
    for k in [
        "p114_targeted_repair",
        "p114_proposal_file_control",
        "p114_repair_budget",
    ] {
        variables.remove(k);
    }
    if targeted {
        variables.insert("p114_targeted_repair".into(), serde_json::Value::Bool(true));
        variables.insert("p114_repair_budget".into(), serde_json::to_value(&budget)?);
    }
    if file_control {
        variables.insert(
            "p114_proposal_file_control".into(),
            serde_json::Value::Bool(true),
        );
    }

    let mut states = HashMap::new();
    for (sid, sdef) in &wf.states {
        states.insert(
            sid.clone(),
            compile_state(sid, sdef, &agent_lookup, &contract_lookup, &variables)?,
        );
    }
    if targeted {
        let mut bound_repair_profile = false;
        for state in states.values_mut() {
            for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
                if task.agent.agent_id == "proposal_writer" && task.task_name == "refine_proposal" {
                    bind_repair_agent(
                        &state.id,
                        &mut task.agent,
                        &cat,
                        repair_bp.as_deref(),
                    )?;
                    bound_repair_profile = true;
                }
            }
        }
        if let Some(id) = repair_bp.filter(|_| !bound_repair_profile) {
            return Err(crate::versioned_admission::reject_profile(
                "workflow",
                &id,
                "proposal_repair_backend_profile requires a proposal_writer/refine_proposal task",
            ));
        }
    }

    let dynamic_candidate_bindings = compile_dynamic_candidate_bindings_with_resolved_agents(
        cat,
        &catalog_snapshot_hash,
        &agent_lookup,
    )?;
    let escalation_policies = compile_escalation_policies_for_workflow(cat, &wf)?;
    let run_plan_snapshot_format_version = states
        .values()
        .any(|s| {
            s.owner.toolchain_cache_policy.is_some()
                || s.tasks
                    .iter()
                    .any(|t| t.agent.toolchain_cache_policy.is_some())
        })
        .then_some(catalog::CATALOG_SNAPSHOT_FORMAT_VERSION);

    if versioned_outputs {
        apply_versioned_outputs(&mut states);
    }
    if review_ctx_ver.as_deref() == Some("v1") {
        apply_review_context_v1(&mut states, review_ob_ver.is_some())?;
    }
    let plan = RunPlan {
        review_context_contract_version: review_ctx_ver,
        review_obligation_schema_version: review_ob_ver,
        versioned_outputs,
        initial_state: wf.initial_state,
        states,
        variables,
        artifact_paths: cat.artifacts.clone().unwrap_or_default(),
        workflow_family: Some(workflow_family),
        risk_class,
        stack,
        legacy_broad_discovery_policy,
        workflow_snapshot_hash,
        catalog_snapshot_hash,
        workflow_snapshot_json,
        catalog_snapshot_json,
        mission_context_version: opts.mission_ver,
        dynamic_candidate_bindings,
        run_plan_snapshot_format_version,
        closeout_readiness_mode,
        escalation_policies,
    };
    // Frozen P114 controls use their independently admitted atomic file exchange.
    if file_control {
        crate::versioned_admission::validate_bindings(&plan, false)?;
    } else {
        crate::versioned_admission::validate(&plan)?;
    }
    // Keep catalog validation for unused agents and historical file plans.
    // Selected API bindings above report the actual stage and profile first.
    for profile in cat.agents.iter().flatten().filter_map(|agent| {
        cat.backend_profiles.as_ref()?.get(&agent.backend_profile)
    }) {
        validate_bounded_text_profile(profile)?;
    }
    Ok(plan)
}

fn apply_versioned_outputs(states: &mut HashMap<String, CompiledState>) {
    for state in states.values_mut() {
        for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
            for name in ["approved_proposal", "delivery_receipt"] {
                if (name == "delivery_receipt" && !state.is_end)
                    || !task.outputs.iter().any(|o| o == name)
                {
                    continue;
                }
                task.outputs.retain(|o| o != name);
                task.output_schemas.remove(name);
                if !task.inputs.iter().any(|i| i == name) {
                    task.inputs.push(name.to_owned());
                }
            }
        }
    }
}

fn apply_review_context_v1(
    states: &mut HashMap<String, CompiledState>,
    freeze_ob: bool,
) -> Result<()> {
    validate_review_context_contract(states)?;
    for state in states.values_mut() {
        for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
            task.outputs.retain(|n| n != "review_corpus_bundle_v2");
            task.output_schemas.remove("review_corpus_bundle_v2");
            task.output_policies.remove("review_corpus_bundle_v2");
            if freeze_ob && task.task_name == "aggregate_proposal_reviews" {
                for name in ["score_lift_backlog", "proposal_review_summary"] {
                    if let Some(schema) = task.output_schemas.get_mut(name) {
                        for field in ["review_pass_id", "review_corpus_ref"] {
                            if !schema.required_fields.iter().any(|k| k == field) {
                                schema.required_fields.push(field.into());
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn apply_targeted_proposal_repair(
    states: &mut HashMap<String, CompiledState>,
    cat: &AgentCatalogFile,
    repair_bp: Option<&str>,
) -> Result<()> {
    for state in states.values_mut() {
        for task in state.tasks.iter_mut().chain(&mut state.post_approval_tasks) {
            if task.agent.agent_id != "proposal_writer" || task.task_name != "refine_proposal" {
                continue;
            }
            if let Some(id) = repair_bp {
                let p = cat
                    .backend_profiles
                    .as_ref()
                    .and_then(|bps| bps.get(id))
                    .with_context(|| format!("unknown proposal_repair_backend_profile: {id}"))?;
                validate_bounded_text_profile(p)?;
                task.agent.backend_profile_id = Some(id.to_owned());
                task.agent.provider = ProviderFamily::canonicalize_alias(&p.provider)?;
                task.agent.model = p.model.clone();
                task.agent.effort = p.effort.clone();
                task.agent.max_turns = p.max_turns;
                task.agent.temperature = p.temperature;
            }
            task.agent.worktree_write_enabled = false;
            task.agent.worktree_strategy = None;
            task.agent.requested_mcp_server_ids.clear();
            task.agent.xcode_broker_required = false;
            task.agent.xcode_shim_injection_signal = false;
            task.agent.requires_xcode_host_execution = false;
        }
    }
    Ok(())
}

struct ContractLookup {
    by_contract_id: HashMap<String, OutputSchema>,
    by_output: HashMap<String, OutputSchema>,
}

impl ContractLookup {
    fn resolve(&self, out: &str, explicit: Option<&str>, count: usize) -> Option<OutputSchema> {
        if let Some(cid) = explicit {
            if count == 1 || self.output_matches_contract(out, cid) {
                return self.by_contract_id.get(cid).cloned();
            }
        }
        self.by_output
            .get(out)
            .cloned()
            .or_else(|| strip_version_suffix(out).and_then(|s| self.by_output.get(&s).cloned()))
    }

    fn output_matches_contract(&self, out: &str, cid: &str) -> bool {
        let Some(s) = self.by_contract_id.get(cid) else {
            return false;
        };
        let stem = strip_version_suffix(out);
        std::iter::once(cid)
            .chain(s.normalized_artifact_name.as_deref())
            .chain(s.raw_artifact_name.as_deref())
            .any(|a| {
                let a_stem = strip_version_suffix(a);
                out == a
                    || a_stem.as_deref() == Some(out)
                    || stem.as_deref() == Some(a)
                    || stem.as_deref() == a_stem.as_deref()
            })
    }
}

fn build_contract_lookup(cat: &AgentCatalogFile) -> ContractLookup {
    let (mut by_contract_id, mut by_output) = (HashMap::new(), HashMap::new());
    for (cid, def) in cat.contracts.iter().flatten() {
        let schema = OutputSchema {
            contract_id: cid.clone(),
            format: def.format.clone().unwrap_or_else(|| "json".into()),
            human_format: def.human_format.clone().or_else(|| {
                (def.validation_mode.as_deref() == Some("structured_with_human_companion"))
                    .then_some("markdown".into())
            }),
            machine_format: def.machine_format.clone(),
            validation_mode: def.validation_mode.clone(),
            normalized_artifact_name: def.normalized_artifact_name.clone(),
            raw_artifact_name: def.raw_artifact_name.clone(),
            required_fields: def.required_fields.clone(),
        };
        by_contract_id.insert(cid.clone(), schema.clone());
        for alias in std::iter::once(cid.as_str())
            .chain(def.normalized_artifact_name.as_deref())
            .chain(def.raw_artifact_name.as_deref())
        {
            by_output
                .entry(alias.to_string())
                .or_insert_with(|| schema.clone());
            if let Some(stem) = strip_version_suffix(alias) {
                by_output.entry(stem).or_insert_with(|| schema.clone());
            }
        }
    }
    ContractLookup {
        by_contract_id,
        by_output,
    }
}

fn strip_version_suffix(id: &str) -> Option<String> {
    for marker in ["_v", "-v", "_V", "-V"] {
        let Some(i) = id.rfind(marker) else { continue };
        let tail = &id[i + marker.len()..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return Some(id[..i].to_string());
        }
    }
    None
}

fn sha256_string(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn canonical_json_string<T: serde::Serialize>(value: &T) -> Result<String> {
    let v = serde_json::to_value(value).context("convert to canonical json value")?;
    serde_json::to_string(&sort_json_value(v)).context("serialize canonical json value")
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
        let next = self.nodes.get().saturating_add(1);
        if depth > self.max_depth || next > self.max_nodes {
            return Err(E::custom(format!(
                "new_run_yaml_complexity_exceeded: YAML reached depth {depth}/{} and node {next}/{}",
                self.max_depth, self.max_nodes
            )));
        }
        self.nodes.set(next);
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DuplicateAwareYamlSeed<'b> {
    budget: &'b YamlDecodeBudgetV1,
    depth: usize,
}

impl<'b> DuplicateAwareYamlSeed<'b> {
    fn child(self) -> Self {
        Self {
            budget: self.budget,
            depth: self.depth.saturating_add(1),
        }
    }
}

impl<'de> DeserializeSeed<'de> for DuplicateAwareYamlSeed<'_> {
    type Value = DuplicateAwareYamlValue;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        d: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        self.budget.enter::<D::Error>(self.depth)?;
        d.deserialize_any(DuplicateAwareYamlVisitor { seed: self })
    }
}

struct DuplicateAwareYamlVisitor<'b> {
    seed: DuplicateAwareYamlSeed<'b>,
}

macro_rules! yaml_scalar_visits {
    ($($fn:ident($ty:ty) => $var:ident),* $(,)?) => {$(
        fn $fn<E: de::Error>(self, v: $ty) -> std::result::Result<Self::Value, E> {
            Ok(DuplicateAwareYamlValue(serde_yaml::Value::$var(v.into())))
        }
    )*};
}

impl<'de> Visitor<'de> for DuplicateAwareYamlVisitor<'_> {
    type Value = DuplicateAwareYamlValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded YAML value without duplicate mapping keys")
    }
    yaml_scalar_visits!(
        visit_bool(bool) => Bool,
        visit_i64(i64) => Number,
        visit_u64(u64) => Number,
        visit_f64(f64) => Number,
        visit_str(&str) => String,
        visit_string(String) => String,
    );
    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Null))
    }
    fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        self.visit_unit()
    }
    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        d: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        d.deserialize_any(DuplicateAwareYamlVisitor { seed: self.seed })
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(v) = seq.next_element_seed(self.seed.child())? {
            values.push(v.0);
        }
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Sequence(values)))
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut values = serde_yaml::Mapping::new();
        while let Some(k) = map.next_key_seed(self.seed.child())? {
            let v = map.next_value_seed(self.seed.child())?;
            if values.contains_key(&k.0) {
                return Err(de::Error::custom("duplicate YAML mapping key"));
            }
            values.insert(k.0, v.0);
        }
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Mapping(values)))
    }
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> std::result::Result<Self::Value, A::Error> {
        let (tag, value) = data.variant::<String>()?;
        let val = value.newtype_variant_seed(self.seed.child())?;
        Ok(DuplicateAwareYamlValue(serde_yaml::Value::Tagged(
            Box::new(serde_yaml::value::TaggedValue {
                tag: serde_yaml::value::Tag::new(tag),
                value: val.0,
            }),
        )))
    }
}

fn parse_duplicate_aware_yaml_with_budget_v1(
    bytes: &[u8],
    max_depth: usize,
    max_nodes: usize,
) -> Result<serde_yaml::Value> {
    let mut docs = serde_yaml::Deserializer::from_slice(bytes);
    let doc = docs
        .next()
        .ok_or_else(|| anyhow!("YAML document is empty"))?;
    let budget = YamlDecodeBudgetV1 {
        nodes: Cell::new(0),
        max_depth,
        max_nodes,
    };
    let val = DuplicateAwareYamlSeed {
        budget: &budget,
        depth: 1,
    }
    .deserialize(doc)
    .context("duplicate-aware YAML decoding")?;
    ensure!(
        docs.next().is_none(),
        "multiple YAML documents are not supported"
    );
    Ok(val.0)
}

fn state_agents(state: &CompiledState) -> impl Iterator<Item = &ResolvedAgent> {
    std::iter::once(&state.owner)
        .chain(state.tasks.iter().map(|t| &t.agent))
        .chain(state.post_approval_tasks.iter().map(|t| &t.agent))
}

fn validate_authored_codex_matrix(
    cat: &AgentCatalogFile,
    pol: &CodexModelVariantPolicyV1,
) -> Result<()> {
    let profiles = cat
        .backend_profiles
        .as_ref()
        .ok_or_else(|| anyhow!("codex_model_variant_matrix_v1: backend_profiles missing"))?;
    let expected: HashSet<&str> = pol
        .production_profiles
        .iter()
        .map(|p| p.backend_profile_id.as_str())
        .collect();
    let actual: HashSet<&str> = profiles
        .iter()
        .filter_map(|(id, p)| {
            (ProviderFamily::resolve(&p.provider).ok() == Some(ProviderFamily::Codex))
                .then_some(id.as_str())
        })
        .collect();
    ensure!(
        actual == expected,
        "codex_model_variant_matrix_v1: production catalog must exactly match the reserved Codex profiles in the pinned policy"
    );
    for exp in &pol.production_profiles {
        let p = profiles.get(&exp.backend_profile_id).ok_or_else(|| {
            anyhow!(
                "codex_model_variant_matrix_v1: missing reserved profile '{}'",
                exp.backend_profile_id
            )
        })?;
        ensure!(
            p.provider == AUTHORED_CODEX_PROVIDER
                && p.model.as_deref() == Some(exp.model_id.as_str())
                && p.effort.as_deref() == Some(exp.effort.as_str()),
            "codex_model_variant_matrix_v1: profile '{}' must use authored provider '{}', model '{}', effort '{}'",
            exp.backend_profile_id,
            AUTHORED_CODEX_PROVIDER,
            exp.model_id,
            exp.effort
        );
    }
    Ok(())
}

fn validate_resolved_codex_matrix(plan: &RunPlan, pol: &CodexModelVariantPolicyV1) -> Result<()> {
    for a in plan.states.values().flat_map(state_agents) {
        let Some(id) = a.backend_profile_id.as_deref() else {
            continue;
        };
        let Some(exp) = pol.production_profile(id) else {
            continue;
        };
        ensure!(
            a.provider == CANONICAL_CODEX_PROVIDER
                && a.model.as_deref() == Some(exp.model_id.as_str())
                && a.effort.as_deref() == Some(exp.effort.as_str()),
            "codex_model_variant_matrix_v1: resolved profile '{id}' does not preserve canonical provider/model/effort"
        );
    }
    Ok(())
}

fn validate_new_run_providers(plan: &RunPlan, cat: &AgentCatalogFile) -> Result<()> {
    let mut states: Vec<_> = plan.states.values().collect();
    states.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    for s in states {
        for a in state_agents(s) {
            validate_new_run_provider(
                &a.provider,
                format_args!("agent {:?} in stage {:?}", a.agent_id, s.id),
            )?;
        }
    }
    if plan.states.values().any(|s| s.dynamic_parallel.is_some()) {
        for b in &plan.dynamic_candidate_bindings {
            let a: ResolvedAgent = serde_json::from_str(&b.resolved_agent_snapshot_json)?;
            validate_new_run_provider(
                &a.provider,
                format_args!("dynamic reviewer {:?}", b.agent_id),
            )?;
        }
    }
    for pol in plan
        .escalation_policies
        .iter()
        .filter(|p| p.enabled_default)
    {
        for t in &pol.tiers {
            let Some(id) = t.backend_profile_id.as_deref() else {
                continue;
            };
            let bp = cat
                .backend_profiles
                .as_ref()
                .and_then(|p| p.get(id))
                .with_context(|| format!("missing escalation backend profile {id:?}"))?;
            validate_new_run_provider(
                &bp.provider,
                format_args!("escalation policy {:?} tier {:?}", pol.policy_id, t.tier_id),
            )?;
        }
    }
    Ok(())
}

fn validate_new_run_provider(provider: &str, binding: fmt::Arguments<'_>) -> Result<()> {
    let fam = ProviderFamily::resolve(provider).with_context(|| format!("{binding}"))?;
    ensure!(
        fam.is_admitted_for_new_runs(),
        "new_run_provider_unavailable: {binding} selects {fam}"
    );
    Ok(())
}

fn sort_json_value(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Array(xs) => {
            serde_json::Value::Array(xs.into_iter().map(sort_json_value).collect())
        }
        serde_json::Value::Object(m) => serde_json::Value::Object(
            m.into_iter()
                .map(|(k, v)| (k, sort_json_value(v)))
                .collect(),
        ),
        scalar => scalar,
    }
}

fn bind_repair_agent(
    stage: &str,
    agent: &mut ResolvedAgent,
    catalog: &catalog::AgentCatalogFile,
    selected: Option<&str>,
) -> Result<()> {
    let id = selected
        .or(agent.backend_profile_id.as_deref())
        .context("missing repair profile")?;
    let invalid = |reason: &str| crate::versioned_admission::reject_profile(stage, id, reason);
    let profile = catalog
        .backend_profiles
        .as_ref()
        .and_then(|profiles| profiles.get(id))
        .ok_or_else(|| invalid("unknown proposal_repair_backend_profile"))?;
    let family = ProviderFamily::resolve(&profile.provider)
        .map_err(|_| invalid("provider has no versioned transport adapter"))?;
    if selected.is_some() && family != ProviderFamily::OllamaText {
        return Err(invalid(
            "proposal_repair_backend_profile lacks enforced repair permissions",
        ));
    }
    if family == ProviderFamily::OllamaText {
        validate_bounded_text_profile(profile).map_err(|error| invalid(&error.to_string()))?;
        if profile.mcp.as_ref().is_some_and(|servers| !servers.is_empty()) {
            return Err(invalid("ollama_text does not support MCP tools"));
        }
        // The stage owner and initial writer keep their catalog session.
        // The bounded repair never joins that session.
        agent.session_reuse_scope = None;
        agent.session_family_id = None;
    }
    agent.backend_profile_id = Some(id.to_owned());
    agent.provider = family.as_str().to_owned();
    agent.model = profile.model.clone();
    agent.effort = profile.effort.clone();
    agent.max_turns = profile.max_turns;
    agent.temperature = profile.temperature;
    agent.worktree_write_enabled = false;
    agent.worktree_strategy = None;
    agent.requested_mcp_server_ids.clear();
    agent.xcode_broker_required = false;
    agent.xcode_shim_injection_signal = false;
    agent.requires_xcode_host_execution = false;
    Ok(())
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

fn map_cache_scope(scope: catalog::ToolchainCacheScope) -> ToolchainCacheScopeSnapshot {
    match scope {
        catalog::ToolchainCacheScope::Run => ToolchainCacheScopeSnapshot::Run,
        catalog::ToolchainCacheScope::Session => ToolchainCacheScopeSnapshot::Session,
    }
}

fn build_agent_lookup(
    cat: &AgentCatalogFile,
    cat_base: &Path,
    scan: &DirectCommandScan,
    bundles: Option<&BTreeMap<String, EmbeddedSkillBundle>>,
) -> Result<HashMap<String, ResolvedAgent>> {
    let (empty_p, empty_s) = (HashMap::new(), HashMap::new());
    let profiles = cat.backend_profiles.as_ref().unwrap_or(&empty_p);
    let skills = cat.skills.as_ref().unwrap_or(&empty_s);
    let mut lookup = HashMap::new();

    for a in cat.agents.as_deref().unwrap_or(&[]) {
        let bp = profiles.get(&a.backend_profile).ok_or_else(|| {
            anyhow!(
                "Agent '{}' references unknown backend_profile '{}'",
                a.id,
                a.backend_profile
            )
        })?;
        validate_bounded_text_profile(bp)?;
        let provider = ProviderFamily::canonicalize_alias(&bp.provider).with_context(|| {
            format!(
                "Agent '{}' backend_profile '{}' has unknown provider '{}'",
                a.id, a.backend_profile, bp.provider
            )
        })?;
        let mut mcp = bp.mcp.clone().unwrap_or_default();
        let sig = scan.signals_for_agent(&a.id, a.permission_profile.as_deref());
        let suppress = matches!(
            a.mode.as_deref(),
            Some("audit" | "prepush_review" | "proposal_authoring")
        );
        if suppress {
            mcp.retain(|id| id != "xcode");
        }
        let xcode_mcp = mcp.iter().any(|id| id == "xcode");

        let resolved_skill = match &a.skill_ref {
            Some(sr) => {
                let def = skills.get(sr).ok_or_else(|| {
                    anyhow!(
                        "Agent '{}' skill_ref '{sr}' not found in catalog skills section",
                        a.id
                    )
                })?;
                let r = resolve_skill(sr, def, a.skill_role.as_deref(), cat_base, bundles)
                    .with_context(|| {
                        format!("Agent '{}' failed to resolve skill_ref '{sr}'", a.id)
                    })?;
                info!(agent_id = %a.id, skill_id = %r.id, skill_type = %r.skill_type, role = ?r.role, content_len = r.injected_content.len(), "Skill resolved");
                Some(r)
            }
            None => None,
        };
        let skill_snapshot_hash = resolved_skill
            .as_ref()
            .map(|s| sha256_string(&s.injected_content));
        let (wt_write, wt_strat) = a
            .worktree_policy
            .as_ref()
            .map(|wp| (wp.write_enabled, Some(wp.strategy.clone())))
            .unwrap_or((false, None));

        lookup.insert(
            a.id.clone(),
            ResolvedAgent {
                agent_id: a.id.clone(),
                backend_profile_id: Some(a.backend_profile.clone()),
                provider,
                model: bp.model.clone(),
                effort: bp.effort.clone(),
                max_turns: bp.max_turns,
                temperature: bp.temperature,
                prompt: a.prompt.clone(),
                permission_profile: a.permission_profile.clone(),
                skill_ref: a.skill_ref.clone(),
                skill_role: a.skill_role.clone(),
                skill_snapshot_hash,
                requested_mcp_server_ids: mcp,
                output_contract: a.output_contract.clone(),
                resolved_skill,
                worktree_write_enabled: wt_write,
                worktree_strategy: wt_strat,
                session_reuse_scope: a.session_reuse_scope.clone(),
                session_family_id: a.session_family_id.clone(),
                xcode_broker_required: !suppress
                    && (a.xcode_broker_required.unwrap_or(false) || xcode_mcp),
                xcode_shim_injection_signal: a.xcode_shim_injection_signal.unwrap_or(false)
                    || sig.xcode_shim_injection_signal,
                requires_xcode_host_execution: a.requires_xcode_host_execution.unwrap_or(false)
                    || sig.requires_xcode_host_execution,
                xcode_prompt_lint_warnings: sig.xcode_prompt_lint_warnings,
                toolchain_cache_policy: a.toolchain_cache_policy.as_ref().map(|p| {
                    ToolchainCachePolicySnapshot {
                        version: p.version,
                        enabled: p.enabled,
                        xcode_scope: p.xcode_scope.map(map_cache_scope),
                        go_scope: p.go_scope.map(map_cache_scope),
                    }
                }),
            },
        );
    }
    Ok(lookup)
}

fn compile_state(
    state_id: &str,
    s: &definition::WorkflowState,
    agents: &HashMap<String, ResolvedAgent>,
    contracts: &ContractLookup,
    vars: &HashMap<String, serde_json::Value>,
) -> Result<CompiledState> {
    let run_tasks = |rb: Option<&definition::RunBlock>| -> Result<Vec<CompiledTask>> {
        Ok(rb
            .map(|b| compile_run_block(b, agents, contracts))
            .transpose()?
            .unwrap_or_default())
    };
    let transitions = s
        .transitions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|t| CompiledTransition {
            to: t.to.clone(),
            condition: t.when.clone(),
        })
        .collect();
    Ok(CompiledState {
        id: state_id.to_string(),
        label: s.label.clone(),
        state_type: s.state_type.clone(),
        owner: resolve_agent(&s.owner, agents)?,
        is_manual_gate: s.is_manual_gate(),
        is_end: s.is_end(),
        tasks: run_tasks(s.run.as_ref())?,
        post_approval_tasks: run_tasks(s.run_after_approval.as_ref())?,
        transitions,
        loop_config: s.loop_config.as_ref().map(|lc| CompiledLoop {
            counter: lc.counter.clone(),
            max: resolve_loop_max(&lc.max, vars),
        }),
        degraded_output_policy: compile_degraded_output_policy(
            s.degraded_output_policy.as_ref(),
            contracts,
        )?,
        dynamic_parallel: s
            .run
            .as_ref()
            .and_then(|r| r.dynamic_parallel.as_ref())
            .map(|d| CompiledDynamicParallel {
                selector_artifact: d.selector_artifact.clone(),
                output_contract: d.output_contract.clone(),
                inputs: d.inputs.clone(),
            }),
        system_task: s
            .run
            .as_ref()
            .and_then(|r| r.system_task.as_ref())
            .map(|st| CompiledSystemTask {
                task_type: st.task_type.clone(),
                executor_mode: st.executor_mode.clone(),
            }),
    })
}

fn compile_degraded_output_policy(
    policy: Option<&definition::DegradedOutputPolicyDef>,
    contracts: &ContractLookup,
) -> Result<DegradedOutputPolicy> {
    let Some(p) = policy else {
        return Ok(DegradedOutputPolicy::default());
    };
    match p.mode.as_str() {
        "deny" => Ok(DegradedOutputPolicy::default()),
        "allow_valid_contract_outputs" => {
            let cids = p.contracts.clone().unwrap_or_default();
            ensure!(
                !cids.is_empty(),
                "degraded_output_policy allow_valid_contract_outputs requires contracts"
            );
            for cid in &cids {
                ensure!(
                    contracts.by_contract_id.contains_key(cid),
                    "unknown degraded_output_policy contract_id: {cid}"
                );
            }
            let fks = p.failure_kinds.clone().unwrap_or_default();
            for fk in &fks {
                ensure!(
                    matches!(
                        fk.as_str(),
                        "provider_failure"
                            | "provider_quota"
                            | "provider_timeout"
                            | "transport_interrupted"
                    ),
                    "unknown degraded_output_policy failure_kind: {fk}"
                );
            }
            let max_s = p
                .max_settlement
                .clone()
                .unwrap_or_else(|| "valid_outputs_from_failed_execution".into());
            ensure!(
                max_s == "valid_outputs_from_failed_execution",
                "unknown degraded_output_policy max_settlement: {max_s}"
            );
            Ok(DegradedOutputPolicy {
                mode: "allow_valid_contract_outputs".into(),
                contracts: cids,
                failure_kinds: fks,
                max_settlement: max_s,
            })
        }
        other => bail!("unknown degraded_output_policy mode: {other}"),
    }
}

fn resolve_agent(id: &str, agents: &HashMap<String, ResolvedAgent>) -> Result<ResolvedAgent> {
    agents.get(id).cloned().ok_or_else(|| {
        anyhow!("agent '{id}' not found in catalog; workflow compile failed. Add the agent to the catalog or correct the reference.")
    })
}

fn compile_run_block(
    rb: &definition::RunBlock,
    agents: &HashMap<String, ResolvedAgent>,
    contracts: &ContractLookup,
) -> Result<Vec<CompiledTask>> {
    let mut tasks = Vec::new();
    for (idx, at) in rb.sequence.iter().flatten().enumerate() {
        let mut t = compile_agent_task(at, agents, contracts, false)?;
        t.phase = idx as u32;
        tasks.push(t);
    }
    for at in rb.parallel.iter().flatten() {
        let mut t = compile_agent_task(at, agents, contracts, true)?;
        t.phase = 0;
        tasks.push(t);
    }
    let mut next_phase = tasks.iter().map(|t| t.phase).max().unwrap_or(0) + 1;
    for at in rb.then.iter().flatten() {
        let mut t = compile_agent_task(at, agents, contracts, false)?;
        t.phase = next_phase;
        next_phase += 1;
        tasks.push(t);
    }
    Ok(tasks)
}

fn compile_agent_task(
    at: &definition::AgentTask,
    agents: &HashMap<String, ResolvedAgent>,
    contracts: &ContractLookup,
    parallel: bool,
) -> Result<CompiledTask> {
    let agent = resolve_agent(&at.agent, agents)?;
    let outputs = at.outputs.clone().unwrap_or_default();
    let explicit = agent.output_contract.as_deref();
    let output_policies = compile_output_policies(&outputs, at.output_policies.as_ref())?;
    let mut output_schemas = HashMap::new();
    for out in &outputs {
        if let Some(s) = contracts.resolve(out, explicit, outputs.len()) {
            output_schemas.insert(out.clone(), s);
        } else if let Some(cid) = explicit.filter(|_| outputs.len() == 1) {
            warn!(output_name = %out, contract_id = %cid, "explicit output_contract did not resolve to a contract");
        }
    }
    Ok(CompiledTask {
        conditional_inputs: at.conditional_inputs.clone(),
        agent,
        task_name: at.task.clone(),
        inputs: at.inputs.clone().unwrap_or_default(),
        outputs,
        output_policies,
        output_schemas,
        parallel,
        phase: 0,
        selected_outputs_from: at.selected_outputs_from.as_ref().map(|s| {
            CompiledSelectedOutputsFrom {
                source_plan: s.source_plan.clone(),
                output_contract: s.output_contract.clone(),
            }
        }),
    })
}

fn compile_output_policies(
    outputs: &[String],
    policies: Option<&HashMap<String, definition::OutputPolicyDef>>,
) -> Result<HashMap<String, OutputPolicy>> {
    let Some(policies) = policies else {
        return Ok(HashMap::new());
    };
    let names: HashSet<&str> = outputs.iter().map(String::as_str).collect();
    for name in policies.keys() {
        ensure!(
            names.contains(name.as_str()),
            "output_policies key '{name}' does not match any declared task output"
        );
    }
    Ok(policies
        .iter()
        .map(|(n, p)| {
            let reuse_policy = match p.reuse_policy {
                Some(definition::OutputReusePolicyDef::AllowUnchangedExisting) => {
                    OutputReusePolicy::AllowUnchangedExisting
                }
                _ => OutputReusePolicy::MustProduce,
            };
            (n.clone(), OutputPolicy { reuse_policy })
        })
        .collect())
}

fn resolve_loop_max(val: &serde_yaml::Value, vars: &HashMap<String, serde_json::Value>) -> u64 {
    val.as_u64()
        .or_else(|| {
            val.as_str()?
                .strip_prefix("vars.")
                .and_then(|n| vars.get(n)?.as_u64())
        })
        .unwrap_or(10)
}

fn validate_skill_relative_path(skill_id: &str, field: &str, raw: &str) -> Result<()> {
    for (ok, msg) in [
        (!raw.is_empty(), "is empty"),
        (!raw.contains('\0'), "contains a null byte"),
        (!raw.contains('\\'), "contains a backslash separator"),
        (!raw.contains("://"), "contains a URI scheme separator"),
    ] {
        ensure!(ok, "skill '{skill_id}': field '{field}' {msg}");
    }
    ensure!(
        !Path::new(raw).is_absolute(),
        "skill '{skill_id}': field '{field}' must be a relative path, got '{raw}'"
    );
    ensure!(
        !raw.split('/').any(|c| c == ".."),
        "skill '{skill_id}': field '{field}' contains a path traversal component '..'"
    );
    Ok(())
}

fn validate_skill_role_name(skill_id: &str, role: &str) -> Result<()> {
    ensure!(!role.is_empty(), "skill '{skill_id}': role name is empty");
    ensure!(
        !(role.contains(['/', '\\', '\0']) || matches!(role, "." | "..")),
        "skill '{skill_id}': role name '{role}' contains unsafe characters or is a traversal token"
    );
    Ok(())
}

fn resolve_skill(
    skill_id: &str,
    def: &SkillDef,
    skill_role: Option<&str>,
    cat_base: &Path,
    bundles: Option<&BTreeMap<String, EmbeddedSkillBundle>>,
) -> Result<ResolvedSkill> {
    if let Some(role) = skill_role {
        validate_skill_role_name(skill_id, role)?;
    }
    let (base, label) = match def.skill_type.as_str() {
        "external_skill" => {
            let raw = def
                .path
                .as_deref()
                .ok_or_else(|| anyhow!("external_skill '{skill_id}' missing 'path'"))?;
            validate_skill_relative_path(skill_id, "path", raw)?;
            let content = if let Some(bs) = bundles {
                let b = bs.get(skill_id).ok_or_else(|| {
                    anyhow!("embedded bundle missing for external skill '{skill_id}'")
                })?;
                validate_embedded_skill_bundle(b, raw)?
            } else {
                let md = cat_base.join(raw).join("SKILL.md");
                std::fs::read_to_string(&md).with_context(|| {
                    format!(
                        "reading legacy SKILL.md for external skill '{skill_id}' at {}",
                        md.display()
                    )
                })?
            };
            ensure!(
                !content.trim().is_empty(),
                "SKILL.md is empty for external skill '{skill_id}'"
            );
            (content, "external")
        }
        "inline_skill" => (
            def.description
                .clone()
                .ok_or_else(|| anyhow!("inline_skill '{skill_id}' missing 'description'"))?,
            "inline",
        ),
        "builtin_agent" => {
            let name = def
                .name
                .as_deref()
                .ok_or_else(|| anyhow!("builtin_agent '{skill_id}' missing 'name'"))?;
            let text = builtin_skill_content(name)
                .ok_or_else(|| anyhow!("unknown builtin skill '{name}' (skill_id='{skill_id}')"))?;
            (text.to_string(), "builtin")
        }
        other => bail!("unsupported skill type '{other}' for skill '{skill_id}'"),
    };
    let spec = apply_role_specialization(
        skill_id,
        &base,
        skill_role,
        def,
        cat_base,
        bundles.is_none(),
    );
    Ok(ResolvedSkill {
        id: skill_id.to_string(),
        skill_type: label.to_string(),
        injected_content: format!("## Skill: {skill_id}\nType: {label}\n\n{spec}"),
        role: skill_role.map(str::to_string),
    })
}

fn apply_role_specialization(
    skill_id: &str,
    base: &str,
    skill_role: Option<&str>,
    def: &SkillDef,
    cat_base: &Path,
    allow_legacy_role_files: bool,
) -> String {
    let Some(role) = skill_role else {
        return base.to_string();
    };
    if matches!(
        skill_id,
        "proposal_review_triad" | "proposal_review_router_skill"
    ) {
        if let Some((mode, instr)) = proposal_review_role_mode(role) {
            return format!("{base}\n\n## Active Role: {role}\n\nMode: {mode}\n\n{instr}");
        }
    }
    if allow_legacy_role_files && def.skill_type == "external_skill" {
        if let Some(raw) = &def.path {
            let file = cat_base.join(raw).join("roles").join(format!("{role}.md"));
            #[cfg(unix)]
            if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
                return base.to_string();
            }
            if let Ok(content) = std::fs::read_to_string(&file) {
                let t = content.trim();
                if !t.is_empty() {
                    return format!("{base}\n\n## Active Role: {role}\n\n{t}");
                }
            }
        }
    }
    format!(
        "{base}\n\n## Active Role: {role}\n\n\
         You are operating in the \"{role}\" role for this skill. \
         Apply all skill instructions through the lens of this role."
    )
}

fn proposal_review_role_mode(role: &str) -> Option<(&'static str, &'static str)> {
    match role {
        "product_owner" => Some((
            "product-only",
            "As the Product Owner lens, focus on user problem clarity, business value, scope discipline, acceptance criteria, rollout risk, metrics, and dependency realism.",
        )),
        "ux_designer" => Some((
            "ux-only",
            "As the UX lens, focus on information architecture, user flows, interaction patterns, error handling, accessibility, and user mental model alignment.",
        )),
        "ui_designer" => Some((
            "ui-only",
            "As the UI lens, focus on visual hierarchy, component consistency, spacing, typography, color, contrast, motion, responsive behavior, and design system compliance.",
        )),
        "architect" => Some((
            "architecture-only",
            "As the Architecture lens, focus on system boundaries, dependency management, data flow, performance, scalability, security boundaries, and technical debt.",
        )),
        _ => None,
    }
}

fn builtin_skill_content(name: &str) -> Option<&'static str> {
    (name == "docs-quality-guardian").then_some(
        "You are the Docs Quality Guardian for Chainworks Forge.\n\
         Keep documentation aligned with approved behavior and implemented truth.\n\
         Prefer existing canonical reference and evidence lanes over duplicating proposal-era text.\n\
         Update only the documents that are genuinely affected, preserve source-of-truth boundaries, \
         and call out missing proof or stale references explicitly.",
    )
}

pub fn compile_dynamic_candidate_bindings(
    cat: &AgentCatalogFile,
    catalog_snapshot_hash: &str,
) -> Vec<domain::routing::CompiledDynamicAgentBinding> {
    let empty = HashMap::new();
    let profiles = cat.backend_profiles.as_ref().unwrap_or(&empty);
    cat.agents
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|a| {
            let r = a.routing.as_ref()?;
            let bp = profiles.get(&a.backend_profile);
            let snap = serde_json::json!({
                "agent_id": a.id, "backend_profile_id": a.backend_profile,
                "provider": bp.map(|p| &p.provider), "model": bp.and_then(|p| p.model.as_ref()),
                "prompt": a.prompt, "output_contract": a.output_contract,
            });
            let wave = r.rollout_wave.clone().unwrap_or_else(|| "unknown".into());
            let mcp_str = bp
                .and_then(|p| p.mcp.as_ref())
                .map(|m| m.join(","))
                .unwrap_or_default();
            Some(domain::routing::CompiledDynamicAgentBinding {
                binding_id: format!("bind-{}", a.id),
                agent_id: a.id.clone(),
                resolved_agent_snapshot_json: serde_json::to_string(&snap)
                    .unwrap_or_else(|_| "{}".into()),
                output_contracts: a.output_contract.clone().into_iter().collect(),
                permission_hash: sha256_string(
                    a.permission_profile.as_deref().unwrap_or("default"),
                ),
                worktree_hash: sha256_string(
                    a.worktree_policy
                        .as_ref()
                        .map(|w| w.strategy.as_str())
                        .unwrap_or(""),
                ),
                mcp_profile_hash: sha256_string(&mcp_str),
                skill_hash: sha256_string(a.skill_ref.as_deref().unwrap_or("none")),
                routing_metadata_hash: sha256_string(&serde_json::to_string(r).unwrap_or_default()),
                enabled_for_proposal_review: r.enabled_for_proposal_review,
                rollout_wave: wave.clone(),
                catalog_snapshot_hash: catalog_snapshot_hash.into(),
                routing_metadata: domain::routing::RoutingMetadata {
                    routing_id: r.routing_id.clone(),
                    family: r.family.clone(),
                    capabilities: r.capabilities.clone(),
                    stacks: r.stacks.clone(),
                    surfaces: r.surfaces.clone(),
                    risks: r.risks.clone(),
                    enabled_for_proposal_review: r.enabled_for_proposal_review,
                    rollout_wave: wave,
                    mandatory_when: r.mandatory_when.clone(),
                    usually_pair_with: r.usually_pair_with.clone(),
                    close_alternatives: r.close_alternatives.clone(),
                    strong_proposal_keywords: r.strong_proposal_keywords.clone(),
                    strong_repo_files: r.strong_repo_files.clone(),
                    strong_repo_symbols: r.strong_repo_symbols.clone(),
                    score_weights: r.score_weights.clone(),
                },
            })
        })
        .collect()
}

fn compile_dynamic_candidate_bindings_with_resolved_agents(
    cat: &AgentCatalogFile,
    cat_hash: &str,
    agents: &HashMap<String, ResolvedAgent>,
) -> Result<Vec<domain::routing::CompiledDynamicAgentBinding>> {
    let mut bindings = compile_dynamic_candidate_bindings(cat, cat_hash);
    for b in &mut bindings {
        let resolved = resolve_agent(&b.agent_id, agents)?;
        b.resolved_agent_snapshot_json = serde_json::to_string(&resolved).with_context(|| {
            format!(
                "serializing frozen dynamic agent binding for '{}'",
                b.agent_id
            )
        })?;
    }
    Ok(bindings)
}

pub fn compile_dynamic_candidate_bindings_from_paths(
    catalog_path: &str,
) -> Result<Vec<domain::routing::CompiledDynamicAgentBinding>> {
    let cat = catalog::load(catalog_path).context("loading agent catalog for routing bindings")?;
    let snap = canonical_json_string(&cat).context("serializing catalog snapshot for bindings")?;
    Ok(compile_dynamic_candidate_bindings(
        &cat,
        &sha256_string(&snap),
    ))
}

fn compile_escalation_policies_for_workflow(
    cat: &AgentCatalogFile,
    wf: &WorkflowFile,
) -> Result<Vec<EscalationPolicySnapshot>> {
    use crate::escalation_policy::*;
    let (mut unsafe_stages, mut unsafe_agents) = (HashSet::new(), HashSet::new());
    for (sid, sd) in wf
        .states
        .iter()
        .filter(|(_, s)| s.is_unsafe_for_escalation())
    {
        unsafe_stages.insert(sid.clone());
        unsafe_agents.insert(sd.owner.clone());
        for rb in sd.run.iter().chain(&sd.run_after_approval) {
            for t in rb
                .sequence
                .iter()
                .flatten()
                .chain(rb.parallel.iter().flatten())
                .chain(rb.then.iter().flatten())
            {
                unsafe_agents.insert(t.agent.clone());
            }
        }
    }
    let unsafe_bps: HashSet<String> = cat
        .agents
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|a| unsafe_agents.contains(a.id.as_str()))
        .map(|a| a.backend_profile.clone())
        .collect();
    let all_stages: HashSet<String> = wf.states.keys().cloned().collect();

    for p in cat.escalation_policies.as_deref().unwrap_or_default() {
        validate_policy_structure(p).map_err(|e| {
            anyhow!("escalation_policy compile failed: [escalation_policy_compile_failed] policy structural validation: {e}")
        })?;
    }
    let mut diags = validate_policies_against_catalog(cat);
    let a2p: HashMap<&str, &str> = cat
        .agents
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|a| (a.id.as_str(), a.backend_profile.as_str()))
        .collect();
    if let Some(ps) = cat.escalation_policies.as_deref() {
        diags.extend(validate_policies_for_ambiguous_bindings(ps, &a2p));
        diags.extend(validate_policies_for_unsafe_stage_bindings(
            ps,
            &unsafe_stages,
            &unsafe_agents,
            &unsafe_bps,
        ));
        diags.extend(validate_applies_to_stage_selectors(ps, &all_stages));
    }
    if !diags.is_empty() {
        let msgs: Vec<_> = diags
            .iter()
            .map(|d| format!("[{}] {}", d.pause_reason_code, d.detail))
            .collect();
        bail!("escalation_policy compile failed:\n{}", msgs.join("\n"));
    }
    cat.escalation_policies
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|p| {
            let policy_hash = compute_policy_hash(p)
                .map_err(|e| anyhow!("policy '{}' hash failed: {e}", p.policy_id))?;
            Ok(EscalationPolicySnapshot {
                policy_id: p.policy_id.clone(),
                schema_version: p.schema_version.clone(),
                enabled_default: p.enabled_default,
                applies_to_agent_id: p.applies_to.agent_id.clone(),
                applies_to_backend_profile_id: p.applies_to.backend_profile_id.clone(),
                applies_to_stage_id: p.applies_to.stage_id.clone(),
                max_chain_attempts: p.max_chain_attempts,
                max_chain_wall_clock_seconds: p.max_chain_wall_clock_seconds,
                triggers: p.triggers.iter().map(|t| t.as_raw_str().into()).collect(),
                tiers: p
                    .tiers
                    .iter()
                    .map(|t| EscalationTierSnapshot {
                        tier_id: t.tier_id.clone(),
                        kind: t.kind.clone(),
                        backend_profile_id: t.backend_profile_id.clone(),
                        max_attempts: t.max_attempts,
                    })
                    .collect(),
                policy_hash,
                digest_version: Some("escalation_blocker_digest_v1".into()),
                rollout_override_state: None,
            })
        })
        .collect()
}

fn yaml_to_json(v: &serde_yaml::Value) -> serde_json::Value {
    match v {
        serde_yaml::Value::Null => serde_json::Value::Null,
        serde_yaml::Value::Bool(b) => serde_json::Value::Bool(*b),
        serde_yaml::Value::Number(n) => n
            .as_i64()
            .map(|i| serde_json::Value::Number(i.into()))
            .or_else(|| {
                n.as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map(serde_json::Value::Number)
            })
            .unwrap_or(serde_json::Value::Null),
        serde_yaml::Value::String(s) => serde_json::Value::String(s.clone()),
        serde_yaml::Value::Sequence(s) => {
            serde_json::Value::Array(s.iter().map(yaml_to_json).collect())
        }
        serde_yaml::Value::Mapping(m) => serde_json::Value::Object(
            m.iter()
                .filter_map(|(k, v)| k.as_str().map(|s| (s.to_string(), yaml_to_json(v))))
                .collect(),
        ),
        serde_yaml::Value::Tagged(t) => yaml_to_json(&t.value),
    }
}

fn validate_review_context_contract(states: &HashMap<String, CompiledState>) -> Result<()> {
    const INPUTS: [&str; 7] = [
        "idea_brief",
        "proposal_current",
        "proposal_review_summary",
        "review_corpus_bundle_v2",
        "score_lift_backlog",
        "proposal_fact_digest",
        "run_state",
    ];
    for (sid, s) in states {
        for t in s
            .tasks
            .iter()
            .chain(&s.post_approval_tasks)
            .filter(|t| t.task_name == "refine_proposal")
        {
            let exact = t.inputs.len() == INPUTS.len()
                && INPUTS
                    .iter()
                    .all(|n| t.inputs.iter().filter(|v| v.as_str() == *n).count() == 1);
            ensure!(
                exact,
                "P113: refine_proposal requires all seven ordinary inputs exactly once"
            );
            ensure!(
                t.conditional_inputs.len() == 1,
                "P113: refine_proposal requires one branch-bound split input"
            );
            let b = &t.conditional_inputs[0];
            ensure!(
                b.name == "proposal_decomposition_plan"
                    && b.when == "proposal_decomposition_plan.requires_split == true",
                "P113: invalid split input binding"
            );
            let src = states
                .get(&b.from_state)
                .context("P113: split input source state is absent")?;
            let bound = src.tasks.iter().any(|t| t.outputs.contains(&b.name))
                && src
                    .transitions
                    .iter()
                    .any(|tr| tr.to == *sid && tr.condition == b.when);
            ensure!(
                bound,
                "P113: split input must bind to its producing state's exact transition"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod new_run_source_tests {
    use super::*;

    fn repository_root() -> PathBuf {
        std::env::current_dir()
            .unwrap()
            .ancestors()
            .find(|c| {
                c.join("examples/workflows/full-mvp-live.yaml").is_file()
                    && c.join("control-plane/Cargo.toml").is_file()
            })
            .map(Path::to_path_buf)
            .expect("inside Chainworks repo")
    }

    fn assert_yaml_budget(exact: &str, over: &str) {
        parse_bounded_admission_yaml_v1(exact.as_bytes()).unwrap();
        let err = format!(
            "{:#}",
            parse_bounded_admission_yaml_v1(over.as_bytes()).unwrap_err()
        );
        assert!(err.contains("new_run_yaml_complexity_exceeded"), "{err}");
    }

    #[test]
    fn new_run_source_reader_reads_workflow_and_catalog_exactly_once() {
        let root = repository_root();
        let wf = root.join("examples/workflows/full-mvp-live.yaml");
        let cat = root.join("examples/agents/agents.yaml");
        let mut reads = HashMap::<PathBuf, usize>::new();
        let plan = compile_for_new_run_v1_with_reader_on_current_thread(
            wf.to_str().unwrap(),
            cat.to_str().unwrap(),
            |p, lim, name| {
                let c = reads.entry(p.to_path_buf()).or_default();
                *c += 1;
                ensure!(*c == 1, "source reopened: {}", p.display());
                read_bounded_new_run_yaml_v1(p, lim, name)
            },
        )
        .unwrap();
        assert_eq!(
            (reads.get(&wf), reads.get(&cat), reads.len()),
            (Some(&1), Some(&1), 2)
        );
        assert!(!plan.states.is_empty());
    }

    #[test]
    fn new_run_source_reader_enforces_exact_byte_limits_before_parse() {
        let root = tempfile::tempdir().unwrap();
        for (name, lim) in [
            ("workflow", MAX_NEW_RUN_WORKFLOW_YAML_BYTES_V1),
            ("catalog", MAX_NEW_RUN_CATALOG_YAML_BYTES_V1),
        ] {
            let p = root.path().join(format!("{name}.yaml"));
            std::fs::write(&p, vec![b' '; lim]).unwrap();
            assert_eq!(
                read_bounded_new_run_yaml_v1(&p, lim, name).unwrap().len(),
                lim
            );
            std::fs::write(&p, vec![b' '; lim + 1]).unwrap();
            let err = read_bounded_new_run_yaml_v1(&p, lim, name)
                .unwrap_err()
                .to_string();
            assert!(err.contains("new_run_yaml_size_exceeded"), "{err}");
        }
    }

    #[test]
    fn new_run_source_reader_rejects_excessive_yaml_nesting() {
        let nest = |n| format!("{}0{}", "[".repeat(n), "]".repeat(n));
        assert_yaml_budget(
            &nest(MAX_NEW_RUN_YAML_DEPTH_V1 - 1),
            &nest(MAX_NEW_RUN_YAML_DEPTH_V1),
        );
    }

    #[test]
    fn new_run_source_reader_enforces_node_budget_during_sequence_decode() {
        assert_yaml_budget(
            &"- 0\n".repeat(MAX_NEW_RUN_YAML_NODES_V1 - 1),
            &"- 0\n".repeat(MAX_NEW_RUN_YAML_NODES_V1),
        );
    }

    #[test]
    fn new_run_source_reader_enforces_node_budget_during_map_decode() {
        let mut exact = String::with_capacity(700_000);
        for i in 0..49_998 {
            exact.push_str(&format!("k{i}: 0\n"));
        }
        exact.push_str("tail: [0]\n");
        assert_yaml_budget(&exact, &exact.replacen("tail: [0]", "tail: [0, 1]", 1));
    }

    #[test]
    fn new_run_source_reader_bounds_pinned_policy_before_loading() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path().join(CODEX_MODEL_VARIANT_POLICY_FILE_V1);
        let lim = CODEX_MODEL_VARIANT_POLICY_BYTES_V1;
        std::fs::write(&p, vec![b' '; lim]).unwrap();
        assert_eq!(read_bounded_codex_policy_v1(&p).unwrap().len(), lim);
        std::fs::write(&p, vec![b' '; lim + 1]).unwrap();
        assert!(read_bounded_codex_policy_v1(&p)
            .unwrap_err()
            .to_string()
            .contains("policy_bytes_mismatch"));
    }
}
