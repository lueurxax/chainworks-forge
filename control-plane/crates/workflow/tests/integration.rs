use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use workflow::catalog::{AgentEntry, RoutingMetadataYaml};
use workflow::compiler;
use workflow::plan::{
    CompiledDynamicParallel, CompiledSystemTask, LegacyBroadDiscoveryPolicy, OutputReusePolicy,
    RunPlan,
};

static TEMP_FIXTURE_COUNTER: AtomicUsize = AtomicUsize::new(0);

const CORE_REVIEWERS: [&str; 7] = [
    "proposal_reviewer_macos",
    "proposal_reviewer_apple_architect",
    "proposal_reviewer_rust_architect",
    "proposal_reviewer_reliability",
    "proposal_reviewer_security",
    "proposal_reviewer_api_contract",
    "proposal_reviewer_observability_rollout",
];

fn example_path(rel: &str) -> String {
    format!("{}/../../../examples/{rel}", env!("CARGO_MANIFEST_DIR"))
}

fn compile_example(wf_name: &str) -> RunPlan {
    let wf = example_path(&format!("workflows/{wf_name}"));
    compiler::compile(&wf, &example_path("agents/agents.yaml")).expect("should compile plan")
}

fn write_temp_fixture(filename: &str, content: &str) -> String {
    let id = TEMP_FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("workflow_contract_slice_{}_{id}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    fs::create_dir_all(&dir).expect("create temp fixture dir");
    let path = PathBuf::from(&dir).join(filename);
    fs::write(&path, content).expect("write temp fixture");
    path.to_string_lossy().into_owned()
}

fn yaml_key(s: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(s.to_string())
}

fn catalog_with_default_system_lead(catalog_yaml: &str) -> String {
    let mut cat: serde_yaml::Value = serde_yaml::from_str(catalog_yaml).expect("parse catalog");
    let map = cat.as_mapping_mut().expect("catalog mapping");
    fn ensure_map<'a>(m: &'a mut serde_yaml::Mapping, key: &str) -> &'a mut serde_yaml::Mapping {
        m.entry(yaml_key(key))
            .or_insert_with(|| serde_yaml::Value::Mapping(Default::default()))
            .as_mapping_mut()
            .expect("nested mapping")
    }
    ensure_map(map, "permission_profiles")
        .entry(yaml_key("ORCH"))
        .or_insert_with(|| serde_yaml::from_str("{}").unwrap());
    let contracts = ensure_map(map, "contracts");
    for (name, yaml) in [
        ("LeadResolutionContract", "{format: json, required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]}"),
        ("proposal_review_v1", "{format: json, required_fields: [agent_id, verdict]}"),
        ("implementation_review_summary_v1", "{format: json, required_fields: [status]}"),
    ] {
        contracts.entry(yaml_key(name)).or_insert_with(|| serde_yaml::from_str(yaml).unwrap());
    }
    if let Some(agents) = cat.get_mut("agents").and_then(|v| v.as_sequence_mut()) {
        let is_lead =
            |a: &serde_yaml::Value| a.get("system_role").and_then(|r| r.as_str()) == Some("lead");
        let idx = agents.iter().position(is_lead).unwrap_or(0);
        if let Some(lead) = agents.get_mut(idx).and_then(|a| a.as_mapping_mut()) {
            for (k, v) in [
                ("system_role", "lead"),
                ("permission_profile", "ORCH"),
                ("lead_resolution_contract", "LeadResolutionContract"),
            ] {
                lead.entry(yaml_key(k)).or_insert_with(|| yaml_key(v));
            }
        }
    }
    serde_yaml::to_string(&cat).expect("serialize test catalog")
}

fn compile_raw(wf_yaml: &str, cat_yaml: &str) -> anyhow::Result<RunPlan> {
    let wf = if wf_yaml.lines().any(|l| l.starts_with("workflow:")) {
        wf_yaml.to_string()
    } else {
        format!("workflow:\n  id: contract-fixture\n  family: contract_fixture\n{wf_yaml}")
    };
    let wfp = write_temp_fixture("workflow.yaml", &wf);
    let catp = write_temp_fixture("catalog.yaml", cat_yaml);
    compiler::compile(&wfp, &catp)
}

fn compile_res(wf: &str, cat: &str) -> anyhow::Result<RunPlan> {
    compile_raw(wf, &catalog_with_default_system_lead(cat))
}

fn compile_ok(wf: &str, cat: &str) -> RunPlan {
    compile_res(wf, cat).expect("should compile plan")
}

fn compile_err(wf: &str, cat: &str) -> String {
    compile_res(wf, cat)
        .expect_err("should fail compile")
        .to_string()
}

fn assert_has(haystack: &str, needles: &[&str]) {
    for &n in needles {
        assert!(haystack.contains(n), "missing {n:?} in: {haystack}");
    }
}

fn find_agent<'a>(agents: &'a [AgentEntry], id: &str) -> &'a AgentEntry {
    agents
        .iter()
        .find(|a| a.id == id)
        .unwrap_or_else(|| panic!("missing {id}"))
}

fn routing<'a>(agents: &'a [AgentEntry], id: &str) -> &'a RoutingMetadataYaml {
    find_agent(agents, id).routing.as_ref().unwrap()
}

fn assert_router_dp(sys: &CompiledSystemTask, dp: &CompiledDynamicParallel) {
    assert_eq!(sys.task_type, "proposal_review_router");
    assert_eq!(sys.executor_mode, "system.routing");
    assert_eq!(dp.selector_artifact, "agent_selection_plan_v1");
    assert_eq!(dp.output_contract, "proposal_review_v1");
}

fn assert_p051_shim(extra_state: &str, extra_agent: &str) {
    let plan = compile_ok(
        &end_wf("builder", extra_state),
        &builder_cat("", "", extra_agent),
    );
    let a = &plan.states["start"].owner;
    assert!(a.xcode_shim_injection_signal && a.requires_xcode_host_execution);
}

fn assert_p051_err(extra_state: &str, extra_agent: &str, needles: &[&str]) {
    let err = compile_err(
        &end_wf("builder", extra_state),
        &builder_cat("", "", extra_agent),
    );
    assert_has(&err, needles);
}

fn two_state_wf(owner: &str) -> String {
    format!("initial_state: start\nstates:\n  start:\n    label: Start\n    type: start\n    owner: {owner}\n    transitions:\n      - {{to: done, when: 'true'}}\n  done:\n    label: Done\n    type: end\n    owner: {owner}\n")
}

fn start_wf(owner: &str, top: &str, state: &str) -> String {
    format!("{top}initial_state: start\nstates:\n  start:\n    label: Start\n    owner: {owner}\n{state}")
}

fn end_wf(owner: &str, state: &str) -> String {
    start_wf(owner, "", &format!("    type: end\n{state}"))
}

fn builder_cat(prof: &str, top: &str, agent: &str) -> String {
    format!("backend_profiles:\n  builder_profile:\n    provider: codex_acp\n    model: gpt-5.4\n{prof}{top}agents:\n  - id: builder\n    backend_profile: builder_profile\n{agent}")
}

fn reviewer_cat(prov: &str, top: &str, agent: &str) -> String {
    format!("backend_profiles:\n  review_profile:\n    provider: {prov}\n{top}agents:\n  - id: reviewer\n    backend_profile: review_profile\n{agent}")
}

fn steward_wf(top: &str, stype: &str, state: &str) -> String {
    format!("workflow:\n  id: steward-workflow\n  family: mvp_live\n  risk_class: high\n  stack: swiftui\n{top}initial_state: start\nstates:\n  start:\n    label: Start\n    type: {stype}\n    owner: steward\n{state}")
}

fn steward_cat(agent: &str) -> String {
    format!("backend_profiles:\n  steward_profile: {{provider: claude, model: steward-model}}\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract:\n    format: json\n    required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]\nagents:\n  - id: steward\n    backend_profile: steward_profile\n    permission_profile: ORCH\n    lead_resolution_contract: LeadResolutionContract\n{agent}    prompt: observe\n")
}

fn p060_wf(id: &str, label: &str, extra: &str) -> String {
    format!("workflow:\n  id: {id}\n  family: test\n  stack: rust\ninitial_state: s1\nstates:\n  s1:\n    label: {label}\n    type: start\n    owner: lead\n{extra}    transitions:\n      - {{to: s2, when: 'true'}}\n  s2:\n    label: End\n    type: end\n    owner: lead\n")
}

fn p060_cat(extra: &str) -> String {
    format!("schema_version: 1\nbackend_profiles:\n  claude_opus: {{provider: claude_acp, model: claude-opus-4-6}}\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: claude_opus, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, prompt: Orchestrate}}\n{extra}")
}

#[test]
fn p117_transport_is_frozen_and_legacy_snapshots_keep_the_file_contract() {
    let wf_p = example_path("workflows/full-mvp-live.yaml");
    let cat_p = example_path("agents/agents.yaml");
    let mut def: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(wf_p).unwrap()).unwrap();
    let mut compile_t = |transport: Option<&str>| {
        let exec = def["workflow"]["execution"].as_mapping_mut().unwrap();
        let key = yaml_key("artifact_transport");
        match transport {
            Some(v) => {
                exec.insert(key, yaml_key(v));
            }
            None => {
                exec.remove(&key);
            }
        }
        let p = write_temp_fixture("workflow.yaml", &serde_yaml::to_string(&def).unwrap());
        compiler::compile(&p, &cat_p)
    };
    let api = compile_t(Some("versioned_api")).unwrap();
    assert!(api.versioned_outputs);
    for stock in [None, Some("files")] {
        assert!(!compile_t(stock).unwrap().versioned_outputs);
    }
    assert_has(
        &compile_t(Some("misspelled")).unwrap_err().to_string(),
        &["artifact_transport"],
    );
    let mut old = serde_json::to_value(api).unwrap();
    old.as_object_mut().unwrap().remove("versioned_outputs");
    assert!(
        !serde_json::from_value::<RunPlan>(old)
            .unwrap()
            .versioned_outputs
    );
}

#[test]
fn test_parse_full_mvp_live_workflow() {
    let wf = workflow::definition::load(&example_path("workflows/full-mvp-live.yaml")).unwrap();
    assert_eq!(wf.initial_state, "state_1_idea_received");
    assert_eq!(wf.states.len(), 22);
    let s1 = &wf.states["state_1_idea_received"];
    assert!(s1.is_start() && s1.owner == "lead_orchestrator");
    assert!(wf.states["state_3_initial_proposal_approval"].is_manual_gate());
    assert!(wf.states["state_12_workflow_complete"].is_end());

    let run = wf.states["state_4_proposal_reviewed"].run.as_ref().unwrap();
    let sys = run.system_task.as_ref().unwrap();
    assert_eq!(sys.task_type, "proposal_review_router");
    assert_eq!(sys.executor_mode, "system.routing");
    let dp = run.dynamic_parallel.as_ref().unwrap();
    assert_eq!(dp.selector_artifact, "agent_selection_plan_v1");
    assert_eq!(dp.output_contract, "proposal_review_v1");
    let so = run.then.as_ref().unwrap()[0]
        .selected_outputs_from
        .as_ref()
        .unwrap();
    assert_eq!(so.source_plan, "agent_selection_plan_v1");
    assert_eq!(so.output_contract, "proposal_review_v1");
    assert!(run.parallel.as_ref().is_none_or(Vec::is_empty));
    let lc = wf.states["state_5_proposal_refined"]
        .loop_config
        .as_ref()
        .unwrap();
    assert_eq!(lc.counter, "proposal_revision_count");
}

#[test]
fn proposal_094_full_mvp_compiles_boundary_flow_with_string_approval() {
    let wf_path = example_path("workflows/full-mvp-live.yaml");
    let plan = compile_example("full-mvp-live.yaml");
    let decomp = &plan.states["state_5a_proposal_decomposition_reviewed"].tasks[0];
    assert_eq!(decomp.outputs, ["proposal_decomposition_plan"]);
    let b = &plan.states["state_9_quality_gate_boundary_evaluated"];
    let sys = b.system_task.as_ref().unwrap();
    assert_eq!(sys.task_type, "quality_gate_boundary_evaluator");
    assert_eq!(sys.executor_mode, "system.quality_gate_boundary");

    let mut wf = workflow::definition::load(&wf_path).unwrap();
    let app = wf
        .states
        .remove("state_9_blocker_boundary_approval")
        .unwrap();
    assert_eq!(app.approval.as_deref(), Some("required"));
    let rej = app.transitions.as_ref().unwrap().iter().any(|t| {
        t.to == "state_9_implementation_reviewed" && t.when == "approval.rejected == true"
    });
    assert!(rej);
    for (st, to) in [
        (
            "output_settlement_required",
            "state_9_output_settlement_recovery",
        ),
        (
            "side_effect_reconciliation_required",
            "state_9_side_effect_reconciliation",
        ),
        ("runtime_recovery_required", "state_9_runtime_recovery"),
        ("invalid_claim", "state_9_implementation_reviewed"),
    ] {
        let cond = format!("blocker_boundary_status.status == '{st}'");
        assert!(
            b.transitions
                .iter()
                .any(|t| t.condition == cond && t.to == to),
            "{st} -> {to}"
        );
    }
}

#[test]
fn proposal_094_boundary_accepted_transitions_are_mutually_exclusive() {
    let wf = workflow::definition::load(&example_path("workflows/full-mvp-live.yaml")).unwrap();
    let acc = &wf.states["state_9_blocker_boundary_accepted"];
    let ts = acc.transitions.as_ref().unwrap();
    let outs = acc.run.as_ref().unwrap().sequence.as_ref().unwrap()[0]
        .outputs
        .as_ref()
        .unwrap();
    assert!(!outs
        .iter()
        .any(|o| o == "blocker_boundary_approval_request"));
    let cases: [(&str, &[&str]); 3] = [
        (
            "state_9_followup_proposal_seeded",
            &["followup_proposal_required == true"],
        ),
        (
            "state_9_external_evidence_blocked",
            &[
                "has_release_blocking_external_blockers == true",
                "has_no_release_blocking_external_blockers == false",
                "followup_proposal_required == false",
            ],
        ),
        (
            "state_11_manual_release",
            &[
                "has_release_blocking_external_blockers == false",
                "has_no_release_blocking_external_blockers == true",
                "followup_proposal_required == false",
            ],
        ),
    ];
    for (to, terms) in cases {
        let ok = ts
            .iter()
            .any(|t| t.to == to && terms.iter().all(|&k| t.when.contains(k)));
        assert!(ok, "{to}");
    }
}

#[test]
fn test_parse_agent_catalog() {
    let cat = workflow::catalog::load(&example_path("agents/agents.yaml")).unwrap();
    let bps = cat.backend_profiles.as_ref().unwrap();
    assert!(bps.contains_key("claude_orchestrator_high") && bps.contains_key("codex_builder_high"));
    let agents = cat.agents.as_ref().unwrap();
    for id in [
        "lead_orchestrator",
        "code_writer",
        "proposal_writer",
        "proposal_reviewer_ux",
        "proposal_review_router",
    ]
    .into_iter()
    .chain(CORE_REVIEWERS)
    {
        find_agent(agents, id);
    }
    let cs = cat.contracts.as_ref().unwrap();
    assert!(
        cs.contains_key("agent_selection_plan_v1") && cs.contains_key("review_corpus_bundle_v2")
    );
    for core in CORE_REVIEWERS {
        let r = routing(agents, core);
        assert!(r.enabled_for_proposal_review && r.rollout_wave.as_deref() == Some("phase_3_core"));
    }
    let perf = routing(agents, "proposal_reviewer_performance");
    assert!(
        !perf.enabled_for_proposal_review && perf.rollout_wave.as_deref() == Some("later_wave")
    );
    let routed = agents
        .iter()
        .filter(|a| {
            a.routing
                .as_ref()
                .is_some_and(|r| r.enabled_for_proposal_review)
        })
        .count();
    assert!(routed >= 6, "got {routed}");

    let lead = workflow::catalog::validate_catalog_has_exactly_one_system_lead(&cat).unwrap();
    assert_eq!(lead.id, "lead_orchestrator");
    assert_eq!(lead.system_role, Some(workflow::catalog::SystemRole::Lead));
    let pw = find_agent(agents, "proposal_writer");
    assert_eq!(
        pw.session_reuse_scope.as_deref(),
        Some("same_agent_family_within_run")
    );
    assert_eq!(
        pw.session_family_id.as_deref(),
        Some("proposal_authoring_loop")
    );
}

#[test]
fn p060_catalog_registers_dynamic_router_and_expanded_reviewers() {
    let cat = workflow::catalog::load(&example_path("agents/agents.yaml")).unwrap();
    let (agents, cs) = (
        cat.agents.as_ref().unwrap(),
        cat.contracts.as_ref().unwrap(),
    );
    assert!(
        cs.contains_key("agent_selection_plan_v1") && cs.contains_key("review_corpus_bundle_v2")
    );
    find_agent(agents, "proposal_review_router");
    for id in CORE_REVIEWERS {
        let r = routing(agents, id);
        assert!(r.enabled_for_proposal_review && r.rollout_wave.as_deref() == Some("phase_3_core"));
    }
    for id in &CORE_REVIEWERS[3..] {
        let r = routing(agents, id);
        let ok = !r.strong_proposal_keywords.is_empty()
            && !r.strong_repo_files.is_empty()
            && !r.strong_repo_symbols.is_empty();
        assert!(ok, "{id}");
    }
    let perf = routing(agents, "proposal_reviewer_performance");
    assert!(
        !perf.enabled_for_proposal_review && perf.rollout_wave.as_deref() == Some("later_wave")
    );
}

#[test]
fn p060_canonical_workflow_uses_dynamic_reviewer_routing() {
    let plan = compile_example("workflow.yaml");
    let s = &plan.states["state_4_proposal_reviewed"];
    assert_router_dp(
        s.system_task.as_ref().unwrap(),
        s.dynamic_parallel.as_ref().unwrap(),
    );
    let static_revs = s
        .tasks
        .iter()
        .filter(|t| t.phase == 0 && t.agent.agent_id.starts_with("proposal_reviewer_"))
        .count();
    assert_eq!(static_revs, 0);
    let agg = s
        .tasks
        .iter()
        .find(|t| t.phase > 0 && t.task_name == "aggregate_proposal_reviews")
        .unwrap();
    assert!(agg.outputs.iter().any(|o| o == "review_corpus_bundle_v2"));
    assert!(!agg.outputs.iter().any(|o| o == "review_corpus_bundle"));
    let so = agg.selected_outputs_from.as_ref().unwrap();
    assert_eq!(so.source_plan, "agent_selection_plan_v1");
    assert_eq!(so.output_contract, "proposal_review_v1");
    assert!(plan.dynamic_candidate_bindings.len() >= 6);
}

#[test]
fn compile_full_mvp_live_from_small_stack_caller() {
    let wf = example_path("workflows/full-mvp-live.yaml");
    let cat = example_path("agents/agents.yaml");
    let plan = std::thread::Builder::new()
        .name("small-stack-workflow-compile-caller".into())
        .stack_size(512 * 1024)
        .spawn(move || compiler::compile(&wf, &cat))
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(plan.initial_state, "state_1_idea_received");
    assert!(plan.states.contains_key("state_12_workflow_complete"));
}

#[test]
fn p060_full_mvp_dynamic_workflow_does_not_require_fixed_quartet_refinement_inputs() {
    let legacy_list = [
        "proposal_review_po",
        "proposal_review_ux",
        "proposal_review_ui",
        "proposal_review_architect",
        "review_corpus_bundle",
    ];
    for wf_file in ["workflow.yaml", "full-mvp-live.yaml"] {
        let wf =
            workflow::definition::load(&example_path(&format!("workflows/{wf_file}"))).unwrap();
        let seq = wf.states["state_5_proposal_refined"]
            .run
            .as_ref()
            .unwrap()
            .sequence
            .as_ref()
            .unwrap();
        let inputs = seq[0].inputs.as_deref().unwrap_or(&[]);
        for leg in legacy_list {
            assert!(!inputs.iter().any(|i| i == leg), "{wf_file} {leg}");
        }
        assert!(inputs.iter().any(|i| i == "review_corpus_bundle_v2"));
    }
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_missing_system_lead() {
    let cat = "backend_profiles:\n  claude_review: {provider: claude_acp}\nagents:\n  - {id: reviewer, backend_profile: claude_review}\n";
    assert_has(
        &compile_raw(&two_state_wf("reviewer"), cat)
            .unwrap_err()
            .to_string(),
        &["lead_missing"],
    );
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_duplicate_system_leads() {
    let cat = "backend_profiles:\n  claude_review: {provider: claude_acp}\nagents:\n  - {id: lead_one, system_role: lead, backend_profile: claude_review}\n  - {id: lead_two, system_role: lead, backend_profile: claude_review}\n";
    assert_has(
        &compile_raw(&two_state_wf("lead_one"), cat)
            .unwrap_err()
            .to_string(),
        &["lead_ambiguous"],
    );
}

#[test]
fn proposal_017_phase_c_executable_catalog_allows_exactly_one_system_lead() {
    let cat = "backend_profiles:\n  claude_review: {provider: claude_acp}\npermission_profiles:\n  ORCH: {}\ncontracts:\n  LeadResolutionContract: {format: json, required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]}\nagents:\n  - {id: lead, system_role: lead, backend_profile: claude_review, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract}\n  - {id: reviewer, backend_profile: claude_review}\n";
    assert_eq!(
        compile_raw(&two_state_wf("lead"), cat)
            .unwrap()
            .initial_state,
        "start"
    );
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_lead_without_resolution_contract() {
    let cat = "backend_profiles:\n  claude_review: {provider: claude_acp}\npermission_profiles:\n  ORCH: {}\nagents:\n  - {id: lead, system_role: lead, backend_profile: claude_review, permission_profile: ORCH}\n";
    let err = compile_raw(&two_state_wf("lead"), cat)
        .unwrap_err()
        .to_string();
    assert_has(&err, &["lead_resolution_contract_missing"]);
}

#[test]
fn p051_example_catalogs_explicitly_mark_xcode_required_tools_for_host_execution() {
    let cat = workflow::catalog::load(&example_path("agents/agents.yaml")).unwrap();
    let is_xc = |c: &String| {
        ["xcodebuild", "simctl", "xcrun"]
            .into_iter()
            .any(|x| c.contains(x))
    };
    let missing: Vec<_> = cat
        .agents
        .as_ref()
        .unwrap()
        .iter()
        .filter(|a| {
            a.required_tools
                .as_ref()
                .is_some_and(|t| t.iter().any(is_xc))
                && a.requires_xcode_host_execution != Some(true)
        })
        .map(|a| a.id.clone())
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn implementation_agents_consume_control_plane_git_evidence_without_direct_git_tools() {
    let cat_path = example_path("agents/agents.yaml");
    let cat = workflow::catalog::load(&cat_path).unwrap();
    let agents = cat.agents.as_ref().unwrap();
    let cw = find_agent(agents, "code_writer");
    assert!(!cw
        .outputs
        .as_ref()
        .is_some_and(|o| o.iter().any(|x| x == "changed_files_manifest")));
    let reviewers = [
        "proposal_implementation_auditor",
        "security_checker",
        "prepush_code_reviewer",
    ];
    for id in std::iter::once("code_writer").chain(reviewers) {
        let tools = find_agent(agents, id)
            .required_tools
            .as_deref()
            .unwrap_or_default();
        assert!(
            tools.iter().all(|t| !t.trim_start().starts_with("git ")),
            "{id}"
        );
    }

    let plan = compile_example("full-mvp-live.yaml");
    for id in reviewers {
        let ins = find_agent(agents, id).inputs.as_deref().unwrap_or_default();
        assert!(ins.iter().any(|x| x == "changed_files_manifest"), "{id}");
        let task = plan
            .states
            .values()
            .flat_map(|s| &s.tasks)
            .find(|t| t.agent.agent_id == id)
            .unwrap();
        let skill = &task.agent.resolved_skill.as_ref().unwrap().injected_content;
        let prompt = format!(
            "{}\n{skill}",
            task.agent.prompt.as_deref().unwrap_or_default()
        );
        let no_git = prompt.contains("Do not run `git status`, `git diff`, or `git rev-parse`")
            || prompt.contains("Never invoke `git status`, `git diff`, or `git rev-parse`");
        let no_dot = prompt.contains("do not read `.git`") || prompt.contains("never read `.git`");
        assert!(no_git && no_dot, "{id}");
    }
    assert_has(
        cw.prompt.as_deref().unwrap_or_default(),
        &[
            "git status",
            "git diff",
            "git rev-parse",
            "Git evidence is generated by the control plane",
        ],
    );

    let raw_cat: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&cat_path).unwrap()).unwrap();
    for pid in ["CODE_WRITE", "RO_VERIFY", "RO_PREPUSH_VERIFY"] {
        let p = &raw_cat["permission_profiles"][pid];
        for cap in ["status", "diff", "checkout"] {
            assert_eq!(p["git"][cap].as_bool(), Some(false), "{pid}.git.{cap}");
        }
        let allow = p["shell"]["allow"]
            .as_sequence()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str());
        assert!(
            allow.clone().all(|e| !e.trim_start().starts_with("git ")),
            "{pid}"
        );
        let deny = p["filesystem"]["deny"]
            .as_sequence()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str());
        assert!(deny.clone().any(|d| d.ends_with("/.git")), "{pid}");
    }

    let cw_tasks: Vec<_> = plan
        .states
        .values()
        .flat_map(|s| &s.tasks)
        .filter(|t| t.agent.agent_id == "code_writer")
        .collect();
    assert!(!cw_tasks.is_empty());
    assert!(cw_tasks
        .iter()
        .all(|t| t.outputs.iter().any(|o| o == "changed_files_manifest")));
}

#[test]
fn p051_parallel_workflow_freezes_two_brokered_xcode_lanes() {
    let plan = compile_ok(
        "initial_state: review\nstates:\n  review:\n    label: Parallel Xcode review\n    type: end\n    owner: ux_reviewer\n    run:\n      parallel:\n        - {agent: ux_reviewer, task: Review UX through Xcode}\n        - {agent: ui_reviewer, task: Review UI through Xcode}\n",
        "backend_profiles:\n  xcode_reviewer: {provider: claude_acp, model: sonnet, mcp: [xcode]}\nagents:\n  - {id: ux_reviewer, backend_profile: xcode_reviewer}\n  - {id: ui_reviewer, backend_profile: xcode_reviewer}\n",
    );
    let tasks = &plan.states["review"].tasks;
    assert_eq!(tasks.len(), 2);
    for id in ["ux_reviewer", "ui_reviewer"] {
        let t = tasks.iter().find(|t| t.agent.agent_id == id).unwrap();
        assert!(t.parallel && t.agent.xcode_broker_required);
        assert_eq!(t.agent.requested_mcp_server_ids, ["xcode"]);
    }
}

#[test]
fn test_compile_full_mvp_live_plan() {
    let plan = compile_example("full-mvp-live.yaml");
    assert_eq!(plan.initial_state, "state_1_idea_received");
    assert_eq!(plan.states.len(), 22);
    for out in ["delivery_receipt", "run_report", "run_state"] {
        assert!(plan.artifact_paths[out].starts_with("${CHAINWORKS_META_ROOT:-.chainworks}/"));
    }
    let s1 = &plan.states["state_1_idea_received"].owner;
    assert_eq!(s1.agent_id, "lead_orchestrator");
    assert_eq!(s1.provider, "codex");
    assert_eq!(s1.model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(s1.effort.as_deref(), Some("high"));
    assert!(s1
        .prompt
        .as_deref()
        .is_some_and(|p| p.contains("make blockers a JSON array, never prose")));

    let s4 = &plan.states["state_4_proposal_reviewed"];
    assert_eq!(s4.owner.provider, "codex");
    assert_eq!(
        s4.system_task.as_ref().unwrap().task_type,
        "proposal_review_router"
    );
    assert_eq!(
        s4.dynamic_parallel.as_ref().unwrap().selector_artifact,
        "agent_selection_plan_v1"
    );
    let has_lead_esc = plan.escalation_policies.iter().any(|p| {
        p.policy_id == "lead_implementation_start_quota_escalation"
            && p.applies_to_stage_id.as_deref() == Some("state_7_implementation_started")
    });
    assert!(has_lead_esc);
    for (pid, bp) in [
        ("code_writer_quota_escalation", "claude_builder_high"),
        ("proposal_writer_quota_escalation", "codex_writer_high"),
        ("claude_reviewer_quota_escalation", "claude_product_high"),
        ("codex_reviewer_quota_escalation", "codex_architect_high"),
        (
            "implementation_auditor_quota_escalation",
            "codex_audit_high",
        ),
        ("security_checker_quota_escalation", "claude_security_high"),
    ] {
        let ok = plan
            .escalation_policies
            .iter()
            .any(|p| p.policy_id == pid && p.applies_to_backend_profile_id.as_deref() == Some(bp));
        assert!(ok, "{pid}");
    }

    let s7 = &plan.states["state_7_implementation_started"];
    let cw = &s7
        .tasks
        .iter()
        .find(|t| t.agent.agent_id == "code_writer")
        .unwrap()
        .agent;
    assert_eq!(cw.provider, "claude");
    assert_eq!(cw.model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(cw.effort, None);
    assert_eq!(cw.requested_mcp_server_ids, ["xcode"]);

    let pw = &plan.states["state_2_proposal_drafted"].owner;
    assert_eq!(pw.requested_mcp_server_ids, ["context7"]);
    assert!(!pw.xcode_broker_required);
    assert_eq!(
        pw.session_reuse_scope.as_deref(),
        Some("same_agent_family_within_run")
    );
    assert_eq!(
        pw.session_family_id.as_deref(),
        Some("proposal_authoring_loop")
    );
    for g in [
        "state_3_initial_proposal_approval",
        "state_6_implementation_approval",
        "state_11_manual_release",
    ] {
        assert!(plan.states[g].is_manual_gate, "{g}");
    }
    assert!(plan.states["state_12_workflow_complete"].is_end);
    let lc = plan.states["state_5_proposal_refined"]
        .loop_config
        .as_ref()
        .unwrap();
    assert_eq!(
        (lc.counter.as_str(), lc.max),
        ("proposal_revision_count", 15)
    );
    assert!(plan.variables.contains_key("proposal_score_target"));
    assert_eq!(
        plan.variables["audit_target_status"].as_str(),
        Some("implemented")
    );
    assert_eq!(
        plan.variables["implementation_review_target_status"].as_str(),
        Some("code_complete")
    );
}

#[test]
fn workflow_status_targets_use_canonical_contract_values() {
    for wf in ["workflow.yaml", "full-mvp-live.yaml"] {
        let p = compile_example(wf);
        assert_eq!(
            p.variables["audit_target_status"].as_str(),
            Some("implemented"),
            "{wf}"
        );
        assert_eq!(
            p.variables["implementation_review_target_status"].as_str(),
            Some("code_complete"),
            "{wf}"
        );
    }
}

#[test]
fn implementation_review_transitions_use_aggregate_review_summary_not_self_assessment() {
    for wf in ["workflow.yaml", "full-mvp-live.yaml"] {
        let s = &compile_example(wf).states["state_9_implementation_reviewed"];
        let rel = s
            .transitions
            .iter()
            .find(|t| t.to == "state_11_manual_release")
            .unwrap();
        let ref_t = s
            .transitions
            .iter()
            .find(|t| t.condition.contains("return_to_code_refine"))
            .unwrap();
        for (t, needle) in [
            (rel, "enter_manual_release"),
            (ref_t, "return_to_code_refine"),
        ] {
            assert!(
                t.condition
                    .contains("implementation_closeout_readiness_v1.decision"),
                "{wf}"
            );
            assert!(t.condition.contains(needle), "{wf}");
            assert!(
                !t.condition
                    .contains("implementation_self_assessment_v2.blocking_remaining_code_tasks"),
                "{wf}"
            );
        }
    }
}

#[test]
fn p051_catalog_lint_sets_xcode_signals_from_mcp_and_declared_commands() {
    let plan = compile_ok(
        &end_wf("builder", "    run:\n      sequence:\n        - {agent: builder, task: build}\n"),
        &builder_cat(
            "    mcp: [xcode]\n",
            "permission_profiles:\n  CODE:\n    shell:\n      allow: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
            "    permission_profile: CODE\n    required_tools: [simctl list devices]\n    prompt: Build.\n",
        ),
    );
    let a = &plan.states["start"].owner;
    assert!(
        a.xcode_broker_required && a.xcode_shim_injection_signal && a.requires_xcode_host_execution
    );
}

#[test]
fn p051_catalog_lint_rejects_structured_absolute_xcode_paths() {
    assert_p051_err(
        "",
        "    required_tools: ['/usr/bin/xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
        &["P051 direct-command catalog lint failed", "p051_absolute_xcode_tool_path"],
    );
}

#[test]
fn p051_catalog_lint_rejects_unknown_xcrun_flags() {
    assert_p051_err(
        "",
        "    required_tools: ['xcrun --diagnose simctl list devices']\n",
        &[
            "P051 direct-command catalog lint failed",
            "p051_xcrun_unknown_flag",
        ],
    );
}

#[test]
fn p051_catalog_lint_allows_proposal_non_consuming_xcrun_flags() {
    let tools = "    required_tools: ['xcrun --verbose --log simctl list devices', 'xcrun --no-cache --kill-cache xcodebuild -version', 'xcrun --show-sdk-platform-path --sdk iphoneos', 'xcrun -l swift --version', 'xcrun --help', 'xcrun -h', 'xcrun --version']\n";
    compile_ok(&end_wf("builder", ""), &builder_cat("", "", tools));
}

#[test]
fn p051_workflow_run_task_sets_xcode_signals_for_invoked_agent() {
    assert_p051_shim(
        "    run:\n      sequence:\n        - {agent: builder, task: 'xcodebuild -project \"Chainworks Forge.xcodeproj\" build'}\n",
        "    prompt: Build from workflow task instructions.\n",
    );
}

#[test]
fn p051_workflow_run_task_rejects_direct_mcpbridge_bypass() {
    assert_p051_err(
        "    run:\n      sequence:\n        - {agent: builder, task: xcrun mcpbridge}\n",
        "    prompt: Build from workflow task instructions.\n",
        &[
            "states.start.run.sequence[0].task",
            "p051_direct_mcpbridge_command",
        ],
    );
}

#[test]
fn p051_agent_adapter_raw_commands_set_xcode_signals_for_agent() {
    assert_p051_shim(
        "",
        "    prompt: Build.\n    codex:\n      launch:\n        commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
    );
}

#[test]
fn p051_agent_adapter_raw_commands_reject_direct_mcpbridge_bypass() {
    assert_p051_err(
        "",
        "    prompt: Build.\n    auggie:\n      session_new:\n        args: [xcrun mcpbridge]\n",
        &[
            "agents.builder.auggie.session_new.args[0]",
            "p051_direct_mcpbridge_command",
        ],
    );
}

#[test]
fn p051_agent_allowed_commands_set_xcode_signals_for_agent() {
    assert_p051_shim(
        "",
        "    prompt: Build.\n    allowed_commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
    );
}

#[test]
fn p051_workflow_state_raw_shell_commands_set_xcode_signals_for_owner() {
    assert_p051_shim(
        "    tools:\n      shell:\n        commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
        "    prompt: Build.\n",
    );
}

#[test]
fn p051_workflow_state_raw_shell_commands_reject_direct_mcpbridge_bypass() {
    assert_p051_err(
        "    tools:\n      shell:\n        commands: [xcrun mcpbridge]\n",
        "    prompt: Build.\n",
        &[
            "states.start.tools.shell.commands[0]",
            "p051_direct_mcpbridge_command",
        ],
    );
}

#[test]
fn steward_metadata_contract_tests_freeze_workflow_metadata_and_parsed_snapshots() {
    let wf = steward_wf(
        "  name: Steward Workflow\nvariables:\n  max_iterations: 2\n",
        "end",
        "",
    );
    let p = compile_ok(&wf, &steward_cat(""));
    assert_eq!(p.workflow_family.as_deref(), Some("mvp_live"));
    assert_eq!(p.risk_class.as_deref(), Some("high"));
    assert_eq!(p.stack.as_deref(), Some("swiftui"));
    assert_eq!(
        (
            p.workflow_snapshot_hash.len(),
            p.catalog_snapshot_hash.len()
        ),
        (64, 64)
    );
    assert!(p
        .workflow_snapshot_json
        .contains("\"initial_state\":\"start\""));
    assert!(p.catalog_snapshot_json.contains("\"backend_profiles\""));
}

#[test]
fn compile_from_snapshot_json_preserves_frozen_plan_truth() {
    let wf = steward_wf(
        "",
        "start",
        "    run:\n      sequence:\n        - {agent: steward, task: observe}\n",
    );
    let cat = catalog_with_default_system_lead(&steward_cat(""));
    let wf_p = write_temp_fixture("snapshot-workflow.yaml", &wf);
    let cat_p = write_temp_fixture("snapshot-catalog.yaml", &cat);
    let plan = compiler::compile(&wf_p, &cat_p).unwrap();
    fs::write(&wf_p, "not: valid: yaml").unwrap();
    let s = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        &cat_p,
    )
    .unwrap();
    assert_eq!(s.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    assert_eq!(s.catalog_snapshot_hash, plan.catalog_snapshot_hash);
    assert_eq!(s.workflow_family, plan.workflow_family);
    assert!(s.states.contains_key("start"));
}

#[test]
fn compile_from_snapshot_json_rejects_policy_snapshot_without_format_version() {
    let wf = steward_wf(
        "",
        "start",
        "    run:\n      sequence:\n        - {agent: steward, task: observe}\n",
    );
    let pol = "    toolchain_cache_policy: {version: 1, enabled: true, xcode_scope: run, go_scope: session}\n";
    let cat = catalog_with_default_system_lead(&steward_cat(pol));
    let wf_p = write_temp_fixture("snapshot-policy-workflow.yaml", &wf);
    let cat_p = write_temp_fixture("snapshot-policy-catalog.yaml", &cat);
    let plan = compiler::compile(&wf_p, &cat_p).unwrap();
    let mut snap: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    snap.as_object_mut()
        .unwrap()
        .remove("catalog_snapshot_format_version");
    let snap_str = serde_json::to_string(&snap).unwrap();
    let err = compiler::compile_from_snapshot_json(&plan.workflow_snapshot_json, &snap_str, &cat_p)
        .unwrap_err();
    assert_has(&err.to_string(), &["frozen_snapshot_contract_incompatible"]);
}

#[test]
fn steward_metadata_contract_tests_snapshot_hashes_are_canonical_over_yaml_ordering() {
    let cat_a = "backend_profiles:\n  steward_profile: {provider: claude, model: steward-model}\nagents:\n  - {id: steward, system_role: lead, backend_profile: steward_profile, prompt: observe}\n";
    let cat_b = "agents:\n  - {prompt: observe, backend_profile: steward_profile, system_role: lead, id: steward}\nbackend_profiles:\n  steward_profile: {model: steward-model, provider: claude}\n";
    let wf_a = steward_wf(
        "  name: Steward Workflow\nvariables:\n  max_iterations: 2\n",
        "end",
        "",
    );
    let wf_b = "states:\n  start: {owner: steward, type: end, label: Start}\ninitial_state: start\nvariables:\n  max_iterations: 2\nworkflow:\n  stack: swiftui\n  risk_class: high\n  family: mvp_live\n  name: Steward Workflow\n  id: steward-workflow\n";
    let (a, b) = (compile_ok(&wf_a, cat_a), compile_ok(wf_b, cat_b));
    assert_eq!(a.workflow_snapshot_json, b.workflow_snapshot_json);
    assert_eq!(a.catalog_snapshot_json, b.catalog_snapshot_json);
    assert_eq!(a.workflow_snapshot_hash, b.workflow_snapshot_hash);
    assert_eq!(a.catalog_snapshot_hash, b.catalog_snapshot_hash);
}

#[test]
fn test_compile_n_phase_ordering() {
    let plan = compile_example("full-mvp-live.yaml");
    let s11 = &plan.states["state_11_manual_release"];
    assert!(s11.is_manual_gate);
    let phases: Vec<_> = s11.post_approval_tasks.iter().map(|t| t.phase).collect();
    assert_eq!(phases, [0, 1]);

    let s9 = &plan.states["state_9_implementation_reviewed"];
    let at = |phase: u32| {
        s9.tasks
            .iter()
            .filter(|t| t.phase == phase)
            .collect::<Vec<_>>()
    };
    assert_eq!(at(0).len(), 2);
    assert!(at(0).iter().all(|t| t.parallel));
    for (phase, id, host) in [
        (1, "proposal_implementation_auditor", true),
        (2, "prepush_code_reviewer", false),
    ] {
        let p = at(phase);
        let a = &p[0].agent;
        assert_eq!((p.len(), a.agent_id.as_str()), (1, id));
        assert!(a.requested_mcp_server_ids.is_empty() && !a.xcode_broker_required);
        assert_eq!(a.requires_xcode_host_execution, host);
    }
    let p3 = at(3);
    assert_eq!(
        (p3.len(), p3[0].agent.agent_id.as_str()),
        (1, "lead_orchestrator")
    );

    let s4 = &plan.states["state_4_proposal_reviewed"];
    assert_eq!(
        s4.system_task.as_ref().unwrap().task_type,
        "proposal_review_router"
    );
    assert_eq!(
        s4.dynamic_parallel.as_ref().unwrap().selector_artifact,
        "agent_selection_plan_v1"
    );
    assert_eq!(s4.tasks.iter().filter(|t| t.phase == 0).count(), 0);
    let p1: Vec<_> = s4.tasks.iter().filter(|t| t.phase == 1).collect();
    assert_eq!(
        (p1.len(), p1[0].task_name.as_str(), p1[0].parallel),
        (1, "aggregate_proposal_reviews", false)
    );
}

#[test]
fn test_output_contract_is_authoritative_and_carries_human_format() {
    let wf = start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review_po]}\n");
    let cat = reviewer_cat(
        "codex_acp",
        "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, raw_artifact_name: proposal_review_raw, normalized_artifact_name: proposal_review_normalized, required_fields: [agent_id, verdict]}\n  proposal_review_po: {format: text, human_format: prose, machine_format: yaml, validation_mode: lenient, raw_artifact_name: proposal_review_po_raw, normalized_artifact_name: proposal_review_po, required_fields: [wrong_field]}\n",
        "    outputs: [proposal_review_po]\n    output_contract: proposal_review_v1\n",
    );
    let s = &compile_ok(&wf, &cat).states["start"].tasks[0].output_schemas["proposal_review_po"];
    assert_eq!(
        (s.contract_id.as_str(), s.format.as_str()),
        ("proposal_review_v1", "json")
    );
    assert_eq!(s.human_format.as_deref(), Some("markdown"));
    assert_eq!(s.machine_format.as_deref(), Some("json"));
    assert_eq!(s.validation_mode.as_deref(), Some("strict_structured"));
    assert_eq!(
        s.normalized_artifact_name.as_deref(),
        Some("proposal_review_normalized")
    );
    assert_eq!(s.raw_artifact_name.as_deref(), Some("proposal_review_raw"));
    assert_eq!(s.required_fields, ["agent_id", "verdict"]);
}

#[test]
fn proposal_061_catalog_provider_aliases_use_shared_provider_family_resolver() {
    let wf = start_wf(
        "reviewer",
        "",
        "    run:\n      sequence:\n        - {agent: reviewer, task: write_review}\n",
    );
    let s = &compile_ok(&wf, &reviewer_cat("openai_codex", "", "")).states["start"];
    assert_eq!(
        (
            s.owner.provider.as_str(),
            s.tasks[0].agent.provider.as_str()
        ),
        ("codex", "codex")
    );
}

#[test]
fn proposal_061_catalog_unknown_provider_fails_validation() {
    let wf = start_wf(
        "reviewer",
        "",
        "    run:\n      sequence:\n        - {agent: reviewer, task: write_review}\n",
    );
    let err = format!(
        "{:#}",
        compile_res(&wf, &reviewer_cat("mystery_acp", "", "")).unwrap_err()
    );
    assert_has(
        &err,
        &[
            "unknown provider family alias: mystery_acp",
            "Agent 'reviewer' backend_profile 'review_profile'",
        ],
    );
}

fn p053_policy_res(entry: &str) -> anyhow::Result<RunPlan> {
    let st = format!("    run:\n      sequence:\n        - agent: reviewer\n          task: write_review\n          outputs: [proposal_review]\n          output_policies:\n            {entry}\n");
    compile_res(
        &start_wf("reviewer", "", &st),
        &reviewer_cat("codex_acp", "", "    outputs: [proposal_review]\n"),
    )
}

#[test]
fn proposal_053_output_policies_compile_reuse_policy() {
    let plan =
        p053_policy_res("proposal_review: {reuse_policy: allow_unchanged_existing}").unwrap();
    let pol = plan.states["start"].tasks[0].output_policies["proposal_review"].reuse_policy;
    assert_eq!(pol, OutputReusePolicy::AllowUnchangedExisting);
}

#[test]
fn proposal_053_output_policies_reject_unknown_output_keys() {
    let err = p053_policy_res("stale_review: {reuse_policy: allow_unchanged_existing}")
        .unwrap_err()
        .to_string();
    assert_has(&err, &["output_policies key 'stale_review'"]);
}

#[test]
fn proposal_053_output_policies_reject_unknown_reuse_policy_values() {
    let err = p053_policy_res("proposal_review: {reuse_policy: sometimes_reuse}")
        .unwrap_err()
        .to_string();
    assert_has(&err, &["loading workflow definition"]);
}

#[test]
fn proposal_053_legacy_broad_discovery_policy_defaults_disabled() {
    let plan = compile_ok(
        &start_wf("reviewer", "", ""),
        &reviewer_cat("codex_acp", "", ""),
    );
    assert_eq!(
        plan.legacy_broad_discovery_policy,
        LegacyBroadDiscoveryPolicy::Disabled
    );
}

#[test]
fn proposal_053_legacy_broad_discovery_policy_compiles_workflow_opt_in() {
    let wf = start_wf(
        "reviewer",
        "discovery:\n  legacy_broad_discovery_policy: workflow_opt_in\n",
        "",
    );
    let plan = compile_ok(&wf, &reviewer_cat("codex_acp", "", ""));
    assert_eq!(
        plan.legacy_broad_discovery_policy,
        LegacyBroadDiscoveryPolicy::WorkflowOptIn
    );
}

#[test]
fn proposal_053_legacy_broad_discovery_policy_rejects_unknown_values() {
    let wf = start_wf(
        "reviewer",
        "discovery:\n  legacy_broad_discovery_policy: always\n",
        "",
    );
    assert_has(
        &compile_err(&wf, &reviewer_cat("codex_acp", "", "")),
        &["loading workflow definition"],
    );
}

#[test]
fn test_multi_output_agent_output_contract_only_binds_matching_output() {
    let wf = start_wf("writer", "", "    run:\n      sequence:\n        - {agent: writer, task: write_outputs, outputs: [implementation_progress, implementation_self_assessment, changed_files_manifest, tests_result]}\n");
    let cat = "backend_profiles:\n  writer_profile: {provider: codex_acp}\ncontracts:\n  implementation_self_assessment_v1: {format: json, validation_mode: strict_structured, required_fields: [seemingly_complete]}\n  implementation_self_assessment_v2: {format: json, validation_mode: strict_structured, required_fields: [implementation_complete]}\n  implementation_progress: {format: markdown, validation_mode: lenient, required_fields: []}\n  changed_files_manifest: {format: json, validation_mode: strict_structured, required_fields: [files]}\n  tests_result: {format: json, validation_mode: strict_structured, required_fields: [status]}\nagents:\n  - {id: writer, backend_profile: writer_profile, outputs: [implementation_progress, implementation_self_assessment, changed_files_manifest, tests_result], output_contract: implementation_self_assessment_v2}\n";
    let schemas = &compile_ok(&wf, cat).states["start"].tasks[0].output_schemas;
    for (out, cid) in [
        (
            "implementation_self_assessment",
            "implementation_self_assessment_v2",
        ),
        ("implementation_progress", "implementation_progress"),
        ("changed_files_manifest", "changed_files_manifest"),
        ("tests_result", "tests_result"),
    ] {
        assert_eq!(schemas[out].contract_id, cid);
    }
}

#[test]
fn test_contract_binding_matches_normalized_and_raw_artifacts_exactly() {
    let wf = start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review_normalized, proposal_review_raw]}\n");
    let cat = reviewer_cat(
        "codex_acp",
        "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, raw_artifact_name: proposal_review_raw, normalized_artifact_name: proposal_review_normalized, required_fields: [agent_id, verdict]}\n",
        "    outputs: [proposal_review_normalized, proposal_review_raw]\n",
    );
    let s = &compile_ok(&wf, &cat).states["start"].tasks[0].output_schemas;
    assert_eq!(
        s["proposal_review_normalized"].contract_id,
        "proposal_review_v1"
    );
    assert_eq!(s["proposal_review_raw"].contract_id, "proposal_review_v1");
    assert_eq!(
        s["proposal_review_normalized"]
            .normalized_artifact_name
            .as_deref(),
        Some("proposal_review_normalized")
    );
    assert_eq!(
        s["proposal_review_raw"].raw_artifact_name.as_deref(),
        Some("proposal_review_raw")
    );
}

#[test]
fn test_contract_binding_uses_versioned_and_stem_fallbacks() {
    let wf = start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review, proposal_review_v2, proposal_review-v3]}\n");
    let cat = reviewer_cat(
        "codex_acp",
        "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, required_fields: [agent_id, verdict]}\n",
        "    outputs: [proposal_review, proposal_review_v2]\n",
    );
    let s = &compile_ok(&wf, &cat).states["start"].tasks[0].output_schemas;
    for k in [
        "proposal_review",
        "proposal_review_v2",
        "proposal_review-v3",
    ] {
        assert_eq!(s[k].contract_id, "proposal_review_v1");
    }
    assert_eq!(
        s["proposal_review"].human_format.as_deref(),
        Some("markdown")
    );
    assert_eq!(
        s["proposal_review_v2"].machine_format.as_deref(),
        Some("json")
    );
    assert_eq!(
        s["proposal_review-v3"].machine_format.as_deref(),
        Some("json")
    );
}

#[test]
fn p060_dynamic_candidate_bindings_from_routing_metadata() {
    let cat = "schema_version: 1\nbackend_profiles:\n  claude_opus: {provider: claude_acp, model: claude-opus-4-6, effort: high}\nagents:\n  - {id: proposal_reviewer_security, backend_profile: claude_opus, prompt: Review for security, output_contract: proposal_review_v1, routing: {routing_id: security, family: proposal_reviewer, capabilities: [security-audit, threat-modeling], stacks: [], surfaces: [], risks: [security, authentication, authorization], enabled_for_proposal_review: true, rollout_wave: phase_3_core, mandatory_when: [security]}}\n  - {id: proposal_reviewer_rust_architect, backend_profile: claude_opus, prompt: Review for Rust architecture, output_contract: proposal_review_v1, routing: {routing_id: rust_arch, family: proposal_reviewer, capabilities: [rust-architecture], stacks: [rust], surfaces: [control-plane], risks: [retry, resume, recovery], enabled_for_proposal_review: true, rollout_wave: phase_3_core}}\n  - {id: proposal_reviewer_ios, backend_profile: claude_opus, prompt: Review for iOS, output_contract: proposal_review_v1, routing: {routing_id: ios, family: proposal_reviewer, capabilities: [ios-review], stacks: [swift], surfaces: [ios], risks: [], enabled_for_proposal_review: false, rollout_wave: later_wave}}\n  - {id: lead_orchestrator, backend_profile: claude_opus, prompt: Orchestrate}\n";
    let p = write_temp_fixture("p060_agents.yaml", cat);
    let bs = compiler::compile_dynamic_candidate_bindings_from_paths(&p).unwrap();
    assert_eq!(bs.len(), 3);
    let sec = bs
        .iter()
        .find(|b| b.agent_id == "proposal_reviewer_security")
        .unwrap();
    assert!(sec.enabled_for_proposal_review);
    assert_eq!(
        (
            sec.rollout_wave.as_str(),
            sec.routing_metadata.routing_id.as_str()
        ),
        ("phase_3_core", "security")
    );
    assert!(sec.routing_metadata.risks.iter().any(|r| r == "security"));
    assert_eq!(sec.routing_metadata.mandatory_when, ["security"]);
    assert_eq!(sec.output_contracts, ["proposal_review_v1"]);
    let ios = bs
        .iter()
        .find(|b| b.agent_id == "proposal_reviewer_ios")
        .unwrap();
    assert!(!ios.enabled_for_proposal_review && ios.rollout_wave == "later_wave");
    assert!(bs.iter().all(|b| b.agent_id != "lead_orchestrator"));
}

#[test]
fn p060_plan_contains_dynamic_candidate_bindings() {
    let extra = "  - {id: reviewer, backend_profile: claude_opus, prompt: Review, routing: {routing_id: test_reviewer, family: proposal_reviewer, capabilities: [test], stacks: [rust], surfaces: [], risks: [], enabled_for_proposal_review: true, rollout_wave: phase_3_core}}\n";
    let plan = compile_ok(&p060_wf("test_routing", "Start", ""), &p060_cat(extra));
    assert_eq!(plan.dynamic_candidate_bindings.len(), 1);
    let b = &plan.dynamic_candidate_bindings[0];
    assert_eq!(
        (b.agent_id.as_str(), b.routing_metadata.routing_id.as_str()),
        ("reviewer", "test_reviewer")
    );
}

#[test]
fn p060_dynamic_parallel_definition_compiles() {
    let run = "    run:\n      system_task: {task_type: proposal_review_router, executor_mode: system.routing}\n      dynamic_parallel: {selector_artifact: agent_selection_plan_v1, output_contract: proposal_review_v1, inputs: [proposal_current, idea_brief]}\n";
    let cat = p060_cat("  - {id: reviewer, backend_profile: claude_opus, prompt: Review}\n");
    let plan = compile_ok(&p060_wf("test_dynamic_parallel", "Start", run), &cat);
    let s1 = &plan.states["s1"];
    let dp = s1.dynamic_parallel.as_ref().unwrap();
    assert_router_dp(s1.system_task.as_ref().unwrap(), dp);
    assert_eq!(dp.inputs, ["proposal_current", "idea_brief"]);
}

#[test]
fn p060_selected_outputs_from_compiles_on_then_task() {
    let run = "    run:\n      parallel:\n        - {agent: reviewer, task: review_security, outputs: [proposal_review_security]}\n        - {agent: reviewer, task: review_rust, outputs: [proposal_review_rust]}\n      then:\n        - {agent: aggregator, task: aggregate_reviews, inputs: [proposal_review_security, proposal_review_rust], outputs: [review_aggregate], selected_outputs_from: {source_plan: agent_selection_plan_v1, output_contract: proposal_review_v1}}\n";
    let cat = p060_cat("  - {id: reviewer, backend_profile: claude_opus, prompt: Review}\n  - {id: aggregator, backend_profile: claude_opus, prompt: Aggregate}\n");
    let s1 = &compile_ok(
        &p060_wf("test_selected_outputs", "Route and Review", run),
        &cat,
    )
    .states["s1"];
    let then_t: Vec<_> = s1.tasks.iter().filter(|t| t.phase > 0).collect();
    assert_eq!(
        (then_t.len(), then_t[0].task_name.as_str()),
        (1, "aggregate_reviews")
    );
    let sof = then_t[0].selected_outputs_from.as_ref().unwrap();
    assert_eq!(sof.source_plan, "agent_selection_plan_v1");
    assert_eq!(sof.output_contract, "proposal_review_v1");
    assert!(s1
        .tasks
        .iter()
        .filter(|t| t.phase == 0)
        .all(|t| t.selected_outputs_from.is_none()));
}

#[test]
fn sec_high_002_missing_state_owner_fails_compile() {
    let wf = "initial_state: only_state\nstates:\n  only_state: {label: Only State, type: end, owner: nonexistent_agent}\n";
    let cat = "backend_profiles:\n  claude_opus: {provider: claude, model: claude-opus-4-7}\nagents:\n  - {id: different_agent, backend_profile: claude_opus, prompt: Some other agent}\n";
    assert_has(
        &compile_err(wf, cat),
        &["nonexistent_agent", "not found in catalog"],
    );
}

#[test]
fn sec_high_002_missing_task_agent_fails_compile() {
    let wf = "initial_state: only_state\nstates:\n  only_state:\n    label: Only State\n    type: end\n    owner: known_agent\n    run:\n      sequence:\n        - {agent: known_agent, task: first_task}\n        - {agent: ghost_agent, task: second_task}\n";
    let cat = "backend_profiles:\n  claude_opus: {provider: claude, model: claude-opus-4-7}\nagents:\n  - {id: known_agent, backend_profile: claude_opus, prompt: Known agent}\n";
    assert_has(
        &compile_err(wf, cat),
        &["ghost_agent", "not found in catalog"],
    );
}
