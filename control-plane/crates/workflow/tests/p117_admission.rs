use serde_json::{json, Value};
use std::path::PathBuf;
use workflow::compiler;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn changed(
    mut change: impl FnMut(&mut serde_yaml::Value),
) -> anyhow::Result<workflow::plan::RunPlan> {
    let mut definition: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(
        root().join("examples/workflows/full-mvp-live.yaml"),
    )?)?;
    change(&mut definition);
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("workflow.yaml");
    std::fs::write(&path, serde_yaml::to_string(&definition)?)?;
    compiler::compile(
        path.to_str().unwrap(),
        root().join("examples/agents/agents.yaml").to_str().unwrap(),
    )
}

#[test]
fn p117_both_executable_presets_admit_inline_idea_without_file_binding() -> anyhow::Result<()> {
    let catalog = root().join("examples/agents/agents.yaml");
    for name in ["workflow.yaml", "full-mvp-live.yaml"] {
        let path = root().join("examples/workflows").join(name);
        let admitted =
            compiler::compile_for_new_run_v1(path.to_str().unwrap(), catalog.to_str().unwrap())?;
        let plan = admitted.plan();
        assert!(plan.versioned_outputs);
        let first = &plan.states["state_1_idea_received"].tasks[0];
        assert_eq!(first.inputs, ["input.idea"], "{name}");
        let recovered = compiler::compile_from_snapshot_json(
            &plan.workflow_snapshot_json,
            &plan.catalog_snapshot_json,
            catalog.to_str().unwrap(),
        )?;
        assert!(recovered.versioned_outputs);
        assert_eq!(
            recovered.workflow_snapshot_hash,
            plan.workflow_snapshot_hash
        );
        assert_eq!(
            recovered.states["state_1_idea_received"].tasks[0].inputs,
            first.inputs
        );
    }
    Ok(())
}

#[test]
fn p117_unknown_input_is_rejected_with_stage_name_and_reason() {
    let error = changed(|d| {
        d["states"]["state_2_proposal_drafted"]["run"]["sequence"][0]["inputs"]
            .as_sequence_mut()
            .unwrap()
            .push("not_a_bound_input".into());
    })
    .err()
    .expect("unbound API input must fail before dispatch");
    let message = error.to_string();
    assert!(message.contains("state_2_proposal_drafted"), "{message}");
    assert!(message.contains("not_a_bound_input"), "{message}");
    assert!(message.contains("input"), "{message}");
}

#[test]
fn p117_unknown_output_is_rejected_before_provider_dispatch() {
    let error = changed(|d| {
        d["states"]["state_2_proposal_drafted"]["run"]["sequence"][0]["outputs"]
            .as_sequence_mut()
            .unwrap()
            .push("not_a_bound_output".into());
    })
    .err()
    .expect("unbound API output must fail before dispatch");
    assert!(error.to_string().contains("not_a_bound_output"));
}

#[test]
fn p117_unknown_exists_binding_is_rejected() {
    let error = changed(|d| {
        d["states"]["state_2_proposal_drafted"]["transitions"][0]["when"] =
            "exists('not_a_bound_condition')".into();
    })
    .err()
    .expect("transition cannot fall back to an arbitrary file");
    assert!(error.to_string().contains("not_a_bound_condition"));
}

#[test]
fn p117_conditional_retry_input_is_checked() {
    let error = changed(|d| {
        d["states"]["state_5_proposal_refined"]["run"]["sequence"][0]["conditional_inputs"][0]
            ["name"] = "not_a_bound_retry_input".into();
    })
    .err()
    .expect("conditional retry input must have an API binding");
    assert!(error.to_string().contains("not_a_bound_retry_input"));
}

#[test]
fn p117_unknown_failure_handler_input_is_checked() {
    let error = changed(|d| {
        d["states"]["state_9_output_settlement_recovery"]["run"]["sequence"][0]["inputs"]
            .as_sequence_mut()
            .unwrap()
            .push("not_a_bound_failure_input".into());
    })
    .err()
    .expect("failure-handler input must have an API binding");
    assert!(error.to_string().contains("not_a_bound_failure_input"));
}

#[test]
fn p117_direct_file_reference_is_not_a_versioned_input() {
    let error = changed(|d| {
        d["states"]["state_2_proposal_drafted"]["run"]["sequence"][0]["inputs"]
            .as_sequence_mut()
            .unwrap()
            .push("file:///tmp/workflow-result.json".into());
    })
    .err()
    .expect("file reference must not enter the API exchange");
    assert!(error
        .to_string()
        .contains("file:///tmp/workflow-result.json"));
}

#[test]
fn p117_file_snapshots_retain_legacy_binding_rules() {
    let plan = changed(|d| {
        d["workflow"]["execution"]["artifact_transport"] = "files".into();
        d["states"]["state_2_proposal_drafted"]["run"]["sequence"][0]["inputs"]
            .as_sequence_mut()
            .unwrap()
            .push("legacy_local_input".into());
    })
    .unwrap();
    assert!(!plan.versioned_outputs);
}

#[test]
fn p117_stock_api_workflow_is_admissible() {
    assert!(changed(|_| {}).unwrap().versioned_outputs);
}

#[test]
fn rejects_missing_native_inputs_and_outputs() {
    for (index, direction, name) in [
        (0, "outputs", "git_push_receipt"),
        (1, "inputs", "release_manifest"),
        (1, "inputs", "git_push_receipt"),
        (1, "outputs", "connect_upload_receipt"),
    ] {
        let error = changed(|d| {
            d["states"]["state_11_manual_release"]["run_after_approval"]["sequence"][index]
                [direction]
                .as_sequence_mut()
                .unwrap()
                .retain(|value| value.as_str() != Some(name));
        })
        .err()
        .expect("native schema must be complete")
        .to_string();
        assert!(
            error.contains("state_11_manual_release") && error.contains(name),
            "{error}"
        );
    }
}

#[test]
fn rejects_unsupported_dynamic_contracts() {
    for consumer in [false, true] {
        let error = changed(|d| {
            let run = &mut d["states"]["state_4_proposal_reviewed"]["run"];
            let selected = if consumer {
                &mut run["then"][0]["selected_outputs_from"]
            } else {
                &mut run["dynamic_parallel"]
            };
            selected["output_contract"] = "unknown_review_v2".into();
        })
        .err()
        .expect("unknown review schema must fail")
        .to_string();
        assert!(
            error.contains("state_4_proposal_reviewed") && error.contains("unknown_review_v2"),
            "{error}"
        );
    }
}

#[test]
fn rejects_conditions_the_engine_cannot_evaluate() {
    for expression in [
        "exists ('proposal_current')",
        "exists('proposal_current'",
        "exists( 'proposal_current' )",
        "exists('proposal_current') trailing",
        "true or nonsense",
        "not_a_function('proposal_current')",
    ] {
        let error = changed(|d| {
            d["states"]["state_2_proposal_drafted"]["transitions"][0]["when"] = expression.into();
        })
        .err()
        .expect("malformed condition must fail before dispatch")
        .to_string();
        assert!(error.contains("state_2_proposal_drafted"), "{error}");
    }
}

#[test]
fn rejects_a_dynamic_reviewer_with_an_incompatible_output_schema() {
    let mut plan = changed(|_| {}).unwrap();
    let candidate = plan
        .dynamic_candidate_bindings
        .iter_mut()
        .find(|c| c.enabled_for_proposal_review)
        .unwrap();
    let mut agent: serde_json::Value =
        serde_json::from_str(&candidate.resolved_agent_snapshot_json).unwrap();
    agent["output_contract"] = "unknown_review_v2".into();
    candidate.resolved_agent_snapshot_json = agent.to_string();
    candidate.output_contracts = vec!["unknown_review_v2".into()];
    let error = workflow::versioned_admission::validate(&plan)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("state_4_proposal_reviewed") && error.contains("unknown_review_v2"),
        "{error}"
    );
}

#[test]
fn rejects_known_conditional_input_on_ordinary_task() {
    let error = changed(|d| {
        let binding = serde_yaml::from_str::<serde_yaml::Value>(
            "[{name: idea_brief, from_state: state_2_proposal_drafted, when: 'true'}]",
        )
        .unwrap();
        d["states"]["state_2_proposal_drafted"]["run"]["sequence"][0]["conditional_inputs"] =
            binding;
    })
    .err()
    .expect("an ordinary invocation cannot discard a declared branch input");
    assert!(error.to_string().contains("idea_brief"));
}

#[test]
fn p114_atomic_control_compiles_independently_of_strict_api_admission() {
    let control = changed(|d| {
        d["workflow"]["review_context_contract_version"] = "v1".into();
        d["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
        d["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
    })
    .unwrap();
    assert!(control.versioned_outputs);
    let error = workflow::versioned_admission::validate(&control).unwrap_err();
    assert!(error.to_string().contains("atomic_v1"));
}

const WRITER: &str = "state_5_proposal_refined";
const SPLIT: &str = "state_5a_proposal_decomposition_reviewed";

fn assert_conditional_topology_rejected(change: impl FnMut(&mut serde_yaml::Value)) {
    let error = changed(change)
        .err()
        .expect("unsupported conditional writer topology reached dispatch")
        .to_string();
    assert!(
        error.contains("unsupported_versioned_binding")
            && error.contains(WRITER)
            && error.contains("kind=conditional_input")
            && error.contains("name=proposal_decomposition_plan"),
        "{error}"
    );
}

#[test]
fn p117_conditional_topology_rejects_an_ordinary_predecessor_producing_a_writer_input() {
    assert_conditional_topology_rejected(|d| {
        let predecessor = serde_yaml::from_str(
            "{agent: lead_orchestrator, task: prepare_proposal, outputs: [proposal_current]}",
        )
        .unwrap();
        d["states"][WRITER]["run"]["sequence"]
            .as_sequence_mut()
            .unwrap()
            .insert(0, predecessor);
    });
}

#[test]
fn p117_conditional_topology_rejects_a_phase_zero_sibling() {
    assert_conditional_topology_rejected(|d| {
        d["states"][WRITER]["run"]["parallel"] = serde_yaml::from_str(
            "[{agent: lead_orchestrator, task: prepare_summary, outputs: [proposal_review_summary]}]",
        ).unwrap();
    });
}

#[test]
fn p117_conditional_topology_rejects_a_lone_then_writer() {
    assert_conditional_topology_rejected(|d| {
        let run = &mut d["states"][WRITER]["run"];
        run["then"] = run.as_mapping_mut().unwrap().remove("sequence").unwrap();
    });
}

#[test]
fn p117_conditional_topology_rejects_a_system_phase_with_a_sole_writer() {
    assert_conditional_topology_rejected(|d| {
        d["states"][WRITER]["run"]["system_task"] =
            d["states"]["state_4_proposal_reviewed"]["run"]["system_task"].clone();
    });
}

#[test]
fn p117_conditional_topology_rejects_a_dynamic_phase_with_a_sole_writer() {
    assert_conditional_topology_rejected(|d| {
        d["states"][WRITER]["run"]["dynamic_parallel"] =
            d["states"]["state_4_proposal_reviewed"]["run"]["dynamic_parallel"].clone();
    });
}

#[test]
fn p117_conditional_topology_rejects_two_edges_from_the_same_p113_source() {
    assert_conditional_topology_rejected(|d| {
        d["workflow"]["review_context_contract_version"] = "v1".into();
        // Both actual decomposition outcomes now target the writer; only the
        // requires_split=true edge carries its declared split-plan input.
        d["states"][SPLIT]["transitions"][1]["to"] = WRITER.into();
    });
}

#[test]
fn p117_conditional_topology_allows_the_unopted_exact_edge_and_stock_p113_handoff() {
    let plan = changed(|d| d["states"][SPLIT]["transitions"][1]["to"] = WRITER.into()).unwrap();
    assert!(plan.versioned_outputs && plan.review_context_contract_version.is_none());
    let edges: Vec<_> = plan.states[SPLIT]
        .transitions
        .iter()
        .filter(|t| t.to == WRITER)
        .collect();
    assert_eq!(edges.len(), 2);
    let binding = &plan.states[WRITER].tasks[0].conditional_inputs[0];
    assert_eq!(edges[0].condition, binding.when);
    assert_ne!(edges[1].condition, binding.when);
    let opted =
        changed(|d| d["workflow"]["review_context_contract_version"] = "v1".into()).unwrap();
    assert_eq!(opted.review_context_contract_version.as_deref(), Some("v1"));
}

const LOCAL: &str = "local_writer";

// Use the production new-run admission path, including policy and skill freezing.
fn with_local_profile(
    change: impl FnOnce(&mut Value, &mut Value),
) -> anyhow::Result<workflow::plan::RunPlan> {
    let examples = root().join("examples");
    let source = examples.join("agents");
    let mut definition: Value = serde_yaml::from_reader(std::fs::File::open(
        examples.join("workflows/full-mvp-live.yaml"),
    )?)?;
    let mut catalog: Value =
        serde_yaml::from_reader(std::fs::File::open(source.join("agents.yaml"))?)?;
    catalog["backend_profiles"][LOCAL] = json!({
        "provider":"ollama-text", "model":domain::provider::OLLAMA_TEXT_PINNED_MODEL,
        "max_turns":1, "temperature":0, "structured_output":"json",
    });
    change(&mut definition, &mut catalog);
    let temp = tempfile::tempdir()?;
    let path = temp.path();
    for skill in std::fs::read_dir(source.join("skills"))? {
        let relative = PathBuf::from("skills").join(skill?.file_name());
        std::fs::create_dir_all(path.join(&relative))?;
        let file = relative.join("SKILL.md");
        std::fs::copy(source.join(&file), path.join(&file))?;
    }
    let policy = "codex-model-variant-matrix.v1.json";
    std::fs::copy(source.join(policy), path.join(policy))?;
    let workflow_path = path.join("workflow.yaml");
    let catalog_path = path.join("catalog.yaml");
    std::fs::write(&workflow_path, serde_yaml::to_string(&definition)?)?;
    std::fs::write(&catalog_path, serde_yaml::to_string(&catalog)?)?;
    Ok(compiler::compile_for_new_run_v1(
        workflow_path.to_str().unwrap(),
        catalog_path.to_str().unwrap(),
    )?
    .into_plan())
}

fn select_local(catalog: &mut Value, id: &str) {
    catalog["agents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|agent| agent["id"] == id)
        .unwrap()["backend_profile"] = LOCAL.into();
}

fn target_local(workflow: &mut Value) {
    let execution = &mut workflow["workflow"]["execution"];
    execution["proposal_repair"] = "targeted_v1".into();
    execution["proposal_repair_backend_profile"] = LOCAL.into();
}

fn assert_rejected(stage: &str, reason: &str, change: impl FnOnce(&mut Value, &mut Value)) {
    let error = with_local_profile(change)
        .err()
        .expect("invalid adapter binding was admitted")
        .to_string();
    assert!(
        error.contains(&format!(
            "unsupported_versioned_binding: stage={stage} kind=profile name={LOCAL} reason="
        )) && error.contains(reason),
        "{error}"
    );
}

#[test]
fn p117_ollama_rejects_non_writer_and_ordinary_writer() {
    for (stage, id) in [
        ("state_9_implementation_reviewed", "security_checker"),
        ("state_2_proposal_drafted", "proposal_writer"),
        ("state_11_manual_release", "commit_and_push_to_github"),
    ] {
        assert_rejected(stage, "repair grant", |wf, cat| {
            wf["variables"]["p114_targeted_repair"] = true.into();
            select_local(cat, id);
        });
    }
    // The owner check alone cannot protect a separately dispatched task.
    assert_rejected("state_2_proposal_drafted", "repair grant", |wf, cat| {
        wf["states"]["state_2_proposal_drafted"]["owner"] = "lead_orchestrator".into();
        target_local(wf);
        select_local(cat, "proposal_writer");
    });
}

#[test]
fn p117_ollama_rejects_dynamic_and_escalation_profiles() {
    assert_rejected("state_4_proposal_reviewed", "repair grant", |_, cat| {
        select_local(cat, "proposal_reviewer_ux");
    });
    for (policy, stage) in [
        (
            "implementation_start_code_writer_escalation",
            "state_7_implementation_started",
        ),
        (
            "proposal_writer_quota_escalation",
            "state_2_proposal_drafted",
        ),
    ] {
        assert_rejected(stage, "escalation", |_, cat| {
            cat["escalation_policies"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|p| p["policy_id"] == policy)
                .unwrap()["tiers"][1]["backend_profile_id"] = LOCAL.into();
        });
    }
}

#[test]
fn p117_ollama_rejects_unpinned_or_incompatible_repair() {
    for (field, value, reason) in [
        ("model", Value::Null, "model_pin_required"),
        ("model", json!("frozen-model@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), "model_pin_required"),
        ("mcp", json!(["xcode"]), "MCP tools"),
        ("runtime_profile", json!("codex_acp"), "runtime override"),
        ("temperature", json!(0.7), "temperature 0"),
        ("structured_output", json!("text"), "JSON output"),
        ("max_turns", json!(2), "one text turn"),
        ("effort", json!("high"), "no effort"),
        ("provider", json!("claude"), "enforced repair permissions"),
    ] {
        assert_rejected(WRITER, reason, |wf, cat| {
            target_local(wf);
            cat["backend_profiles"][LOCAL][field] = value;
        });
    }
    assert_rejected(WRITER, "three-output", |wf, _| {
        target_local(wf);
        wf["states"][WRITER]["run"]["sequence"][0]["outputs"][1] = "proposal_current".into();
    });
    assert_rejected(WRITER, "permission_scope", |wf, cat| {
        target_local(wf);
        cat["agents"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|a| a["id"] == "proposal_writer")
            .unwrap()["toolchain_cache_policy"] = json!({"version":1,"enabled":true});
    });
}

#[test]
fn p117_new_run_rejects_inherited_targeted_writer_without_enforced_permissions() {
    for atomic_control in [false, true] {
        let error = with_local_profile(|wf, _| {
            let execution = &mut wf["workflow"]["execution"];
            execution["proposal_repair"] = "targeted_v1".into();
            if atomic_control {
                execution["proposal_file_control"] = "atomic_v1".into();
            }
        })
        .err()
        .expect("an inherited Codex profile cannot enforce targeted repair")
        .to_string();
        assert!(
            error.contains(&format!(
                "unsupported_versioned_binding: stage={WRITER} kind=profile name=codex_writer_high reason=repair_permission_unavailable"
            )),
            "{error}"
        );
    }
}

#[test]
fn p117_new_run_rejects_targeted_escalation_without_enforced_permissions() {
    let error = with_local_profile(|wf, cat| {
        target_local(wf);
        cat["escalation_policies"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|p| p["policy_id"] == "proposal_writer_quota_escalation")
            .unwrap()["applies_to"]["backend_profile_id"] = LOCAL.into();
    })
    .err()
    .expect("a bounded repair task cannot switch to an unrestricted fallback")
    .to_string();
    assert!(
        error.contains(&format!(
            "stage={WRITER} kind=profile name=codex_writer_high reason=repair_permission_unavailable"
        )) && error.contains("escalation"),
        "{error}"
    );
}

#[test]
fn p117_production_repair_admission_preserves_ordinary_and_frozen_codex() {
    let ordinary = with_local_profile(|_, _| {}).unwrap();
    let writer = &ordinary.states[WRITER].tasks[0].agent;
    assert_eq!(writer.provider, "codex");
    assert!(writer.worktree_write_enabled);

    // In-process fixture compilation and previously frozen plans must retain
    // the original read-only writer. The executor checks the concrete adapter.
    let fixture = changed(|wf| {
        wf["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
    })
    .unwrap();
    let resumed = compiler::compile_from_snapshot_json(
        &fixture.workflow_snapshot_json,
        &fixture.catalog_snapshot_json,
        root().join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        resumed.workflow_snapshot_hash,
        fixture.workflow_snapshot_hash
    );
    assert_eq!(resumed.catalog_snapshot_hash, fixture.catalog_snapshot_hash);
    let agent = &resumed.states[WRITER].tasks[0].agent;
    assert_eq!(
        agent.backend_profile_id.as_deref(),
        Some("codex_writer_high")
    );
    assert_eq!(agent.provider, "codex");
    assert!(!agent.worktree_write_enabled);
}

#[test]
fn p117_ollama_admits_only_bounded_targeted_repair() {
    for atomic_control in [false, true] {
        let plan = with_local_profile(|wf, _| {
            target_local(wf);
            if atomic_control {
                wf["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
            }
        })
        .unwrap();
        let task = &plan.states[WRITER].tasks[0];
        assert_eq!(task.agent.provider, "ollama_text");
        assert_eq!(
            task.agent.model.as_deref(),
            Some(domain::provider::OLLAMA_TEXT_PINNED_MODEL)
        );
        assert!(!task.agent.worktree_write_enabled);
        assert!(task.agent.session_reuse_scope.is_none() && task.agent.session_family_id.is_none());
        assert!(task.agent.requested_mcp_server_ids.is_empty());
        assert!(
            !task.agent.xcode_broker_required
                && !task.agent.requires_xcode_host_execution
                && !task.agent.xcode_shim_injection_signal
        );
        assert_eq!(
            plan.states["state_2_proposal_drafted"].tasks[0]
                .agent
                .provider,
            "codex"
        );
        let resumed = compiler::compile_from_snapshot_json(
            &plan.workflow_snapshot_json,
            &plan.catalog_snapshot_json,
            "removed/catalog.yaml",
        )
        .unwrap();
        assert_eq!(resumed.workflow_snapshot_hash, plan.workflow_snapshot_hash);
        assert_eq!(resumed.catalog_snapshot_hash, plan.catalog_snapshot_hash);
        assert_eq!(
            resumed.states[WRITER].tasks[0].agent.model,
            task.agent.model
        );
    }
}

#[test]
fn p117_muse_new_run_and_frozen_writer_use_distinct_exact_pins() {
    use domain::provider::{
        OLLAMA_TEXT_PINNED_MODEL as CURRENT, OLLAMA_TEXT_PREVIOUS_MODEL as ORIGINAL,
    };

    const QWEN4: &str = "qwen4:35b-a3b-nvfp4@sha256:3586b16b4539c00b95fe3314a68008c45077540e0b490edea14495a1c22dcfb0";
    assert_eq!(CURRENT, "muse-glimmer-1.5:30b-nvfp4@sha256:4cf00de1d52460d18f0db1f3af41f2be666c46e95aa6b8f0120d923f9a6b63ab");
    for atomic in [false, true] {
        let bind = |wf: &mut Value| {
            target_local(wf);
            if atomic {
                wf["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
            }
        };
        let plan = with_local_profile(|wf, _| bind(wf)).unwrap();
        assert_eq!(
            plan.states[WRITER].tasks[0].agent.model.as_deref(),
            Some(CURRENT)
        );
        let resume = |catalog: &str| {
            compiler::compile_from_snapshot_json(
                &plan.workflow_snapshot_json,
                catalog,
                "removed/catalog.yaml",
            )
        };
        for old in [ORIGINAL, QWEN4] {
            assert_rejected(WRITER, "model_pin_required", |wf, cat| {
                bind(wf);
                cat["backend_profiles"][LOCAL]["model"] = old.into();
            });
            let historical = plan.catalog_snapshot_json.replace(CURRENT, old);
            assert_ne!(historical, plan.catalog_snapshot_json);
            let resumed = resume(&historical).unwrap();
            assert_eq!(
                resumed.states[WRITER].tasks[0].agent.model.as_deref(),
                Some(old)
            );
            assert_eq!(resumed.catalog_snapshot_json, historical);
            for (name, hash) in [(old, CURRENT), (CURRENT, old)] {
                let retagged = format!(
                    "{}@{}",
                    name.split_once('@').unwrap().0,
                    hash.split_once('@').unwrap().1
                );
                assert!(resume(&historical.replace(old, &retagged)).is_err());
            }
        }
    }
}

#[test]
fn p117_ollama_preserves_frozen_file_bindings() {
    assert_rejected("state_2_proposal_drafted", "repair grant", |wf, cat| {
        wf["workflow"]["execution"]["artifact_transport"] = "files".into();
        select_local(cat, "proposal_writer");
    });
    let plan = with_local_profile(|wf, _| {
        wf["workflow"]["execution"]["artifact_transport"] = "files".into();
    })
    .unwrap();
    let mut historical: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    select_local(&mut historical, "proposal_writer");
    let frozen_catalog = historical.to_string();
    let resumed = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &frozen_catalog,
        "removed/catalog.yaml",
    )
    .unwrap();
    assert!(!resumed.versioned_outputs);
    assert_eq!(resumed.catalog_snapshot_json, frozen_catalog);
    assert_eq!(
        resumed.states[WRITER].tasks[0].agent.provider,
        "ollama_text"
    );
    assert!(resumed.states[WRITER].tasks[0].agent.worktree_write_enabled);
}
