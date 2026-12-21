use chrono::Utc;
use db::repos::{ideas, runs, work_items};
use domain::commands::{CallerContext, Command, PrincipalClass, StartRunCmd};
use domain::escalation::EscalationLedger;
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{IdeaId, RunId};
use domain::mediation::{LeadConflictMediationRecord, LeadMediationStatus};
use domain::run::Run;
use domain::workflow_conflict::{
    WorkflowConflictReason, WorkflowConflictRecord, WorkflowConflictStatus,
};
use engine::agent_mission_context::{
    finalize_mediation_prompt_v1, finalize_owner_prompt_v1, finalize_task_prompt_v1,
    p017_mediation_copy_truth, p058_mediation_copy_truth, preflight_run_mission_context,
    validate_legacy_flat_invoke_agent, validate_persisted_v1_payload_prompt,
    validate_persisted_v1_payload_prompt_with_copy_truth,
    validate_persisted_v1_payload_prompt_with_truth, validate_persisted_v1_prompt,
    MAX_IDEA_CONTEXT_BYTES, MAX_MISSION_CONTEXT_BYTES,
};
use engine::command_handler::{compile_run_plan_for_run, CommandHandler, CommandResult};
use engine::event_bus;
use engine::executor::BackgroundExecutor;
use engine::orchestrator::Orchestrator;
use engine::work_queue::WorkQueue;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use workflow::plan::{
    CompiledState, CompiledTask, CompiledTransition, DegradedOutputPolicy,
    EscalationPolicySnapshot, EscalationTierSnapshot, ResolvedAgent, ResolvedSkill, RunPlan,
};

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

fn compile_plan() -> RunPlan {
    compile_workflow("full-mvp-live.yaml")
}

fn compile_workflow(workflow_file: &str) -> RunPlan {
    let root = repository_root();
    workflow::compiler::compile(
        root.join("examples/workflows")
            .join(workflow_file)
            .to_str()
            .unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .expect("active workflow should compile")
}

fn read_fixture<T: DeserializeOwned>(rel: &str) -> T {
    serde_json::from_slice(&std::fs::read(repository_root().join(rel)).unwrap()).unwrap()
}

fn task_for_name<'a>(
    plan: &'a RunPlan,
    state_id: &str,
    task_name: &str,
) -> (&'a CompiledState, &'a CompiledTask) {
    let s = &plan.states[state_id];
    (
        s,
        s.tasks
            .iter()
            .find(|t| t.task_name == task_name)
            .expect("task should exist"),
    )
}

fn task_for_agent<'a>(plan: &'a RunPlan, agent_id: &str) -> (&'a CompiledState, &'a CompiledTask) {
    plan.states
        .values()
        .find_map(|s| {
            s.tasks
                .iter()
                .find(|t| t.agent.agent_id == agent_id)
                .map(|t| (s, t))
        })
        .expect("agent task should exist")
}

fn idea(title: &str, body: &str) -> Idea {
    Idea {
        title: title.into(),
        body: body.into(),
        workspace_root_path: Some("/workspace".into()),
        status: IdeaStatus::Draft,
        ..crate::test_records::test_idea()
    }
}

fn run(plan: &RunPlan, idea: &Idea, state_id: &str) -> Run {
    Run {
        workflow_id: "full-mvp-live".into(),
        workflow_title: "Full MVP".into(),
        workspace_root: "/workspace".into(),
        artifact_root: "/workspace/.chainworks".into(),
        current_state: Some(state_id.into()),
        worktree_root: Some("/workspace/.chainworks/worktrees/implementation".into()),
        workflow_family: plan.workflow_family.clone(),
        risk_class: plan.risk_class.clone(),
        stack: plan.stack.clone(),
        workflow_snapshot_hash: Some(plan.workflow_snapshot_hash.clone()),
        catalog_snapshot_hash: Some(plan.catalog_snapshot_hash.clone()),
        workflow_snapshot_json: Some(plan.workflow_snapshot_json.clone()),
        catalog_snapshot_json: Some(plan.catalog_snapshot_json.clone()),
        chainworks_meta_root: Some("/workspace/.chainworks/runs/test".into()),
        ..crate::test_records::test_run(idea.id)
    }
}

fn finalize_v1(
    plan: &RunPlan,
    i: &Idea,
    s: &CompiledState,
    t: &CompiledTask,
    body: &str,
) -> String {
    finalize_task_prompt_v1(plan, &run(plan, i, &s.id), s, t, i, body).unwrap()
}

fn task_payload_v1(
    plan: &RunPlan,
    r: &Run,
    s: &CompiledState,
    t: &CompiledTask,
    i: &Idea,
    body: &str,
) -> Value {
    let prompt = finalize_task_prompt_v1(plan, r, s, t, i, body).unwrap();
    invoke_payload_base(
        r,
        &s.id,
        &t.task_name,
        &t.outputs,
        &t.agent,
        t.agent.output_contract.as_deref(),
        prompt,
    )
}

fn mediation_v1(
    plan: &RunPlan,
    r: &Run,
    s: &CompiledState,
    a: &ResolvedAgent,
    i: &Idea,
    orig: &str,
    id: &str,
    contract: &str,
) -> Value {
    let prompt = finalize_mediation_prompt_v1(
        plan,
        r,
        s,
        a,
        i,
        orig,
        id,
        contract,
        "mediate the frozen evidence",
    )
    .unwrap();
    mediation_payload(r, s, a, orig, id, contract, prompt)
}

fn caller() -> CallerContext {
    CallerContext::mcp("operator", &PrincipalClass::Operator, "runs.start")
}

fn invoke_payload_base(
    run: &Run,
    stage: &str,
    task: &str,
    outputs: &[String],
    a: &ResolvedAgent,
    contract: Option<&str>,
    prompt: String,
) -> Value {
    json!({
        "run_id": run.id.to_string(), "stage_id": stage, "task_name": task, "task_outputs": outputs,
        "agent_id": a.agent_id, "backend_profile_id": a.backend_profile_id, "provider": a.provider,
        "model": a.model, "effort": a.effort, "max_turns": a.max_turns, "temperature": a.temperature,
        "permission_profile": a.permission_profile, "skill_ref": a.skill_ref, "skill_role": a.skill_role,
        "skill_snapshot_hash": a.skill_snapshot_hash, "requested_mcp_server_ids": a.requested_mcp_server_ids,
        "worktree_write_enabled": a.worktree_write_enabled, "worktree_strategy": a.worktree_strategy,
        "session_reuse_scope": a.session_reuse_scope, "session_family_id": a.session_family_id,
        "xcode_broker_required": a.xcode_broker_required, "xcode_shim_injection_signal": a.xcode_shim_injection_signal,
        "requires_xcode_host_execution": a.requires_xcode_host_execution, "output_contract": contract, "prompt": prompt,
    })
}

fn mediation_payload(
    run: &Run,
    state: &CompiledState,
    a: &ResolvedAgent,
    origin: &str,
    id: &str,
    contract: &str,
    prompt: String,
) -> Value {
    let mut p = invoke_payload_base(
        run,
        &state.id,
        &format!("mediation_{id}"),
        &["lead_resolution".into()],
        a,
        Some(contract),
        prompt,
    );
    p["mediation_origin"] = json!(origin);
    p["conflict_or_escalation_id"] = json!(id);
    if origin == "p017_conflict" {
        let med_id = format!("mediation-{id}");
        p["owner_kind"] = json!("lead_conflict_mediation");
        p["owner_id"] = json!(med_id);
        p["mediation_record_id"] = json!(med_id);
    }
    p
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalCase {
    case_id: String,
    run_id: String,
    idea_id: String,
    idea: ContextEvalIdea,
    frozen_plan: ContextEvalPlan,
    dispatch_task: ContextEvalTask,
    task_body: String,
    expected_context: Value,
    #[serde(default)]
    required_prompt_substrings: Vec<String>,
    #[serde(default)]
    prohibited_mission_substrings: Vec<String>,
    negative_mutations: Vec<ContextEvalMutation>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalIdea {
    title: String,
    body: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalPlan {
    workflow_family: String,
    state_id: String,
    state_label: String,
    owner: ContextEvalAgent,
    #[serde(default)]
    declared_tasks: Vec<ContextEvalTask>,
    #[serde(default)]
    transitions: Vec<ContextEvalTransition>,
    #[serde(default)]
    target_owners: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalTask {
    task_name: String,
    agent: ContextEvalAgent,
    #[serde(default)]
    outputs: Vec<String>,
    #[serde(default)]
    parallel: bool,
    #[serde(default)]
    phase: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalAgent {
    agent_id: String,
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    permission_profile: Option<String>,
    #[serde(default)]
    worktree_write_enabled: bool,
    #[serde(default)]
    output_contract: Option<String>,
    #[serde(default)]
    procedure: Option<ContextEvalProcedure>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalProcedure {
    id: String,
    source_kind: String,
    hash: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalTransition {
    to: String,
    when: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextEvalMutation {
    json_pointer: String,
    replacement: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveReviewContextCase {
    case_id: String,
    workflow_path: String,
    state_id: String,
    task_name: String,
    idea: ContextEvalIdea,
    task_body: String,
    expected_inputs: Vec<String>,
    expected_output: String,
    expected_contract: String,
    expected_permission_profile: String,
    expected_skill_ref: String,
    expected_system_prompt_clause: String,
    expected_consumer_task: String,
    expected_consumer_agent: String,
    expected_claim_ids: BTreeSet<String>,
    negative_mutations: Vec<PromptMutation>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PromptMutation {
    MissionJsonReplace {
        claim_id: String,
        json_pointer: String,
        replacement: Value,
    },
    SystemPromptRemove {
        claim_id: String,
        needle: String,
    },
    ProcedureRemove {
        claim_id: String,
        needle: String,
    },
    TaskInputRemove {
        claim_id: String,
        input: String,
    },
    TaskInputAdd {
        claim_id: String,
        input: String,
    },
    TaskBodyRemove {
        claim_id: String,
        needle: String,
    },
}

impl PromptMutation {
    fn claim_id(&self) -> &str {
        match self {
            Self::MissionJsonReplace { claim_id, .. }
            | Self::SystemPromptRemove { claim_id, .. }
            | Self::ProcedureRemove { claim_id, .. }
            | Self::TaskInputRemove { claim_id, .. }
            | Self::TaskInputAdd { claim_id, .. }
            | Self::TaskBodyRemove { claim_id, .. } => claim_id,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvokeAgentProducerFixture {
    producer_id: String,
    source_file: String,
    function: String,
    classification: String,
    guard: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecurityPrepushSnapshotFixture {
    schema_version: String,
    source_commit: String,
    workflow_snapshot: Value,
    catalog_snapshot: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecurityPrepushGoldenPrompts {
    schema_version: String,
    security_prompt: String,
    prepush_prompt: String,
}

fn finalize_owner_v1(plan: &RunPlan, i: &Idea, s: &CompiledState, body: &str) -> String {
    finalize_owner_prompt_v1(plan, &run(plan, i, &s.id), s, i, body).unwrap()
}

fn default_agent(id: &str, provider: &str) -> ResolvedAgent {
    ResolvedAgent {
        agent_id: id.into(),
        backend_profile_id: Some(format!("{id}_profile")),
        provider: provider.into(),
        model: None,
        effort: None,
        max_turns: Some(8),
        temperature: None,
        prompt: None,
        permission_profile: None,
        skill_ref: None,
        skill_role: None,
        skill_snapshot_hash: None,
        requested_mcp_server_ids: Vec::new(),
        resolved_skill: None,
        output_contract: None,
        worktree_write_enabled: false,
        worktree_strategy: None,
        session_reuse_scope: None,
        session_family_id: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        xcode_prompt_lint_warnings: Vec::new(),
        toolchain_cache_policy: None,
    }
}

fn context_eval_agent(f: &ContextEvalAgent) -> ResolvedAgent {
    let (skill_ref, skill_snapshot_hash, resolved_skill) = match &f.procedure {
        Some(p) => (
            Some(p.id.clone()),
            Some(p.hash.clone()),
            Some(ResolvedSkill {
                id: p.id.clone(),
                skill_type: p.source_kind.clone(),
                injected_content: p.content.clone(),
                role: None,
            }),
        ),
        None => (None, None, None),
    };
    ResolvedAgent {
        model: f.model.clone(),
        prompt: f.system_prompt.clone(),
        permission_profile: f.permission_profile.clone(),
        skill_ref,
        skill_snapshot_hash,
        resolved_skill,
        output_contract: f.output_contract.clone(),
        worktree_write_enabled: f.worktree_write_enabled,
        ..default_agent(&f.agent_id, &f.provider)
    }
}

fn context_eval_task(f: &ContextEvalTask) -> CompiledTask {
    CompiledTask {
        conditional_inputs: Vec::new(),
        agent: context_eval_agent(&f.agent),
        task_name: f.task_name.clone(),
        inputs: Vec::new(),
        outputs: f.outputs.clone(),
        output_policies: HashMap::new(),
        output_schemas: HashMap::new(),
        parallel: f.parallel,
        phase: f.phase,
        selected_outputs_from: None,
    }
}

fn empty_state(id: String, label: String, owner: ResolvedAgent, is_end: bool) -> CompiledState {
    CompiledState {
        id,
        label,
        state_type: None,
        owner,
        is_manual_gate: false,
        is_end,
        tasks: Vec::new(),
        post_approval_tasks: Vec::new(),
        transitions: Vec::new(),
        loop_config: None,
        degraded_output_policy: DegradedOutputPolicy::default(),
        dynamic_parallel: None,
        system_task: None,
    }
}

fn context_eval_plan(f: &ContextEvalPlan) -> RunPlan {
    let mut states = HashMap::new();
    let mut main = empty_state(
        f.state_id.clone(),
        f.state_label.clone(),
        context_eval_agent(&f.owner),
        false,
    );
    main.tasks = f.declared_tasks.iter().map(context_eval_task).collect();
    main.transitions = f
        .transitions
        .iter()
        .map(|t| CompiledTransition {
            to: t.to.clone(),
            condition: t.when.clone(),
        })
        .collect();
    states.insert(f.state_id.clone(), main);
    for (state_id, owner_id) in &f.target_owners {
        states.insert(
            state_id.clone(),
            empty_state(
                state_id.clone(),
                state_id.clone(),
                default_agent(owner_id, "fixture"),
                true,
            ),
        );
    }
    RunPlan {
        review_context_contract_version: None,
        review_obligation_schema_version: None,
        versioned_outputs: false,
        initial_state: f.state_id.clone(),
        states,
        variables: HashMap::new(),
        artifact_paths: HashMap::new(),
        workflow_family: Some(f.workflow_family.clone()),
        risk_class: None,
        stack: None,
        legacy_broad_discovery_policy: Default::default(),
        workflow_snapshot_hash: "1".repeat(64),
        catalog_snapshot_hash: "2".repeat(64),
        workflow_snapshot_json: "{}".into(),
        catalog_snapshot_json: "{}".into(),
        mission_context_version: Some("agent_mission_context_v1".into()),
        dynamic_candidate_bindings: Vec::new(),
        run_plan_snapshot_format_version: None,
        closeout_readiness_mode: None,
        escalation_policies: Vec::new(),
    }
}

fn extract_mission_context(prompt: &str) -> Value {
    let raw = prompt
        .split_once("## Mission Context\n")
        .and_then(|(_, rest)| rest.split_once("\n\nFrozen precedence rules:"))
        .map(|(ctx, _)| ctx)
        .expect("prompt must contain one bounded mission context block");
    serde_json::from_str(raw).expect("mission context must be JSON")
}

fn replace_mission_context(prompt: &str, context: &Value) -> String {
    let (prefix, rest) = prompt.split_once("## Mission Context\n").unwrap();
    let (_, suffix) = rest.split_once("\n\nFrozen precedence rules:").unwrap();
    format!(
        "{prefix}## Mission Context\n{}\n\nFrozen precedence rules:{suffix}",
        serde_json::to_string(context).unwrap()
    )
}

fn score_context_case(f: &ContextEvalCase, prompt: &str, actual: &Value) -> Result<(), String> {
    if prompt.matches("## Mission Context").count() != 1 {
        return Err(format!("{} mission block cardinality", f.case_id));
    }
    if actual != &f.expected_context {
        return Err(format!("{} mission context differs", f.case_id));
    }
    let m = prompt
        .find("## Mission Context")
        .ok_or_else(|| format!("{} mission missing", f.case_id))?;
    let p = prompt
        .find("Frozen precedence rules:")
        .ok_or_else(|| format!("{} precedence missing", f.case_id))?;
    let b = prompt
        .rfind(&f.task_body)
        .ok_or_else(|| format!("{} task body missing", f.case_id))?;
    if !(m < p && p < b) {
        return Err(format!("{} prompt ordering", f.case_id));
    }
    if f.required_prompt_substrings
        .iter()
        .any(|r| !prompt.contains(r))
    {
        return Err(format!("{} required evidence missing", f.case_id));
    }
    let bytes = serde_json::to_string(actual).map_err(|e| e.to_string())?;
    if f.prohibited_mission_substrings
        .iter()
        .any(|x| bytes.contains(x))
    {
        return Err(format!("{} prohibited mission content", f.case_id));
    }
    Ok(())
}

fn materialized_review_task_body(f: &ActiveReviewContextCase, task: &CompiledTask) -> String {
    let direct = if task.inputs.iter().any(|i| i == "tests_result") {
        "Direct tests_result evidence: declared by the compiled task; assess it directly."
    } else {
        "Direct tests_result evidence: not declared by the compiled task; do not invent or fetch it."
    };
    format!(
        "{}\n\nDeclared task inputs: {}\nLogical output: {}\nOutput contract: {}.\n{direct}",
        f.task_body,
        serde_json::to_string(&task.inputs).unwrap(),
        task.outputs.join(","),
        task.agent.output_contract.as_deref().unwrap_or("none"),
    )
}

fn apply_mission_source_mutation(
    f: &ActiveReviewContextCase,
    plan: &mut RunPlan,
    task: &mut CompiledTask,
    i: &mut Idea,
    ptr: &str,
    rep: &Value,
) {
    let rep = rep.as_str().unwrap().to_string();
    match ptr {
        "/mission/operator_request_title" => i.title = rep,
        "/runtime/permission_profile" => task.agent.permission_profile = Some(rep),
        "/runtime/procedure/source_kind" => {
            task.agent.resolved_skill.as_mut().unwrap().skill_type = rep
        }
        "/assignment/declared_outputs/0" => {
            *task.outputs.first_mut().unwrap() = rep.clone();
            let s = plan.states.get_mut(&f.state_id).unwrap();
            let frozen = s
                .tasks
                .iter_mut()
                .chain(s.post_approval_tasks.iter_mut())
                .find(|c| c.task_name == task.task_name && c.agent.agent_id == task.agent.agent_id)
                .unwrap();
            *frozen.outputs.first_mut().unwrap() = rep;
        }
        "/assignment/consumers/0/task" => {
            let s = plan.states.get_mut(&f.state_id).unwrap();
            let next = s
                .tasks
                .iter()
                .map(|c| c.phase)
                .filter(|p| *p > task.phase)
                .min()
                .unwrap();
            s.tasks
                .iter_mut()
                .find(|c| c.phase == next)
                .unwrap()
                .task_name = rep;
        }
        other => panic!("{} unsupported pointer {other}", f.case_id),
    }
}

fn remove_once(s: &mut String, needle: &str, ctx: &str) {
    assert!(s.contains(needle), "{ctx} mutation needle must exist");
    *s = s.replacen(needle, "", 1);
}

fn finalized_active_review_case(
    f: &ActiveReviewContextCase,
    mutation: Option<&PromptMutation>,
) -> (CompiledTask, String, Value) {
    let wf = Path::new(&f.workflow_path)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap();
    let mut plan = compile_workflow(wf);
    let mut task = task_for_name(&plan, &f.state_id, &f.task_name).1.clone();
    let mut i = idea(&f.idea.title, &f.idea.body);
    let mut body_removal = None;
    if let Some(m) = mutation {
        match m {
            PromptMutation::MissionJsonReplace {
                json_pointer,
                replacement,
                ..
            } => apply_mission_source_mutation(
                f,
                &mut plan,
                &mut task,
                &mut i,
                json_pointer,
                replacement,
            ),
            PromptMutation::SystemPromptRemove { needle, .. } => {
                remove_once(task.agent.prompt.as_mut().unwrap(), needle, &f.case_id)
            }
            PromptMutation::ProcedureRemove { needle, .. } => remove_once(
                &mut task.agent.resolved_skill.as_mut().unwrap().injected_content,
                needle,
                &f.case_id,
            ),
            PromptMutation::TaskInputRemove { input, .. } => {
                let n = task.inputs.len();
                task.inputs.retain(|c| c != input);
                assert_eq!(task.inputs.len() + 1, n, "{}", f.case_id);
            }
            PromptMutation::TaskInputAdd { input, .. } => {
                assert!(!task.inputs.contains(input), "{}", f.case_id);
                task.inputs.push(input.clone());
            }
            PromptMutation::TaskBodyRemove { needle, .. } => body_removal = Some(needle.as_str()),
        }
    }
    let mut body = materialized_review_task_body(f, &task);
    if let Some(needle) = body_removal {
        remove_once(&mut body, needle, &f.case_id);
    }
    let prompt = finalize_v1(&plan, &i, &plan.states[&f.state_id], &task, &body);
    let mission = extract_mission_context(&prompt);
    (task, prompt, mission)
}

fn ptr_str<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer).and_then(Value::as_str)
}

fn string_array(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn score_active_review_case(
    f: &ActiveReviewContextCase,
    task: &CompiledTask,
    prompt: &str,
    mission: &Value,
) -> BTreeSet<String> {
    let mut claims = BTreeSet::new();
    let body = prompt
        .rsplit_once("## Security Assignment")
        .or_else(|| prompt.rsplit_once("## Pre-Push Assignment"))
        .map(|(_, b)| b)
        .unwrap_or_default();
    if ptr_str(mission, "/mission/operator_request_title") == Some(&*f.idea.title)
        && ptr_str(mission, "/mission/operator_request_body") == Some(&*f.idea.body)
    {
        claims.insert("operator_objective".into());
    }
    if prompt.contains(&f.expected_system_prompt_clause) {
        claims.insert("review_assignment".into());
    }
    if ptr_str(mission, "/runtime/procedure/kind") == Some("resolved")
        && ptr_str(mission, "/runtime/procedure/id") == Some(&*f.expected_skill_ref)
        && ptr_str(mission, "/runtime/procedure/source_kind") == Some("external")
    {
        claims.insert("external_procedure".into());
    }
    if ptr_str(mission, "/runtime/permission_profile") == Some(&*f.expected_permission_profile) {
        claims.insert("permission_profile".into());
    }
    if string_array(mission.pointer("/assignment/declared_outputs")) == [f.expected_output.as_str()]
        && string_array(mission.pointer("/assignment/provider_outputs"))
            == [f.expected_output.as_str()]
        && body.contains(&format!("Logical output: {}", f.expected_output))
    {
        claims.insert("logical_output".into());
    }
    if task.agent.output_contract.as_deref() == Some(&*f.expected_contract)
        && body.contains(&format!("Output contract: {}.", f.expected_contract))
    {
        claims.insert("output_contract".into());
    }
    fn non_tests(v: &[String]) -> Vec<&str> {
        v.iter()
            .filter(|i| *i != "tests_result")
            .map(String::as_str)
            .collect()
    }
    if non_tests(&task.inputs) == non_tests(&f.expected_inputs) {
        claims.insert("required_evidence_inputs".into());
    }
    let cond = prompt.contains("Inspect `tests_result` directly only when it is declared by the compiled task; otherwise do not invent or fetch it.");
    let has_t = task.inputs.iter().any(|i| i == "tests_result");
    if f.expected_inputs.iter().any(|i| i == "tests_result") {
        if has_t && cond && body.contains("Direct tests_result evidence: declared by the compiled task; assess it directly.") {
            claims.insert("declared_test_evidence_available".into());
        }
    } else if !has_t && cond && body.contains("Direct tests_result evidence: not declared by the compiled task; do not invent or fetch it.") {
        claims.insert("no_undeclared_test_evidence".into());
    }
    for (needle, claim) in [
        ("only the declared control-plane-generated `changed_files_manifest` as canonical Git evidence", "control_plane_manifest_provenance"),
        ("read-only scanner results as evidence rather than as a substitute for reasoning", "scanner_as_evidence"),
        ("Keep discovery bounded to changed and implicated paths.", "bounded_discovery"),
        ("Never invoke `git status`, `git diff`, or `git rev-parse`, and never read `.git`.", "no_direct_git"),
        ("Publish only the logical output `security_report` under `security_report_v1`; do not mutate source, proposal, approval, release, or external state.", "no_mutation_authority"),
        ("Return `block` when required evidence is missing, invalid, red, or contains an unresolved blocking finding.", "fail_closed"),
        ("Publish only the logical output `prepush_review_report` under `prepush_review_v1`; do not edit source, commit, push, approve, release, or cause external effects.", "no_release_authority"),
    ] {
        if prompt.contains(needle) { claims.insert(claim.into()); }
    }
    if mission
        .pointer("/assignment/consumers")
        .and_then(Value::as_array)
        .is_some_and(|v| {
            v.len() == 1
                && v[0]["kind"] == "task"
                && v[0]["task"] == f.expected_consumer_task
                && v[0]["agent_id"] == f.expected_consumer_agent
        })
    {
        claims.insert("next_phase_consumer".into());
    }
    if body.contains(
        "audit_report is invalid and security_report contains an unresolved blocking finding",
    ) {
        claims.insert("blocking_upstream_evidence".into());
    }
    claims
}

#[test]
fn ctx_007_and_008_compile_active_tasks_and_reject_each_prompt_mutation() {
    for case_id in ["CTX-007", "CTX-008"] {
        let f: ActiveReviewContextCase = read_fixture(&format!(
            "control-plane/crates/engine/tests/fixtures/agent_context/{case_id}.json"
        ));
        assert_eq!(f.case_id, case_id);
        let mutation_claims: BTreeSet<String> = f
            .negative_mutations
            .iter()
            .map(|m| m.claim_id().into())
            .collect();
        assert_eq!(
            mutation_claims, f.expected_claim_ids,
            "{case_id} claim coverage"
        );
        assert_eq!(
            f.negative_mutations.len(),
            f.expected_claim_ids.len(),
            "{case_id} 1:1 mutations"
        );
        let (task, prompt, mission) = finalized_active_review_case(&f, None);
        assert_eq!(
            score_active_review_case(&f, &task, &prompt, &mission),
            f.expected_claim_ids,
            "{case_id} baseline"
        );
        for m in &f.negative_mutations {
            let (t, p, ms) = finalized_active_review_case(&f, Some(m));
            let mut exp = f.expected_claim_ids.clone();
            exp.remove(m.claim_id());
            assert_eq!(
                score_active_review_case(&f, &t, &p, &ms),
                exp,
                "{case_id} mutation {}",
                m.claim_id()
            );
        }
    }
}

#[test]
fn active_review_tasks_cover_conditional_test_evidence_branches() {
    let sec_in = &[
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result",
    ][..];
    let pre_in = &[
        "approved_proposal",
        "implementation_progress",
        "changed_files_manifest",
        "tests_result",
        "audit_report",
        "security_report",
    ][..];
    let cases = [
        (
            "full-mvp-live.yaml",
            "check_implementation_security",
            sec_in,
            "security_report",
            "security_report_v1",
            "audit_implementation_against_proposal",
            "proposal_implementation_auditor",
        ),
        (
            "full-mvp-live.yaml",
            "prepush_review",
            pre_in,
            "prepush_review_report",
            "prepush_review_v1",
            "aggregate_implementation_reviews",
            "lead_orchestrator",
        ),
        (
            "workflow.yaml",
            "review_security",
            sec_in,
            "security_report",
            "security_report_v1",
            "sync_docs_for_review",
            "docs_guardian",
        ),
        (
            "workflow.yaml",
            "review_before_push",
            pre_in,
            "prepush_review_report",
            "prepush_review_v1",
            "aggregate_implementation_reviews",
            "lead_orchestrator",
        ),
    ];
    for (wf, name, inputs, out, contract, c_task, c_agent) in cases {
        let plan = compile_workflow(wf);
        let (state, task) = task_for_name(&plan, "state_9_implementation_reviewed", name);
        assert_eq!(
            task.inputs,
            inputs.iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(task.outputs, [out]);
        assert_eq!(task.agent.output_contract.as_deref(), Some(contract));
        assert_eq!(
            task.agent.resolved_skill.as_ref().map(|s| &*s.skill_type),
            Some("external")
        );
        let hdr = if contract == "security_report_v1" {
            "## Security Assignment"
        } else {
            "## Pre-Push Assignment"
        };
        let f = ActiveReviewContextCase {
            case_id: format!("{wf}:{name}"),
            workflow_path: format!("examples/workflows/{wf}"),
            state_id: state.id.clone(),
            task_name: task.task_name.clone(),
            idea: ContextEvalIdea {
                title: "Conditional evidence compatibility".into(),
                body: "Use exactly the evidence declared by the compiled task.".into(),
            },
            task_body: format!("{hdr}\nReview the declared evidence."),
            expected_inputs: inputs.iter().map(|s| s.to_string()).collect(),
            expected_output: out.into(),
            expected_contract: contract.into(),
            expected_permission_profile: task.agent.permission_profile.clone().unwrap(),
            expected_skill_ref: task.agent.skill_ref.clone().unwrap(),
            expected_system_prompt_clause: task.agent.prompt.clone().unwrap_or_default(),
            expected_consumer_task: c_task.into(),
            expected_consumer_agent: c_agent.into(),
            expected_claim_ids: BTreeSet::new(),
            negative_mutations: Vec::new(),
        };
        let (bt, bp, bm) = finalized_active_review_case(&f, None);
        let base = score_active_review_case(&f, &bt, &bp, &bm);
        let claim = if inputs.contains(&"tests_result") {
            "declared_test_evidence_available"
        } else {
            "no_undeclared_test_evidence"
        };
        for r in [
            claim,
            "logical_output",
            "output_contract",
            "required_evidence_inputs",
            "next_phase_consumer",
        ] {
            assert!(base.contains(r), "{} missing {r}", f.case_id);
        }
        let m = if inputs.contains(&"tests_result") {
            PromptMutation::TaskInputRemove {
                claim_id: claim.into(),
                input: "tests_result".into(),
            }
        } else {
            PromptMutation::TaskInputAdd {
                claim_id: claim.into(),
                input: "tests_result".into(),
            }
        };
        let (mt, mp, mm) = finalized_active_review_case(&f, Some(&m));
        assert!(
            !score_active_review_case(&f, &mt, &mp, &mm).contains(claim),
            "{}",
            f.case_id
        );
        if inputs.contains(&"tests_result") {
            let mut u = f;
            u.expected_inputs.retain(|i| i != "tests_result");
            assert!(
                score_active_review_case(&u, &mt, &mp, &mm).contains("no_undeclared_test_evidence")
            );
        }
    }
}

fn security_prepush_compatibility_prompts(plan: &RunPlan) -> (String, String) {
    let s = &plan.states["state_9_implementation_reviewed"];
    let mut i = idea(
        "Preserve pre-migration review prompts",
        "Existing frozen runs must retain their exact inline security and pre-push procedures.",
    );
    i.id = "00000000-0000-4000-8000-000000002829".parse().unwrap();
    let mut r = run(plan, &i, &s.id);
    r.id = "00000000-0000-4000-8000-000000002830".parse().unwrap();
    let p = |name, body| {
        finalize_task_prompt_v1(
            plan,
            &r,
            s,
            s.tasks.iter().find(|t| t.task_name == name).unwrap(),
            &i,
            body,
        )
        .unwrap()
    };
    (
        p(
            "check_implementation_security",
            "## Security Assignment\nReview the historical inline security procedure.",
        ),
        p(
            "prepush_review",
            "## Pre-Push Assignment\nReview the historical inline pre-push procedure.",
        ),
    )
}

#[test]
fn pre_migration_v2_inline_snapshot_survives_external_bundle_migration() {
    let f: SecurityPrepushSnapshotFixture = read_fixture("control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_catalog_v2.json");
    let g: SecurityPrepushGoldenPrompts = read_fixture("control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_golden_prompts.json");
    assert_eq!(f.schema_version, "security_prepush_catalog_v2_fixture_v1");
    assert_eq!(f.source_commit, "465fa72a880333347fbc0988f788f0f82d8b2523");
    assert_eq!(g.schema_version, "security_prepush_golden_prompts_v1");
    assert_eq!(f.catalog_snapshot["catalog_snapshot_format_version"], 2);
    for id in ["security_checker_core", "prepush_review_core"] {
        assert!(f.catalog_snapshot["chainworks_compiled"]["skill_bundles"]
            .get(id)
            .is_none());
    }
    let wf_json = serde_json::to_string(&f.workflow_snapshot).unwrap();
    let missing = "/tmp/chainworks-agent-context-missing-live-catalog/catalog.yaml";
    let err = workflow::compiler::compile_from_snapshot_json(
        &wf_json,
        &serde_json::to_string(&f.catalog_snapshot).unwrap(),
        missing,
    )
    .expect_err("retired provider");
    assert!(format!("{err:#}").contains("unknown provider"));
    // Keep the recorded snapshot untouched; isolate historical inline skills from retired lanes.
    let mut cat = f.catalog_snapshot.clone();
    let profiles = cat["backend_profiles"].as_object_mut().unwrap();
    let supported = profiles["claude_prepush_medium"].clone();
    for p in profiles.values_mut() {
        if domain::provider::ProviderFamily::resolve(p["provider"].as_str().unwrap()).is_err() {
            *p = supported.clone();
        }
    }
    let plan = workflow::compiler::compile_from_snapshot_json(
        &wf_json,
        &serde_json::to_string(&cat).unwrap(),
        missing,
    )
    .expect("inline replay");
    let state = &plan.states["state_9_implementation_reviewed"];
    for name in ["check_implementation_security", "prepush_review"] {
        assert_eq!(
            state
                .tasks
                .iter()
                .find(|t| t.task_name == name)
                .unwrap()
                .agent
                .resolved_skill
                .as_ref()
                .unwrap()
                .skill_type,
            "inline"
        );
    }
    let (sp, pp) = security_prepush_compatibility_prompts(&plan);
    assert_eq!(sp.as_bytes(), g.security_prompt.as_bytes());
    assert_eq!(pp.as_bytes(), g.prepush_prompt.as_bytes());
}

// boundary-no-op: test-only fixture authoring preserves historical bytes and API authorization.
#[test]
#[ignore = "fixture regeneration requires explicit historical source paths"]
fn regenerate_security_prepush_compatibility_fixtures() {
    let plan = workflow::compiler::compile(
        &std::env::var("CHAINWORKS_PREMIGRATION_WORKFLOW_PATH")
            .expect("set CHAINWORKS_PREMIGRATION_WORKFLOW_PATH"),
        &std::env::var("CHAINWORKS_PREMIGRATION_CATALOG_PATH")
            .expect("set CHAINWORKS_PREMIGRATION_CATALOG_PATH"),
    )
    .expect("historical workflow and catalog should compile");
    let (sp, pp) = security_prepush_compatibility_prompts(&plan);
    let root = repository_root();
    let snap = json!({"schema_version":"security_prepush_catalog_v2_fixture_v1","source_commit":"465fa72a880333347fbc0988f788f0f82d8b2523","workflow_snapshot":serde_json::from_str::<Value>(&plan.workflow_snapshot_json).unwrap(),"catalog_snapshot":serde_json::from_str::<Value>(&plan.catalog_snapshot_json).unwrap()});
    let golden = json!({"schema_version":"security_prepush_golden_prompts_v1","security_prompt":sp,"prepush_prompt":pp});
    frozen_fixtures::record_legacy(&root, &serde_json::to_vec_pretty(&snap).unwrap()).unwrap();
    std::fs::write(root.join("control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_golden_prompts.json"), serde_json::to_vec_pretty(&golden).unwrap()).unwrap();
}

#[test]
fn ctx_001_through_ctx_006_have_exact_positive_and_mutation_negative_scores() {
    let dir = repository_root().join("control-plane/crates/engine/tests/fixtures/agent_context");
    for idx in 1..=6 {
        let name = format!("CTX-{idx:03}.json");
        let path = dir.join(&name);
        let f: ContextEvalCase = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(path.file_stem().unwrap().to_string_lossy(), f.case_id);
        assert!(!f.negative_mutations.is_empty());
        let plan = context_eval_plan(&f.frozen_plan);
        let mut i = idea(&f.idea.title, &f.idea.body);
        i.id = f.idea_id.parse().unwrap();
        let state = &plan.states[&f.frozen_plan.state_id];
        let task = context_eval_task(&f.dispatch_task);
        let mut r = run(&plan, &i, &state.id);
        r.id = f.run_id.parse().unwrap();
        let prompt = finalize_task_prompt_v1(&plan, &r, state, &task, &i, &f.task_body).unwrap();
        let actual = extract_mission_context(&prompt);
        score_context_case(&f, &prompt, &actual).unwrap();
        for m in &f.negative_mutations {
            let mut mutated = actual.clone();
            *mutated.pointer_mut(&m.json_pointer).unwrap() = m.replacement.clone();
            assert!(
                score_context_case(&f, &prompt, &mutated).is_err(),
                "{} {}",
                f.case_id,
                m.json_pointer
            );
        }
    }
}

fn producer_function_span(source: &str, function: &str) -> Result<(usize, usize), String> {
    let sigs = ["async fn ", "pub async fn ", "fn ", "pub fn "];
    let target = sigs.map(|p| format!("{p}{function}("));
    let (mut starts, mut off) = (Vec::new(), 0);
    for line in source.split_inclusive('\n') {
        let t = line.trim_start();
        if target.iter().any(|s| t.starts_with(s)) {
            starts.push((off, line.len() - t.len()));
        }
        off += line.len();
    }
    if starts.len() != 1 {
        return Err(format!("fn {function}: found {}", starts.len()));
    }
    let (start, indent) = starts[0];
    let (mut end, mut rel) = (source.len(), 0);
    for (idx, line) in source[start..].split_inclusive('\n').enumerate() {
        let t = line.trim_start();
        if idx > 0 && line.len() - t.len() == indent && sigs.iter().any(|p| t.starts_with(p)) {
            end = start + rel;
            break;
        }
        rel += line.len();
    }
    Ok((start, end))
}

fn validate_producer_inventory(
    manifest: &[InvokeAgentProducerFixture],
    sources: &HashMap<String, String>,
) -> Result<(), String> {
    let allowed = ["fresh_finalized", "copy_validated", "legacy_non_v1"];
    let (mut ids, mut classified) = (BTreeSet::new(), Vec::new());
    for e in manifest {
        if !ids.insert(&e.producer_id) {
            return Err(format!("duplicate {}", e.producer_id));
        }
        if !allowed.contains(&e.classification.as_str()) {
            return Err(format!("{} bad class", e.producer_id));
        }
        let src = sources
            .get(&e.source_file)
            .ok_or_else(|| format!("{} missing", e.producer_id))?;
        let (start, end) = producer_function_span(src, &e.function)?;
        let fn_src = &src[start..end];
        let raw: Vec<_> = fn_src
            .match_indices("WorkItemKind::InvokeAgent,")
            .map(|(o, _)| start + o)
            .collect();
        if raw.len() != 1 {
            return Err(format!("{} producer count {}", e.producer_id, raw.len()));
        }
        let guard_off = fn_src
            .find(&e.guard)
            .ok_or_else(|| format!("{} missing guard", e.producer_id))?;
        if start + guard_off >= raw[0] {
            return Err(format!("{} guard order", e.producer_id));
        }
        classified.push((e.source_file.as_str(), raw[0]));
    }
    for (file, src) in sources {
        for (off, _) in src.match_indices("WorkItemKind::InvokeAgent,") {
            if classified
                .iter()
                .filter(|(f, o)| *f == file && *o == off)
                .count()
                != 1
            {
                return Err(format!(
                    "unclassified InvokeAgent producer in {file} at byte {off}"
                ));
            }
        }
    }
    Ok(())
}

fn production_engine_sources(root: &Path) -> HashMap<String, String> {
    use syn::{spanned::Spanned, visit::Visit};
    struct Modules {
        dir: PathBuf,
        base: PathBuf,
        children: Vec<(PathBuf, PathBuf, bool)>,
        in_test: bool,
        excluded: Vec<std::ops::Range<usize>>,
    }
    let test_attr = |a: &[syn::Attribute]| {
        a.iter().any(|a| {
            a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test")
        })
    };
    impl Modules {
        fn record_fn(&mut self, attrs: &[syn::Attribute], span: proc_macro2::Span) -> bool {
            if self.in_test {
                return true;
            }
            if attrs.iter().any(|a| {
                a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test")
            }) {
                self.excluded.push(span.byte_range());
                return true;
            }
            false
        }
    }
    impl<'ast> Visit<'ast> for Modules {
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            let (parent, is_test) = (
                self.in_test,
                self.in_test
                    || item.attrs.iter().any(|a| {
                        a.path().is_ident("cfg")
                            && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test")
                    }),
            );
            if is_test && !parent {
                self.excluded.push(item.span().byte_range());
            }
            let name = item.ident.to_string();
            let explicit = item
                .attrs
                .iter()
                .find(|a| a.path().is_ident("path"))
                .map(|a| {
                    let syn::Expr::Lit(v) = &a.meta.require_name_value().unwrap().value else {
                        panic!("path")
                    };
                    let syn::Lit::Str(p) = &v.lit else {
                        panic!("str")
                    };
                    self.base.join(p.value())
                });
            if let Some((_, items)) = &item.content {
                let d = explicit.unwrap_or_else(|| self.dir.join(&name));
                let (od, ob) = (
                    std::mem::replace(&mut self.dir, d.clone()),
                    std::mem::replace(&mut self.base, d),
                );
                self.in_test = is_test;
                items.iter().for_each(|c| self.visit_item(c));
                (self.in_test, self.base, self.dir) = (parent, ob, od);
            } else {
                let ex = explicit.is_some();
                let file = explicit.unwrap_or_else(|| {
                    let flat = self.dir.join(format!("{name}.rs"));
                    if flat.exists() {
                        flat
                    } else {
                        self.dir.join(&name).join("mod.rs")
                    }
                });
                let dir = if ex || file.ends_with("mod.rs") {
                    file.parent().unwrap().to_path_buf()
                } else {
                    file.with_extension("")
                };
                self.children.push((file, dir, is_test));
            }
        }
        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            if !self.record_fn(&item.attrs, item.span()) {
                syn::visit::visit_item_fn(self, item);
            }
        }
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if !self.record_fn(&item.attrs, item.span()) {
                syn::visit::visit_impl_item_fn(self, item);
            }
        }
    }
    let _ = test_attr;
    let base = root
        .join("control-plane/crates/engine/src")
        .canonicalize()
        .unwrap();
    let rel = |p: &Path| {
        p.strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    };
    let (mut pending, mut visited, mut sources) = (
        vec![(base.join("lib.rs"), base.clone(), false)],
        std::collections::HashSet::new(),
        HashMap::new(),
    );
    while let Some((file, dir, in_test)) = pending.pop() {
        let file = file.canonicalize().unwrap();
        if !file.starts_with(&base) || !visited.insert((file.clone(), in_test)) {
            continue;
        }
        let mut src = std::fs::read_to_string(&file).unwrap();
        let syntax = syn::parse_file(&src).unwrap();
        let mut modules = Modules {
            base: file.parent().unwrap().to_owned(),
            dir,
            in_test,
            children: Vec::new(),
            excluded: Vec::new(),
        };
        modules.visit_file(&syntax);
        pending.extend(modules.children);
        if in_test {
            continue;
        }
        for span in modules.excluded.into_iter().rev() {
            src.replace_range(span, "\n");
        }
        sources.insert(rel(&file), src);
    }
    let mut dirs = vec![base.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|e| e == "rs")
                && !visited.contains(&(p.clone(), true))
                && !visited.contains(&(p.clone(), false))
            {
                sources.insert(rel(&p), std::fs::read_to_string(&p).unwrap());
            }
        }
    }
    sources
}

#[test]
fn invoke_agent_producer_manifest_is_closed_and_each_guard_is_mutation_sensitive() {
    let manifest: Vec<InvokeAgentProducerFixture> = read_fixture(
        "control-plane/crates/engine/tests/fixtures/agent_context/invoke_agent_producers.json",
    );
    let expected = BTreeSet::from([
        "command_handler.targeted_retry",
        "orchestrator.auto_contract_retry",
        "orchestrator.dynamic_parallel",
        "orchestrator.legacy_flat",
        "orchestrator.owner_only",
        "orchestrator.p017_mediation",
        "orchestrator.p058_escalation_retry",
        "orchestrator.standard_task",
        "p058_deadline_resume.operator_resume",
    ]);
    assert_eq!(
        manifest
            .iter()
            .map(|e| &*e.producer_id)
            .collect::<BTreeSet<_>>(),
        expected
    );
    let sources = production_engine_sources(&repository_root());
    assert!(
        !sources.contains_key("executor/tests/mod.rs")
            && !sources.contains_key("orchestrator/tests/reviewer_retry.rs")
    );
    assert!(sources["orchestrator.rs"].contains("fn resolve_path_template("));
    validate_producer_inventory(&manifest, &sources).unwrap();
    for e in &manifest {
        let mut m = sources.clone();
        let src = m.get_mut(&e.source_file).unwrap();
        let (s, end) = producer_function_span(src, &e.function).unwrap();
        let g = s + src[s..end].find(&e.guard).unwrap();
        src.replace_range(g..g + e.guard.len(), "removed_guard_for_mutation");
        assert!(validate_producer_inventory(&manifest, &m)
            .unwrap_err()
            .contains(&e.producer_id));
    }
    for (file, append, expect) in [
        ("orchestrator.rs", true, "unclassified InvokeAgent producer"),
        (
            "work_queue.rs",
            true,
            "unclassified InvokeAgent producer in work_queue.rs",
        ),
        (
            "future/new_producer.rs",
            false,
            "unclassified InvokeAgent producer in future/new_producer.rs",
        ),
    ] {
        let mut m = sources.clone();
        let snip = "\nfn mutation_only_unknown_producer() { WorkItemKind::InvokeAgent, }\n";
        if append {
            m.get_mut(file).unwrap().push_str(snip);
        } else {
            m.insert(file.into(), snip.into());
        }
        assert!(validate_producer_inventory(&manifest, &m)
            .unwrap_err()
            .contains(expect));
    }
}

#[test]
fn v1_task_prompt_orders_mission_before_skill_and_projects_authoritative_outputs() {
    let plan = compile_plan();
    let (state, task) = task_for_agent(&plan, "code_writer");
    let i = idea(
        "Implement the approved request",
        "The feature works by default; do not add a flag.",
    );
    let prompt = finalize_v1(
        &plan,
        &i,
        state,
        task,
        "## Task Body\nPerform the implementation.",
    );
    assert_eq!(prompt.matches("## Mission Context").count(), 1);
    let (sys, mis, skl, body) = (
        prompt.find("## System Instructions").unwrap(),
        prompt.find("## Mission Context").unwrap(),
        prompt.find("## Skill: code_writer_core").unwrap(),
        prompt.find("## Task Body").unwrap(),
    );
    assert!(sys < mis && mis < skl && skl < body);
    for needle in ["\"operator_request_title\":\"Implement the approved request\"", "\"permission_profile\":\"CODE_WRITE\"", "\"engine_owned_outputs\":[\"changed_files_manifest\"]", "\"provider_outputs\":[\"implementation_progress\",\"implementation_self_assessment\",\"tests_result\"]", "\"kind\":\"resolved\""] {
        assert!(prompt.contains(needle));
    }
    validate_persisted_v1_prompt(&plan, &prompt).expect("fresh prompt validates");
}

#[test]
fn implementation_auditor_uses_external_procedure_without_prompt_duplication() {
    let plan = compile_plan();
    let (state, task) = task_for_agent(&plan, "proposal_implementation_auditor");
    let skill = task.agent.resolved_skill.as_ref().expect("procedure");
    let clause = "Use changed_files_manifest as canonical Git evidence";
    assert_eq!(skill.skill_type, "external");
    assert!(skill.injected_content.contains(clause));
    assert!(!task
        .agent
        .prompt
        .as_deref()
        .unwrap_or_default()
        .contains(clause));
    let prompt = finalize_v1(
        &plan,
        &idea(
            "Audit the approved implementation",
            "Keep conformance and readiness evidence exact.",
        ),
        state,
        task,
        "## Task Body\nAudit this implementation.",
    );
    let (mis, skl, body) = (
        prompt.find("## Mission Context").unwrap(),
        prompt
            .find("## Skill: proposal_implementation_audit")
            .unwrap(),
        prompt.find("## Task Body").unwrap(),
    );
    assert!(mis < skl && skl < body);
    assert_eq!(prompt.matches(clause).count(), 1);
    assert!(prompt.contains("\"permission_profile\":\"RO_VERIFY\""));
    assert!(prompt.contains("\"provider_outputs\":[\"audit_report\"]"));
}

#[test]
fn security_and_prepush_external_procedures_inject_once_after_mission() {
    let plan = compile_plan();
    let i = idea(
        "Review the implementation safely",
        "Preserve the frozen evidence and authority boundaries.",
    );
    for (agent_id, skill_id, clause, hdr) in [
        (
            "security_checker",
            "security_checker_core",
            "read-only scanner results as evidence rather than as a substitute for reasoning",
            "## Security Assignment",
        ),
        (
            "prepush_code_reviewer",
            "prepush_review_core",
            "Never reinterpret a blocking security or audit result as `pass`.",
            "## Pre-Push Assignment",
        ),
    ] {
        let (state, task) = task_for_agent(&plan, agent_id);
        assert_eq!(
            task.agent.resolved_skill.as_ref().unwrap().skill_type,
            "external"
        );
        assert!(!task
            .agent
            .prompt
            .as_deref()
            .unwrap_or_default()
            .contains(clause));
        let prompt = finalize_v1(
            &plan,
            &i,
            state,
            task,
            &format!("{hdr}\nReview only the declared evidence."),
        );
        assert!(
            prompt.find("## Mission Context").unwrap()
                < prompt.find(&format!("## Skill: {skill_id}")).unwrap()
        );
        assert!(prompt.find(&format!("## Skill: {skill_id}")).unwrap() < prompt.find(hdr).unwrap());
        assert_eq!(prompt.matches(clause).count(), 1);
    }
}

#[test]
fn mission_consumers_cover_next_phase_and_transitions() {
    let plan = compile_plan();
    let i = idea("Consumer test", "Keep downstream work explicit.");
    let ns = &plan.states["state_10_implementation_refined"];
    assert!(finalize_v1(&plan, &i, ns, &ns.tasks[0], "body")
        .contains("\"kind\":\"task\",\"task\":\"sync_docs_after_refinement\""));
    let ts = &plan.states["state_7_implementation_started"];
    let tt = ts.tasks.iter().max_by_key(|t| t.phase).unwrap();
    let tp = finalize_v1(&plan, &i, ts, tt, "body");
    assert!(
        tp.contains("\"kind\":\"transition\"")
            && tp.contains("\"target_state_id\":\"state_8_implementation_continued\"")
    );
}

#[test]
fn consumer_grammar_covers_multi_transition_owner_and_terminal_shapes() {
    let plan = compile_plan();
    let i = idea(
        "Consumer grammar",
        "Preserve every downstream consumer shape.",
    );
    let multi = plan
        .states
        .values()
        .find(|s| s.transitions.len() > 1)
        .unwrap();
    let mp = match multi.tasks.iter().max_by_key(|t| t.phase) {
        Some(t) => finalize_v1(&plan, &i, multi, t, "multi body"),
        None => finalize_owner_v1(&plan, &i, multi, "multi body"),
    };
    let consumers = extract_mission_context(&mp)["assignment"]["consumers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(consumers.len(), multi.transitions.len());
    for t in &multi.transitions {
        assert!(consumers.iter().any(|c| c["kind"] == "transition"
            && c["target_state_id"] == t.to
            && c["when"] == t.condition));
    }
    let owner_only = plan
        .states
        .values()
        .find(|s| s.tasks.is_empty() && !s.is_end)
        .unwrap();
    let owner_ctx =
        extract_mission_context(&finalize_owner_v1(&plan, &i, owner_only, "owner body"));
    assert_eq!(owner_ctx["assignment"]["kind"], "state_owner");
    assert_eq!(
        owner_ctx["assignment"]["consumers"]
            .as_array()
            .unwrap()
            .len(),
        owner_only.transitions.len()
    );
    let mut term = plan.states.values().find(|s| s.is_end).unwrap().clone();
    term.transitions.clear();
    let mut tplan = plan.clone();
    tplan.states.insert(term.id.clone(), term.clone());
    let tctx = extract_mission_context(&finalize_owner_v1(&tplan, &i, &term, "terminal body"));
    assert_eq!(tctx["assignment"]["kind"], "state_owner");
    assert_eq!(tctx["assignment"]["consumers"], json!([]));
}

#[test]
fn owner_prompt_uses_state_owner_assignment_and_copy_validation_rejects_duplicates() {
    let plan = compile_plan();
    let state = plan
        .states
        .values()
        .find(|s| s.tasks.is_empty() && !s.is_end)
        .unwrap();
    let prompt = finalize_owner_v1(
        &plan,
        &idea("Owner test", "Preserve exact mission context."),
        state,
        "owner body",
    );
    assert!(
        prompt.contains("\"kind\":\"state_owner\"") && !prompt.contains("\"declared_outputs\"")
    );
    assert!(
        validate_persisted_v1_prompt(&plan, &format!("{prompt}\n\n{prompt}"))
            .unwrap_err()
            .to_string()
            .contains("exactly one")
    );
    assert!(validate_persisted_v1_payload_prompt(&plan, &json!({}))
        .unwrap_err()
        .to_string()
        .contains("no persisted prompt"));
}

#[test]
fn persisted_v1_parser_enforces_the_mission_bound_before_deserialization() {
    let plan = compile_plan();
    let (state, task) = task_for_agent(&plan, "code_writer");
    let prompt = finalize_v1(
        &plan,
        &idea("Bounded parser", "Validate persisted bytes first."),
        state,
        task,
        "body",
    );
    let (hdr, delim) = ("## Mission Context\n", "\n\nFrozen precedence rules:");
    let start = prompt.find(hdr).unwrap() + hdr.len();
    let end = prompt[start..].find(delim).unwrap() + start;
    assert!(end - start < MAX_MISSION_CONTEXT_BYTES);
    let mut exact = prompt;
    exact.insert_str(end, &" ".repeat(MAX_MISSION_CONTEXT_BYTES - (end - start)));
    validate_persisted_v1_prompt(&plan, &exact).expect("exact limit passes");
    let mut plus_one = exact;
    plus_one.insert(plus_one.find(delim).unwrap(), ' ');
    assert!(validate_persisted_v1_prompt(&plan, &plus_one)
        .unwrap_err()
        .to_string()
        .contains("mission_context_input_too_large"));
}

#[test]
fn persisted_v1_validation_rejects_structural_and_authority_mutations_without_rewriting() {
    let plan = compile_plan();
    let (state, task) = task_for_agent(&plan, "code_writer");
    let i = idea(
        "Validate copied context",
        "Persisted bytes must remain authoritative.",
    );
    let r = run(&plan, &i, &state.id);
    let payload = task_payload_v1(
        &plan,
        &r,
        state,
        task,
        &i,
        "Implement the bounded assignment.",
    );
    let exact = payload["prompt"].as_str().unwrap().to_string();
    validate_persisted_v1_payload_prompt(&plan, &payload).unwrap();
    validate_persisted_v1_payload_prompt_with_truth(&plan, &r, &i, &payload).unwrap();
    assert_eq!(payload["prompt"], exact);
    validate_persisted_v1_prompt(
        &plan,
        &format!(
            "{exact}\n\n## Mission Context\nThis is narrative text, not a canonical mission block."
        ),
    )
    .unwrap();
    let mut missing = extract_mission_context(&exact);
    missing.as_object_mut().unwrap().remove("mission");
    let mut extra = extract_mission_context(&exact);
    extra["unexpected"] = json!(true);
    for ctx in [
        missing,
        extra,
        json!({"schema_version": "agent_mission_context_v1"}),
    ] {
        assert!(
            validate_persisted_v1_prompt(&plan, &replace_mission_context(&exact, &ctx)).is_err()
        );
    }
    for (field, rep) in [
        ("run_id", json!(RunId::new().to_string())),
        ("stage_id", json!("different_state")),
        ("agent_id", json!("different_agent")),
        ("permission_profile", json!("BROADER_PROFILE")),
    ] {
        let mut mutated = payload.clone();
        mutated[field] = rep;
        assert!(
            validate_persisted_v1_payload_prompt(&plan, &mutated).is_err(),
            "{field}"
        );
    }
    let with_prompt = |ctx: Value| {
        let mut p = payload.clone();
        p["prompt"] = json!(replace_mission_context(&exact, &ctx));
        p
    };
    let diff = RunId::new().to_string();
    let mut coord_ctx = extract_mission_context(&exact);
    coord_ctx["run_id"] = json!(diff);
    let mut coord = with_prompt(coord_ctx);
    coord["run_id"] = json!(diff);
    assert!(validate_persisted_v1_payload_prompt(&plan, &coord).is_ok());
    assert!(validate_persisted_v1_payload_prompt_with_truth(&plan, &r, &i, &coord).is_err());
    let mut idea_ctx = extract_mission_context(&exact);
    idea_ctx["idea_id"] = json!(IdeaId::new().to_string());
    idea_ctx["mission"]["operator_request_title"] = json!("Different request");
    idea_ctx["mission"]["operator_request_body"] = json!("Different scope");
    assert!(
        validate_persisted_v1_payload_prompt_with_truth(&plan, &r, &i, &with_prompt(idea_ctx))
            .is_err()
    );
    let mut consumer_ctx = extract_mission_context(&exact);
    let consumers = consumer_ctx["assignment"]["consumers"]
        .as_array_mut()
        .unwrap();
    if let Some(c) = consumers.first_mut() {
        let (k, v) = if c["kind"] == "transition" {
            ("when", "true")
        } else {
            ("task", "different_consumer")
        };
        c[k] = json!(v);
    } else {
        consumers.push(
            json!({"kind": "task", "task": "injected_consumer", "agent_id": task.agent.agent_id}),
        );
    }
    assert!(validate_persisted_v1_payload_prompt_with_truth(
        &plan,
        &r,
        &i,
        &with_prompt(consumer_ctx)
    )
    .is_err());
}

#[test]
fn persisted_mediation_copy_validation_rejects_coordinated_frozen_authority_substitution() {
    let mut plan = compile_plan();
    plan.escalation_policies.push(EscalationPolicySnapshot {
        policy_id: "mission_context_test_policy".into(),
        schema_version: "p058_escalation_policy_v1".into(),
        enabled_default: true,
        applies_to_agent_id: Some("code_writer".into()),
        applies_to_backend_profile_id: None,
        applies_to_stage_id: None,
        max_chain_attempts: 2,
        max_chain_wall_clock_seconds: 300,
        triggers: vec!["contract_output_failure".into()],
        tiers: vec![EscalationTierSnapshot {
            tier_id: "lead_mediation".into(),
            kind: "lead_mediation".into(),
            backend_profile_id: None,
            max_attempts: Some(1),
        }],
        policy_hash: "sha256:mission-context-test-policy".into(),
        digest_version: Some("escalation_blocker_digest_v1".into()),
        rollout_override_state: None,
    });
    let lead_state = plan
        .states
        .values()
        .find(|s| s.owner.agent_id == "lead_orchestrator")
        .unwrap();
    let (_, alt) = task_for_agent(&plan, "code_writer");
    let i = idea(
        "Mediation copy authority",
        "Copied mediation must remain bound to durable truth.",
    );
    let (r, now) = (run(&plan, &i, &lead_state.id), Utc::now());
    let conflict = WorkflowConflictRecord {
        conflict_id: "conflict-canonical".into(),
        conflict_fingerprint: "sha256:mission-context-conflict".into(),
        run_id: r.id.to_string(),
        current_state_id: lead_state.id.clone(),
        reason: WorkflowConflictReason::NoDeclarativeTransitionMatched,
        operator_label: "No declarative transition matched".into(),
        status: WorkflowConflictStatus::LeadMediationPending,
        candidate_transition_hash: "sha256:empty".into(),
        lead_agent_id: Some(lead_state.owner.agent_id.clone()),
        mediation_record_id: Some("mediation-conflict-canonical".into()),
        created_at: now,
        updated_at: now,
        diagnostic_redaction_tier: "operator_safe".into(),
        ..crate::test_records::workflow_conflict()
    };
    let mediation = LeadConflictMediationRecord {
        id: "mediation-conflict-canonical".into(),
        run_id: r.id.to_string(),
        conflict_id: conflict.conflict_id.clone(),
        conflict_fingerprint: conflict.conflict_fingerprint.clone(),
        lead_agent_id: lead_state.owner.agent_id.clone(),
        status: LeadMediationStatus::Queued,
        created_at: now,
        updated_at: now,
        ..crate::test_records::lead_mediation()
    };
    let p017 = p017_mediation_copy_truth(&plan, &r, &conflict, &mediation).unwrap();
    let (policy, tier) = plan
        .escalation_policies
        .iter()
        .find_map(|p| {
            p.tiers
                .iter()
                .find(|t| t.kind == "lead_mediation")
                .map(|t| (p, t))
        })
        .unwrap();
    let ledger = EscalationLedger {
        id: "ledger-canonical".into(),
        stage_id: lead_state.id.clone(),
        agent_id: "code_writer".into(),
        policy_id: policy.policy_id.clone(),
        policy_hash: policy.policy_hash.clone(),
        status_raw: "active".into(),
        current_tier_id: Some(tier.tier_id.clone()),
        current_tier_kind_raw: Some(tier.kind.clone()),
        chain_attempt_index: 1,
        trigger_raw: Some("contract_output_failure".into()),
        created_at: now,
        updated_at: now,
        ..crate::test_records::test_escalation_ledger(r.id)
    };
    let p058 = p058_mediation_copy_truth(&plan, &r, &ledger).unwrap();
    for (orig, id, truth) in [
        ("p017_conflict", "conflict-canonical", p017),
        ("p058_lead_mediation", "ledger-canonical", p058),
    ] {
        let can = mediation_v1(
            &plan,
            &r,
            lead_state,
            &lead_state.owner,
            &i,
            orig,
            id,
            "LeadResolutionContract",
        );
        validate_persisted_v1_payload_prompt_with_copy_truth(&plan, &r, &i, &can, Some(&truth))
            .unwrap();
        let sub = mediation_v1(
            &plan,
            &r,
            lead_state,
            &alt.agent,
            &i,
            orig,
            &format!("{id}-substituted"),
            "AlternateLeadResolutionContract",
        );
        assert!(
            validate_persisted_v1_payload_prompt_with_copy_truth(&plan, &r, &i, &sub, Some(&truth))
                .is_err(),
            "{orig}"
        );
    }
}

#[test]
fn dynamic_post_approval_and_mediation_assignments_use_the_common_finalizer() {
    let plan = compile_plan();
    let i = idea(
        "Assignment coverage",
        "Keep every fresh provider prompt on one finalizer.",
    );
    let dyn_state = plan
        .states
        .values()
        .find(|s| s.dynamic_parallel.is_some())
        .unwrap();
    let dyn_agent: ResolvedAgent =
        serde_json::from_str(&plan.dynamic_candidate_bindings[0].resolved_agent_snapshot_json)
            .unwrap();
    assert!(
        dyn_agent.permission_profile.is_some()
            && dyn_agent.skill_ref.is_some()
            && dyn_agent.skill_snapshot_hash.is_some()
    );
    let dyn_task = CompiledTask {
        conditional_inputs: Vec::new(),
        agent: dyn_agent,
        task_name: "dynamic_review_fixture".into(),
        inputs: vec!["proposal_current".into()],
        outputs: vec!["proposal_review_dynamic".into()],
        output_policies: HashMap::new(),
        output_schemas: HashMap::new(),
        parallel: true,
        phase: 0,
        selected_outputs_from: None,
    };
    let dp = finalize_v1(&plan, &i, dyn_state, &dyn_task, "dynamic body");
    assert!(
        dp.contains("\"origin\":\"dynamic_parallel\"")
            && dp.matches("## Mission Context").count() == 1
    );
    let next_phase = dyn_state
        .tasks
        .iter()
        .map(|t| t.phase)
        .filter(|p| *p > dyn_task.phase)
        .min()
        .unwrap();
    let exp_next: Vec<_> = dyn_state
        .tasks
        .iter()
        .filter(|t| t.phase == next_phase)
        .collect();
    let d_cons = extract_mission_context(&dp)["assignment"]["consumers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(d_cons.len(), exp_next.len());
    for t in exp_next {
        assert!(d_cons.iter().any(|c| c["kind"] == "task"
            && c["task"] == t.task_name
            && c["agent_id"] == t.agent.agent_id));
    }
    let (ps, pt) = plan
        .states
        .values()
        .find_map(|s| s.post_approval_tasks.first().map(|t| (s, t)))
        .unwrap();
    assert!(finalize_v1(&plan, &i, ps, pt, "post body").contains("\"origin\":\"static\""));
    let ls = plan
        .states
        .values()
        .find(|s| s.owner.agent_id == "lead_orchestrator")
        .unwrap();
    let mr = run(&plan, &i, &ls.id);
    for orig in ["p017_conflict", "p058_lead_mediation"] {
        let p = finalize_mediation_prompt_v1(
            &plan,
            &mr,
            ls,
            &ls.owner,
            &i,
            orig,
            "conflict-or-ledger-id",
            "LeadResolutionContract",
            "mediate the frozen evidence",
        )
        .unwrap();
        assert!(
            p.contains(&format!("\"origin\":\"{orig}\""))
                && p.contains("\"kind\":\"mediation\"")
                && p.matches("## Mission Context").count() == 1
        );
    }
}

#[test]
fn active_catalog_preserves_procedure_kinds_and_does_not_duplicate_bundle_body_in_prompts() {
    let plan = compile_plan();
    let mut kinds = BTreeSet::new();
    for s in plan.states.values() {
        for a in std::iter::once(&s.owner).chain(
            s.tasks
                .iter()
                .chain(&s.post_approval_tasks)
                .map(|t| &t.agent),
        ) {
            kinds.insert(
                a.resolved_skill
                    .as_ref()
                    .map(|s| &*s.skill_type)
                    .unwrap_or("none"),
            );
            if matches!(
                a.skill_ref.as_deref(),
                Some(
                    "proposal_review_router_skill"
                        | "code_writer_core"
                        | "proposal_implementation_audit"
                        | "security_checker_core"
                        | "prepush_review_core"
                )
            ) {
                let skill = a.resolved_skill.as_ref().unwrap();
                assert_eq!(skill.skill_type, "external");
                assert!(!a
                    .prompt
                    .as_deref()
                    .unwrap_or_default()
                    .contains(&skill.injected_content));
            }
        }
    }
    assert!(["external", "inline", "builtin"]
        .into_iter()
        .all(|k| kinds.contains(k)));
    let (state, task) = task_for_agent(&plan, "code_writer");
    let mut no_skill = task.clone();
    (
        no_skill.agent.skill_ref,
        no_skill.agent.skill_role,
        no_skill.agent.skill_snapshot_hash,
        no_skill.agent.resolved_skill,
    ) = (None, None, None, None);
    let prompt = finalize_v1(
        &plan,
        &idea("No skill", "Exercise the closed none arm."),
        state,
        &no_skill,
        "body",
    );
    assert!(prompt.contains("\"procedure\":{\"kind\":\"none\"}"));
}

#[test]
fn run_preflight_enforces_exact_idea_bound_without_writes() {
    let plan = compile_plan();
    preflight_run_mission_context(
        &plan,
        RunId::new(),
        &idea("", &"x".repeat(MAX_IDEA_CONTEXT_BYTES)),
    )
    .unwrap();
    assert!(preflight_run_mission_context(
        &plan,
        RunId::new(),
        &idea("", &"x".repeat(MAX_IDEA_CONTEXT_BYTES + 1))
    )
    .unwrap_err()
    .to_string()
    .contains("mission_context_input_too_large"));
}

async fn test_pool() -> PgPool {
    let pool = crate::pg_fixture::open("")
        .await
        .expect("in-memory pool should open");
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("shared test writer should register");
    pool
}

const MATRIX_PROFILES: [(&str, &str); 10] = [
    ("codex_orchestrator_high", "gpt-6.1-sol"),
    ("codex_architect_high", "gpt-6.1-sol"),
    ("codex_audit_high", "gpt-6.1-sol"),
    ("codex_writer_high", "gpt-6.1-sol"),
    ("codex_builder_high", "gpt-6.1-sol"),
    ("codex_orchestrator_acp", "gpt-6.1-sol"),
    ("codex_ops_low", "gpt-6-luna"),
    ("astra_orchestrator_critical", "gpt-6-astra"),
    ("astra_audit_critical", "gpt-6-astra"),
    ("astra_builder_critical", "gpt-6-astra"),
];

fn start_run_catalog(lead_prompt: &str) -> String {
    use std::fmt::Write;
    let mut cat = String::from("schema_version: 1\npermission_profiles:\n  ORCH: {}\ncontracts:\n  LeadResolutionContract:\n    format: json\n    required_fields: [resolution_mode]\nbackend_profiles:\n");
    for (p, m) in MATRIX_PROFILES {
        writeln!(
            cat,
            "  {p}:\n    provider: codex_acp\n    model: {m}\n    effort: high"
        )
        .unwrap();
    }
    writeln!(cat, "agents:\n  - id: lead\n    system_role: lead\n    backend_profile: codex_orchestrator_high\n    permission_profile: ORCH\n    lead_resolution_contract: LeadResolutionContract\n    prompt: {lead_prompt}").unwrap();
    cat
}

fn start_run_fixture(root: &Path, idea_id: IdeaId) -> Command {
    let (wf, cat) = (root.join("workflow.yaml"), root.join("catalog.yaml"));
    std::fs::write(&wf, "workflow:\n  id: mission-start-test\n  family: mission_start_test\ninitial_state: done\nstates:\n  done:\n    label: Done\n    type: end\n    owner: lead\n").unwrap();
    std::fs::write(&cat, start_run_catalog("Lead the run.")).unwrap();
    std::fs::copy(
        repository_root().join("examples/agents/codex-model-variant-matrix.v1.json"),
        root.join("codex-model-variant-matrix.v1.json"),
    )
    .unwrap();
    Command::StartRun(StartRunCmd {
        idea_id,
        workflow_id: "mission-start-test".into(),
        workflow_title: "Mission start test".into(),
        workspace_root: root.to_string_lossy().into(),
        artifact_root: root.join("artifacts").to_string_lossy().into(),
        delivery_configuration_json: None,
        workflow_yaml_path: wf.to_string_lossy().into(),
        agent_catalog_yaml_path: cat.to_string_lossy().into(),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    })
}

fn matrix_bridge_start_run_fixture(root: &Path, idea_id: IdeaId) -> Command {
    use std::fmt::Write;
    let cmd = start_run_fixture(root, idea_id);
    let rows = [
        (
            "lead",
            "Orchestrate",
            "codex_orchestrator_high",
            "Orchestrate the test.",
        ),
        (
            "architect",
            "Architect",
            "codex_architect_high",
            "Architect the test.",
        ),
        ("auditor", "Audit", "codex_audit_high", "Audit the test."),
        ("writer", "Write", "codex_writer_high", "Write the test."),
        ("builder", "Build", "codex_builder_high", "Build the test."),
        (
            "routine_orchestrator",
            "Coordinate",
            "codex_orchestrator_acp",
            "Coordinate the test.",
        ),
        ("operator", "Operate", "codex_ops_low", "Operate the test."),
        (
            "critical_orchestrator",
            "Critical coordination",
            "astra_orchestrator_critical",
            "Coordinate the critical test.",
        ),
        (
            "critical_auditor",
            "Critical audit",
            "astra_audit_critical",
            "Audit the critical test.",
        ),
        (
            "critical_builder",
            "Critical build",
            "astra_builder_critical",
            "Build the critical test.",
        ),
    ];
    let mut wf = String::from("workflow:\n  id: codex-variant-production-bridge\n  family: codex_variant_production_bridge\ninitial_state: work\nstates:\n  work:\n    label: Work\n    owner: lead\n    run:\n      parallel:\n");
    let mut cat = start_run_catalog("Orchestrate the test.");
    for (idx, (id, task, profile, prompt)) in rows.into_iter().enumerate() {
        writeln!(wf, "        - agent: {id}\n          task: {task}").unwrap();
        if idx > 0 {
            writeln!(cat, "  - id: {id}\n    backend_profile: {profile}\n    permission_profile: ORCH\n    prompt: {prompt}").unwrap();
        }
    }
    std::fs::write(root.join("workflow.yaml"), wf).unwrap();
    std::fs::write(root.join("catalog.yaml"), cat).unwrap();
    cmd
}

#[tokio::test]
async fn production_start_run_rejects_matrix_drift_before_any_run_stage_or_work_write() {
    let pool = test_pool().await;
    let handler = CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(32),
        WorkQueue::new(pool.clone()),
    );
    for (profile_id, _) in MATRIX_PROFILES {
        for (field, rep) in [
            ("model", "gpt-5.6"),
            ("effort", "medium"),
            ("provider", "codex"),
        ] {
            assert_start_run_catalog_mutation_is_write_free(
                &pool,
                &handler,
                &format!("{profile_id}.{field}"),
                |profiles| {
                    profiles
                        .get_mut(serde_yaml::Value::String(profile_id.into()))
                        .and_then(serde_yaml::Value::as_mapping_mut)
                        .unwrap()
                        .insert(
                            serde_yaml::Value::String(field.into()),
                            serde_yaml::Value::String(rep.into()),
                        );
                },
            )
            .await;
        }
        assert_start_run_catalog_mutation_is_write_free(
            &pool,
            &handler,
            &format!("missing {profile_id}"),
            |profiles| {
                profiles.remove(serde_yaml::Value::String(profile_id.into()));
            },
        )
        .await;
    }
    assert_start_run_catalog_mutation_is_write_free(
        &pool,
        &handler,
        "extra Codex profile",
        |profiles| {
            let extra = profiles
                .get(serde_yaml::Value::String("codex_builder_high".into()))
                .unwrap()
                .clone();
            profiles.insert(serde_yaml::Value::String("codex_extra".into()), extra);
        },
    )
    .await;
    assert_start_run_catalog_text_mutation_is_write_free(
        &pool,
        &handler,
        "duplicate root key",
        |c| format!("{c}schema_version: 1\n"),
    )
    .await;
    assert_start_run_catalog_text_mutation_is_write_free(
        &pool,
        &handler,
        "duplicate nested key",
        |c| {
            c.replacen(
                "    model: gpt-6.1-sol\n    effort: high",
                "    model: gpt-6.1-sol\n    model: gpt-6-luna\n    effort: high",
                1,
            )
        },
    )
    .await;
}

async fn assert_start_run_catalog_mutation_is_write_free(
    pool: &PgPool,
    handler: &CommandHandler,
    case: &str,
    mutate: impl FnOnce(&mut serde_yaml::Mapping),
) {
    assert_start_run_catalog_text_mutation_is_write_free(pool, handler, case, |text| {
        let mut cat: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
        mutate(
            cat.get_mut("backend_profiles")
                .and_then(serde_yaml::Value::as_mapping_mut)
                .unwrap(),
        );
        serde_yaml::to_string(&cat).unwrap()
    })
    .await;
}

async fn assert_start_run_catalog_text_mutation_is_write_free(
    pool: &PgPool,
    handler: &CommandHandler,
    case: &str,
    mutate: impl FnOnce(String) -> String,
) {
    let root = tempfile::tempdir().unwrap();
    let valid = idea(
        &format!("Matrix admission {case}"),
        "Reject drift before writes.",
    );
    ideas::insert(pool, &valid).await.unwrap();
    let cmd = start_run_fixture(root.path(), valid.id);
    let path = root.path().join("catalog.yaml");
    std::fs::write(&path, mutate(std::fs::read_to_string(&path).unwrap())).unwrap();
    let err = handler
        .handle(cmd, caller())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("codex_model_variant_matrix_v1") || err.contains("duplicate YAML mapping key"),
        "{case}: {err}"
    );
    assert_eq!(
        pg_test_support::scalar!(i64; pool, "SELECT COUNT(*) FROM runs"),
        0,
        "{case}"
    );
    assert_eq!(
        pg_test_support::scalar!(i64; pool, "SELECT COUNT(*) FROM stage_executions"),
        0,
        "{case}"
    );
    assert_eq!(
        pg_test_support::scalar!(i64; pool, "SELECT COUNT(*) FROM work_items"),
        0,
        "{case}"
    );
}

#[tokio::test]
async fn production_start_run_rejects_missing_or_oversized_idea_before_run_and_work_insert() {
    let pool = test_pool().await;
    let handler = CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(32),
        WorkQueue::new(pool.clone()),
    );
    let root = tempfile::tempdir().unwrap();
    let oversized = idea("", &"x".repeat(MAX_IDEA_CONTEXT_BYTES + 1));
    ideas::insert(&pool, &oversized).await.unwrap();
    for (id, needle) in [
        (oversized.id, "mission_context_input_too_large"),
        (IdeaId::new(), "not found"),
    ] {
        let err = handler
            .handle(start_run_fixture(root.path(), id), caller())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains(needle), "expected {needle} in {err}");
        assert!(runs::list_by_idea(&pool, id).await.unwrap().is_empty());
    }
    assert_eq!(
        pg_test_support::scalar!(i64; &pool, "SELECT COUNT(*) FROM work_items"),
        0
    );
}

#[cfg(unix)]
#[tokio::test]
// boundary-no-op: model fixture coverage only; runtime authorization is unchanged.
async fn production_codex_variant_bridge_serializes_all_admitted_rows() {
    use acp::adapters::{
        codex::CodexAdapter, AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard,
    };
    use acp::AcpRuntimeManager;
    use std::os::unix::fs::PermissionsExt;
    let (pool, workspace, peer) = (
        test_pool().await,
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let ws_root = std::fs::canonicalize(workspace.path()).unwrap();
    let (observed_path, script) = (
        peer.path().join("observed.ndjson"),
        peer.path().join("codex_variant_peer.py"),
    );
    std::fs::write(&script, format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys
observed = pathlib.Path({observed_path:?})
def send(v): sys.stdout.write(json.dumps(v) + '\n'); sys.stdout.flush()
def recv(): line = sys.stdin.readline(); return json.loads(line) if line else None
m = recv(); send({{"jsonrpc":"2.0","id":m["id"],"result":{{"protocolVersion":1}}}})
m = recv()
if m is None or m.get("method") != "session/new": sys.exit(2)
model, sid = m.get("params", {{}}).get("model"), "codex-variant-" + str(m["id"])
send({{"jsonrpc":"2.0","id":m["id"],"result":{{"sessionId":sid,"configOptions":[{{"id":"reasoning_effort","name":"Reasoning effort","options":[{{"value":"provider-substitute","name":"max"}},{{"value":"other","name":"Maximum"}}]}}]}}}})
m = recv()
if m is None or m.get("method") != "session/set_config_option": sys.exit(3)
with observed.open("a") as out: out.write(json.dumps({{"model":model,"config":m.get("params",{{}})}}) + "\n")
send({{"jsonrpc":"2.0","id":m["id"],"result":{{}}}})
m = recv()
if m is None or m.get("method") != "session/prompt": sys.exit(4)
send({{"jsonrpc":"2.0","id":m["id"],"result":{{"stopReason":"end_turn","sessionId":sid}}}})
"#, observed_path = observed_path.to_string_lossy()
    )).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    struct ScriptedCodexAdapter {
        inner: CodexAdapter,
        script: String,
    }
    #[async_trait::async_trait]
    impl AcpAdapter for ScriptedCodexAdapter {
        fn provider_name(&self) -> &str {
            "codex"
        }
        fn prepare_launch_spec(
            &self,
            _: &acp::ExecutionRequest,
            _: &mut LaunchResourceGuard,
        ) -> anyhow::Result<AcpLaunchSpec> {
            Ok(AcpLaunchSpec::new(&self.script))
        }
        fn prepare_session_new_spec(
            &self,
            req: &acp::ExecutionRequest,
        ) -> anyhow::Result<AcpSessionNewSpec> {
            self.inner.prepare_session_new_spec(req)
        }
    }
    let i = idea(
        "Codex variant production bridge",
        "Carry all admitted assignments through the standard queue.",
    );
    ideas::insert(&pool, &i).await.unwrap();
    let (wq, events) = (WorkQueue::new(pool.clone()), event_bus::new_bus(64));
    let handler = CommandHandler::new(pool.clone(), events.clone(), wq.clone());
    let CommandResult::RunStarted { run_id } = handler
        .handle(matrix_bridge_start_run_fixture(&ws_root, i.id), caller())
        .await
        .unwrap()
        .result
    else {
        panic!("unexpected StartRun")
    };
    let adapter = std::sync::Arc::new(ScriptedCodexAdapter {
        inner: CodexAdapter::new_with_binary(script.to_string_lossy()),
        script: script.to_string_lossy().into(),
    }) as std::sync::Arc<dyn AcpAdapter>;
    let runtime = std::sync::Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter]));
    let orch = std::sync::Arc::new(Orchestrator::new(pool.clone(), events.clone(), wq.clone()));
    orch.advance_run(run_id).await.unwrap();
    let executor = BackgroundExecutor::new(pool.clone(), wq.clone(), orch, runtime, events);
    let items: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|it| it.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(items.len(), 10, "must enqueue all ten rows");
    let mut queued: Vec<_> = items
        .iter()
        .map(|it| {
            let d: Value = serde_json::from_slice(it.payload_json.as_bytes()).unwrap();
            let s = |k| d[k].as_str().unwrap().to_string();
            (
                s("backend_profile_id"),
                s("provider"),
                s("model"),
                s("effort"),
            )
        })
        .collect();
    queued.sort();
    let mut exp_q: Vec<_> = MATRIX_PROFILES
        .iter()
        .map(|(p, m)| (p.to_string(), "codex".into(), m.to_string(), "high".into()))
        .collect();
    exp_q.sort();
    assert_eq!(queued, exp_q);
    // Production queue selection deliberately applies a one-second window for legacy precision.
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    for _ in 0..items.len() * 4 {
        if std::fs::read_to_string(&observed_path)
            .unwrap_or_default()
            .lines()
            .count()
            == exp_q.len()
        {
            break;
        }
        let ok = match executor.process_next_item().await {
            Ok(p) => p,
            Err(e) if e.to_string().contains("valid required outputs") => true,
            Err(e) => panic!("production bridge failed before ACP observation: {e:#}"),
        };
        if !ok {
            let ws: Vec<_> = work_items::list_by_run(&pool, run_id)
                .await
                .unwrap()
                .into_iter()
                .map(|it| format!("{}:{}", it.kind, it.status))
                .collect();
            let ag = sqlx::query_as::<_, (String, String)>("SELECT ae.agent_id, ae.status FROM agent_executions ae JOIN stage_executions se ON se.id = ae.stage_execution_id WHERE se.run_id = $1 ORDER BY ae.agent_id")
                .bind(run_id.to_string()).fetch_all(&pool).await.unwrap();
            panic!("production queue stopped early: work={ws:?} agents={ag:?}");
        }
    }
    let mut observed: Vec<_> = std::fs::read_to_string(&observed_path)
        .unwrap()
        .lines()
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["config"]["configId"], "reasoning_effort");
            assert!(v["config"]["sessionId"].as_str().is_some());
            (
                v["model"].as_str().unwrap().to_string(),
                v["config"]["value"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    observed.sort();
    let mut exp_o: Vec<_> = MATRIX_PROFILES
        .iter()
        .map(|(_, m)| (m.to_string(), "high".into()))
        .collect();
    exp_o.sort();
    assert_eq!(observed, exp_o);
}

fn clear_snapshots(run: &mut Run) {
    (
        run.workflow_snapshot_json,
        run.workflow_snapshot_hash,
        run.catalog_snapshot_json,
        run.catalog_snapshot_hash,
    ) = (None, None, None, None);
}

#[test]
fn persisted_snapshot_quartet_fails_closed_on_hash_mismatch_or_partial_presence() {
    let plan = compile_plan();
    let mut p = run(
        &plan,
        &idea("Snapshot test", "Use only frozen bytes."),
        "state_0_idea_submitted",
    );
    p.catalog_snapshot_hash = Some("0".repeat(64));
    assert!(compile_run_plan_for_run(&p)
        .unwrap_err()
        .to_string()
        .contains("stored snapshot digest mismatch"));
    p.catalog_snapshot_hash = None;
    assert!(compile_run_plan_for_run(&p)
        .unwrap_err()
        .to_string()
        .contains("complete JSON/hash quartet"));
}

#[test]
fn persisted_snapshot_quartet_exhausts_all_presence_states_and_never_falls_back() {
    let plan = compile_plan();
    let base = run(
        &plan,
        &idea("Snapshot matrix", "Use authenticated bytes only."),
        "state_0_idea_submitted",
    );
    for mask in 0u8..16 {
        let mut p = base.clone();
        p.workflow_snapshot_json = (mask & 1 != 0).then(|| plan.workflow_snapshot_json.clone());
        p.workflow_snapshot_hash = (mask & 2 != 0).then(|| plan.workflow_snapshot_hash.clone());
        p.catalog_snapshot_json = (mask & 4 != 0).then(|| plan.catalog_snapshot_json.clone());
        p.catalog_snapshot_hash = (mask & 8 != 0).then(|| plan.catalog_snapshot_hash.clone());
        match mask {
            0 => assert!(
                compile_run_plan_for_run(&p).unwrap().is_none(),
                "all-absent legacy state"
            ),
            15 => assert!(
                compile_run_plan_for_run(&p).unwrap().is_some(),
                "complete quartet"
            ),
            _ => {
                p.workflow_yaml_path = Some("/must/not/be-read/workflow.yaml".into());
                p.agent_catalog_yaml_path = Some("/must/not/be-read/catalog.yaml".into());
                assert!(
                    compile_run_plan_for_run(&p)
                        .unwrap_err()
                        .to_string()
                        .contains("complete JSON/hash quartet"),
                    "mask {mask:04b}"
                );
            }
        }
    }
    let mut malformed = base;
    malformed.workflow_snapshot_json = Some("{".into());
    malformed.workflow_snapshot_hash = Some(format!("{:x}", Sha256::digest(b"{")));
    let err = compile_run_plan_for_run(&malformed)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("snapshot") || err.contains("JSON") || err.contains("EOF"),
        "{err}"
    );
}

#[test]
fn persisted_snapshot_quartet_all_absent_uses_valid_mutable_live_paths() {
    let (root, temp) = (repository_root(), tempfile::tempdir().unwrap());
    let mutable_wf = temp.path().join("workflow.yaml");
    let orig = std::fs::read_to_string(root.join("examples/workflows/full-mvp-live.yaml")).unwrap();
    std::fs::write(&mutable_wf, &orig).unwrap();
    let mut p = run(
        &compile_plan(),
        &idea("Legacy mutable paths", "Compatibility proof"),
        "state_1_idea_received",
    );
    clear_snapshots(&mut p);
    p.workflow_yaml_path = Some(mutable_wf.to_string_lossy().into());
    p.agent_catalog_yaml_path = Some(
        root.join("examples/agents/agents.yaml")
            .to_string_lossy()
            .into(),
    );
    assert_eq!(
        compile_run_plan_for_run(&p).unwrap().unwrap().states["state_1_idea_received"].label,
        "Idea received"
    );
    std::fs::write(
        &mutable_wf,
        orig.replacen("label: Idea received", "label: Mutable idea received", 1),
    )
    .unwrap();
    assert_eq!(
        compile_run_plan_for_run(&p).unwrap().unwrap().states["state_1_idea_received"].label,
        "Mutable idea received"
    );
}

#[test]
fn persisted_snapshot_quartet_replays_historical_generic_and_custom_tuples() {
    let (root, temp) = (
        repository_root(),
        tempfile::tempdir_in(&repository_root()).unwrap(),
    );
    let (wf_path, cat_path) = (
        temp.path().join("workflow.yaml"),
        temp.path().join("agents.yaml"),
    );
    std::fs::copy(root.join("examples/workflows/full-mvp-live.yaml"), &wf_path).unwrap();
    let mut cat = std::fs::read_to_string(root.join("examples/agents/agents.yaml")).unwrap();
    for (profile, model, effort) in [
        ("codex_orchestrator_high", "gpt-5.6", "custom-effort"),
        ("codex_audit_high", "custom-model", "ultra"),
        ("codex_writer_high", "gpt-6-sol", "high"),
    ] {
        cat = cat.replacen(
            &format!(
                "  {profile}:\n    provider: codex_acp\n    model: gpt-6.1-sol\n    effort: high"
            ),
            &format!(
                "  {profile}:\n    provider: codex_acp\n    model: {model}\n    effort: {effort}"
            ),
            1,
        );
    }
    std::fs::write(&cat_path, cat).unwrap();
    for skill in [
        "code-implementation",
        "implementation-audit",
        "prepush-review",
        "proposal-review-router",
        "security-review",
    ] {
        let dest = temp.path().join("skills").join(skill);
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::copy(
            root.join("examples/agents/skills")
                .join(skill)
                .join("SKILL.md"),
            dest.join("SKILL.md"),
        )
        .unwrap();
    }
    let hist =
        workflow::compiler::compile(wf_path.to_str().unwrap(), cat_path.to_str().unwrap()).unwrap();
    assert_eq!(
        hist.states["state_2_proposal_drafted"]
            .owner
            .model
            .as_deref(),
        Some("gpt-6-sol")
    );
    let mut p = run(
        &hist,
        &idea("Historical quartet", "Replay authenticated tuples"),
        "state_1_idea_received",
    );
    p.workflow_yaml_path = Some(wf_path.to_string_lossy().into());
    p.agent_catalog_yaml_path = Some(cat_path.to_string_lossy().into());
    std::fs::write(&wf_path, "not: valid: yaml").unwrap();
    std::fs::write(&cat_path, "not: valid: yaml").unwrap();
    let replayed = compile_run_plan_for_run(&p).unwrap().unwrap();
    assert_eq!(replayed.workflow_snapshot_json, hist.workflow_snapshot_json);
    assert_eq!(replayed.catalog_snapshot_json, hist.catalog_snapshot_json);
    assert_eq!(replayed.workflow_snapshot_hash, hist.workflow_snapshot_hash);
    assert_eq!(replayed.catalog_snapshot_hash, hist.catalog_snapshot_hash);
    let tuples: Vec<_> = replayed
        .states
        .values()
        .flat_map(|s| std::iter::once(&s.owner).chain(s.tasks.iter().map(|t| &t.agent)))
        .map(|a| (a.model.as_deref(), a.effort.as_deref()))
        .collect();
    for exp in [
        (Some("gpt-5.6"), Some("custom-effort")),
        (Some("custom-model"), Some("ultra")),
        (Some("gpt-6-sol"), Some("high")),
    ] {
        assert!(tuples.contains(&exp), "{tuples:?}");
    }
    p.catalog_snapshot_hash = Some("0".repeat(64));
    assert!(compile_run_plan_for_run(&p)
        .unwrap_err()
        .to_string()
        .contains("stored snapshot digest mismatch"));
}

#[test]
fn legacy_prompt_validation_preserves_pre_v1_bytes_exactly() {
    let mut plan = compile_plan();
    plan.mission_context_version = None;
    let legacy = "legacy prompt bytes\nwithout a mission block";
    validate_persisted_v1_prompt(&plan, legacy).unwrap();
    let payload = json!({"prompt": legacy});
    validate_persisted_v1_payload_prompt(&plan, &payload).unwrap();
    assert_eq!(payload["prompt"], legacy);
}

#[test]
fn legacy_flat_producer_rejects_workflow_or_snapshot_backed_runs() {
    let mut legacy = run(
        &compile_plan(),
        &idea("Legacy boundary", "Keep V1 out of flat orchestration."),
        "legacy",
    );
    clear_snapshots(&mut legacy);
    validate_legacy_flat_invoke_agent(&legacy).unwrap();
    legacy.workflow_yaml_path = Some("workflow.yaml".into());
    assert!(validate_legacy_flat_invoke_agent(&legacy).is_err());
    legacy.workflow_yaml_path = None;
    legacy.catalog_snapshot_json = Some("{}".into());
    assert!(validate_legacy_flat_invoke_agent(&legacy).is_err());
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
