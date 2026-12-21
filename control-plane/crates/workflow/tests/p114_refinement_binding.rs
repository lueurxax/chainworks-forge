use std::path::PathBuf;

use serde_json::{json, Value};
use workflow::{compiler, plan::RunPlan};

fn stock_catalog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/agents/agents.yaml")
}

fn stock_workflow() -> serde_yaml::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../examples/workflows/full-mvp-live.yaml");
    serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn compile(wf: &serde_yaml::Value) -> anyhow::Result<RunPlan> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("workflow.yaml");
    std::fs::write(&p, serde_yaml::to_string(wf).unwrap()).unwrap();
    compiler::compile(p.to_str().unwrap(), stock_catalog().to_str().unwrap())
}

fn resume(wf_json: &str, cat_json: &str) -> anyhow::Result<RunPlan> {
    compiler::compile_from_snapshot_json(wf_json, cat_json, stock_catalog().to_str().unwrap())
}

fn targeted_workflow() -> serde_yaml::Value {
    let mut wf = stock_workflow();
    wf["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
    wf
}

fn compile_with_local_settings(workflow: &serde_yaml::Value, settings: serde_json::Value) -> anyhow::Result<RunPlan> {
    let mut baseline_workflow = workflow.clone();
    let selected = baseline_workflow["workflow"]["execution"].as_mapping_mut().unwrap()
        .remove(serde_yaml::Value::String("proposal_repair_backend_profile".into()));
    let baseline = compile(&baseline_workflow)?;
    let mut catalog: serde_json::Value = serde_json::from_str(&baseline.catalog_snapshot_json)?;
    catalog["backend_profiles"]["p114_local_text"] = json!({"provider":"ollama_text",
        "model":domain::provider::OLLAMA_TEXT_PINNED_MODEL});
    for (key, value) in settings.as_object().unwrap() {
        catalog["backend_profiles"]["p114_local_text"][key] = value.clone();
    }
    let mut frozen_wf: Value = serde_json::from_str(&baseline.workflow_snapshot_json)?;
    if let Some(sel) = selected {
        frozen_wf["workflow"]["execution"]["proposal_repair_backend_profile"] =
            serde_json::to_value(sel)?;
    }
    resume(&frozen_wf.to_string(), &catalog.to_string())
}

#[test]
fn p114_backend_override_freezes_only_refinement_and_preserves_initial_writer() {
    let mut workflow = targeted_workflow();
    workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    let plan = compile_with_local_settings(&workflow, json!({})).unwrap();
    let task = &plan.states["state_5_proposal_refined"].tasks[0];
    assert_eq!(task.agent.provider, "ollama_text");
    assert_eq!(task.agent.backend_profile_id.as_deref(), Some("p114_local_text"));
    assert_eq!(task.agent.model.as_deref(), Some(domain::provider::OLLAMA_TEXT_PINNED_MODEL));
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
    let mut wf = targeted_workflow();
    wf["workflow"]["execution"]["proposal_repair_backend_profile"] = "missing_profile".into();
    assert!(compile_with_local_settings(&wf, json!({})).is_err());
    wf["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    wf["workflow"]["execution"]
        .as_mapping_mut()
        .unwrap()
        .remove(serde_yaml::Value::String("proposal_repair".into()));
    assert!(compile_with_local_settings(&wf, json!({})).is_err());
}

#[test]
fn targeted_stock_refinement_loses_direct_write_access_without_changing_initial_draft() {
    let mut wf = targeted_workflow();
    let init_tasks = wf["states"]["state_2_proposal_drafted"]["run"]["sequence"]
        .as_sequence_mut()
        .unwrap();
    let mut other = init_tasks[0].clone();
    other["task"] = "refine_proposal_preview".into();
    init_tasks.push(other);

    let plan = compile(&wf).unwrap();
    assert!(
        plan.versioned_outputs && plan.variables.get("p114_targeted_repair") == Some(&json!(true))
    );
    let ref_s = &plan.states["state_5_proposal_refined"];
    let t = &ref_s.tasks[0];
    assert_eq!(
        (t.agent.agent_id.as_str(), t.task_name.as_str()),
        ("proposal_writer", "refine_proposal")
    );
    assert!(!t.agent.worktree_write_enabled && t.agent.worktree_strategy.is_none());
    assert!(ref_s.owner.worktree_write_enabled);
    assert_eq!(ref_s.owner.worktree_strategy.as_deref(), Some("meta_only"));

    let init = &plan.states["state_2_proposal_drafted"].tasks[0];
    assert_eq!(init.task_name, "draft_initial_proposal");
    assert_eq!(
        init.outputs,
        ["proposal_current", "proposal_revision_summary"]
    );
    assert!(!init.inputs.iter().any(|n| n == "score_lift_backlog"));
    for t in &plan.states["state_2_proposal_drafted"].tasks {
        assert!(
            t.agent.worktree_write_enabled
                && t.agent.worktree_strategy.as_deref() == Some("meta_only")
        );
    }
}

#[test]
fn targeted_refinement_requires_explicit_versioned_api_transport() {
    for transport in [Some("files"), None] {
        let mut wf = targeted_workflow();
        let exec = wf["workflow"]["execution"].as_mapping_mut().unwrap();
        let key = serde_yaml::Value::String("artifact_transport".into());
        match transport {
            Some(v) => {
                exec.insert(key, v.into());
            }
            None => {
                exec.remove(&key);
            }
        }
        let err = compile(&wf).unwrap_err().to_string();
        assert!(
            err.contains("proposal_repair") && err.contains("versioned_api"),
            "{err}"
        );
    }
}

#[test]
fn unknown_and_malformed_repair_modes_are_rejected() {
    for v in [
        json!("targeted_v2"),
        json!("off"),
        json!(true),
        json!(1),
        json!(null),
        json!([]),
        json!({}),
    ] {
        let mut wf = stock_workflow();
        wf["workflow"]["execution"]["proposal_repair"] = serde_yaml::to_value(v).unwrap();
        let err = compile(&wf).unwrap_err().to_string();
        assert!(
            err.contains("proposal_repair") && err.contains("targeted_v1"),
            "{err}"
        );
    }
}

#[test]
fn authored_variable_cannot_enable_targeted_repair() {
    let mut wf = stock_workflow();
    wf["variables"]["p114_targeted_repair"] = true.into();
    let plan = compile(&wf).unwrap();
    assert!(!plan.variables.contains_key("p114_targeted_repair"));
    assert!(
        plan.states["state_5_proposal_refined"].tasks[0]
            .agent
            .worktree_write_enabled
    );
    let src: Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    assert_eq!(src["variables"]["p114_targeted_repair"], true);
}

#[test]
fn targeted_binding_resumes_from_unchanged_source_snapshots_and_hashes() {
    let plan = compile(&targeted_workflow()).unwrap();
    let src: Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    assert_eq!(
        src["workflow"]["execution"]["proposal_repair"],
        "targeted_v1"
    );
    assert!(src["variables"].get("p114_targeted_repair").is_none());
    let cat: Value = serde_json::from_str(&plan.catalog_snapshot_json).unwrap();
    let pw = cat["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "proposal_writer")
        .unwrap();
    assert_eq!(pw["worktree_policy"]["write_enabled"], true);
    assert_eq!(pw["worktree_policy"]["strategy"], "meta_only");

    let r = resume(&plan.workflow_snapshot_json, &plan.catalog_snapshot_json).unwrap();
    assert_eq!(r.workflow_snapshot_json, plan.workflow_snapshot_json);
    assert_eq!(r.catalog_snapshot_json, plan.catalog_snapshot_json);
    assert_eq!(r.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    assert_eq!(r.catalog_snapshot_hash, plan.catalog_snapshot_hash);
    assert_eq!(r.variables.get("p114_targeted_repair"), Some(&json!(true)));
    assert!(
        !r.states["state_5_proposal_refined"].tasks[0]
            .agent
            .worktree_write_enabled
    );
}

#[test]
fn legacy_snapshot_has_no_marker_and_keeps_writable_refinement_binding() {
    let plan = compile(&stock_workflow()).unwrap();
    let r = resume(&plan.workflow_snapshot_json, &plan.catalog_snapshot_json).unwrap();
    for p in [plan, r] {
        assert!(!p.variables.contains_key("p114_targeted_repair"));
        let t = &p.states["state_5_proposal_refined"].tasks[0];
        assert!(
            t.agent.worktree_write_enabled
                && t.agent.worktree_strategy.as_deref() == Some("meta_only")
        );
    }
}

#[test]
fn p114_native_file_control_and_budget_bind_to_canonical_new_run_snapshot() {
    let mut wf = targeted_workflow();
    wf["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
    wf["variables"]["p114_repair_budget"] = 64.into();
    let plan = compile(&wf).unwrap();
    let snap: Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    let def_budget = json!({"max_attempts_per_defect": 2, "max_total_attempts": 2});
    assert_eq!(
        snap["workflow"]["execution"]["proposal_file_control"],
        "atomic_v1"
    );
    assert_eq!(
        snap["workflow"]["execution"]["proposal_repair_budget"],
        def_budget
    );
    assert_eq!(plan.variables["p114_proposal_file_control"], true);
    assert_eq!(plan.variables["p114_repair_budget"], def_budget);
}

#[test]
fn p114_native_file_control_requires_targeted_versioned_authority() {
    let mut wf = stock_workflow();
    wf["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
    assert!(compile(&wf).is_err());
    let mut wf = targeted_workflow();
    wf["workflow"]["execution"]["proposal_repair_budget"] =
        serde_yaml::to_value(json!({"max_attempts_per_defect": 3, "max_total_attempts": 2}))
            .unwrap();
    assert!(compile(&wf).is_err());
    wf["workflow"]["execution"]["proposal_repair_budget"] =
        serde_yaml::to_value(json!({"max_attempts_per_defect": 2, "max_total_attempts": 4}))
            .unwrap();
    assert_eq!(
        compile(&wf).unwrap().variables["p114_repair_budget"]["max_total_attempts"],
        4
    );
}

#[test]
fn p114_legacy_targeted_snapshot_keeps_original_bytes_on_resume() {
    let plan = compile(&targeted_workflow()).unwrap();
    let mut before: Value = serde_json::from_str(&plan.workflow_snapshot_json).unwrap();
    before["workflow"]["execution"]
        .as_object_mut()
        .unwrap()
        .remove("proposal_repair_budget");
    let before = before.to_string();
    let r = resume(&before, &plan.catalog_snapshot_json).unwrap();
    assert_eq!(r.workflow_snapshot_json, before);
    assert_eq!(
        r.variables["p114_repair_budget"],
        json!({"max_attempts_per_defect": 2, "max_total_attempts": 2})
    );
}

#[test]
fn p114_local_backend_rejects_settings_unavailable_to_text_transport() {
    let mut wf = targeted_workflow();
    wf["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
    for s in [
        json!({"effort": "high"}),
        json!({"temperature": 0.7}),
        json!({"max_turns": 2}),
        json!({"structured_output": "text"}),
    ] {
        assert!(compile_with_local_settings(&wf, s.clone()).is_err(), "{s}");
    }
}
