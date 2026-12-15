use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use workflow::compiler;
use workflow::plan::{LegacyBroadDiscoveryPolicy, OutputReusePolicy, RunPlan};

static TEMP_FIXTURE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fixtures_dir() -> String {
    format!("{}/../../../examples", env!("CARGO_MANIFEST_DIR"))
}

fn example_path(rel: &str) -> String {
    format!("{}/{rel}", fixtures_dir())
}

fn compile_example(wf_name: &str) -> RunPlan {
    compiler::compile(
        &example_path(&format!("workflows/{wf_name}")),
        &example_path("agents/agents.yaml"),
    )
    .expect("should compile plan")
}

fn write_temp_fixture(filename: &str, content: &str) -> String {
    let unique = TEMP_FIXTURE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "workflow_contract_slice_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir_all(&dir).expect("should create temp fixture directory");
    let path = PathBuf::from(&dir).join(filename);
    fs::write(&path, content).expect("should write temp fixture");
    path.to_string_lossy().into_owned()
}

fn yaml_key(s: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(s.to_string())
}

fn catalog_with_default_system_lead(catalog_yaml: &str) -> String {
    let mut catalog: serde_yaml::Value =
        serde_yaml::from_str(catalog_yaml).expect("test catalog fixture should parse as YAML");
    let map = catalog.as_mapping_mut().expect("catalog mapping");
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
        (
            "LeadResolutionContract",
            "{format: json, required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]}",
        ),
        (
            "proposal_review_v1",
            "{format: json, required_fields: [agent_id, verdict]}",
        ),
        (
            "implementation_review_summary_v1",
            "{format: json, required_fields: [status]}",
        ),
    ] {
        contracts
            .entry(yaml_key(name))
            .or_insert_with(|| serde_yaml::from_str(yaml).unwrap());
    }
    if let Some(agents) = catalog.get_mut("agents").and_then(|v| v.as_sequence_mut()) {
        let lead_idx = agents
            .iter()
            .position(|a| a.get("system_role").and_then(|r| r.as_str()) == Some("lead"))
            .unwrap_or(0);
        if let Some(lead) = agents.get_mut(lead_idx).and_then(|a| a.as_mapping_mut()) {
            lead.entry(yaml_key("system_role"))
                .or_insert_with(|| yaml_key("lead"));
            lead.entry(yaml_key("permission_profile"))
                .or_insert_with(|| yaml_key("ORCH"));
            lead.entry(yaml_key("lead_resolution_contract"))
                .or_insert_with(|| yaml_key("LeadResolutionContract"));
        }
    }
    serde_yaml::to_string(&catalog).expect("test catalog fixture should serialize")
}

fn compile_result_from_raw_strings(
    workflow_yaml: &str,
    catalog_yaml: &str,
) -> anyhow::Result<RunPlan> {
    let wf = if workflow_yaml.lines().any(|l| l.starts_with("workflow:")) {
        workflow_yaml.to_string()
    } else {
        format!("workflow:\n  id: contract-fixture\n  family: contract_fixture\n{workflow_yaml}")
    };
    let wf_path = write_temp_fixture("workflow.yaml", &wf);
    let cat_path = write_temp_fixture("catalog.yaml", catalog_yaml);
    compiler::compile(&wf_path, &cat_path)
}

fn compile_result_from_strings(workflow_yaml: &str, catalog_yaml: &str) -> anyhow::Result<RunPlan> {
    compile_result_from_raw_strings(
        workflow_yaml,
        &catalog_with_default_system_lead(catalog_yaml),
    )
}

fn compile_from_strings(workflow_yaml: &str, catalog_yaml: &str) -> RunPlan {
    compile_result_from_strings(workflow_yaml, catalog_yaml).expect("should compile plan")
}

fn compile_error_from_strings(workflow_yaml: &str, catalog_yaml: &str) -> String {
    compile_result_from_strings(workflow_yaml, catalog_yaml)
        .expect_err("plan should fail direct-command lint")
        .to_string()
}

fn two_state_wf(owner: &str) -> String {
    format!(
        "initial_state: start\nstates:\n  start:\n    label: Start\n    type: start\n    owner: {owner}\n    transitions:\n      - {{to: done, when: 'true'}}\n  done:\n    label: Done\n    type: end\n    owner: {owner}\n"
    )
}

fn start_wf(owner: &str, extra_top: &str, extra_state: &str) -> String {
    format!("{extra_top}initial_state: start\nstates:\n  start:\n    label: Start\n    owner: {owner}\n{extra_state}")
}

fn end_wf(owner: &str, extra_state: &str) -> String {
    start_wf(owner, "", &format!("    type: end\n{extra_state}"))
}

fn builder_cat(extra_profile: &str, extra_top: &str, extra_agent: &str) -> String {
    format!(
        "backend_profiles:\n  builder_profile:\n    provider: codex_acp\n    model: gpt-5.4\n{extra_profile}{extra_top}agents:\n  - id: builder\n    backend_profile: builder_profile\n{extra_agent}"
    )
}

fn reviewer_cat(provider: &str, extra_top: &str, extra_agent: &str) -> String {
    format!(
        "backend_profiles:\n  review_profile:\n    provider: {provider}\n{extra_top}agents:\n  - id: reviewer\n    backend_profile: review_profile\n{extra_agent}"
    )
}

fn steward_wf(extra_top: &str, state_type: &str, extra_state: &str) -> String {
    format!(
        "workflow:\n  id: steward-workflow\n  family: mvp_live\n  risk_class: high\n  stack: swiftui\n{extra_top}initial_state: start\nstates:\n  start:\n    label: Start\n    type: {state_type}\n    owner: steward\n{extra_state}"
    )
}

fn steward_cat(extra_agent: &str) -> String {
    format!(
        "backend_profiles:\n  steward_profile: {{provider: claude, model: steward-model}}\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract:\n    format: json\n    required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]\nagents:\n  - id: steward\n    backend_profile: steward_profile\n    permission_profile: ORCH\n    lead_resolution_contract: LeadResolutionContract\n{extra_agent}    prompt: observe\n"
    )
}

fn p060_wf(id: &str, label: &str, extra_s1: &str) -> String {
    format!(
        "workflow:\n  id: {id}\n  family: test\n  stack: rust\ninitial_state: s1\nstates:\n  s1:\n    label: {label}\n    type: start\n    owner: lead\n{extra_s1}    transitions:\n      - {{to: s2, when: 'true'}}\n  s2:\n    label: End\n    type: end\n    owner: lead\n"
    )
}

fn p060_cat(extra_agents: &str) -> String {
    format!(
        "schema_version: 1\nbackend_profiles:\n  claude_opus: {{provider: claude_acp, model: claude-opus-4-6}}\npermission_profiles:\n  ORCH: {{}}\ncontracts:\n  LeadResolutionContract: {{format: json, required_fields: [resolution_mode]}}\nagents:\n  - {{id: lead, system_role: lead, backend_profile: claude_opus, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract, prompt: Orchestrate}}\n{extra_agents}"
    )
}

fn declares_xcode_host_tool(command: &str) -> bool {
    ["xcodebuild", "simctl", "xcrun"]
        .iter()
        .any(|tool| command.contains(tool))
}

#[test]
fn p117_transport_is_frozen_and_legacy_snapshots_keep_the_file_contract() {
    let wf_path = example_path("workflows/full-mvp-live.yaml");
    let cat_path = example_path("agents/agents.yaml");
    let mut def: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(wf_path).unwrap()).unwrap();
    let mut compile_transport = |transport: Option<&str>| {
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
        let path = write_temp_fixture("workflow.yaml", &serde_yaml::to_string(&def).unwrap());
        compiler::compile(&path, &cat_path)
    };
    let api = compile_transport(Some("versioned_api")).unwrap();
    assert!(api.versioned_outputs);
    for stock in [None, Some("files")] {
        assert!(!compile_transport(stock).unwrap().versioned_outputs);
    }
    assert!(compile_transport(Some("misspelled"))
        .unwrap_err()
        .to_string()
        .contains("artifact_transport"));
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
    let wf = workflow::definition::load(&example_path("workflows/full-mvp-live.yaml"))
        .expect("parse workflow");
    assert_eq!(wf.initial_state, "state_1_idea_received");
    assert_eq!(wf.states.len(), 22, "full-mvp-live has 22 states");

    let s1 = &wf.states["state_1_idea_received"];
    assert!(s1.is_start());
    assert_eq!(s1.owner, "lead_orchestrator");
    assert!(wf.states["state_3_initial_proposal_approval"].is_manual_gate());
    assert!(wf.states["state_12_workflow_complete"].is_end());

    let run = wf.states["state_4_proposal_reviewed"]
        .run
        .as_ref()
        .expect("state_4 run");
    let sys = run.system_task.as_ref().expect("state_4 router");
    assert_eq!(
        (sys.task_type.as_str(), sys.executor_mode.as_str()),
        ("proposal_review_router", "system.routing")
    );
    let dp = run
        .dynamic_parallel
        .as_ref()
        .expect("state_4 dynamic_parallel");
    assert_eq!(
        (dp.selector_artifact.as_str(), dp.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    let so = run
        .then
        .as_ref()
        .and_then(|t| t.first())
        .and_then(|a| a.selected_outputs_from.as_ref())
        .expect("aggregator selected_outputs");
    assert_eq!(
        (so.source_plan.as_str(), so.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    assert!(run.parallel.as_ref().is_none_or(Vec::is_empty));

    assert_eq!(
        wf.states["state_5_proposal_refined"]
            .loop_config
            .as_ref()
            .unwrap()
            .counter,
        "proposal_revision_count"
    );
}

#[test]
fn proposal_094_full_mvp_compiles_boundary_flow_with_string_approval() {
    let wf_path = example_path("workflows/full-mvp-live.yaml");
    let plan = compile_example("full-mvp-live.yaml");

    assert_eq!(
        plan.states["state_5a_proposal_decomposition_reviewed"].tasks[0].outputs,
        vec!["proposal_decomposition_plan"]
    );
    let boundary = &plan.states["state_9_quality_gate_boundary_evaluated"];
    let sys = boundary
        .system_task
        .as_ref()
        .expect("P094 boundary evaluator");
    assert_eq!(
        (sys.task_type.as_str(), sys.executor_mode.as_str()),
        (
            "quality_gate_boundary_evaluator",
            "system.quality_gate_boundary"
        )
    );

    let approval_def = workflow::definition::load(&wf_path)
        .unwrap()
        .states
        .remove("state_9_blocker_boundary_approval")
        .unwrap();
    assert_eq!(approval_def.approval.as_deref(), Some("required"));
    assert!(approval_def.transitions.as_ref().unwrap().iter().any(|t| {
        t.to == "state_9_implementation_reviewed" && t.when == "approval.rejected == true"
    }));
    for (status, target) in [
        (
            "blocker_boundary_status.status == 'output_settlement_required'",
            "state_9_output_settlement_recovery",
        ),
        (
            "blocker_boundary_status.status == 'side_effect_reconciliation_required'",
            "state_9_side_effect_reconciliation",
        ),
        (
            "blocker_boundary_status.status == 'runtime_recovery_required'",
            "state_9_runtime_recovery",
        ),
        (
            "blocker_boundary_status.status == 'invalid_claim'",
            "state_9_implementation_reviewed",
        ),
    ] {
        assert!(
            boundary
                .transitions
                .iter()
                .any(|t| t.condition == status && t.to == target),
            "{status} -> {target}"
        );
    }
}

#[test]
fn proposal_094_boundary_accepted_transitions_are_mutually_exclusive() {
    let wf = workflow::definition::load(&example_path("workflows/full-mvp-live.yaml")).unwrap();
    let accepted = &wf.states["state_9_blocker_boundary_accepted"];
    let transitions = accepted.transitions.as_ref().unwrap();
    let outputs = accepted.run.as_ref().unwrap().sequence.as_ref().unwrap()[0]
        .outputs
        .as_ref()
        .unwrap();
    assert!(!outputs
        .iter()
        .any(|o| o == "blocker_boundary_approval_request"));

    for (target, required_terms) in [
        (
            "state_9_followup_proposal_seeded",
            &["followup_proposal_required == true"][..],
        ),
        (
            "state_9_external_evidence_blocked",
            &[
                "has_release_blocking_external_blockers == true",
                "has_no_release_blocking_external_blockers == false",
                "followup_proposal_required == false",
            ][..],
        ),
        (
            "state_11_manual_release",
            &[
                "has_release_blocking_external_blockers == false",
                "has_no_release_blocking_external_blockers == true",
                "followup_proposal_required == false",
            ][..],
        ),
    ] {
        assert!(
            transitions
                .iter()
                .any(|t| t.to == target && required_terms.iter().all(|term| t.when.contains(term))),
            "{target}"
        );
    }
}

#[test]
fn test_parse_agent_catalog() {
    let cat = workflow::catalog::load(&example_path("agents/agents.yaml")).unwrap();
    let profiles = cat.backend_profiles.as_ref().unwrap();
    for key in ["claude_orchestrator_high", "codex_builder_high"] {
        assert!(profiles.contains_key(key));
    }
    let agents = cat.agents.as_ref().unwrap();
    for id in [
        "lead_orchestrator",
        "code_writer",
        "proposal_writer",
        "proposal_reviewer_ux",
        "proposal_review_router",
        "proposal_reviewer_macos",
        "proposal_reviewer_rust_architect",
        "proposal_reviewer_reliability",
        "proposal_reviewer_security",
        "proposal_reviewer_api_contract",
        "proposal_reviewer_observability_rollout",
    ] {
        assert!(agents.iter().any(|a| a.id == id), "missing {id}");
    }
    let contracts = cat.contracts.as_ref().unwrap();
    assert!(contracts.contains_key("agent_selection_plan_v1"));
    assert!(contracts.contains_key("review_corpus_bundle_v2"));
    for core in [
        "proposal_reviewer_macos",
        "proposal_reviewer_apple_architect",
        "proposal_reviewer_rust_architect",
        "proposal_reviewer_reliability",
        "proposal_reviewer_security",
        "proposal_reviewer_api_contract",
        "proposal_reviewer_observability_rollout",
    ] {
        let routing = agents
            .iter()
            .find(|a| a.id == core)
            .unwrap()
            .routing
            .as_ref()
            .unwrap();
        assert!(routing.enabled_for_proposal_review, "{core}");
        assert_eq!(routing.rollout_wave.as_deref(), Some("phase_3_core"));
    }
    let perf = agents
        .iter()
        .find(|a| a.id == "proposal_reviewer_performance")
        .unwrap()
        .routing
        .as_ref()
        .unwrap();
    assert!(!perf.enabled_for_proposal_review);
    assert_eq!(perf.rollout_wave.as_deref(), Some("later_wave"));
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
    assert_eq!(
        (lead.id.as_str(), lead.system_role),
        (
            "lead_orchestrator",
            Some(workflow::catalog::SystemRole::Lead)
        )
    );
    let pw = agents.iter().find(|a| a.id == "proposal_writer").unwrap();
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
    let agents = cat.agents.as_ref().unwrap();
    let contracts = cat.contracts.as_ref().unwrap();
    for cid in ["agent_selection_plan_v1", "review_corpus_bundle_v2"] {
        assert!(contracts.contains_key(cid), "missing {cid}");
    }
    for id in [
        "proposal_review_router",
        "proposal_reviewer_macos",
        "proposal_reviewer_apple_architect",
        "proposal_reviewer_rust_architect",
        "proposal_reviewer_reliability",
        "proposal_reviewer_security",
        "proposal_reviewer_api_contract",
        "proposal_reviewer_observability_rollout",
    ] {
        let agent = agents
            .iter()
            .find(|a| a.id == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        if id != "proposal_review_router" {
            let r = agent.routing.as_ref().unwrap();
            assert!(r.enabled_for_proposal_review, "{id}");
            assert_eq!(r.rollout_wave.as_deref(), Some("phase_3_core"));
        }
    }
    for id in [
        "proposal_reviewer_reliability",
        "proposal_reviewer_security",
        "proposal_reviewer_api_contract",
        "proposal_reviewer_observability_rollout",
    ] {
        let r = agents
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .routing
            .as_ref()
            .unwrap();
        assert!(
            !r.strong_proposal_keywords.is_empty()
                && !r.strong_repo_files.is_empty()
                && !r.strong_repo_symbols.is_empty(),
            "{id}"
        );
    }
    let perf = agents
        .iter()
        .find(|a| a.id == "proposal_reviewer_performance")
        .unwrap()
        .routing
        .as_ref()
        .unwrap();
    assert!(!perf.enabled_for_proposal_review);
    assert_eq!(perf.rollout_wave.as_deref(), Some("later_wave"));
}

#[test]
fn p060_canonical_workflow_uses_dynamic_reviewer_routing() {
    let plan = compile_example("workflow.yaml");
    let state = &plan.states["state_4_proposal_reviewed"];
    let sys = state.system_task.as_ref().unwrap();
    assert_eq!(
        (sys.task_type.as_str(), sys.executor_mode.as_str()),
        ("proposal_review_router", "system.routing")
    );
    let dp = state.dynamic_parallel.as_ref().unwrap();
    assert_eq!(
        (dp.selector_artifact.as_str(), dp.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    assert!(
        state
            .tasks
            .iter()
            .filter(|t| t.phase == 0 && t.agent.agent_id.starts_with("proposal_reviewer_"))
            .count()
            == 0
    );
    let agg = state
        .tasks
        .iter()
        .find(|t| t.phase > 0 && t.task_name == "aggregate_proposal_reviews")
        .unwrap();
    assert!(agg.outputs.iter().any(|o| o == "review_corpus_bundle_v2"));
    assert!(!agg.outputs.iter().any(|o| o == "review_corpus_bundle"));
    let so = agg.selected_outputs_from.as_ref().unwrap();
    assert_eq!(
        (so.source_plan.as_str(), so.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    assert!(plan.dynamic_candidate_bindings.len() >= 6);
}

#[test]
fn compile_full_mvp_live_from_small_stack_caller() {
    let wf_path = example_path("workflows/full-mvp-live.yaml");
    let cat_path = example_path("agents/agents.yaml");
    let plan = std::thread::Builder::new()
        .name("small-stack-workflow-compile-caller".to_string())
        .stack_size(512 * 1024)
        .spawn(move || compiler::compile(&wf_path, &cat_path))
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(plan.initial_state, "state_1_idea_received");
    assert!(plan.states.contains_key("state_12_workflow_complete"));
}

#[test]
fn p060_full_mvp_dynamic_workflow_does_not_require_fixed_quartet_refinement_inputs() {
    for wf_file in ["workflow.yaml", "full-mvp-live.yaml"] {
        let wf =
            workflow::definition::load(&example_path(&format!("workflows/{wf_file}"))).unwrap();
        let inputs = wf.states["state_5_proposal_refined"]
            .run
            .as_ref()
            .unwrap()
            .sequence
            .as_ref()
            .unwrap()[0]
            .inputs
            .as_deref()
            .unwrap_or(&[]);
        for legacy in [
            "proposal_review_po",
            "proposal_review_ux",
            "proposal_review_ui",
            "proposal_review_architect",
            "review_corpus_bundle",
        ] {
            assert!(!inputs.iter().any(|i| i == legacy), "{wf_file} {legacy}");
        }
        assert!(inputs.iter().any(|i| i == "review_corpus_bundle_v2"));
    }
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_missing_system_lead() {
    let err = compile_result_from_raw_strings(
        &two_state_wf("reviewer"),
        "backend_profiles:\n  claude_review: {provider: claude_acp}\nagents:\n  - {id: reviewer, backend_profile: claude_review}\n",
    ).unwrap_err().to_string();
    assert!(err.contains("lead_missing"), "{err}");
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_duplicate_system_leads() {
    let err = compile_result_from_raw_strings(
        &two_state_wf("lead_one"),
        "backend_profiles:\n  claude_review: {provider: claude_acp}\nagents:\n  - {id: lead_one, system_role: lead, backend_profile: claude_review}\n  - {id: lead_two, system_role: lead, backend_profile: claude_review}\n",
    ).unwrap_err().to_string();
    assert!(err.contains("lead_ambiguous"), "{err}");
}

#[test]
fn proposal_017_phase_c_executable_catalog_allows_exactly_one_system_lead() {
    let catalog = "backend_profiles:\n  claude_review: {provider: claude_acp}\npermission_profiles:\n  ORCH: {}\ncontracts:\n  LeadResolutionContract: {format: json, required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]}\nagents:\n  - {id: lead, system_role: lead, backend_profile: claude_review, permission_profile: ORCH, lead_resolution_contract: LeadResolutionContract}\n  - {id: reviewer, backend_profile: claude_review}\n";
    let plan = compile_result_from_raw_strings(&two_state_wf("lead"), catalog).unwrap();
    assert_eq!(plan.initial_state, "start");
}

#[test]
fn proposal_017_phase_c_executable_catalog_rejects_lead_without_resolution_contract() {
    let err = compile_result_from_raw_strings(
        &two_state_wf("lead"),
        "backend_profiles:\n  claude_review: {provider: claude_acp}\npermission_profiles:\n  ORCH: {}\nagents:\n  - {id: lead, system_role: lead, backend_profile: claude_review, permission_profile: ORCH}\n",
    ).unwrap_err().to_string();
    assert!(err.contains("lead_resolution_contract_missing"), "{err}");
}

#[test]
fn p051_example_catalogs_explicitly_mark_xcode_required_tools_for_host_execution() {
    for rel in ["agents/agents.yaml"] {
        let cat = workflow::catalog::load(&example_path(rel)).unwrap();
        let missing: Vec<_> = cat
            .agents
            .as_ref()
            .unwrap()
            .iter()
            .filter(|a| {
                a.required_tools
                    .as_ref()
                    .is_some_and(|t| t.iter().any(|c| declares_xcode_host_tool(c)))
                    && a.requires_xcode_host_execution != Some(true)
            })
            .map(|a| a.id.clone())
            .collect();
        assert!(missing.is_empty(), "{rel}: {missing:?}");
    }
}

#[test]
fn implementation_agents_consume_control_plane_git_evidence_without_direct_git_tools() {
    let cat_path = example_path("agents/agents.yaml");
    let cat = workflow::catalog::load(&cat_path).unwrap();
    let agents = cat.agents.as_ref().unwrap();
    let code_writer = agents.iter().find(|a| a.id == "code_writer").unwrap();
    assert!(!code_writer
        .outputs
        .as_ref()
        .is_some_and(|o| o.iter().any(|x| x == "changed_files_manifest")));

    for id in [
        "code_writer",
        "proposal_implementation_auditor",
        "security_checker",
        "prepush_code_reviewer",
    ] {
        let agent = agents.iter().find(|a| a.id == id).unwrap();
        let git_tools: Vec<_> = agent
            .required_tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|t| t.trim_start().starts_with("git "))
            .collect();
        assert!(git_tools.is_empty(), "{id}: {git_tools:?}");
    }

    let plan = compile_example("full-mvp-live.yaml");
    for id in [
        "proposal_implementation_auditor",
        "security_checker",
        "prepush_code_reviewer",
    ] {
        let agent = agents.iter().find(|a| a.id == id).unwrap();
        assert!(
            agent
                .inputs
                .as_ref()
                .is_some_and(|i| i.iter().any(|x| x == "changed_files_manifest")),
            "{id}"
        );
        let task = plan
            .states
            .values()
            .flat_map(|s| s.tasks.iter())
            .find(|t| t.agent.agent_id == id)
            .unwrap();
        let prompt = format!(
            "{}\n{}",
            task.agent.prompt.as_deref().unwrap_or_default(),
            task.agent.resolved_skill.as_ref().unwrap().injected_content
        );
        assert!(
            (prompt.contains("Do not run `git status`, `git diff`, or `git rev-parse`")
                || prompt.contains("Never invoke `git status`, `git diff`, or `git rev-parse`"))
                && (prompt.contains("do not read `.git`") || prompt.contains("never read `.git`")),
            "{id}"
        );
    }

    let cw_prompt = code_writer.prompt.as_deref().unwrap_or_default();
    for term in [
        "git status",
        "git diff",
        "git rev-parse",
        "Git evidence is generated by the control plane",
    ] {
        assert!(
            cw_prompt.contains(term),
            "code_writer prompt missing {term}"
        );
    }

    let raw_cat: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&cat_path).unwrap()).unwrap();
    for pid in ["CODE_WRITE", "RO_VERIFY", "RO_PREPUSH_VERIFY"] {
        let p = &raw_cat["permission_profiles"][pid];
        for cap in ["status", "diff", "checkout"] {
            assert_eq!(p["git"][cap].as_bool(), Some(false), "{pid}.git.{cap}");
        }
        assert!(
            p["shell"]["allow"]
                .as_sequence()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .all(|e| !e.trim_start().starts_with("git ")),
            "{pid}"
        );
        assert!(
            p["filesystem"]["deny"]
                .as_sequence()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .any(|d| d.ends_with("/.git")),
            "{pid}"
        );
    }

    let cw_tasks: Vec<_> = plan
        .states
        .values()
        .flat_map(|s| s.tasks.iter())
        .filter(|t| t.agent.agent_id == "code_writer")
        .collect();
    assert!(!cw_tasks.is_empty());
    assert!(cw_tasks
        .iter()
        .all(|t| t.outputs.iter().any(|o| o == "changed_files_manifest")));
}

#[test]
fn p051_parallel_workflow_freezes_two_brokered_xcode_lanes() {
    let plan = compile_from_strings(
        "initial_state: review\nstates:\n  review:\n    label: Parallel Xcode review\n    type: end\n    owner: ux_reviewer\n    run:\n      parallel:\n        - {agent: ux_reviewer, task: Review UX through Xcode}\n        - {agent: ui_reviewer, task: Review UI through Xcode}\n",
        "backend_profiles:\n  xcode_reviewer: {provider: claude_acp, model: sonnet, mcp: [xcode]}\nagents:\n  - {id: ux_reviewer, backend_profile: xcode_reviewer}\n  - {id: ui_reviewer, backend_profile: xcode_reviewer}\n",
    );
    let review = &plan.states["review"];
    assert_eq!(review.tasks.len(), 2);
    for id in ["ux_reviewer", "ui_reviewer"] {
        let task = review
            .tasks
            .iter()
            .find(|t| t.agent.agent_id == id)
            .unwrap();
        assert!(task.parallel && task.agent.xcode_broker_required);
        assert_eq!(task.agent.requested_mcp_server_ids, vec!["xcode"]);
    }
}

#[test]
fn test_compile_full_mvp_live_plan() {
    let plan = compile_example("full-mvp-live.yaml");
    assert_eq!(
        (plan.initial_state.as_str(), plan.states.len()),
        ("state_1_idea_received", 22)
    );
    for out in ["delivery_receipt", "run_report", "run_state"] {
        assert!(
            plan.artifact_paths[out].starts_with("${CHAINWORKS_META_ROOT:-.chainworks}/"),
            "{out}"
        );
    }

    let s1 = &plan.states["state_1_idea_received"].owner;
    assert_eq!(
        (
            s1.agent_id.as_str(),
            s1.provider.as_str(),
            s1.model.as_deref(),
            s1.effort.as_deref()
        ),
        (
            "lead_orchestrator",
            "codex",
            Some("gpt-6.1-sol"),
            Some("high")
        )
    );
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

    assert!(plan.escalation_policies.iter().any(|p| {
        p.policy_id == "lead_implementation_start_quota_escalation"
            && p.applies_to_stage_id.as_deref() == Some("state_7_implementation_started")
    }));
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
        assert!(
            plan.escalation_policies
                .iter()
                .any(|p| p.policy_id == pid
                    && p.applies_to_backend_profile_id.as_deref() == Some(bp)),
            "{pid}"
        );
    }

    let cw = &plan.states["state_7_implementation_started"]
        .tasks
        .iter()
        .find(|t| t.agent.agent_id == "code_writer")
        .unwrap()
        .agent;
    assert_eq!(
        (
            cw.provider.as_str(),
            cw.model.as_deref(),
            cw.effort.as_deref()
        ),
        ("claude", Some("claude-sonnet-5-5"), None)
    );
    assert_eq!(cw.requested_mcp_server_ids, vec!["xcode"]);

    let pw = &plan.states["state_2_proposal_drafted"].owner;
    assert_eq!(pw.requested_mcp_server_ids, vec!["context7"]);
    assert!(!pw.xcode_broker_required);
    assert_eq!(
        pw.session_reuse_scope.as_deref(),
        Some("same_agent_family_within_run")
    );
    assert_eq!(
        pw.session_family_id.as_deref(),
        Some("proposal_authoring_loop")
    );

    for gate in [
        "state_3_initial_proposal_approval",
        "state_6_implementation_approval",
        "state_11_manual_release",
    ] {
        assert!(plan.states[gate].is_manual_gate, "{gate}");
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
        let plan = compile_example(wf);
        assert_eq!(
            plan.variables["audit_target_status"].as_str(),
            Some("implemented"),
            "{wf}"
        );
        assert_eq!(
            plan.variables["implementation_review_target_status"].as_str(),
            Some("code_complete"),
            "{wf}"
        );
    }
}

#[test]
fn implementation_review_transitions_use_aggregate_review_summary_not_self_assessment() {
    for wf in ["workflow.yaml", "full-mvp-live.yaml"] {
        let state = &compile_example(wf).states["state_9_implementation_reviewed"];
        let release = state
            .transitions
            .iter()
            .find(|t| t.to == "state_11_manual_release")
            .unwrap();
        let refine = state
            .transitions
            .iter()
            .find(|t| t.condition.contains("return_to_code_refine"))
            .unwrap();
        for (t, needle) in [
            (release, "enter_manual_release"),
            (refine, "return_to_code_refine"),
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
    let plan = compile_from_strings(
        &end_wf("builder", "    run:\n      sequence:\n        - {agent: builder, task: build}\n"),
        &builder_cat(
            "    mcp: [xcode]\n",
            "permission_profiles:\n  CODE:\n    shell:\n      allow: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n",
            "    permission_profile: CODE\n    required_tools: [simctl list devices]\n    prompt: Build through the declared commands.\n",
        ),
    );
    let agent = &plan.states["start"].owner;
    assert!(
        agent.xcode_broker_required
            && agent.xcode_shim_injection_signal
            && agent.requires_xcode_host_execution
    );
}

#[test]
fn p051_catalog_lint_rejects_structured_absolute_xcode_paths() {
    let err = compile_error_from_strings(
        &end_wf("builder", ""),
        &builder_cat("", "", "    required_tools: ['/usr/bin/xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n"),
    );
    assert!(
        err.contains("P051 direct-command catalog lint failed")
            && err.contains("p051_absolute_xcode_tool_path"),
        "{err}"
    );
}

#[test]
fn p051_catalog_lint_rejects_unknown_xcrun_flags() {
    let err = compile_error_from_strings(
        &end_wf("builder", ""),
        &builder_cat(
            "",
            "",
            "    required_tools: ['xcrun --diagnose simctl list devices']\n",
        ),
    );
    assert!(
        err.contains("P051 direct-command catalog lint failed")
            && err.contains("p051_xcrun_unknown_flag"),
        "{err}"
    );
}

#[test]
fn p051_catalog_lint_allows_proposal_non_consuming_xcrun_flags() {
    compile_from_strings(
        &end_wf("builder", ""),
        &builder_cat(
            "", "",
            "    required_tools:\n      - xcrun --verbose --log simctl list devices\n      - xcrun --no-cache --kill-cache xcodebuild -version\n      - xcrun --show-sdk-platform-path --sdk iphoneos\n      - xcrun -l swift --version\n      - xcrun --help\n      - xcrun -h\n      - xcrun --version\n",
        ),
    );
}

#[test]
fn p051_workflow_run_task_sets_xcode_signals_for_invoked_agent() {
    let plan = compile_from_strings(
        &end_wf("builder", "    run:\n      sequence:\n        - {agent: builder, task: 'xcodebuild -project \"Chainworks Forge.xcodeproj\" build'}\n"),
        &builder_cat("", "", "    prompt: Build from workflow task instructions.\n"),
    );
    let agent = &plan.states["start"].owner;
    assert!(agent.xcode_shim_injection_signal && agent.requires_xcode_host_execution);
}

#[test]
fn p051_workflow_run_task_rejects_direct_mcpbridge_bypass() {
    let err = compile_error_from_strings(
        &end_wf(
            "builder",
            "    run:\n      sequence:\n        - {agent: builder, task: xcrun mcpbridge}\n",
        ),
        &builder_cat(
            "",
            "",
            "    prompt: Build from workflow task instructions.\n",
        ),
    );
    assert!(
        err.contains("states.start.run.sequence[0].task")
            && err.contains("p051_direct_mcpbridge_command"),
        "{err}"
    );
}

#[test]
fn p051_agent_adapter_raw_commands_set_xcode_signals_for_agent() {
    let plan = compile_from_strings(
        &end_wf("builder", ""),
        &builder_cat("", "", "    prompt: Build from adapter-specific launch instructions.\n    codex:\n      launch:\n        commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n"),
    );
    let agent = &plan.states["start"].owner;
    assert!(agent.xcode_shim_injection_signal && agent.requires_xcode_host_execution);
}

#[test]
fn p051_agent_adapter_raw_commands_reject_direct_mcpbridge_bypass() {
    let err = compile_error_from_strings(
        &end_wf("builder", ""),
        &builder_cat("", "", "    prompt: Build from adapter-specific launch instructions.\n    auggie:\n      session_new:\n        args: [xcrun mcpbridge]\n"),
    );
    assert!(
        err.contains("agents.builder.auggie.session_new.args[0]")
            && err.contains("p051_direct_mcpbridge_command"),
        "{err}"
    );
}

#[test]
fn p051_agent_allowed_commands_set_xcode_signals_for_agent() {
    let plan = compile_from_strings(
        &end_wf("builder", ""),
        &builder_cat("", "", "    prompt: Build from declared allowed commands.\n    allowed_commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n"),
    );
    let agent = &plan.states["start"].owner;
    assert!(agent.xcode_shim_injection_signal && agent.requires_xcode_host_execution);
}

#[test]
fn p051_workflow_state_raw_shell_commands_set_xcode_signals_for_owner() {
    let plan = compile_from_strings(
        &end_wf("builder", "    tools:\n      shell:\n        commands: ['xcodebuild -project \"Chainworks Forge.xcodeproj\" build']\n"),
        &builder_cat("", "", "    prompt: Build from state-owned shell commands.\n"),
    );
    let agent = &plan.states["start"].owner;
    assert!(agent.xcode_shim_injection_signal && agent.requires_xcode_host_execution);
}

#[test]
fn p051_workflow_state_raw_shell_commands_reject_direct_mcpbridge_bypass() {
    let err = compile_error_from_strings(
        &end_wf(
            "builder",
            "    tools:\n      shell:\n        commands: [xcrun mcpbridge]\n",
        ),
        &builder_cat(
            "",
            "",
            "    prompt: Build from state-owned shell commands.\n",
        ),
    );
    assert!(
        err.contains("states.start.tools.shell.commands[0]")
            && err.contains("p051_direct_mcpbridge_command"),
        "{err}"
    );
}

#[test]
fn steward_metadata_contract_tests_freeze_workflow_metadata_and_parsed_snapshots() {
    let plan = compile_from_strings(
        &steward_wf(
            "  name: Steward Workflow\nvariables:\n  max_iterations: 2\n",
            "end",
            "",
        ),
        &steward_cat(""),
    );
    assert_eq!(plan.workflow_family.as_deref(), Some("mvp_live"));
    assert_eq!(plan.risk_class.as_deref(), Some("high"));
    assert_eq!(plan.stack.as_deref(), Some("swiftui"));
    assert_eq!(
        (
            plan.workflow_snapshot_hash.len(),
            plan.catalog_snapshot_hash.len()
        ),
        (64, 64)
    );
    assert!(plan
        .workflow_snapshot_json
        .contains("\"initial_state\":\"start\""));
    assert!(plan.catalog_snapshot_json.contains("\"backend_profiles\""));
}

#[test]
fn compile_from_snapshot_json_preserves_frozen_plan_truth() {
    let wf = steward_wf(
        "",
        "start",
        "    run:\n      sequence:\n        - {agent: steward, task: observe}\n",
    );
    let cat = catalog_with_default_system_lead(&steward_cat(""));
    let wf_path = write_temp_fixture("snapshot-workflow.yaml", &wf);
    let cat_path = write_temp_fixture("snapshot-catalog.yaml", &cat);
    let plan = compiler::compile(&wf_path, &cat_path).unwrap();

    fs::write(&wf_path, "not: valid: yaml").unwrap();
    let snap = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        &cat_path,
    )
    .unwrap();
    assert_eq!(snap.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    assert_eq!(snap.catalog_snapshot_hash, plan.catalog_snapshot_hash);
    assert_eq!(snap.workflow_family, plan.workflow_family);
    assert!(snap.states.contains_key("start"));
}

#[test]
fn compile_from_snapshot_json_rejects_policy_snapshot_without_format_version() {
    let wf = steward_wf(
        "",
        "start",
        "    run:\n      sequence:\n        - {agent: steward, task: observe}\n",
    );
    let cat = catalog_with_default_system_lead(&steward_cat(
        "    toolchain_cache_policy: {version: 1, enabled: true, xcode_scope: run, go_scope: session}\n",
    ));
    let wf_path = write_temp_fixture("snapshot-policy-workflow.yaml", &wf);
    let cat_path = write_temp_fixture("snapshot-policy-catalog.yaml", &cat);
    let plan = compiler::compile(&wf_path, &cat_path).unwrap();

    let mut snap: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    snap.as_object_mut()
        .unwrap()
        .remove("catalog_snapshot_format_version");
    let err = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &serde_json::to_string(&snap).unwrap(),
        &cat_path,
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("frozen_snapshot_contract_incompatible"),
        "{err}"
    );
}

#[test]
fn steward_metadata_contract_tests_snapshot_hashes_are_canonical_over_yaml_ordering() {
    let cat_a = "backend_profiles:\n  steward_profile:\n    provider: claude\n    model: steward-model\nagents:\n  - id: steward\n    system_role: lead\n    backend_profile: steward_profile\n    prompt: observe\n";
    let cat_b = "agents:\n  - prompt: observe\n    backend_profile: steward_profile\n    system_role: lead\n    id: steward\nbackend_profiles:\n  steward_profile:\n    model: steward-model\n    provider: claude\n";
    let wf_a = steward_wf(
        "  name: Steward Workflow\nvariables:\n  max_iterations: 2\n",
        "end",
        "",
    );
    let wf_b = "states:\n  start:\n    owner: steward\n    type: end\n    label: Start\ninitial_state: start\nvariables:\n  max_iterations: 2\nworkflow:\n  stack: swiftui\n  risk_class: high\n  family: mvp_live\n  name: Steward Workflow\n  id: steward-workflow\n";
    let plan_a = compile_from_strings(&wf_a, cat_a);
    let plan_b = compile_from_strings(wf_b, cat_b);
    assert_eq!(plan_a.workflow_snapshot_json, plan_b.workflow_snapshot_json);
    assert_eq!(plan_a.catalog_snapshot_json, plan_b.catalog_snapshot_json);
    assert_eq!(plan_a.workflow_snapshot_hash, plan_b.workflow_snapshot_hash);
    assert_eq!(plan_a.catalog_snapshot_hash, plan_b.catalog_snapshot_hash);
}

#[test]
fn test_compile_n_phase_ordering() {
    let plan = compile_example("full-mvp-live.yaml");
    let s11 = &plan.states["state_11_manual_release"];
    assert!(s11.is_manual_gate);
    assert_eq!(
        s11.post_approval_tasks
            .iter()
            .map(|t| t.phase)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );

    let s9 = &plan.states["state_9_implementation_reviewed"];
    let at = |phase: u32| {
        s9.tasks
            .iter()
            .filter(|t| t.phase == phase)
            .collect::<Vec<_>>()
    };
    assert_eq!(at(0).len(), 2);
    assert!(at(0).iter().all(|t| t.parallel));

    let p1 = at(1);
    assert_eq!(
        (p1.len(), p1[0].agent.agent_id.as_str()),
        (1, "proposal_implementation_auditor")
    );
    assert!(
        p1[0].agent.requested_mcp_server_ids.is_empty()
            && !p1[0].agent.xcode_broker_required
            && p1[0].agent.requires_xcode_host_execution
    );

    let p2 = at(2);
    assert_eq!(
        (p2.len(), p2[0].agent.agent_id.as_str()),
        (1, "prepush_code_reviewer")
    );
    assert!(
        p2[0].agent.requested_mcp_server_ids.is_empty()
            && !p2[0].agent.xcode_broker_required
            && !p2[0].agent.requires_xcode_host_execution
    );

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
    let s4_p1: Vec<_> = s4.tasks.iter().filter(|t| t.phase == 1).collect();
    assert_eq!(
        (s4_p1.len(), s4_p1[0].task_name.as_str(), s4_p1[0].parallel),
        (1, "aggregate_proposal_reviews", false)
    );
}

#[test]
fn test_output_contract_is_authoritative_and_carries_human_format() {
    let plan = compile_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review_po]}\n"),
        &reviewer_cat(
            "codex_acp",
            "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, raw_artifact_name: proposal_review_raw, normalized_artifact_name: proposal_review_normalized, required_fields: [agent_id, verdict]}\n  proposal_review_po: {format: text, human_format: prose, machine_format: yaml, validation_mode: lenient, raw_artifact_name: proposal_review_po_raw, normalized_artifact_name: proposal_review_po, required_fields: [wrong_field]}\n",
            "    outputs: [proposal_review_po]\n    output_contract: proposal_review_v1\n",
        ),
    );
    let s = &plan.states["start"].tasks[0].output_schemas["proposal_review_po"];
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
    assert_eq!(s.required_fields, vec!["agent_id", "verdict"]);
}

#[test]
fn proposal_061_catalog_provider_aliases_use_shared_provider_family_resolver() {
    let wf = start_wf(
        "reviewer",
        "",
        "    run:\n      sequence:\n        - {agent: reviewer, task: write_review}\n",
    );
    let plan = compile_from_strings(&wf, &reviewer_cat("openai_codex", "", ""));
    assert_eq!(plan.states["start"].owner.provider, "codex");
    assert_eq!(plan.states["start"].tasks[0].agent.provider, "codex");
}

#[test]
fn proposal_061_catalog_unknown_provider_fails_validation() {
    let wf = start_wf(
        "reviewer",
        "",
        "    run:\n      sequence:\n        - {agent: reviewer, task: write_review}\n",
    );
    let msg = format!(
        "{:#}",
        compile_result_from_strings(&wf, &reviewer_cat("mystery_acp", "", "")).unwrap_err()
    );
    assert!(
        msg.contains("unknown provider family alias: mystery_acp")
            && msg.contains("Agent 'reviewer' backend_profile 'review_profile'"),
        "{msg}"
    );
}

#[test]
fn proposal_053_output_policies_compile_reuse_policy() {
    let plan = compile_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - agent: reviewer\n          task: write_review\n          outputs: [proposal_review]\n          output_policies:\n            proposal_review: {reuse_policy: allow_unchanged_existing}\n"),
        &reviewer_cat("codex_acp", "", "    outputs: [proposal_review]\n"),
    );
    assert_eq!(
        plan.states["start"].tasks[0].output_policies["proposal_review"].reuse_policy,
        OutputReusePolicy::AllowUnchangedExisting
    );
}

#[test]
fn proposal_053_output_policies_reject_unknown_output_keys() {
    let err = compile_result_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - agent: reviewer\n          task: write_review\n          outputs: [proposal_review]\n          output_policies:\n            stale_review: {reuse_policy: allow_unchanged_existing}\n"),
        &reviewer_cat("codex_acp", "", "    outputs: [proposal_review]\n"),
    ).unwrap_err();
    assert!(
        err.to_string()
            .contains("output_policies key 'stale_review'"),
        "{err}"
    );
}

#[test]
fn proposal_053_output_policies_reject_unknown_reuse_policy_values() {
    let err = compile_result_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - agent: reviewer\n          task: write_review\n          outputs: [proposal_review]\n          output_policies:\n            proposal_review: {reuse_policy: sometimes_reuse}\n"),
        &reviewer_cat("codex_acp", "", "    outputs: [proposal_review]\n"),
    ).unwrap_err();
    assert!(
        err.to_string().contains("loading workflow definition"),
        "{err}"
    );
}

#[test]
fn proposal_053_legacy_broad_discovery_policy_defaults_disabled() {
    let plan = compile_from_strings(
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
    let plan = compile_from_strings(
        &start_wf(
            "reviewer",
            "discovery:\n  legacy_broad_discovery_policy: workflow_opt_in\n",
            "",
        ),
        &reviewer_cat("codex_acp", "", ""),
    );
    assert_eq!(
        plan.legacy_broad_discovery_policy,
        LegacyBroadDiscoveryPolicy::WorkflowOptIn
    );
}

#[test]
fn proposal_053_legacy_broad_discovery_policy_rejects_unknown_values() {
    let err = compile_result_from_strings(
        &start_wf(
            "reviewer",
            "discovery:\n  legacy_broad_discovery_policy: always\n",
            "",
        ),
        &reviewer_cat("codex_acp", "", ""),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("loading workflow definition"),
        "{err}"
    );
}

#[test]
fn test_multi_output_agent_output_contract_only_binds_matching_output() {
    let plan = compile_from_strings(
        &start_wf("writer", "", "    run:\n      sequence:\n        - {agent: writer, task: write_outputs, outputs: [implementation_progress, implementation_self_assessment, changed_files_manifest, tests_result]}\n"),
        "backend_profiles:\n  writer_profile: {provider: codex_acp}\ncontracts:\n  implementation_self_assessment_v1: {format: json, validation_mode: strict_structured, required_fields: [seemingly_complete]}\n  implementation_self_assessment_v2: {format: json, validation_mode: strict_structured, required_fields: [implementation_complete]}\n  implementation_progress: {format: markdown, validation_mode: lenient, required_fields: []}\n  changed_files_manifest: {format: json, validation_mode: strict_structured, required_fields: [files]}\n  tests_result: {format: json, validation_mode: strict_structured, required_fields: [status]}\nagents:\n  - {id: writer, backend_profile: writer_profile, outputs: [implementation_progress, implementation_self_assessment, changed_files_manifest, tests_result], output_contract: implementation_self_assessment_v2}\n",
    );
    let schemas = &plan.states["start"].tasks[0].output_schemas;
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
    let plan = compile_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review_normalized, proposal_review_raw]}\n"),
        &reviewer_cat(
            "codex_acp",
            "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, raw_artifact_name: proposal_review_raw, normalized_artifact_name: proposal_review_normalized, required_fields: [agent_id, verdict]}\n",
            "    outputs: [proposal_review_normalized, proposal_review_raw]\n",
        ),
    );
    let schemas = &plan.states["start"].tasks[0].output_schemas;
    assert_eq!(
        schemas["proposal_review_normalized"].contract_id,
        "proposal_review_v1"
    );
    assert_eq!(
        schemas["proposal_review_raw"].contract_id,
        "proposal_review_v1"
    );
    assert_eq!(
        schemas["proposal_review_normalized"]
            .normalized_artifact_name
            .as_deref(),
        Some("proposal_review_normalized")
    );
    assert_eq!(
        schemas["proposal_review_raw"].raw_artifact_name.as_deref(),
        Some("proposal_review_raw")
    );
}

#[test]
fn test_contract_binding_uses_versioned_and_stem_fallbacks() {
    let plan = compile_from_strings(
        &start_wf("reviewer", "", "    run:\n      sequence:\n        - {agent: reviewer, task: write_review, outputs: [proposal_review, proposal_review_v2, proposal_review-v3]}\n"),
        &reviewer_cat(
            "codex_acp",
            "contracts:\n  proposal_review_v1: {format: json, human_format: markdown, machine_format: json, validation_mode: strict_structured, required_fields: [agent_id, verdict]}\n",
            "    outputs: [proposal_review, proposal_review_v2]\n",
        ),
    );
    let schemas = &plan.states["start"].tasks[0].output_schemas;
    for key in [
        "proposal_review",
        "proposal_review_v2",
        "proposal_review-v3",
    ] {
        assert_eq!(schemas[key].contract_id, "proposal_review_v1");
    }
    assert_eq!(
        schemas["proposal_review"].human_format.as_deref(),
        Some("markdown")
    );
    assert_eq!(
        schemas["proposal_review_v2"].machine_format.as_deref(),
        Some("json")
    );
    assert_eq!(
        schemas["proposal_review-v3"].machine_format.as_deref(),
        Some("json")
    );
}

#[test]
fn p060_dynamic_candidate_bindings_from_routing_metadata() {
    let catalog_yaml = r#"schema_version: 1
backend_profiles:
  claude_opus: {provider: claude_acp, model: claude-opus-4-6, effort: high}
agents:
  - id: proposal_reviewer_security
    backend_profile: claude_opus
    prompt: Review for security
    output_contract: proposal_review_v1
    routing: {routing_id: security, family: proposal_reviewer, capabilities: [security-audit, threat-modeling], stacks: [], surfaces: [], risks: [security, authentication, authorization], enabled_for_proposal_review: true, rollout_wave: phase_3_core, mandatory_when: [security]}
  - id: proposal_reviewer_rust_architect
    backend_profile: claude_opus
    prompt: Review for Rust architecture
    output_contract: proposal_review_v1
    routing: {routing_id: rust_arch, family: proposal_reviewer, capabilities: [rust-architecture], stacks: [rust], surfaces: [control-plane], risks: [retry, resume, recovery], enabled_for_proposal_review: true, rollout_wave: phase_3_core}
  - id: proposal_reviewer_ios
    backend_profile: claude_opus
    prompt: Review for iOS
    output_contract: proposal_review_v1
    routing: {routing_id: ios, family: proposal_reviewer, capabilities: [ios-review], stacks: [swift], surfaces: [ios], risks: [], enabled_for_proposal_review: false, rollout_wave: later_wave}
  - {id: lead_orchestrator, backend_profile: claude_opus, prompt: Orchestrate}
"#;
    let bindings = compiler::compile_dynamic_candidate_bindings_from_paths(&write_temp_fixture(
        "p060_agents.yaml",
        catalog_yaml,
    ))
    .unwrap();
    assert_eq!(bindings.len(), 3);
    let sec = bindings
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
    assert!(sec.routing_metadata.risks.contains(&"security".to_string()));
    assert_eq!(sec.routing_metadata.mandatory_when, vec!["security"]);
    assert_eq!(sec.output_contracts, vec!["proposal_review_v1"]);
    let ios = bindings
        .iter()
        .find(|b| b.agent_id == "proposal_reviewer_ios")
        .unwrap();
    assert!(!ios.enabled_for_proposal_review && ios.rollout_wave == "later_wave");
    assert!(bindings.iter().all(|b| b.agent_id != "lead_orchestrator"));
}

#[test]
fn p060_plan_contains_dynamic_candidate_bindings() {
    let plan = compile_result_from_strings(
        &p060_wf("test_routing", "Start", ""),
        &p060_cat("  - id: reviewer\n    backend_profile: claude_opus\n    prompt: Review\n    routing: {routing_id: test_reviewer, family: proposal_reviewer, capabilities: [test], stacks: [rust], surfaces: [], risks: [], enabled_for_proposal_review: true, rollout_wave: phase_3_core}\n"),
    ).unwrap();
    assert_eq!(plan.dynamic_candidate_bindings.len(), 1);
    assert_eq!(plan.dynamic_candidate_bindings[0].agent_id, "reviewer");
    assert_eq!(
        plan.dynamic_candidate_bindings[0]
            .routing_metadata
            .routing_id,
        "test_reviewer"
    );
}

#[test]
fn p060_dynamic_parallel_definition_compiles() {
    let plan = compile_result_from_strings(
        &p060_wf("test_dynamic_parallel", "Start", "    run:\n      system_task: {task_type: proposal_review_router, executor_mode: system.routing}\n      dynamic_parallel: {selector_artifact: agent_selection_plan_v1, output_contract: proposal_review_v1, inputs: [proposal_current, idea_brief]}\n"),
        &p060_cat("  - {id: reviewer, backend_profile: claude_opus, prompt: Review}\n"),
    ).unwrap();
    let s1 = &plan.states["s1"];
    let sys = s1.system_task.as_ref().unwrap();
    assert_eq!(
        (sys.task_type.as_str(), sys.executor_mode.as_str()),
        ("proposal_review_router", "system.routing")
    );
    let dp = s1.dynamic_parallel.as_ref().unwrap();
    assert_eq!(
        (dp.selector_artifact.as_str(), dp.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    assert_eq!(dp.inputs, vec!["proposal_current", "idea_brief"]);
}

#[test]
fn p060_selected_outputs_from_compiles_on_then_task() {
    let plan = compile_result_from_strings(
        &p060_wf(
            "test_selected_outputs",
            "Route and Review",
            "    run:\n      parallel:\n        - {agent: reviewer, task: review_security, outputs: [proposal_review_security]}\n        - {agent: reviewer, task: review_rust, outputs: [proposal_review_rust]}\n      then:\n        - {agent: aggregator, task: aggregate_reviews, inputs: [proposal_review_security, proposal_review_rust], outputs: [review_aggregate], selected_outputs_from: {source_plan: agent_selection_plan_v1, output_contract: proposal_review_v1}}\n",
        ),
        &p060_cat("  - {id: reviewer, backend_profile: claude_opus, prompt: Review}\n  - {id: aggregator, backend_profile: claude_opus, prompt: Aggregate}\n"),
    ).unwrap();
    let s1 = &plan.states["s1"];
    let then_tasks: Vec<_> = s1.tasks.iter().filter(|t| t.phase > 0).collect();
    assert_eq!(
        (then_tasks.len(), then_tasks[0].task_name.as_str()),
        (1, "aggregate_reviews")
    );
    let sof = then_tasks[0].selected_outputs_from.as_ref().unwrap();
    assert_eq!(
        (sof.source_plan.as_str(), sof.output_contract.as_str()),
        ("agent_selection_plan_v1", "proposal_review_v1")
    );
    assert!(s1
        .tasks
        .iter()
        .filter(|t| t.phase == 0)
        .all(|t| t.selected_outputs_from.is_none()));
}

#[test]
fn sec_high_002_missing_state_owner_fails_compile() {
    let msg = compile_result_from_strings(
        "initial_state: only_state\nstates:\n  only_state: {label: Only State, type: end, owner: nonexistent_agent}\n",
        "backend_profiles:\n  claude_opus: {provider: claude, model: claude-opus-4-7}\nagents:\n  - {id: different_agent, backend_profile: claude_opus, prompt: Some other agent}\n",
    ).unwrap_err().to_string();
    assert!(
        msg.contains("nonexistent_agent") && msg.contains("not found in catalog"),
        "{msg}"
    );
}

#[test]
fn sec_high_002_missing_task_agent_fails_compile() {
    let msg = compile_result_from_strings(
        "initial_state: only_state\nstates:\n  only_state:\n    label: Only State\n    type: end\n    owner: known_agent\n    run:\n      sequence:\n        - {agent: known_agent, task: first_task}\n        - {agent: ghost_agent, task: second_task}\n",
        "backend_profiles:\n  claude_opus: {provider: claude, model: claude-opus-4-7}\nagents:\n  - {id: known_agent, backend_profile: claude_opus, prompt: Known agent}\n",
    ).unwrap_err().to_string();
    assert!(
        msg.contains("ghost_agent") && msg.contains("not found in catalog"),
        "{msg}"
    );
}
