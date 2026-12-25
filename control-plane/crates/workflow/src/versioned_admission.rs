//! Admission of logical API bindings. Never probes an artifact's filesystem path.
use std::collections::BTreeMap;

use anyhow::Result;
use domain::provider::{ollama_text_pin, ProviderFamily, OLLAMA_TEXT_REFINEMENT_OUTPUTS};

use crate::plan::{CompiledState, CompiledTask, ResolvedAgent, RunPlan};

fn reject(stage: &str, kind: &str, name: &str, reason: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "unsupported_versioned_binding: stage={stage} kind={kind} name={name} reason={reason}"
    )
}

fn binding(plan: &RunPlan, stage: &str, kind: &str, name: &str) -> Result<()> {
    if name == "input.idea" && kind == "input" {
        return Ok(());
    }
    // P077 records are produced by the engine's closeout gate, not agents.
    if kind == "transition"
        && matches!(
            name,
            domain::closeout_readiness::IMPLEMENTATION_CLOSEOUT_READINESS_V1_CONTRACT_ID
                | domain::proposal_gate_result::PROPOSAL_GATE_RESULT_V1_CONTRACT_ID
        )
    {
        return Ok(());
    }
    if name.starts_with("file:")
        || name.starts_with('/')
        || name.starts_with("./")
        || name.starts_with("../")
        || name == "direct_file_ref"
        || name.contains('\\')
    {
        return Err(reject(
            stage,
            kind,
            name,
            "filesystem reference is not an API record",
        ));
    }
    if !plan.artifact_paths.contains_key(name) {
        return Err(reject(
            stage,
            kind,
            name,
            "logical record is not declared in the frozen catalog",
        ));
    }
    Ok(())
}

pub(crate) fn reject_profile(stage: &str, profile: &str, reason: &str) -> anyhow::Error {
    reject(stage, "profile", profile, reason)
}

pub(crate) fn is_repair_task(task: &CompiledTask) -> bool {
    task.agent.agent_id == "proposal_writer" && task.task_name == "refine_proposal"
}

/// Only the targeted stage invocation receives the executor's P114 repair
/// grant. An owner, ordinary writer, reviewer or fallback never inherits it.
fn provider(
    stage: &str,
    agent: &ResolvedAgent,
    repair: Option<&CompiledTask>,
    frozen: bool,
) -> Result<()> {
    let id = agent
        .backend_profile_id
        .as_deref()
        .unwrap_or(&agent.agent_id);
    let invalid = |reason| reject_profile(stage, id, reason);
    match ProviderFamily::resolve(&agent.provider) {
        Err(_) => return Err(invalid("provider has no versioned transport adapter")),
        Ok(ProviderFamily::OllamaText) => (),
        Ok(_) => return Ok(()),
    }
    let Some(task) = repair.filter(|task| is_repair_task(task)) else {
        return Err(invalid(
            "ollama_text requires the targeted_v1 proposal_writer/refine_proposal stage repair grant",
        ));
    };
    if !cfg!(unix) {
        return Err(invalid("ollama_text permission enforcement requires Unix"));
    }
    if ollama_text_pin(agent.model.as_deref(), frozen).is_none() {
        return Err(invalid("ollama_text_model_pin_required"));
    }
    if agent.worktree_write_enabled
        || agent.worktree_strategy.is_some()
        || agent.session_reuse_scope.is_some()
        || agent.session_family_id.is_some()
        || agent.xcode_broker_required
        || agent.xcode_shim_injection_signal
        || agent.requires_xcode_host_execution
        || !agent.requested_mcp_server_ids.is_empty()
        || agent
            .toolchain_cache_policy
            .as_ref()
            .is_some_and(|p| p.enabled)
    {
        return Err(invalid("ollama_text_permission_scope"));
    }
    if agent.effort.is_some()
        || agent.max_turns.is_some_and(|turns| turns != 1)
        || agent
            .temperature
            .is_some_and(|temperature| temperature != 0.0)
    {
        return Err(invalid(
            "ollama_text requires one turn at temperature 0 without effort",
        ));
    }
    if task.outputs.len() != OLLAMA_TEXT_REFINEMENT_OUTPUTS.len()
        || !OLLAMA_TEXT_REFINEMENT_OUTPUTS
            .iter()
            .all(|name| task.outputs.iter().any(|output| output == name))
    {
        return Err(invalid(
            "ollama_text requires the exact three-output refinement bundle",
        ));
    }
    Ok(())
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn condition(plan: &RunPlan, stage: &str, expression: &str) -> Result<()> {
    use crate::condition::{literal, parse, Expression};
    let mut pending = vec![expression];
    while let Some(value) = pending.pop() {
        let malformed = || {
            reject(
                stage,
                "transition",
                value,
                "unsupported condition expression",
            )
        };
        match parse(value, true).ok_or_else(malformed)? {
            Expression::Boolean(_) | Expression::Approval { .. } => (),
            Expression::Connective { left, right, .. } => {
                pending.push(right);
                pending.push(left);
            }
            Expression::Exists(name) => binding(plan, stage, "transition", name)?,
            Expression::Comparison { lhs, rhs, .. } => {
                for operand in [lhs, rhs] {
                    if literal(operand).is_some() {
                        continue;
                    }
                    let (root, field) = operand.split_once('.').ok_or_else(malformed)?;
                    if !identifier(root) || !identifier(field) {
                        return Err(malformed());
                    }
                    if root == "vars" {
                        if !plan.variables.contains_key(field) {
                            return Err(reject(
                                stage,
                                "variable",
                                field,
                                "unknown frozen variable",
                            ));
                        }
                    } else {
                        binding(plan, stage, "transition", root)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn schema(stage: &str, kind: &str, value: &str, expected: &str) -> Result<()> {
    if value != expected {
        return Err(reject(
            stage,
            kind,
            value,
            &format!("native handler requires {expected}"),
        ));
    }
    Ok(())
}

/// Applied to every state, including conditional retries, failure routes,
/// post-approval native tasks, dynamic reviewers and escalation profiles.
/// Legacy file snapshots keep their historical rules.
pub fn validate(plan: &RunPlan) -> Result<()> {
    validate_for_source(plan, false)
}

pub(crate) fn validate_for_source(plan: &RunPlan, frozen: bool) -> Result<()> {
    if !plan.versioned_outputs {
        return Ok(());
    }
    if plan
        .variables
        .get("p114_proposal_file_control")
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        return Err(reject(
            "workflow",
            "transport",
            "atomic_v1",
            "P114 file control",
        ));
    }
    validate_bindings(plan, true, frozen)
}

fn ordered_states(plan: &RunPlan) -> Vec<&CompiledState> {
    let mut states: Vec<_> = plan.states.values().collect();
    states.sort_by(|a, b| a.id.cmp(&b.id));
    states
}

fn targeted_repair(plan: &RunPlan) -> bool {
    plan.versioned_outputs
        && plan
            .variables
            .get("p114_targeted_repair")
            .and_then(|v| v.as_bool())
            == Some(true)
}

/// Production StartRun must enforce P114 even if the task inherits its writer's
/// profile. Historical snapshots and in-process fixtures retain their bindings
/// and the executor still checks the actual adapter before dispatch.
pub(crate) fn validate_new_run_profiles(plan: &RunPlan) -> Result<()> {
    if !plan.versioned_outputs {
        return validate_profiles(plan, &ordered_states(plan), false);
    }
    if !targeted_repair(plan) {
        return Ok(());
    }
    for state in ordered_states(plan) {
        for task in state
            .tasks
            .iter()
            .chain(&state.post_approval_tasks)
            .filter(|task| is_repair_task(task))
        {
            let agent = &task.agent;
            let id = agent
                .backend_profile_id
                .as_deref()
                .unwrap_or(&agent.agent_id);
            if agent.provider != ProviderFamily::OllamaText.as_str() {
                return Err(reject_profile(&state.id, id,
                    "repair_permission_unavailable: targeted_v1 requires enforced repair permissions"));
            }
            // Only the directly bound Ollama task has the bounded repair grant.
            // A matched escalation cannot exchange it for a different profile.
            if let Some(policy) = crate::escalation_policy::resolve_policy_for_agent(
                &plan.escalation_policies,
                &state.id,
                &agent.agent_id,
                Some(id),
            ) {
                if let Some(fallback) = plan
                    .escalation_policies
                    .iter()
                    .find(|p| p.policy_id == policy.policy_id)
                    .and_then(|p| {
                        p.tiers
                            .iter()
                            .find_map(|tier| tier.backend_profile_id.as_deref())
                    })
                {
                    return Err(reject_profile(&state.id, fallback,
                        "repair_permission_unavailable: targeted_v1 escalation lacks enforced repair permissions"));
                }
            }
        }
    }
    Ok(())
}

fn validate_profiles(plan: &RunPlan, states: &[&CompiledState], frozen: bool) -> Result<()> {
    let targeted = targeted_repair(plan);
    let mut escalation_stages = BTreeMap::new();
    let mut check =
        |stage: &str, agent: &ResolvedAgent, repair: Option<&CompiledTask>| -> Result<()> {
            provider(stage, agent, repair, frozen)?;
            if let Some(policy) = crate::escalation_policy::resolve_policy_for_agent(
                &plan.escalation_policies,
                stage,
                &agent.agent_id,
                agent.backend_profile_id.as_deref(),
            ) {
                escalation_stages
                    .entry(policy.policy_id)
                    .or_insert_with(|| stage.to_owned());
            }
            Ok(())
        };
    for state in states {
        provider(&state.id, &state.owner, None, frozen)?;
        for task in &state.tasks {
            check(&state.id, &task.agent, targeted.then_some(task))?;
        }
        for task in &state.post_approval_tasks {
            check(&state.id, &task.agent, None)?;
        }
    }
    let dynamic = states.iter().find(|state| state.dynamic_parallel.is_some());
    if dynamic.is_some() || plan.versioned_outputs {
        let stage = dynamic.map_or("dynamic_review", |state| state.id.as_str());
        for candidate in plan
            .dynamic_candidate_bindings
            .iter()
            .filter(|c| c.enabled_for_proposal_review)
        {
            let agent: ResolvedAgent =
                serde_json::from_str(&candidate.resolved_agent_snapshot_json)?;
            check(stage, &agent, None)?;
        }
    }
    let catalog: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json)?;
    for policy in plan
        .escalation_policies
        .iter()
        .filter(|p| p.enabled_default)
    {
        let stage = policy
            .applies_to_stage_id
            .as_deref()
            .or_else(|| escalation_stages.get(&policy.policy_id).map(String::as_str))
            .unwrap_or("escalation");
        for id in policy
            .tiers
            .iter()
            .filter_map(|t| t.backend_profile_id.as_deref())
        {
            let key = catalog["backend_profiles"][id]["provider"]
                .as_str()
                .unwrap_or("");
            match ProviderFamily::resolve(key) {
                Err(_) => {
                    return Err(reject_profile(
                        stage,
                        id,
                        "provider has no versioned transport adapter",
                    ))
                }
                Ok(ProviderFamily::OllamaText) => {
                    return Err(reject_profile(
                        stage,
                        id,
                        "ollama_text escalation has no targeted_v1 repair grant",
                    ))
                }
                Ok(_) => (),
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_bindings(plan: &RunPlan, strict_api: bool, frozen: bool) -> Result<()> {
    let states = ordered_states(plan);
    validate_profiles(plan, &states, frozen)?;
    for state in states {
        if let Some(system) = &state.system_task {
            if !matches!(
                (system.task_type.as_str(), system.executor_mode.as_str()),
                ("proposal_review_router", "system.routing")
                    | (
                        "quality_gate_boundary_evaluator",
                        "system.quality_gate_boundary"
                    )
            ) {
                return Err(reject(
                    &state.id,
                    "system_handler",
                    &system.task_type,
                    "no versioned system handler",
                ));
            }
        }
        for (task, post_approval) in state
            .tasks
            .iter()
            .map(|t| (t, false))
            .chain(state.post_approval_tasks.iter().map(|t| (t, true)))
        {
            let (inputs, outputs): (&[&str], &[&str]) = match task.agent.agent_id.as_str() {
                "commit_and_push_to_github" => (&[], &["release_manifest", "git_push_receipt"]),
                "build_archive_and_push_connect" => (
                    &["release_manifest", "git_push_receipt"],
                    &["release_bundle_manifest", "connect_upload_receipt"],
                ),
                _ => (&[], &[]),
            };
            for (kind, required, actual) in [
                ("input", inputs, &task.inputs),
                ("output", outputs, &task.outputs),
            ] {
                for &name in required {
                    if !actual.iter().any(|entry| entry == name) {
                        return Err(reject(
                            &state.id,
                            kind,
                            name,
                            "required by native release handler",
                        ));
                    }
                }
            }
            if !outputs.is_empty() {
                for name in &task.outputs {
                    if !outputs.contains(&name.as_str()) {
                        return Err(reject(
                            &state.id,
                            "output",
                            name,
                            "native handler cannot produce this record",
                        ));
                    }
                }
            }
            for name in &task.inputs {
                binding(plan, &state.id, "input", name)?;
            }
            for name in &task.outputs {
                binding(plan, &state.id, "output", name)?;
            }
            for input in &task.conditional_inputs {
                binding(plan, &state.id, "input", &input.name)?;
                let Some(source) = plan.states.get(&input.from_state) else {
                    return Err(reject(
                        &state.id,
                        "retry",
                        &input.from_state,
                        "conditional source state does not exist",
                    ));
                };
                condition(plan, &state.id, &input.when)?;
                if !strict_api {
                    continue;
                }
                // The incoming transition pins all writer inputs before any destination work runs.
                if task.task_name != "refine_proposal"
                    || task.agent.agent_id != "proposal_writer"
                    || post_approval
                    || state.tasks.len() != 1
                    || task.phase != 0
                    || state.system_task.is_some()
                    || state.dynamic_parallel.is_some()
                    || task.conditional_inputs.len() != 1
                {
                    return Err(reject(
                        &state.id,
                        "conditional_input",
                        &input.name,
                        "requires a sole phase-zero proposal writer with one conditional input and no system or dynamic work",
                    ));
                }
                if !source.tasks.iter().any(|t| t.outputs.contains(&input.name))
                    || !source
                        .transitions
                        .iter()
                        .any(|t| t.to == state.id && t.condition == input.when)
                {
                    return Err(reject(
                        &state.id,
                        "conditional_input",
                        &input.name,
                        "requires its exact producing transition",
                    ));
                }
                // P113 selects the handoff by source state; an alternate edge to the same writer is ambiguous.
                if plan.review_context_contract_version.as_deref() == Some("v1")
                    && source
                        .transitions
                        .iter()
                        .filter(|t| t.to == state.id)
                        .count()
                        > 1
                {
                    return Err(reject(
                        &state.id,
                        "conditional_input",
                        &input.name,
                        "P113 requires a single transition from its producing state to the writer",
                    ));
                }
            }
            if let Some(selected) = &task.selected_outputs_from {
                schema(
                    &state.id,
                    "selector",
                    &selected.source_plan,
                    "agent_selection_plan_v1",
                )?;
                schema(
                    &state.id,
                    "selected_output_contract",
                    &selected.output_contract,
                    "proposal_review_v1",
                )?;
                if state.dynamic_parallel.is_none() {
                    return Err(reject(
                        &state.id,
                        "selector",
                        &selected.source_plan,
                        "selected outputs require a dynamic review producer",
                    ));
                }
                binding(plan, &state.id, "selector", &selected.source_plan)?;
            }
        }
        if let Some(dynamic) = &state.dynamic_parallel {
            schema(
                &state.id,
                "selector",
                &dynamic.selector_artifact,
                "agent_selection_plan_v1",
            )?;
            schema(
                &state.id,
                "dynamic_output_contract",
                &dynamic.output_contract,
                "proposal_review_v1",
            )?;
            for candidate in plan
                .dynamic_candidate_bindings
                .iter()
                .filter(|c| c.enabled_for_proposal_review)
            {
                let agent: ResolvedAgent =
                    serde_json::from_str(&candidate.resolved_agent_snapshot_json)?;
                let contract = agent.output_contract.as_deref().unwrap_or("<missing>");
                schema(
                    &state.id,
                    "reviewer_output_contract",
                    contract,
                    &dynamic.output_contract,
                )?;
                if candidate.output_contracts.as_slice() != [contract] {
                    return Err(reject(
                        &state.id,
                        "reviewer_output_contract",
                        &candidate.agent_id,
                        "frozen reviewer schema disagrees with binding",
                    ));
                }
            }
            binding(plan, &state.id, "selector", &dynamic.selector_artifact)?;
            for name in &dynamic.inputs {
                binding(plan, &state.id, "input", name)?;
            }
        }
        for transition in &state.transitions {
            condition(plan, &state.id, &transition.condition)?;
        }
    }
    Ok(())
}
