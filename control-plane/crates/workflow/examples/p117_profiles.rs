//! P117 preregistration. Compile the shipped presets with real new-run
//! admission. No installed model, provider invocation or trial is inferred.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use domain::provider::{ProviderFamily, OLLAMA_TEXT_PINNED_MODEL, OLLAMA_TEXT_REFINEMENT_OUTPUTS};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use workflow::{
    compiler::{compile_for_new_run_v1, compile_from_snapshot_json},
    condition::{parse, Expression},
    escalation_policy::resolve_policy_for_agent,
    plan::{ResolvedAgent, RunPlan},
};

fn digest(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

// Find one shortest nominal path. Other reachable edges get distinct trials,
// even when two guards have the same endpoints. Guards still need live proof.
fn nominal_path(plan: &RunPlan) -> Result<Vec<(String, usize)>> {
    let mut pending = VecDeque::from([(plan.initial_state.clone(), vec![])]);
    let mut seen = BTreeSet::new();
    while let Some((id, path)) = pending.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let state = plan.states.get(&id).context("missing route target")?;
        if state.is_end {
            return Ok(path);
        }
        for (index, edge) in state.transitions.iter().enumerate() {
            if !matches!(
                parse(&edge.condition, plan.versioned_outputs),
                Some(Expression::Boolean(false))
            ) {
                let mut next = path.clone();
                next.push((id.clone(), index));
                pending.push_back((edge.to.clone(), next));
            }
        }
    }
    anyhow::bail!("no nominal route reaches a terminal state")
}

type ProfileTrials = BTreeMap<String, BTreeSet<String>>;

/// Register one success case and the effective failure policy of this exact
/// invocation. A fallback trial fails the first provider of the ordered tiers.
/// Where a third provider exists, one more trial fails the first two in a row.
/// Absent policies still require a failed invocation.
fn binding(
    plan: &RunPlan,
    stage: &str,
    agent: &ResolvedAgent,
    id: &str,
    success: &str,
    native: bool,
    trials: &mut ProfileTrials,
) -> Result<Value> {
    let profile = agent
        .backend_profile_id
        .as_deref()
        .context("missing profile")?;
    let selected = resolve_policy_for_agent(
        &plan.escalation_policies,
        stage,
        &agent.agent_id,
        Some(profile),
    );
    let policy = selected.as_ref().and_then(|p| {
        plan.escalation_policies
            .iter()
            .find(|frozen| frozen.policy_id == p.policy_id)
    });
    let mut failures = vec![format!("{id}/error")];
    if let Some(policy) = policy {
        let providers: Vec<_> = policy
            .tiers
            .iter()
            .filter_map(|tier| tier.backend_profile_id.as_ref())
            .collect();
        let mut chains: Vec<_> = policy
            .triggers
            .iter()
            .map(|trigger| (format!("{id}/escalation/{trigger}"), 2))
            .collect();
        // A disconnect pauses the chain after the first failure, so it has no longer route.
        if providers.len() > 2 {
            let longer = policy.triggers.iter().filter(|t| *t != "transport_failure");
            chains.extend(longer.map(|t| (format!("{id}/third_provider/{t}"), 3)));
        }
        for (trial, reached) in chains {
            for target in providers.iter().take(reached) {
                trials
                    .entry((*target).clone())
                    .or_default()
                    .insert(trial.clone());
            }
            failures.push(trial);
        }
    }
    if !native {
        let assigned = trials.entry(profile.to_owned()).or_default();
        assigned.insert(success.to_owned());
        assigned.extend(failures.iter().cloned());
    }
    Ok(json!({
        "id":id, "stage":stage, "agent":agent.agent_id, "profile":profile,
        "dispatch":if native {"native_release"} else {"adapter"},
        "permission_profile":agent.permission_profile, "mcp":agent.requested_mcp_server_ids,
        "worktree_write":agent.worktree_write_enabled, "session_scope":agent.session_reuse_scope,
        "success_trial":success, "failure_trials":failures,
        "escalation_policy":selected.map(|p| p.policy_id), "status":"unverified",
    }))
}

fn workflow(plan: &RunPlan, catalog_path: &str, trials: &mut ProfileTrials) -> Result<Value> {
    let source: Value = serde_json::from_str(&plan.workflow_snapshot_json)?;
    let name = source["workflow"]["id"]
        .as_str()
        .context("missing workflow id")?;
    let nominal = nominal_path(plan)?;
    let nominal_stages = std::iter::once(&plan.initial_state)
        .chain(
            nominal
                .iter()
                .map(|(from, ordinal)| &plan.states[from].transitions[*ordinal].to),
        )
        .collect::<Vec<_>>();
    let main = format!("{name}/nominal");
    let mut stages = Vec::new();
    let mut routes = Vec::new();
    let mut bindings = Vec::new();
    let mut states: Vec<_> = plan.states.values().collect();
    states.sort_by_key(|s| &s.id);
    for state in states {
        let stage = &state.id;
        let address = format!("{name}/{stage}");
        let success = if nominal_stages.contains(&stage) {
            main.clone()
        } else {
            format!("{address}/branch")
        };
        stages.push(json!({
            "id":stage, "owner":state.owner.agent_id, "owner_profile":state.owner.backend_profile_id,
            "manual_gate":state.is_manual_gate, "terminal":state.is_end,
            "system_task":state.system_task, "loop":state.loop_config,
            "degraded_output_policy":state.degraded_output_policy, "trial":success,
            "loop_exhaustion_trial":state.loop_config.as_ref().map(|_| format!("{address}/loop_exhausted")),
            "rejection_trial":state.is_manual_gate.then(|| format!("{address}/rejected")),
            "status":"unverified",
        }));
        for (index, edge) in state.transitions.iter().enumerate() {
            ensure!(
                plan.states.contains_key(&edge.to),
                "unknown destination {}",
                edge.to
            );
            let disabled = state.is_end
                || matches!(
                    parse(&edge.condition, plan.versioned_outputs),
                    Some(Expression::Boolean(false))
                );
            let trial = if nominal.contains(&(stage.clone(), index)) {
                main.clone()
            } else {
                format!("{address}/edge/{index}")
            };
            routes.push(json!({
                "from":stage, "ordinal":index, "to":edge.to, "when":edge.condition,
                "trial":(!disabled).then_some(trial),
                "status":if disabled {"terminal_or_false"} else {"unverified"},
            }));
        }
        for (kind, tasks) in [
            ("run", &state.tasks),
            ("post_approval", &state.post_approval_tasks),
        ] {
            for (index, task) in tasks.iter().enumerate() {
                let id = format!("{address}/{kind}/{index}");
                let native = matches!(
                    task.agent.agent_id.as_str(),
                    "commit_and_push_to_github" | "build_archive_and_push_connect"
                );
                let mut row = binding(plan, stage, &task.agent, &id, &success, native, trials)?;
                row["task"] = json!({
                    "kind":kind, "name":task.task_name, "phase":task.phase, "parallel":task.parallel,
                    "inputs":task.inputs, "outputs":task.outputs, "conditional_inputs":task.conditional_inputs,
                    "selected_outputs_from":task.selected_outputs_from,
                });
                bindings.push(row);
            }
        }
        if let Some(dynamic) = &state.dynamic_parallel {
            for candidate in plan
                .dynamic_candidate_bindings
                .iter()
                .filter(|c| c.enabled_for_proposal_review)
            {
                let agent: ResolvedAgent =
                    serde_json::from_str(&candidate.resolved_agent_snapshot_json)?;
                let id = format!("{address}/dynamic/{}", candidate.binding_id);
                let mut row = binding(plan, stage, &agent, &id, &id, false, trials)?;
                row["task"] = json!({
                    "kind":"dynamic", "binding_id":candidate.binding_id, "selector":dynamic.selector_artifact,
                    "inputs":dynamic.inputs, "output_contract":dynamic.output_contract,
                    "routing_metadata_sha256":candidate.routing_metadata_hash,
                });
                bindings.push(row);
            }
        }
    }
    // A file preset is kept in the inventory even if a transport-only API
    // migration would fail. Record the first real compiler diagnostic.
    let api = if plan.versioned_outputs {
        json!({"status":"admitted","scope":"shipped_new_run"})
    } else {
        let mut candidate = source.clone();
        candidate["workflow"]["execution"]["artifact_transport"] = "versioned_api".into();
        match compile_from_snapshot_json(
            &candidate.to_string(),
            &plan.catalog_snapshot_json,
            catalog_path,
        ) {
            Ok(_) => json!({"status":"admitted","scope":"transport_only_snapshot_probe"}),
            Err(error) => {
                json!({"status":"rejected","scope":"transport_only_snapshot_probe","error":error.to_string()})
            }
        }
    };
    Ok(json!({
        "id":name, "status":"unverified", "api_admission":api,
        "workflow_snapshot_sha256":plan.workflow_snapshot_hash,
        "catalog_snapshot_sha256":plan.catalog_snapshot_hash,
        "transport":if plan.versioned_outputs {"versioned_api"} else {"files"},
        "initial_state":plan.initial_state, "nominal_trial":main, "nominal_stages":nominal_stages,
        "required_providers":source["workflow"]["required_providers"],
        "failure_policy":source["failure_policy"], "escalation_policies":plan.escalation_policies,
        "stages":stages, "bindings":bindings, "routes":routes,
    }))
}

fn matrix() -> Result<Value> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let catalog_path = root.join("agents/agents.yaml");
    let policy_path = root.join("agents/codex-model-variant-matrix.v1.json");
    let catalog_hash = digest(&catalog_path)?;
    let policy_hash = digest(&policy_path)?;
    let catalog = catalog_path.to_str().context("non-UTF8 catalog path")?;
    let mut trials = ProfileTrials::new();
    let mut workflows = Vec::new();
    let mut sources = Vec::new();
    for entry in fs::read_dir(root.join("workflows"))? {
        let path = entry?.path();
        if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml" | "yml")
        ) {
            sources.push(path);
        }
    }
    sources.sort();
    let mut frozen = None;
    for path in sources {
        let bytes = fs::read(&path)?;
        let raw: Value = serde_yaml::from_slice(&bytes)?;
        let mut row =
            match compile_for_new_run_v1(path.to_str().context("non-UTF8 workflow path")?, catalog)
            {
                Ok(admission) => {
                    let plan = admission.plan();
                    let snapshot = frozen.get_or_insert_with(|| plan.catalog_snapshot_json.clone());
                    ensure!(
                        *snapshot == plan.catalog_snapshot_json,
                        "catalog changed during registration"
                    );
                    workflow(plan, catalog, &mut trials)?
                }
                Err(error)
                    if raw["workflow"]["stages"].is_array() && raw.get("states").is_none() =>
                {
                    // Compact UI reference in examples/README.md. Never credit it as a daemon run.
                    json!({"id":raw["workflow"]["id"],"status":"compact_reference",
                    "api_admission":{"status":"rejected","error":error.root_cause().to_string()},
                    "stages":raw["workflow"]["stages"]})
                }
                Err(error) => return Err(error.context(format!("compiling {}", path.display()))),
            };
        row["source"] = json!(format!("examples/{}", path.strip_prefix(&root)?.display()));
        row["source_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        ensure!(
            row["source_sha256"] == digest(&path)?,
            "preset changed during registration"
        );
        workflows.push(row);
    }
    let catalog: Value = serde_json::from_str(&frozen.context("no executable presets")?)?;
    let mut profiles = Vec::new();
    for (id, settings) in catalog["backend_profiles"]
        .as_object()
        .context("missing profiles")?
    {
        let adapter =
            ProviderFamily::resolve(settings["provider"].as_str().context("missing provider")?)?;
        let assigned = trials.remove(id).unwrap_or_default();
        let agents: Vec<_> = catalog["agents"].as_array().context("missing agents")?.iter()
            .filter(|agent| agent["backend_profile"] == *id)
            .map(|agent| json!({"id":agent["id"], "dynamic_enabled":agent["routing"]["enabled_for_proposal_review"]})).collect();
        profiles.push(json!({
            "id":id, "adapter":adapter, "settings":settings, "agents":agents,
            "adapter_trial":format!("profile/{id}/real_adapter"),
            "binding_trials":assigned, "status":"unverified",
        }));
    }
    ensure!(
        trials.is_empty(),
        "unregistered profiles: {:?}",
        trials.keys()
    );
    ensure!(!profiles.is_empty(), "no backend profiles");
    ensure!(
        catalog_hash == digest(&catalog_path)? && policy_hash == digest(&policy_path)?,
        "catalog or policy changed during registration"
    );
    Ok(json!({
        "schema_version":"p117_profile_matrix_v1", "status":"unverified", "full_cutover_status":"hold",
        "catalog":"examples/agents/agents.yaml", "catalog_sha256":catalog_hash,
        "codex_policy_sha256":policy_hash,
        "profiles":profiles, "runtime_profiles":catalog["runtime_profiles"], "workflows":workflows,
        "opt_in_repair":{
            "adapter":ProviderFamily::OllamaText, "model":OLLAMA_TEXT_PINNED_MODEL,
            "agent":"proposal_writer", "task":"refine_proposal", "proposal_repair":"targeted_v1",
            "outputs":OLLAMA_TEXT_REFINEMENT_OUTPUTS, "amendment":"proposal_draft_amendment",
            "adapter_trial":"p114/targeted_v1/real_adapter", "status":"unverified",
        },
        "evidence_required":[
            "Pinned source, binary, input, workflow and catalog hashes and actual run IDs for each trial",
            "Installed adapter identity and provider-side controlled replies for each profile, including profiles without assigned trials",
            "Observed invocation, input/output versions, guards, approvals and recovery in paired file/API runs",
            "For every failure trigger exercise the resolved policy in tier order including terminal pause",
            "Calibrated process-tree observer over restart, both negative controls and zero API exchange file attempts",
        ],
    }))
}

fn main() -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&matrix()?)?);
    Ok(())
}

#[test]
fn p117_profile_matrix_covers_routes_and_real_adapters() -> Result<()> {
    let m = matrix()?;
    assert_eq!(m["status"], "unverified");
    assert_eq!(m["full_cutover_status"], "hold");
    let profiles = m["profiles"].as_array().unwrap();
    assert!(profiles
        .iter()
        .all(|p| p["status"] == "unverified" && p["adapter_trial"].is_string()));
    assert!(profiles.iter().any(|p| p["id"] == "antigravity_builder"
        && p["binding_trials"].as_array().unwrap().iter().any(|id| id
            .as_str()
            .unwrap()
            .ends_with("/escalation/transport_failure"))));
    assert!(profiles.iter().any(|p| p["binding_trials"] == json!([])));
    // A last-resort profile is reached only after two failures in a row.
    for id in ["astra_orchestrator_critical", "astra_audit_critical"] {
        let profile = profiles.iter().find(|p| p["id"] == id).unwrap();
        let trials = profile["binding_trials"].as_array().unwrap();
        let triggers: BTreeSet<_> = trials
            .iter()
            .map(|t| t.as_str().unwrap().split_once("/third_provider/").unwrap().1)
            .collect();
        assert_eq!(
            triggers,
            BTreeSet::from(["contract_output_failure", "provider_quota_exhausted", "stale_no_output"]),
            "{id}"
        );
    }
    let presets = m["workflows"].as_array().unwrap();
    for name in ["full_mvp_live", "proposal_to_release"] {
        let preset = presets.iter().find(|p| p["id"] == name).unwrap();
        assert_eq!(preset["transport"], "versioned_api", "{name}");
        assert_eq!(preset["api_admission"]["status"], "admitted", "{name}");
        assert_eq!(preset["api_admission"]["scope"], "shipped_new_run", "{name}");
    }
    assert!(presets.iter().any(|p| p["status"] == "compact_reference"));
    let live = presets.iter().find(|p| p["id"] == "full_mvp_live").unwrap();
    assert_eq!(live["api_admission"]["status"], "admitted");
    assert_eq!(live["nominal_stages"][0], live["initial_state"]);
    assert_eq!(
        live["nominal_stages"].as_array().unwrap().last().unwrap(),
        "state_12_workflow_complete"
    );
    let bindings = live["bindings"].as_array().unwrap();
    assert!(bindings
        .iter()
        .any(|r| r["task"]["kind"] == "dynamic" && r["agent"] == "proposal_reviewer_ux"));
    assert!(!bindings
        .iter()
        .any(|r| r["agent"] == "proposal_reviewer_performance"));
    assert!(bindings
        .iter()
        .any(|r| r["task"]["kind"] == "post_approval" && r["dispatch"] == "native_release"));
    assert!(bindings
        .iter()
        .any(|r| r["stage"] == "state_9_output_settlement_recovery"
            && r["task"]["inputs"][0] == "blocker_boundary_status"));
    let routes = live["routes"].as_array().unwrap();
    assert!(routes
        .iter()
        .any(|r| r["to"] == "state_12_workflow_complete" && r["trial"] == live["nominal_trial"]));
    let approvals: BTreeSet<_> = routes
        .iter()
        .filter(|r| r["to"] == "state_9_blocker_boundary_approval")
        .map(|r| r["trial"].as_str().unwrap())
        .collect();
    assert_eq!(approvals.len(), 2);
    // The same inputs produce a portable, reproducible preregistration.
    assert_eq!(m, matrix()?);
    assert!(!m.to_string().contains(env!("CARGO_MANIFEST_DIR")));
    Ok(())
}
