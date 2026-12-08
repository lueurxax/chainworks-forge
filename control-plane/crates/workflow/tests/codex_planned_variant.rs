use std::fs;
use std::path::{Path, PathBuf};

use workflow::compiler::compile_for_new_run_v1;

const WORKFLOW: &str = r#"workflow:
  id: codex-planned-variant-test
  family: codex_planned_variant_test
initial_state: work
states:
  work:
    label: Work
    owner: orchestrator
    run:
      parallel:
        - agent: architect
          task: Architecture
        - agent: auditor
          task: Audit
        - agent: writer
          task: Write
        - agent: builder
          task: Build
        - agent: routine_orchestrator
          task: Coordinate
        - agent: operator
          task: Operate
        - agent: critical_orchestrator
          task: Critical coordination
        - agent: critical_auditor
          task: Critical audit
        - agent: critical_builder
          task: Critical build
"#;

const CATALOG: &str = r#"schema_version: 1
backend_profiles:
  codex_orchestrator_high:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_architect_high:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_audit_high:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_writer_high:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_builder_high:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_orchestrator_acp:
    provider: codex_acp
    model: gpt-6.1-sol
    effort: high
  codex_ops_low:
    provider: codex_acp
    model: gpt-6-luna
    effort: high
  astra_orchestrator_critical:
    provider: codex_acp
    model: gpt-6-astra
    effort: high
  astra_audit_critical:
    provider: codex_acp
    model: gpt-6-astra
    effort: high
  astra_builder_critical:
    provider: codex_acp
    model: gpt-6-astra
    effort: high
permission_profiles:
  TEST: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields: [resolution_mode]
agents:
  - id: orchestrator
    system_role: lead
    backend_profile: codex_orchestrator_high
    permission_profile: TEST
    lead_resolution_contract: LeadResolutionContract
  - id: architect
    backend_profile: codex_architect_high
    permission_profile: TEST
  - id: auditor
    backend_profile: codex_audit_high
    permission_profile: TEST
  - id: writer
    backend_profile: codex_writer_high
    permission_profile: TEST
  - id: builder
    backend_profile: codex_builder_high
    permission_profile: TEST
  - id: routine_orchestrator
    backend_profile: codex_orchestrator_acp
    permission_profile: TEST
  - id: operator
    backend_profile: codex_ops_low
    permission_profile: TEST
  - id: critical_orchestrator
    backend_profile: astra_orchestrator_critical
    permission_profile: TEST
  - id: critical_auditor
    backend_profile: astra_audit_critical
    permission_profile: TEST
  - id: critical_builder
    backend_profile: astra_builder_critical
    permission_profile: TEST
"#;

fn repository_root() -> PathBuf {
    std::env::current_dir()
        .expect("test process should have a working directory")
        .ancestors()
        .find(|candidate| {
            candidate
                .join("examples/agents/codex-model-variant-matrix.v1.json")
                .is_file()
                && candidate.join("control-plane/Cargo.toml").is_file()
        })
        .map(Path::to_path_buf)
        .expect("test working directory should be inside the Chainworks repository")
}

fn policy_fixture() -> PathBuf {
    repository_root().join("examples/agents/codex-model-variant-matrix.v1.json")
}

fn write_sources(catalog: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let workflow = root.path().join("workflow.yaml");
    let catalog_path = root.path().join("agents.yaml");
    fs::write(&workflow, WORKFLOW).unwrap();
    fs::write(&catalog_path, catalog).unwrap();
    fs::copy(
        policy_fixture(),
        root.path().join("codex-model-variant-matrix.v1.json"),
    )
    .unwrap();
    (root, workflow, catalog_path)
}

fn compile(catalog: &str) -> anyhow::Result<workflow::compiler::NewRunAdmissionV1> {
    let (_root, workflow, catalog_path) = write_sources(catalog);
    compile_for_new_run_v1(path(&workflow), path(&catalog_path))
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}

#[test]
fn canonical_catalog_uses_september_2026_models_without_changing_effort_lanes() {
    let catalog: serde_yaml::Value = serde_yaml::from_slice(
        &fs::read(repository_root().join("examples/agents/agents.yaml")).unwrap(),
    )
    .unwrap();
    let profiles = catalog["backend_profiles"].as_mapping().unwrap();
    let expected = [
        ("claude_orchestrator_high", "claude-opus-5-5"),
        ("claude_writer_high", "claude-opus-5-5"),
        ("codex_writer_high", "gpt-6.1-sol"),
        ("claude_product_high", "claude-opus-5-5"),
        ("codex_architect_high", "gpt-6.1-sol"),
        ("codex_builder_high", "gpt-6.1-sol"),
        ("claude_builder_high", "claude-sonnet-5-5"),
        ("codex_audit_high", "gpt-6.1-sol"),
        ("claude_security_high", "claude-opus-5-5"),
        ("claude_prepush_medium", "claude-opus-5-5"),
        ("codex_ops_low", "gpt-6-luna"),
        ("claude_docs_medium", "claude-sonnet-5-5"),
        ("claude_steward_high", "claude-opus-5-5"),
        ("claude_auditor_medium", "claude-opus-5-5"),
        ("claude_retrospective_medium", "claude-sonnet-5-5"),
        ("codex_orchestrator_acp", "gpt-6.1-sol"),
        ("codex_orchestrator_high", "gpt-6.1-sol"),
        ("astra_orchestrator_critical", "gpt-6-astra"),
        ("astra_builder_critical", "gpt-6-astra"),
        ("astra_audit_critical", "gpt-6-astra"),
    ];
    let antigravity_profiles = [
        ("antigravity_review", "high"),
        ("antigravity_docs", "medium"),
        ("antigravity_prepush", "high"),
        ("antigravity_builder", "high"),
        ("antigravity_ops", "low"),
    ];
    assert_eq!(profiles.len(), expected.len() + antigravity_profiles.len());
    for (id, effort) in antigravity_profiles {
        let profile = &catalog["backend_profiles"][id];
        assert_eq!(profile["provider"], "antigravity_acp", "{id}");
        assert_eq!(profile["model"], "gemini-4-hydrogen", "{id}");
        assert_eq!(profile["effort"], effort, "{id}");
        assert_eq!(profile["runtime_profile"], "antigravity_cli_acp", "{id}");
        assert!(profile["temperature"].is_null(), "{id}");
    }
    let runtime_profile = &catalog["runtime_profiles"]["antigravity_cli_acp"];
    assert_eq!(runtime_profile["adapter_family"], "antigravity_cli_acp");
    assert_eq!(runtime_profile["capability_class"], "control_capable");
    assert_eq!(runtime_profile["transport_kind"], "acp_stdio");
    assert_eq!(runtime_profile["mcp_realization_path"], "acp_native");
    assert_eq!(
        runtime_profile["requires"],
        serde_yaml::to_value(["streaming", "tools"]).unwrap()
    );
    for (id, model) in expected {
        let profile = &catalog["backend_profiles"][id];
        assert_eq!(profile["model"].as_str(), Some(model), "{id}");
        let effort = if profile["provider"] == "codex_acp" {
            Some("high")
        } else {
            None
        };
        assert_eq!(profile["effort"].as_str(), effort, "{id}");
        assert!(profile["temperature"].is_null(), "{id}");
    }
}

#[test]
fn canonical_production_sources_satisfy_new_run_admission() {
    let root = repository_root();
    let workflow = root.join("examples/workflows/full-mvp-live.yaml");
    let catalog = root.join("examples/agents/agents.yaml");
    compile_for_new_run_v1(path(&workflow), path(&catalog))
        .expect("canonical production sources must satisfy the pinned matrix");
}

#[test]
fn canonical_production_escalations_preserve_role_bindings_and_bounded_attempts() {
    use workflow::escalation_policy::resolve_policy_for_agent;

    let root = repository_root();
    let admission = compile_for_new_run_v1(
        path(&root.join("examples/workflows/full-mvp-live.yaml")),
        path(&root.join("examples/agents/agents.yaml")),
    )
    .unwrap();
    let plan = admission.plan();
    let expected_chains: [(&str, &[&str]); 12] = [
        (
            "lead_implementation_start_quota_escalation",
            &[
                "codex_orchestrator_high",
                "claude_orchestrator_high",
                "astra_orchestrator_critical",
            ],
        ),
        (
            "implementation_start_code_writer_escalation",
            &["claude_builder_high", "antigravity_builder"],
        ),
        (
            "code_writer_quota_escalation",
            &["claude_builder_high", "antigravity_builder"],
        ),
        (
            "implementation_refinement_codex_quota_escalation",
            &["claude_builder_high", "antigravity_builder"],
        ),
        (
            "proposal_writer_quota_escalation",
            &[
                "codex_writer_high",
                "claude_writer_high",
                "astra_orchestrator_critical",
            ],
        ),
        (
            "antigravity_reviewer_quota_escalation",
            &["antigravity_review"],
        ),
        (
            "claude_reviewer_quota_escalation",
            &["claude_product_high", "antigravity_review"],
        ),
        (
            "codex_reviewer_quota_escalation",
            &[
                "codex_architect_high",
                "claude_product_high",
                "antigravity_review",
            ],
        ),
        (
            "implementation_auditor_quota_escalation",
            &[
                "codex_audit_high",
                "claude_auditor_medium",
                "astra_audit_critical",
            ],
        ),
        (
            "security_checker_quota_escalation",
            &[
                "claude_security_high",
                "codex_architect_high",
                "astra_audit_critical",
            ],
        ),
        (
            "prepush_reviewer_quota_escalation",
            &["antigravity_prepush"],
        ),
        ("docs_guardian_quota_escalation", &["antigravity_docs"]),
    ];
    assert_eq!(plan.escalation_policies.len(), expected_chains.len());
    for (policy_id, backends) in expected_chains {
        let policy = plan
            .escalation_policies
            .iter()
            .find(|policy| policy.policy_id == policy_id)
            .unwrap_or_else(|| panic!("missing catalog policy {policy_id}"));
        assert!(policy.enabled_default);
        assert_eq!(policy.max_chain_attempts, 3, "{}", policy.policy_id);
        assert_eq!(
            policy.max_chain_wall_clock_seconds, 7200,
            "{}",
            policy.policy_id
        );
        let (terminal, attempts) = policy.tiers.split_last().unwrap();
        assert_eq!(terminal.kind, "pause", "{policy_id}");
        assert_eq!(terminal.backend_profile_id, None, "{policy_id}");
        assert_eq!(attempts.len(), backends.len(), "{policy_id}");
        for (tier, backend) in attempts.iter().zip(backends) {
            assert_eq!(tier.kind, "backend_profile", "{policy_id}");
            assert_eq!(
                tier.backend_profile_id.as_deref(),
                Some(*backend),
                "{policy_id}"
            );
            assert_eq!(tier.max_attempts, Some(1), "{policy_id}");
        }
    }

    for (stage_id, state) in &plan.states {
        for agent in std::iter::once(&state.owner).chain(state.tasks.iter().map(|task| &task.agent))
        {
            if let Some(resolved) = resolve_policy_for_agent(
                &plan.escalation_policies,
                stage_id,
                &agent.agent_id,
                agent.backend_profile_id.as_deref(),
            ) {
                let policy = plan
                    .escalation_policies
                    .iter()
                    .find(|policy| policy.policy_id == resolved.policy_id)
                    .unwrap();
                assert_eq!(
                    policy.tiers[0].backend_profile_id, agent.backend_profile_id,
                    "{stage_id}/{} must start with its assigned role profile",
                    agent.agent_id
                );
            }
        }
    }

    for (stage_id, agent_id, profile_id, expected_policy) in [
        (
            "state_7_implementation_started",
            "lead_orchestrator",
            "codex_orchestrator_high",
            Some("lead_implementation_start_quota_escalation"),
        ),
        (
            "state_7_implementation_started",
            "code_writer",
            "claude_builder_high",
            Some("implementation_start_code_writer_escalation"),
        ),
        (
            "state_10_implementation_refined",
            "code_writer",
            "claude_builder_high",
            Some("implementation_refinement_codex_quota_escalation"),
        ),
    ] {
        let resolved = resolve_policy_for_agent(
            &plan.escalation_policies,
            stage_id,
            agent_id,
            Some(profile_id),
        );
        assert_eq!(
            resolved.as_ref().map(|policy| policy.policy_id.as_str()),
            expected_policy,
            "{stage_id}/{agent_id}"
        );
    }
}

#[test]
fn canonical_admission_restores_antigravity_roles_and_keeps_system_and_release_authority() {
    let root = repository_root();
    let workflow_path = root.join("examples/workflows/full-mvp-live.yaml");
    let catalog_path = root.join("examples/agents/agents.yaml");
    let admission = compile_for_new_run_v1(path(&workflow_path), path(&catalog_path)).unwrap();
    let plan = admission.plan();
    let catalog: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let roles = catalog["agents"].as_array().unwrap();

    for (agent_id, profile_id, human_approval) in [
        ("proposal_reviewer_ux", "antigravity_review", false),
        ("proposal_reviewer_ui", "antigravity_review", false),
        ("proposal_reviewer_macos", "antigravity_review", false),
        ("proposal_review_router", "antigravity_ops", false),
        ("commit_and_push_to_github", "antigravity_ops", true),
        ("prepush_code_reviewer", "antigravity_prepush", false),
        ("build_archive_and_push_connect", "antigravity_ops", true),
        ("docs_guardian", "antigravity_docs", false),
    ] {
        let role = roles.iter().find(|role| role["id"] == agent_id).unwrap();
        assert_eq!(role["backend_profile"], profile_id, "{agent_id}");
        assert_eq!(
            role["requires_human_approval"], human_approval,
            "{agent_id}"
        );
    }

    let workflow: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let required = serde_json::json!(["codex_acp", "claude_acp", "antigravity_acp"]);
    assert_eq!(catalog["app"]["required_providers"], required);
    assert_eq!(workflow["workflow"]["required_providers"], required);

    let router_state = &plan.states["state_4_proposal_reviewed"];
    let router = router_state.system_task.as_ref().unwrap();
    assert_eq!(router.task_type, "proposal_review_router");
    assert_eq!(router.executor_mode, "system.routing");
    assert!(router_state
        .tasks
        .iter()
        .all(|task| task.agent.agent_id != "proposal_review_router"));

    let release = &plan.states["state_11_manual_release"];
    assert!(release.is_manual_gate);
    assert!(release.tasks.is_empty());
    assert_eq!(
        release
            .post_approval_tasks
            .iter()
            .map(|task| (
                task.agent.agent_id.as_str(),
                task.agent.provider.as_str(),
                task.agent.model.as_deref(),
                task.agent.effort.as_deref(),
            ))
            .collect::<Vec<_>>(),
        [
            (
                "commit_and_push_to_github",
                "antigravity",
                Some("gemini-4-hydrogen"),
                Some("low")
            ),
            (
                "build_archive_and_push_connect",
                "antigravity",
                Some("gemini-4-hydrogen"),
                Some("low")
            ),
        ]
    );

    for stage_id in [
        "state_7_implementation_started",
        "state_10_implementation_refined",
    ] {
        let code_writer = &plan.states[stage_id]
            .tasks
            .iter()
            .find(|task| task.agent.agent_id == "code_writer")
            .unwrap()
            .agent;
        assert_eq!(
            code_writer.backend_profile_id.as_deref(),
            Some("claude_builder_high")
        );
        assert_eq!(code_writer.requested_mcp_server_ids, ["xcode"]);
        assert!(code_writer.xcode_broker_required);
    }
}

#[test]
fn new_run_admission_freezes_all_admitted_canonical_bindings() {
    let admission = compile(CATALOG).expect("approved matrix must compile");
    let plan = admission.plan();
    let state = plan.states.get("work").unwrap();
    let bindings = std::iter::once(&state.owner)
        .chain(state.tasks.iter().map(|task| &task.agent))
        .map(|agent| {
            (
                agent.backend_profile_id.as_deref().unwrap(),
                agent.provider.as_str(),
                agent.model.as_deref().unwrap(),
                agent.effort.as_deref().unwrap(),
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(bindings.len(), 10);
    assert!(bindings
        .iter()
        .all(|(_, provider, _, _)| *provider == "codex"));
    assert!(bindings.contains(&("codex_orchestrator_high", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_architect_high", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_audit_high", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_writer_high", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_builder_high", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_orchestrator_acp", "codex", "gpt-6.1-sol", "high")));
    assert!(bindings.contains(&("codex_ops_low", "codex", "gpt-6-luna", "high")));
    assert!(bindings.contains(&(
        "astra_orchestrator_critical",
        "codex",
        "gpt-6-astra",
        "high"
    )));
    assert!(bindings.contains(&("astra_audit_critical", "codex", "gpt-6-astra", "high")));
    assert!(bindings.contains(&("astra_builder_critical", "codex", "gpt-6-astra", "high")));
}

#[test]
fn new_run_admission_rejects_duplicate_root_and_nested_yaml_keys() {
    let duplicate_root = format!("{CATALOG}schema_version: 1\n");
    let error = compile(&duplicate_root)
        .expect_err("duplicate root key must fail")
        .to_string();
    assert!(error.contains("duplicate YAML mapping key"), "{error}");

    let duplicate_nested = CATALOG.replacen(
        "    model: gpt-6.1-sol\n    effort: high",
        "    model: gpt-6.1-sol\n    model: gpt-6-luna\n    effort: high",
        1,
    );
    let error = compile(&duplicate_nested)
        .expect_err("duplicate nested key must fail")
        .to_string();
    assert!(error.contains("duplicate YAML mapping key"), "{error}");
}

#[test]
fn new_run_admission_rejects_every_reserved_matrix_shape_mutation() {
    let cases = [
        (
            "generic model",
            CATALOG.replacen("model: gpt-6.1-sol", "model: gpt-5.6", 1),
        ),
        (
            "generic GPT-6 model",
            CATALOG.replacen("model: gpt-6.1-sol", "model: gpt-6", 1),
        ),
        (
            "historical known model is not a current production assignment",
            CATALOG.replacen("model: gpt-6.1-sol", "model: gpt-5.6-sol", 1),
        ),
        (
            "historical Sol 6 is not a current production assignment",
            CATALOG.replacen("model: gpt-6.1-sol", "model: gpt-6-sol", 1),
        ),
        (
            "wrong effort",
            CATALOG.replacen("effort: high", "effort: medium", 1),
        ),
        (
            "wrong authored provider",
            CATALOG.replacen("provider: codex_acp", "provider: codex", 1),
        ),
        (
            "missing reserved profile",
            CATALOG.replacen(
                "  codex_ops_low:\n    provider: codex_acp\n    model: gpt-6-luna\n    effort: high\n",
                "",
                1,
            ),
        ),
        (
            "extra Codex profile",
            CATALOG.replacen(
                "permission_profiles:",
                "  codex_extra:\n    provider: codex_acp\n    model: gpt-6.1-sol\n    effort: high\npermission_profiles:",
                1,
            ),
        ),
    ];

    for (name, catalog) in cases {
        let error = compile(&catalog).expect_err(name).to_string();
        assert!(
            error.contains("codex_model_variant_matrix_v1"),
            "{name}: {error}"
        );
    }
}

#[test]
fn new_run_admission_rejects_missing_or_mutated_policy_bytes() {
    let (root, workflow, catalog) = write_sources(CATALOG);
    let policy = root.path().join("codex-model-variant-matrix.v1.json");
    fs::remove_file(&policy).unwrap();
    let error = compile_for_new_run_v1(path(&workflow), path(&catalog))
        .expect_err("missing policy must fail")
        .to_string();
    assert!(error.contains("codex model variant policy"), "{error}");

    fs::write(&policy, b"{}\n").unwrap();
    let error = compile_for_new_run_v1(path(&workflow), path(&catalog))
        .expect_err("mutated policy must fail")
        .to_string();
    assert!(error.contains("policy_bytes_mismatch"), "{error}");
}

#[test]
fn verified_generic_and_custom_historical_replay_is_byte_identical() {
    let historical_catalog = CATALOG
        .replacen(
            "model: gpt-6.1-sol\n    effort: high",
            "model: gpt-5.6\n    effort: max",
            1,
        )
        .replacen(
            "model: gpt-6.1-sol\n    effort: high",
            "model: custom-model\n    effort: custom-effort",
            1,
        )
        .replacen(
            "model: gpt-6.1-sol\n    effort: high",
            "model: gpt-5.6-sol\n    effort: ultra",
            1,
        )
        .replacen(
            "model: gpt-6.1-sol\n    effort: high",
            "model: gpt-6-sol\n    effort: high",
            1,
        );
    let (_root, workflow_path, catalog_path) = write_sources(&historical_catalog);
    let original = workflow::compiler::compile(path(&workflow_path), path(&catalog_path))
        .expect("the compatibility compiler must retain historical generic/custom tuples");

    fs::write(&workflow_path, "not: valid: yaml").unwrap();
    fs::write(&catalog_path, "not: valid: yaml").unwrap();
    let replayed = workflow::compiler::compile_from_snapshot_json(
        &original.workflow_snapshot_json,
        &original.catalog_snapshot_json,
        path(&catalog_path),
    )
    .expect("verified replay must not re-admit frozen tuples against the current matrix");

    assert_eq!(
        replayed.workflow_snapshot_json,
        original.workflow_snapshot_json
    );
    assert_eq!(
        replayed.catalog_snapshot_json,
        original.catalog_snapshot_json
    );
    assert_eq!(
        replayed.workflow_snapshot_hash,
        original.workflow_snapshot_hash
    );
    assert_eq!(
        replayed.catalog_snapshot_hash,
        original.catalog_snapshot_hash
    );
    assert_eq!(
        replayed.states["work"].owner.model.as_deref(),
        Some("gpt-5.6")
    );
    assert_eq!(replayed.states["work"].owner.effort.as_deref(), Some("max"));
    assert!(replayed.states["work"]
        .tasks
        .iter()
        .any(|task| task.agent.model.as_deref() == Some("gpt-6-sol")
            && task.agent.effort.as_deref() == Some("high")));
    assert!(replayed.states["work"]
        .tasks
        .iter()
        .any(|task| task.agent.model.as_deref() == Some("gpt-5.6-sol")
            && task.agent.effort.as_deref() == Some("ultra")));
    assert!(replayed.states["work"]
        .tasks
        .iter()
        .any(|task| task.agent.model.as_deref() == Some("custom-model")
            && task.agent.effort.as_deref() == Some("custom-effort")));
}

fn with_additional_backend(catalog: &str, provider: &str) -> String {
    catalog.replacen(
        "backend_profiles:\n",
        &format!("backend_profiles:\n  extra_backend:\n    provider: {provider}\n    model: extra-model\n"),
        1,
    )
}

#[test]
fn new_run_admission_rejects_retired_owner_and_task_providers() {
    for (profile, provider, agent) in [
        ("codex_orchestrator_high", "junie_acp", "orchestrator"),
        ("codex_writer_high", "auggie_acp", "writer"),
    ] {
        let catalog = with_additional_backend(CATALOG, provider).replace(
            &format!("backend_profile: {profile}\n"),
            "backend_profile: extra_backend\n",
        );
        let error = compile(&catalog)
            .err()
            .expect("retired workflow binding must fail admission");
        let message = error.to_string();
        assert!(
            message.contains("new_run_provider_unavailable"),
            "{error:#}"
        );
        assert!(message.contains(agent), "{error:#}");
        assert!(
            message.contains(provider.trim_end_matches("_acp")),
            "{error:#}"
        );
    }
}

#[test]
fn new_run_admission_rejects_retired_post_approval_task_provider() {
    let catalog = with_additional_backend(CATALOG, "auggie_acp").replace(
        "backend_profile: codex_writer_high\n",
        "backend_profile: extra_backend\n",
    );
    let (_root, workflow, catalog_path) = write_sources(&catalog);
    let workflow_text = WORKFLOW.replace(
        "    run:\n",
        "    type: manual_gate\n    approval: required\n    approval_policy: manual_release\n    run_after_approval:\n",
    );
    fs::write(&workflow, workflow_text).unwrap();

    let error = compile_for_new_run_v1(path(&workflow), path(&catalog_path))
        .err()
        .expect("retired post-approval binding must fail admission");
    assert!(
        error.to_string().contains("new_run_provider_unavailable"),
        "{error:#}"
    );
    assert!(error.to_string().contains("writer"), "{error:#}");
}

#[test]
fn new_run_admission_rejects_retired_enabled_escalation_tier() {
    let catalog = with_additional_backend(CATALOG, "junie_acp");
    let catalog = catalog
        + r#"escalation_policies:
  - policy_id: writer_failure
    schema_version: escalation_policy_v1
    enabled_default: true
    applies_to:
      stage_id: work
      agent_id: writer
    max_chain_attempts: 1
    max_chain_wall_clock_seconds: 600
    triggers: [transport_failure]
    tiers:
      - tier_id: alternate
        kind: backend_profile
        backend_profile_id: extra_backend
        max_attempts: 1
      - tier_id: human_pause
        kind: pause
"#;
    let error = compile(&catalog)
        .err()
        .expect("retired escalation binding must fail admission");
    let message = error.to_string();
    assert!(
        message.contains("new_run_provider_unavailable"),
        "{error:#}"
    );
    assert!(message.contains("writer_failure"), "{error:#}");

    let disabled = catalog.replace("enabled_default: true", "enabled_default: false");
    assert!(compile(&disabled).is_ok());
}

#[test]
fn new_run_admission_rejects_retired_dynamic_reviewer() {
    let catalog = with_additional_backend(CATALOG, "junie_acp")
        + r#"  - id: old_reviewer
    backend_profile: extra_backend
    permission_profile: TEST
    routing:
      routing_id: old_reviewer
      family: proposal_reviewer
      capabilities: [review]
      stacks: [rust]
      surfaces: []
      risks: []
      enabled_for_proposal_review: true
      rollout_wave: phase_3_core
"#;
    assert!(compile(&catalog).is_ok(), "unused dynamic declaration");
    let (_root, workflow, catalog_path) = write_sources(&catalog);
    let workflow_text = WORKFLOW.replace(
        "    run:\n",
        "    run:\n      dynamic_parallel:\n        selector_artifact: agent_selection_plan_v1\n        output_contract: proposal_review_v1\n",
    );
    fs::write(&workflow, workflow_text).unwrap();

    for enabled in [true, false] {
        let catalog = catalog.replace(
            "enabled_for_proposal_review: true",
            &format!("enabled_for_proposal_review: {enabled}"),
        );
        fs::write(&catalog_path, catalog).unwrap();
        let error = compile_for_new_run_v1(path(&workflow), path(&catalog_path))
            .err()
            .expect("retired dynamic reviewer must fail admission");
        assert!(
            error.to_string().contains("new_run_provider_unavailable"),
            "{error:#}"
        );
        assert!(error.to_string().contains("old_reviewer"), "{error:#}");
    }
}

#[test]
fn new_run_admission_allows_unused_retired_profile_and_supported_aliases() {
    let catalog = with_additional_backend(CATALOG, "auggie_acp").replace(
        "backend_profiles:\n",
        "backend_profiles:\n  active_backend:\n    provider: claude_agent_acp\n    model: active-model\n",
    );
    let catalog = catalog.replace(
        "backend_profile: codex_orchestrator_high\n",
        "backend_profile: active_backend\n",
    );
    let admission = compile(&catalog).expect("unused retired profile and Claude alias are valid");
    assert_eq!(admission.plan().states["work"].owner.provider, "claude");
}

#[test]
fn frozen_replay_preserves_retired_provider_bindings_and_snapshot_hashes() {
    let catalog = with_additional_backend(CATALOG, "junie_acp").replace(
        "backend_profile: codex_writer_high\n",
        "backend_profile: extra_backend\n",
    );
    let (_root, workflow, catalog_path) = write_sources(&catalog);
    let original = workflow::compiler::compile(path(&workflow), path(&catalog_path))
        .expect("legacy workflow and catalog still compile");
    fs::write(&catalog_path, "no: current catalog").unwrap();

    let replayed = workflow::compiler::compile_from_snapshot_json(
        &original.workflow_snapshot_json,
        &original.catalog_snapshot_json,
        path(&catalog_path),
    )
    .expect("frozen run keeps the historical binding");
    assert_eq!(replayed.states["work"].tasks[2].agent.provider, "junie");
    assert_eq!(
        replayed.workflow_snapshot_hash,
        original.workflow_snapshot_hash
    );
    assert_eq!(
        replayed.catalog_snapshot_hash,
        original.catalog_snapshot_hash
    );
}
