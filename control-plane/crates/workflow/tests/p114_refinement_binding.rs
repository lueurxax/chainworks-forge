use std::path::PathBuf;

use serde_json::json;
use workflow::{compiler, plan::RunPlan};

fn stock_catalog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/agents/agents.yaml")
}

fn stock_workflow() -> serde_yaml::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../examples/workflows/full-mvp-live.yaml");
    serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn compile(workflow: &serde_yaml::Value) -> anyhow::Result<RunPlan> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflow.yaml");
    std::fs::write(&path, serde_yaml::to_string(workflow).unwrap()).unwrap();
    compiler::compile(path.to_str().unwrap(), stock_catalog().to_str().unwrap())
}

fn targeted_workflow() -> serde_yaml::Value {
    let mut workflow = stock_workflow();
    workflow["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
    workflow
}

fn compile_with_local_profile(workflow: &serde_yaml::Value) -> anyhow::Result<RunPlan> {
    compile_with_local_settings(workflow, json!({}))
}

fn compile_with_local_settings(workflow: &serde_yaml::Value, settings: serde_json::Value) -> anyhow::Result<RunPlan> {
    let mut baseline_workflow = workflow.clone();
    let selected = baseline_workflow["workflow"]["execution"].as_mapping_mut().unwrap()
        .remove(serde_yaml::Value::String("proposal_repair_backend_profile".into()));
    let baseline = compile(&baseline_workflow)?;
    let mut catalog: serde_json::Value = serde_json::from_str(&baseline.catalog_snapshot_json)?;
    catalog["backend_profiles"]["p114_local_text"] = json!({"provider":"ollama_text",
        "model":"frozen-model@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
    for (key, value) in settings.as_object().unwrap() {
        catalog["backend_profiles"]["p114_local_text"][key] = value.clone();
    }
    let mut frozen_workflow: serde_json::Value = serde_json::from_str(&baseline.workflow_snapshot_json)?;
    if let Some(selected) = selected {
        frozen_workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = serde_json::to_value(selected)?;
    }
    compiler::compile_from_snapshot_json(&frozen_workflow.to_string(), &catalog.to_string(), stock_catalog().to_str().unwrap())
}

#[test]
fn p114_backend_override_freezes_only_refinement_and_preserves_initial_writer() {
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    let plan = compile_with_local_profile(&workflow).unwrap();
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    assert_eq!(task.agent.provider, "ollama_text");
    assert_eq!(task.agent.backend_profile_id.as_deref(), Some("p114_local_text"));
    assert_eq!(task.agent.model.as_deref(), Some("frozen-model@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(!task.agent.worktree_write_enabled);
    let initial = &plan.states["state_2_proposal_drafted"].tasks[0];
    assert_eq!(initial.agent.provider, "codex");
    assert!(initial.agent.worktree_write_enabled);
    assert_eq!(initial.outputs.len(), 2);
    let resumed = compiler::compile_from_snapshot_json(&plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json, stock_catalog().to_str().unwrap()).unwrap();
    assert_eq!(resumed.states["state_5_proposal_refined"].tasks[0].agent.provider, "ollama_text");
    assert_eq!(resumed.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    assert_eq!(resumed.catalog_snapshot_hash, plan.catalog_snapshot_hash);
}

#[test]
fn p114_backend_override_requires_targeted_mode_and_existing_profile() {
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "missing_profile".into();
    assert!(compile_with_local_profile(&workflow).is_err());
    workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    workflow["workflow"]["execution"].as_mapping_mut().unwrap()
        .remove(serde_yaml::Value::String("proposal_repair".into()));
    assert!(compile_with_local_profile(&workflow).is_err());
}

#[test]
fn targeted_stock_refinement_loses_direct_write_access_without_changing_initial_draft() {
    let mut workflow = targeted_workflow();
    let initial_tasks = workflow["states"]["state_2_proposal_drafted"]["run"]["sequence"]
        .as_sequence_mut()
        .unwrap();
    let mut other_writer_task = initial_tasks[0].clone();
    other_writer_task["task"] = "refine_proposal_preview".into();
    initial_tasks.push(other_writer_task);

    let plan = compile(&workflow).unwrap();
    assert!(plan.versioned_outputs);
    assert_eq!(
        plan.variables.get("p114_targeted_repair"),
        Some(&json!(true))
    );
    let refinement = &plan.states["state_5_proposal_refined"];
    let task = &refinement.tasks[0];
    assert_eq!(task.agent.agent_id, "proposal_writer");
    assert_eq!(task.task_name, "refine_proposal");
    assert!(!task.agent.worktree_write_enabled);
    assert_eq!(task.agent.worktree_strategy, None);
    assert!(refinement.owner.worktree_write_enabled);
    assert_eq!(
        refinement.owner.worktree_strategy.as_deref(),
        Some("meta_only")
    );

    let initial = &plan.states["state_2_proposal_drafted"].tasks[0];
    assert_eq!(initial.task_name, "draft_initial_proposal");
    assert_eq!(
        initial.outputs,
        ["proposal_current", "proposal_revision_summary"]
    );
    assert!(!initial
        .inputs
        .iter()
        .any(|name| name == "score_lift_backlog"));
    for task in &plan.states["state_2_proposal_drafted"].tasks {
        assert!(task.agent.worktree_write_enabled);
        assert_eq!(task.agent.worktree_strategy.as_deref(), Some("meta_only"));
    }
}

#[test]
fn targeted_refinement_requires_explicit_versioned_api_transport() {
    for transport in [Some("files"), None] {
        let mut workflow = targeted_workflow();
        let execution = workflow["workflow"]["execution"].as_mapping_mut().unwrap();
        let key = serde_yaml::Value::String("artifact_transport".into());
        match transport {
            Some(value) => {
                execution.insert(key, value.into());
            }
            None => {
                execution.remove(&key);
            }
        }
        let error = compile(&workflow)
            .err()
            .expect("file transport must reject P114")
            .to_string();
        assert!(error.contains("proposal_repair"), "{error}");
        assert!(error.contains("versioned_api"), "{error}");
    }
}

#[test]
fn unknown_and_malformed_repair_modes_are_rejected() {
    for value in [
        json!("targeted_v2"),
        json!("off"),
        json!(true),
        json!(1),
        json!(null),
        json!([]),
        json!({}),
    ] {
        let mut workflow = stock_workflow();
        workflow["workflow"]["execution"]["proposal_repair"] = serde_yaml::to_value(value).unwrap();
        let error = compile(&workflow)
            .err()
            .expect("invalid repair mode must reject P114")
            .to_string();
        assert!(error.contains("proposal_repair"), "{error}");
        assert!(error.contains("targeted_v1"), "{error}");
    }
}

#[test]
fn authored_variable_cannot_enable_targeted_repair() {
    let mut workflow = stock_workflow();
    workflow["variables"]["p114_targeted_repair"] = true.into();
    let plan = compile(&workflow).unwrap();
    assert!(!plan.variables.contains_key("p114_targeted_repair"));
    assert!(
        plan.states["state_5_proposal_refined"].tasks[0]
            .agent
            .worktree_write_enabled
    );
    let source: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    assert_eq!(source["variables"]["p114_targeted_repair"], true);
}

#[test]
fn targeted_binding_resumes_from_unchanged_source_snapshots_and_hashes() {
    let plan = compile(&targeted_workflow()).unwrap();
    let source: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    assert_eq!(
        source["workflow"]["execution"]["proposal_repair"],
        "targeted_v1"
    );
    assert!(source["variables"].get("p114_targeted_repair").is_none());
    let catalog: serde_json::Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let writer = catalog["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["id"] == "proposal_writer")
        .unwrap();
    assert_eq!(writer["worktree_policy"]["write_enabled"], true);
    assert_eq!(writer["worktree_policy"]["strategy"], "meta_only");

    let resumed = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        stock_catalog().to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(resumed.workflow_snapshot_json, plan.workflow_snapshot_json);
    assert_eq!(resumed.catalog_snapshot_json, plan.catalog_snapshot_json);
    assert_eq!(resumed.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    assert_eq!(resumed.catalog_snapshot_hash, plan.catalog_snapshot_hash);
    assert_eq!(
        resumed.variables.get("p114_targeted_repair"),
        Some(&json!(true))
    );
    assert!(
        !resumed.states["state_5_proposal_refined"].tasks[0]
            .agent
            .worktree_write_enabled
    );
}

#[test]
fn legacy_snapshot_has_no_marker_and_keeps_writable_refinement_binding() {
    let plan = compile(&stock_workflow()).unwrap();
    let resumed = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        stock_catalog().to_str().unwrap(),
    )
    .unwrap();
    for plan in [plan, resumed] {
        assert!(!plan.variables.contains_key("p114_targeted_repair"));
        let task = &plan.states["state_5_proposal_refined"].tasks[0];
        assert!(task.agent.worktree_write_enabled);
        assert_eq!(task.agent.worktree_strategy.as_deref(), Some("meta_only"));
    }
}

#[test]
fn p114_native_file_control_and_budget_bind_to_canonical_new_run_snapshot() {
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
    workflow["variables"]["p114_repair_budget"] = 64.into();
    let plan = compile(&workflow).unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    assert_eq!(
        snapshot["workflow"]["execution"]["proposal_file_control"],
        "atomic_v1"
    );
    assert_eq!(
        snapshot["workflow"]["execution"]["proposal_repair_budget"],
        json!({"max_attempts_per_defect":2,"max_total_attempts":2})
    );
    assert_eq!(plan.variables["p114_proposal_file_control"], true);
    assert_eq!(
        plan.variables["p114_repair_budget"],
        json!({"max_attempts_per_defect":2,"max_total_attempts":2})
    );
}

#[test]
fn p114_native_file_control_requires_targeted_versioned_authority() {
    let mut workflow = stock_workflow();
    workflow["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
    assert!(compile(&workflow).is_err());
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_repair_budget"] =
        serde_yaml::to_value(json!({"max_attempts_per_defect":3,"max_total_attempts":2})).unwrap();
    assert!(compile(&workflow).is_err());
    workflow["workflow"]["execution"]["proposal_repair_budget"] =
        serde_yaml::to_value(json!({"max_attempts_per_defect":2,"max_total_attempts":4})).unwrap();
    let plan = compile(&workflow).unwrap();
    assert_eq!(
        plan.variables["p114_repair_budget"]["max_total_attempts"],
        4
    );
}

#[test]
fn p114_legacy_targeted_snapshot_keeps_original_bytes_on_resume() {
    let plan = compile(&targeted_workflow()).unwrap();
    let mut before: serde_json::Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    before["workflow"]["execution"]
        .as_object_mut()
        .unwrap()
        .remove("proposal_repair_budget");
    let before = before.to_string();
    let resumed = compiler::compile_from_snapshot_json(
        &before,
        &plan.catalog_snapshot_json,
        stock_catalog().to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(resumed.workflow_snapshot_json, before);
    assert_eq!(
        resumed.variables["p114_repair_budget"],
        json!({
            "max_attempts_per_defect":2,"max_total_attempts":2
        })
    );
}


#[test]
fn p114_local_backend_rejects_settings_unavailable_to_text_transport() {
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    for settings in [json!({"effort":"high"}),json!({"temperature":0.7}),
        json!({"max_turns":2}),json!({"structured_output":"text"})] {
        assert!(compile_with_local_settings(&workflow, settings.clone()).is_err(),
            "unavailable settings must not be silently ignored: {settings}");
    }
}
