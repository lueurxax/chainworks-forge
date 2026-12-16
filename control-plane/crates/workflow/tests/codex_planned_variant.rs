use std::fs;
use std::path::{Path, PathBuf};
use workflow::compiler::compile_for_new_run_v1;

const WORKFLOW: &str = "workflow: {id: codex-planned-variant-test, family: codex_planned_variant_test}\ninitial_state: work\nstates:\n  work:\n    label: Work\n    owner: orchestrator\n    run:\n      parallel:\n        - {agent: architect, task: Architecture}\n        - {agent: auditor, task: Audit}\n        - {agent: writer, task: Write}\n        - {agent: builder, task: Build}\n        - {agent: routine_orchestrator, task: Coordinate}\n        - {agent: operator, task: Operate}\n        - {agent: critical_orchestrator, task: Critical coordination}\n        - {agent: critical_auditor, task: Critical audit}\n        - {agent: critical_builder, task: Critical build}\n";

const CATALOG: &str = "schema_version: 1\nbackend_profiles:\n  codex_orchestrator_high: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_architect_high: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_audit_high: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_writer_high: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_builder_high: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_orchestrator_acp: {provider: codex_acp, model: gpt-6.1-sol, effort: high}\n  codex_ops_low: {provider: codex_acp, model: gpt-6-luna, effort: high}\n  astra_orchestrator_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}\n  astra_audit_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}\n  astra_builder_critical: {provider: codex_acp, model: gpt-6-astra, effort: high}\npermission_profiles:\n  TEST: {}\ncontracts:\n  LeadResolutionContract: {format: json, required_fields: [resolution_mode]}\nagents:\n  - {id: orchestrator, system_role: lead, backend_profile: codex_orchestrator_high, permission_profile: TEST, lead_resolution_contract: LeadResolutionContract}\n  - {id: architect, backend_profile: codex_architect_high, permission_profile: TEST}\n  - {id: auditor, backend_profile: codex_audit_high, permission_profile: TEST}\n  - {id: writer, backend_profile: codex_writer_high, permission_profile: TEST}\n  - {id: builder, backend_profile: codex_builder_high, permission_profile: TEST}\n  - {id: routine_orchestrator, backend_profile: codex_orchestrator_acp, permission_profile: TEST}\n  - {id: operator, backend_profile: codex_ops_low, permission_profile: TEST}\n  - {id: critical_orchestrator, backend_profile: astra_orchestrator_critical, permission_profile: TEST}\n  - {id: critical_auditor, backend_profile: astra_audit_critical, permission_profile: TEST}\n  - {id: critical_builder, backend_profile: astra_builder_critical, permission_profile: TEST}\n";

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
    let wf = root.join("examples/workflows/full-mvp-live.yaml");
    let cat = root.join("examples/agents/agents.yaml");
    compile_for_new_run_v1(path(&wf), path(&cat)).expect("canonical sources satisfy pinned matrix")
}

fn write_sources(catalog: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let (wf, cat) = (
        root.path().join("workflow.yaml"),
        root.path().join("agents.yaml"),
    );
    fs::write(&wf, WORKFLOW).unwrap();
    fs::write(&cat, catalog).unwrap();
    let src = repository_root().join("examples/agents/codex-model-variant-matrix.v1.json");
    fs::copy(src, root.path().join("codex-model-variant-matrix.v1.json")).unwrap();
    (root, wf, cat)
}

fn compile(catalog: &str) -> anyhow::Result<workflow::compiler::NewRunAdmissionV1> {
    let (_root, wf, cat) = write_sources(catalog);
    compile_for_new_run_v1(path(&wf), path(&cat))
}

fn with_additional_backend(catalog: &str, provider: &str) -> String {
    let add = format!(
        "backend_profiles:\n  extra_backend: {{provider: {provider}, model: extra-model}}\n"
    );
    catalog.replacen("backend_profiles:\n", &add, 1)
}

#[test]
fn canonical_catalog_uses_september_2026_models_without_changing_effort_lanes() {
    let cat_bytes = fs::read(repository_root().join("examples/agents/agents.yaml")).unwrap();
    let cat: serde_yaml::Value = serde_yaml::from_slice(&cat_bytes).unwrap();
    let profiles = cat["backend_profiles"].as_mapping().unwrap();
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
        let p = &cat["backend_profiles"][id];
        assert_eq!(p["provider"].as_str(), Some("antigravity_acp"), "{id}");
        assert_eq!(p["model"].as_str(), Some("gemini-4-hydrogen"), "{id}");
        assert_eq!(p["effort"].as_str(), Some(effort), "{id}");
        assert_eq!(
            p["runtime_profile"].as_str(),
            Some("antigravity_cli_acp"),
            "{id}"
        );
        assert!(p["temperature"].is_null(), "{id}");
    }
    let rp = &cat["runtime_profiles"]["antigravity_cli_acp"];
    assert_eq!(rp["adapter_family"].as_str(), Some("antigravity_cli_acp"));
    assert_eq!(rp["capability_class"].as_str(), Some("control_capable"));
    assert_eq!(rp["transport_kind"].as_str(), Some("acp_stdio"));
    assert_eq!(rp["mcp_realization_path"].as_str(), Some("acp_native"));
    assert_eq!(
        rp["requires"],
        serde_yaml::to_value(["streaming", "tools"]).unwrap()
    );
    for (id, model) in expected {
        let p = &cat["backend_profiles"][id];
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
    let chains: [(&str, &[&str]); 12] = [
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
    assert_eq!(plan.escalation_policies.len(), chains.len());
    for (pid, backends) in chains {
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
        for (t, bp) in attempts.iter().zip(backends) {
            assert_eq!(t.kind, "backend_profile", "{pid}");
            assert_eq!(
                (t.backend_profile_id.as_deref(), t.max_attempts),
                (Some(*bp), Some(1)),
                "{pid}"
            );
        }
    }
    for (sid, state) in &plan.states {
        for a in std::iter::once(&state.owner).chain(state.tasks.iter().map(|t| &t.agent)) {
            let bp = a.backend_profile_id.as_deref();
            if let Some(res) =
                resolve_policy_for_agent(&plan.escalation_policies, sid, &a.agent_id, bp)
            {
                let pol = plan
                    .escalation_policies
                    .iter()
                    .find(|p| p.policy_id == res.policy_id)
                    .unwrap();
                assert_eq!(
                    pol.tiers[0].backend_profile_id, a.backend_profile_id,
                    "{sid}/{}",
                    a.agent_id
                );
            }
        }
    }
    for (stage, agent, bp, exp) in [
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
        let res = resolve_policy_for_agent(&plan.escalation_policies, stage, agent, Some(bp));
        assert_eq!(
            res.as_ref().map(|p| p.policy_id.as_str()),
            exp,
            "{stage}/{agent}"
        );
    }
}

#[test]
fn canonical_admission_restores_antigravity_roles_and_keeps_system_and_release_authority() {
    let admission = compile_canonical_production();
    let plan = admission.plan();
    let cat: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let roles = cat["agents"].as_array().unwrap();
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
        let r = roles.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(r["backend_profile"], bp, "{id}");
        assert_eq!(r["requires_human_approval"], human, "{id}");
    }

    let wf: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let req = serde_json::json!(["codex_acp", "claude_acp", "antigravity_acp"]);
    assert_eq!(cat["app"]["required_providers"], req);
    assert_eq!(wf["workflow"]["required_providers"], req);

    let rs = &plan.states["state_4_proposal_reviewed"];
    let sys = rs.system_task.as_ref().unwrap();
    assert_eq!(
        (sys.task_type.as_str(), sys.executor_mode.as_str()),
        ("proposal_review_router", "system.routing")
    );
    assert!(rs
        .tasks
        .iter()
        .all(|t| t.agent.agent_id != "proposal_review_router"));

    let rel = &plan.states["state_11_manual_release"];
    assert!(rel.is_manual_gate && rel.tasks.is_empty());
    let post: Vec<_> = rel
        .post_approval_tasks
        .iter()
        .map(|t| {
            let a = &t.agent;
            (
                a.agent_id.as_str(),
                a.provider.as_str(),
                a.model.as_deref(),
                a.effort.as_deref(),
            )
        })
        .collect();
    assert_eq!(post.len(), 2);
    assert_eq!(
        post[0],
        (
            "commit_and_push_to_github",
            "antigravity",
            Some("gemini-4-hydrogen"),
            Some("low")
        )
    );
    assert_eq!(
        post[1],
        (
            "build_archive_and_push_connect",
            "antigravity",
            Some("gemini-4-hydrogen"),
            Some("low")
        )
    );

    for sid in [
        "state_7_implementation_started",
        "state_10_implementation_refined",
    ] {
        let cw = &plan.states[sid]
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
            let bp = a.backend_profile_id.as_deref().unwrap();
            (
                bp,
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
    let nested = CATALOG.replacen(
        "model: gpt-6.1-sol, effort: high",
        "model: gpt-6.1-sol, model: gpt-6-luna, effort: high",
        1,
    );
    for cat in [format!("{CATALOG}schema_version: 1\n"), nested] {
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
        ("missing reserved profile", "  codex_ops_low: {provider: codex_acp, model: gpt-6-luna, effort: high}\n", ""),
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
    let e1 = compile_for_new_run_v1(path(&wf), path(&cat))
        .unwrap_err()
        .to_string();
    assert!(e1.contains("codex model variant policy"), "{e1}");
    fs::write(&policy, b"{}\n").unwrap();
    let e2 = compile_for_new_run_v1(path(&wf), path(&cat))
        .unwrap_err()
        .to_string();
    assert!(e2.contains("policy_bytes_mismatch"), "{e2}");
}

#[test]
fn verified_generic_and_custom_historical_replay_is_byte_identical() {
    let mut hist = CATALOG.to_string();
    for (m, e) in [
        ("gpt-5.6", "max"),
        ("custom-model", "custom-effort"),
        ("gpt-5.6-sol", "ultra"),
        ("gpt-6-sol", "high"),
    ] {
        hist = hist.replacen(
            "model: gpt-6.1-sol, effort: high",
            &format!("model: {m}, effort: {e}"),
            1,
        );
    }
    let (_root, wf, cat) = write_sources(&hist);
    let orig = workflow::compiler::compile(path(&wf), path(&cat)).unwrap();
    fs::write(&wf, "not: valid: yaml").unwrap();
    fs::write(&cat, "not: valid: yaml").unwrap();
    let rep = workflow::compiler::compile_from_snapshot_json(
        &orig.workflow_snapshot_json,
        &orig.catalog_snapshot_json,
        path(&cat),
    )
    .unwrap();
    assert_eq!(rep.workflow_snapshot_json, orig.workflow_snapshot_json);
    assert_eq!(rep.catalog_snapshot_json, orig.catalog_snapshot_json);
    assert_eq!(rep.workflow_snapshot_hash, orig.workflow_snapshot_hash);
    assert_eq!(rep.catalog_snapshot_hash, orig.catalog_snapshot_hash);
    let s = &rep.states["work"];
    assert_eq!(
        (s.owner.model.as_deref(), s.owner.effort.as_deref()),
        (Some("gpt-5.6"), Some("max"))
    );
    for (m, e) in [
        ("gpt-6-sol", "high"),
        ("gpt-5.6-sol", "ultra"),
        ("custom-model", "custom-effort"),
    ] {
        let ok = s
            .tasks
            .iter()
            .any(|t| t.agent.model.as_deref() == Some(m) && t.agent.effort.as_deref() == Some(e));
        assert!(ok, "{m}/{e}");
    }
}

#[test]
fn new_run_admission_rejects_retired_owner_and_task_providers() {
    for (profile, provider, agent) in [
        ("codex_orchestrator_high", "junie_acp", "orchestrator"),
        ("codex_writer_high", "auggie_acp", "writer"),
    ] {
        let from = format!("backend_profile: {profile}");
        let cat = with_additional_backend(CATALOG, provider)
            .replace(&from, "backend_profile: extra_backend");
        let msg = compile(&cat).unwrap_err().to_string();
        assert!(
            msg.contains("new_run_provider_unavailable") && msg.contains(agent),
            "{msg}"
        );
        assert!(msg.contains(provider.trim_end_matches("_acp")), "{msg}");
    }
}

#[test]
fn new_run_admission_rejects_retired_post_approval_task_provider() {
    let cat = with_additional_backend(CATALOG, "auggie_acp").replace(
        "backend_profile: codex_writer_high",
        "backend_profile: extra_backend",
    );
    let (_root, wf, cat_p) = write_sources(&cat);
    let gate_wf = WORKFLOW.replace("    run:\n", "    type: manual_gate\n    approval: required\n    approval_policy: manual_release\n    run_after_approval:\n");
    fs::write(&wf, gate_wf).unwrap();
    let msg = compile_for_new_run_v1(path(&wf), path(&cat_p))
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
    let (_root, wf, cat_p) = write_sources(&cat);
    let dp_wf = WORKFLOW.replace("    run:\n", "    run:\n      dynamic_parallel: {selector_artifact: agent_selection_plan_v1, output_contract: proposal_review_v1}\n");
    fs::write(&wf, dp_wf).unwrap();
    for enabled in [true, false] {
        let mutated = cat.replace(
            "enabled_for_proposal_review: true",
            &format!("enabled_for_proposal_review: {enabled}"),
        );
        fs::write(&cat_p, mutated).unwrap();
        let msg = compile_for_new_run_v1(path(&wf), path(&cat_p))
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
        .replace("backend_profile: codex_orchestrator_high", "backend_profile: active_backend");
    assert_eq!(
        compile(&cat).unwrap().plan().states["work"].owner.provider,
        "claude"
    );
}

#[test]
fn frozen_replay_preserves_retired_provider_bindings_and_snapshot_hashes() {
    let cat = with_additional_backend(CATALOG, "junie_acp").replace(
        "backend_profile: codex_writer_high",
        "backend_profile: extra_backend",
    );
    let (_root, wf, cat_p) = write_sources(&cat);
    let orig = workflow::compiler::compile(path(&wf), path(&cat_p)).unwrap();
    fs::write(&cat_p, "no: current catalog").unwrap();
    let rep = workflow::compiler::compile_from_snapshot_json(
        &orig.workflow_snapshot_json,
        &orig.catalog_snapshot_json,
        path(&cat_p),
    )
    .unwrap();
    assert_eq!(rep.states["work"].tasks[2].agent.provider, "junie");
    assert_eq!(rep.workflow_snapshot_hash, orig.workflow_snapshot_hash);
    assert_eq!(rep.catalog_snapshot_hash, orig.catalog_snapshot_hash);
}
