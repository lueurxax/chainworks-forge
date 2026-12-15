use std::fs;
use std::path::{Path, PathBuf};
use workflow::compiler::compile_for_new_run_v1;

const WORKFLOW: &str = r#"workflow: {id: codex-planned-variant-test, family: codex_planned_variant_test}
initial_state: work
states:
  work:
    label: Work
    owner: orchestrator
    run:
      parallel:
        - {agent: architect, task: Architecture}
        - {agent: auditor, task: Audit}
        - {agent: writer, task: Write}
        - {agent: builder, task: Build}
        - {agent: routine_orchestrator, task: Coordinate}
        - {agent: operator, task: Operate}
        - {agent: critical_orchestrator, task: Critical coordination}
        - {agent: critical_auditor, task: Critical audit}
        - {agent: critical_builder, task: Critical build}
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
  astra_orchestrator_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}
  astra_audit_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}
  astra_builder_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}
permission_profiles:
  TEST: {}
contracts:
  LeadResolutionContract: {format: json, required_fields: [resolution_mode]}
agents:
  - id: orchestrator
    system_role: lead
    backend_profile: codex_orchestrator_high
    permission_profile: TEST
    lead_resolution_contract: LeadResolutionContract
  - {id: architect, backend_profile: codex_architect_high, permission_profile: TEST}
  - {id: auditor, backend_profile: codex_audit_high, permission_profile: TEST}
  - id: writer
    backend_profile: codex_writer_high
    permission_profile: TEST
  - {id: builder, backend_profile: codex_builder_high, permission_profile: TEST}
  - {id: routine_orchestrator, backend_profile: codex_orchestrator_acp, permission_profile: TEST}
  - {id: operator, backend_profile: codex_ops_low, permission_profile: TEST}
  - {id: critical_orchestrator, backend_profile: astra_orchestrator_critical, permission_profile: TEST}
  - {id: critical_auditor, backend_profile: astra_audit_critical, permission_profile: TEST}
  - {id: critical_builder, backend_profile: astra_builder_critical, permission_profile: TEST}
"#;

fn repository_root() -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .ancestors()
        .find(|c| {
            c.join("examples/agents/codex-model-variant-matrix.v1.json")
                .is_file()
                && c.join("control-plane/Cargo.toml").is_file()
        })
        .map(Path::to_path_buf)
        .expect("inside Chainworks repo")
}

fn path(value: &Path) -> &str {
    value.to_str().unwrap()
}

fn compile_canonical_production() -> workflow::compiler::NewRunAdmissionV1 {
    let root = repository_root();
    compile_for_new_run_v1(
        path(&root.join("examples/workflows/full-mvp-live.yaml")),
        path(&root.join("examples/agents/agents.yaml")),
    )
    .expect("canonical production sources must satisfy the pinned matrix")
}

fn write_sources(catalog: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let wf = root.path().join("workflow.yaml");
    let cat = root.path().join("agents.yaml");
    fs::write(&wf, WORKFLOW).unwrap();
    fs::write(&cat, catalog).unwrap();
    fs::copy(
        repository_root().join("examples/agents/codex-model-variant-matrix.v1.json"),
        root.path().join("codex-model-variant-matrix.v1.json"),
    )
    .unwrap();
    (root, wf, cat)
}

fn compile(catalog: &str) -> anyhow::Result<workflow::compiler::NewRunAdmissionV1> {
    let (_root, wf, cat) = write_sources(catalog);
    compile_for_new_run_v1(path(&wf), path(&cat))
}

fn with_additional_backend(catalog: &str, provider: &str) -> String {
    catalog.replacen(
        "backend_profiles:\n",
        &format!(
            "backend_profiles:\n  extra_backend: {{provider: {provider}, model: extra-model}}\n"
        ),
        1,
    )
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
    let antigravity = [
        ("antigravity_review", "high"),
        ("antigravity_docs", "medium"),
        ("antigravity_prepush", "high"),
        ("antigravity_builder", "high"),
        ("antigravity_ops", "low"),
    ];
    assert_eq!(profiles.len(), expected.len() + antigravity.len());
    for (id, effort) in antigravity {
        let p = &catalog["backend_profiles"][id];
        assert_eq!(
            (
                p["provider"].as_str(),
                p["model"].as_str(),
                p["effort"].as_str(),
                p["runtime_profile"].as_str()
            ),
            (
                Some("antigravity_acp"),
                Some("gemini-4-hydrogen"),
                Some(effort),
                Some("antigravity_cli_acp")
            ),
            "{id}"
        );
        assert!(p["temperature"].is_null(), "{id}");
    }
    let rp = &catalog["runtime_profiles"]["antigravity_cli_acp"];
    assert_eq!(
        (
            rp["adapter_family"].as_str(),
            rp["capability_class"].as_str(),
            rp["transport_kind"].as_str(),
            rp["mcp_realization_path"].as_str()
        ),
        (
            Some("antigravity_cli_acp"),
            Some("control_capable"),
            Some("acp_stdio"),
            Some("acp_native")
        )
    );
    assert_eq!(
        rp["requires"],
        serde_yaml::to_value(["streaming", "tools"]).unwrap()
    );
    for (id, model) in expected {
        let p = &catalog["backend_profiles"][id];
        assert_eq!(p["model"].as_str(), Some(model), "{id}");
        assert_eq!(
            p["effort"].as_str(),
            (p["provider"] == "codex_acp").then_some("high"),
            "{id}"
        );
        assert!(p["temperature"].is_null(), "{id}");
    }
}

#[test]
fn canonical_production_sources_satisfy_new_run_admission() {
    let _ = compile_canonical_production();
}

#[test]
fn canonical_production_escalations_preserve_role_bindings_and_bounded_attempts() {
    use workflow::escalation_policy::resolve_policy_for_agent;

    let admission = compile_canonical_production();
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
    for (pid, backends) in expected_chains {
        let pol = plan
            .escalation_policies
            .iter()
            .find(|p| p.policy_id == pid)
            .unwrap();
        assert!(pol.enabled_default);
        assert_eq!(
            (pol.max_chain_attempts, pol.max_chain_wall_clock_seconds),
            (3, 7200),
            "{pid}"
        );
        let (term, attempts) = pol.tiers.split_last().unwrap();
        assert_eq!(
            (term.kind.as_str(), term.backend_profile_id.as_deref()),
            ("pause", None),
            "{pid}"
        );
        assert_eq!(attempts.len(), backends.len(), "{pid}");
        for (tier, backend) in attempts.iter().zip(backends) {
            assert_eq!(
                (
                    tier.kind.as_str(),
                    tier.backend_profile_id.as_deref(),
                    tier.max_attempts
                ),
                ("backend_profile", Some(*backend), Some(1)),
                "{pid}"
            );
        }
    }

    for (stage_id, state) in &plan.states {
        for agent in std::iter::once(&state.owner).chain(state.tasks.iter().map(|t| &t.agent)) {
            if let Some(res) = resolve_policy_for_agent(
                &plan.escalation_policies,
                stage_id,
                &agent.agent_id,
                agent.backend_profile_id.as_deref(),
            ) {
                let pol = plan
                    .escalation_policies
                    .iter()
                    .find(|p| p.policy_id == res.policy_id)
                    .unwrap();
                assert_eq!(
                    pol.tiers[0].backend_profile_id, agent.backend_profile_id,
                    "{stage_id}/{}",
                    agent.agent_id
                );
            }
        }
    }
    for (stage, agent, bp, expected) in [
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
        let resolved = resolve_policy_for_agent(&plan.escalation_policies, stage, agent, Some(bp));
        assert_eq!(
            resolved.as_ref().map(|p| p.policy_id.as_str()),
            expected,
            "{stage}/{agent}"
        );
    }
}

#[test]
fn canonical_admission_restores_antigravity_roles_and_keeps_system_and_release_authority() {
    let admission = compile_canonical_production();
    let plan = admission.plan();
    let catalog: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let roles = catalog["agents"].as_array().unwrap();
    for (id, bp, human) in [
        ("proposal_reviewer_ux", "antigravity_review", false),
        ("proposal_reviewer_ui", "antigravity_review", false),
        ("proposal_reviewer_macos", "antigravity_review", false),
        ("proposal_review_router", "antigravity_ops", false),
        ("commit_and_push_to_github", "antigravity_ops", true),
        ("prepush_code_reviewer", "antigravity_prepush", false),
        ("build_archive_and_push_connect", "antigravity_ops", true),
        ("docs_guardian", "antigravity_docs", false),
    ] {
        let role = roles.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(
            (&role["backend_profile"], &role["requires_human_approval"]),
            (&serde_json::json!(bp), &serde_json::json!(human)),
            "{id}"
        );
    }

    let workflow: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let required = serde_json::json!(["codex_acp", "claude_acp", "antigravity_acp"]);
    assert_eq!(catalog["app"]["required_providers"], required);
    assert_eq!(workflow["workflow"]["required_providers"], required);

    let router_state = &plan.states["state_4_proposal_reviewed"];
    let router = router_state.system_task.as_ref().unwrap();
    assert_eq!(
        (router.task_type.as_str(), router.executor_mode.as_str()),
        ("proposal_review_router", "system.routing")
    );
    assert!(router_state
        .tasks
        .iter()
        .all(|t| t.agent.agent_id != "proposal_review_router"));

    let release = &plan.states["state_11_manual_release"];
    assert!(release.is_manual_gate && release.tasks.is_empty());
    let post: Vec<_> = release
        .post_approval_tasks
        .iter()
        .map(|t| {
            (
                t.agent.agent_id.as_str(),
                t.agent.provider.as_str(),
                t.agent.model.as_deref(),
                t.agent.effort.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        post,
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
        let cw = &plan.states[stage_id]
            .tasks
            .iter()
            .find(|t| t.agent.agent_id == "code_writer")
            .unwrap()
            .agent;
        assert_eq!(
            cw.backend_profile_id.as_deref(),
            Some("claude_builder_high")
        );
        assert_eq!(cw.requested_mcp_server_ids, ["xcode"]);
        assert!(cw.xcode_broker_required);
    }
}

#[test]
fn new_run_admission_freezes_all_admitted_canonical_bindings() {
    let admission = compile(CATALOG).expect("approved matrix compiles");
    let state = &admission.plan().states["work"];
    let bindings: Vec<_> = std::iter::once(&state.owner)
        .chain(state.tasks.iter().map(|t| &t.agent))
        .map(|a| {
            (
                a.backend_profile_id.as_deref().unwrap(),
                a.provider.as_str(),
                a.model.as_deref().unwrap(),
                a.effort.as_deref().unwrap(),
            )
        })
        .collect();
    assert_eq!(bindings.len(), 10);
    assert!(bindings.iter().all(|(_, p, _, _)| *p == "codex"));
    for (bp, model) in [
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
    ] {
        assert!(
            bindings.contains(&(bp, "codex", model, "high")),
            "missing {bp}"
        );
    }
}

#[test]
fn new_run_admission_rejects_duplicate_root_and_nested_yaml_keys() {
    for cat in [
        format!("{CATALOG}schema_version: 1\n"),
        CATALOG.replacen(
            "    model: gpt-6.1-sol\n    effort: high",
            "    model: gpt-6.1-sol\n    model: gpt-6-luna\n    effort: high",
            1,
        ),
    ] {
        let err = compile(&cat).unwrap_err().to_string();
        assert!(err.contains("duplicate YAML mapping key"), "{err}");
    }
}

#[test]
fn new_run_admission_rejects_every_reserved_matrix_shape_mutation() {
    for (name, from, to) in [
        ("generic model", "model: gpt-6.1-sol", "model: gpt-5.6"),
        ("generic GPT-6 model", "model: gpt-6.1-sol", "model: gpt-6"),
        ("historical known model", "model: gpt-6.1-sol", "model: gpt-5.6-sol"),
        ("historical Sol 6", "model: gpt-6.1-sol", "model: gpt-6-sol"),
        ("wrong effort", "effort: high", "effort: medium"),
        ("wrong authored provider", "provider: codex_acp", "provider: codex"),
        ("missing reserved profile", "  codex_ops_low:\n    provider: codex_acp\n    model: gpt-6-luna\n    effort: high\n", ""),
        ("extra Codex profile", "permission_profiles:", "  codex_extra: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\npermission_profiles:"),
    ] {
        let mutated = CATALOG.replacen(from, to, 1);
        assert_ne!(mutated, CATALOG, "mutation did not apply: {name}");
        let err = compile(&mutated).expect_err(name).to_string();
        assert!(err.contains("codex_model_variant_matrix_v1"), "{name}: {err}");
    }
}

#[test]
fn new_run_admission_rejects_missing_or_mutated_policy_bytes() {
    let (root, wf, cat) = write_sources(CATALOG);
    let policy = root.path().join("codex-model-variant-matrix.v1.json");
    fs::remove_file(&policy).unwrap();
    assert!(compile_for_new_run_v1(path(&wf), path(&cat))
        .unwrap_err()
        .to_string()
        .contains("codex model variant policy"));

    fs::write(&policy, b"{}\n").unwrap();
    assert!(compile_for_new_run_v1(path(&wf), path(&cat))
        .unwrap_err()
        .to_string()
        .contains("policy_bytes_mismatch"));
}

#[test]
fn verified_generic_and_custom_historical_replay_is_byte_identical() {
    let mut historical = CATALOG.to_string();
    for (model, effort) in [
        ("gpt-5.6", "max"),
        ("custom-model", "custom-effort"),
        ("gpt-5.6-sol", "ultra"),
        ("gpt-6-sol", "high"),
    ] {
        historical = historical.replacen(
            "model: gpt-6.1-sol\n    effort: high",
            &format!("model: {model}\n    effort: {effort}"),
            1,
        );
    }
    let (_root, wf, cat) = write_sources(&historical);
    let original = workflow::compiler::compile(path(&wf), path(&cat)).unwrap();
    fs::write(&wf, "not: valid: yaml").unwrap();
    fs::write(&cat, "not: valid: yaml").unwrap();
    let replayed = workflow::compiler::compile_from_snapshot_json(
        &original.workflow_snapshot_json,
        &original.catalog_snapshot_json,
        path(&cat),
    )
    .unwrap();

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
    let state = &replayed.states["work"];
    assert_eq!(
        (state.owner.model.as_deref(), state.owner.effort.as_deref()),
        (Some("gpt-5.6"), Some("max"))
    );
    for (m, e) in [
        ("gpt-6-sol", "high"),
        ("gpt-5.6-sol", "ultra"),
        ("custom-model", "custom-effort"),
    ] {
        assert!(
            state.tasks.iter().any(
                |t| t.agent.model.as_deref() == Some(m) && t.agent.effort.as_deref() == Some(e)
            ),
            "{m}/{e}"
        );
    }
}

#[test]
fn new_run_admission_rejects_retired_owner_and_task_providers() {
    for (profile, provider, agent) in [
        ("codex_orchestrator_high", "junie_acp", "orchestrator"),
        ("codex_writer_high", "auggie_acp", "writer"),
    ] {
        let cat = with_additional_backend(CATALOG, provider).replace(
            &format!("backend_profile: {profile}\n"),
            "backend_profile: extra_backend\n",
        );
        let msg = compile(&cat).unwrap_err().to_string();
        assert!(
            msg.contains("new_run_provider_unavailable")
                && msg.contains(agent)
                && msg.contains(provider.trim_end_matches("_acp")),
            "{msg}"
        );
    }
}

#[test]
fn new_run_admission_rejects_retired_post_approval_task_provider() {
    let cat = with_additional_backend(CATALOG, "auggie_acp").replace(
        "backend_profile: codex_writer_high\n",
        "backend_profile: extra_backend\n",
    );
    let (_root, wf, cat_path) = write_sources(&cat);
    fs::write(&wf, WORKFLOW.replace("    run:\n", "    type: manual_gate\n    approval: required\n    approval_policy: manual_release\n    run_after_approval:\n")).unwrap();
    let msg = compile_for_new_run_v1(path(&wf), path(&cat_path))
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("new_run_provider_unavailable") && msg.contains("writer"),
        "{msg}"
    );
}

#[test]
fn new_run_admission_rejects_retired_enabled_escalation_tier() {
    let cat = with_additional_backend(CATALOG, "junie_acp")
        + "escalation_policies:\n  - {policy_id: writer_failure, schema_version: escalation_policy_v1, enabled_default: true, applies_to: {stage_id: work, agent_id: writer}, max_chain_attempts: 1, max_chain_wall_clock_seconds: 600, triggers: [transport_failure], tiers: [{tier_id: alternate, kind: backend_profile, backend_profile_id: extra_backend, max_attempts: 1}, {tier_id: human_pause, kind: pause}]}\n";
    let msg = compile(&cat).unwrap_err().to_string();
    assert!(
        msg.contains("new_run_provider_unavailable") && msg.contains("writer_failure"),
        "{msg}"
    );
    assert!(compile(&cat.replace("enabled_default: true", "enabled_default: false")).is_ok());
}

#[test]
fn new_run_admission_rejects_retired_dynamic_reviewer() {
    let cat = with_additional_backend(CATALOG, "junie_acp")
        + "  - {id: old_reviewer, backend_profile: extra_backend, permission_profile: TEST, routing: {routing_id: old_reviewer, family: proposal_reviewer, capabilities: [review], stacks: [rust], surfaces: [], risks: [], enabled_for_proposal_review: true, rollout_wave: phase_3_core}}\n";
    assert!(compile(&cat).is_ok(), "unused dynamic declaration");
    let (_root, wf, cat_path) = write_sources(&cat);
    fs::write(&wf, WORKFLOW.replace("    run:\n", "    run:\n      dynamic_parallel: {selector_artifact: agent_selection_plan_v1, output_contract: proposal_review_v1}\n")).unwrap();
    for enabled in [true, false] {
        fs::write(
            &cat_path,
            cat.replace(
                "enabled_for_proposal_review: true",
                &format!("enabled_for_proposal_review: {enabled}"),
            ),
        )
        .unwrap();
        let msg = compile_for_new_run_v1(path(&wf), path(&cat_path))
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains("new_run_provider_unavailable") && msg.contains("old_reviewer"),
            "{msg}"
        );
    }
}

#[test]
fn new_run_admission_allows_unused_retired_profile_and_supported_aliases() {
    let cat = with_additional_backend(CATALOG, "auggie_acp")
        .replace("backend_profiles:\n", "backend_profiles:\n  active_backend: {provider: claude_agent_acp, model: active-model}\n")
        .replace("backend_profile: codex_orchestrator_high\n", "backend_profile: active_backend\n");
    assert_eq!(
        compile(&cat).unwrap().plan().states["work"].owner.provider,
        "claude"
    );
}

#[test]
fn frozen_replay_preserves_retired_provider_bindings_and_snapshot_hashes() {
    let cat = with_additional_backend(CATALOG, "junie_acp").replace(
        "backend_profile: codex_writer_high\n",
        "backend_profile: extra_backend\n",
    );
    let (_root, wf, cat_path) = write_sources(&cat);
    let original = workflow::compiler::compile(path(&wf), path(&cat_path)).unwrap();
    fs::write(&cat_path, "no: current catalog").unwrap();
    let replayed = workflow::compiler::compile_from_snapshot_json(
        &original.workflow_snapshot_json,
        &original.catalog_snapshot_json,
        path(&cat_path),
    )
    .unwrap();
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
