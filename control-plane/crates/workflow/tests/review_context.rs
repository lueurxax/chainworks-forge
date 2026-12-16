use std::path::PathBuf;
use workflow::{compiler, plan::RunPlan};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn cat_path() -> String {
    root()
        .join("examples/agents/agents.yaml")
        .to_str()
        .unwrap()
        .to_string()
}

fn v1_source() -> String {
    std::fs::read_to_string(root().join("examples/workflows/full-mvp-live.yaml"))
        .unwrap()
        .replacen(
            "workflow:\n",
            "workflow:\n  review_context_contract_version: v1\n",
            1,
        )
}

fn compile_source(src: &str) -> anyhow::Result<RunPlan> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workflow.yaml");
    std::fs::write(&path, src).unwrap();
    compiler::compile(path.to_str().unwrap(), &cat_path())
}

fn canonical() -> RunPlan {
    compile_source(&v1_source()).unwrap()
}

#[test]
fn review_context_obligation_revision_is_frozen_only_by_new_compiles() {
    let fresh = canonical();
    let mut snap: serde_json::Value = serde_json::from_str(&fresh.workflow_snapshot_json).unwrap();
    assert_eq!(snap["workflow"]["review_obligation_schema_version"], 1);
    snap["workflow"]
        .as_object_mut()
        .unwrap()
        .remove("review_obligation_schema_version");
    let hist = serde_json::to_string_pretty(&snap).unwrap();
    let restored =
        compiler::compile_from_snapshot_json(&hist, &fresh.catalog_snapshot_json, &cat_path())
            .unwrap();
    assert_eq!(restored.workflow_snapshot_json, hist);
    assert!(serde_json::to_value(restored).unwrap()["review_obligation_schema_version"].is_null());
}

#[test]
fn review_context_opt_in_freezes_system_ownership_and_split_input() {
    let plan = canonical();
    let val = serde_json::to_value(&plan).unwrap();
    assert_eq!(val["review_context_contract_version"], "v1");
    let agg = &plan.states["state_4_proposal_reviewed"].tasks[0];
    assert!(!agg.outputs.iter().any(|n| n == "review_corpus_bundle_v2"));
    for name in ["proposal_review_summary", "score_lift_backlog"] {
        let f = &agg.output_schemas[name].required_fields;
        assert!(
            f.iter().any(|k| k == "review_pass_id") && f.iter().any(|k| k == "review_corpus_ref")
        );
    }
    let refine = &val["states"]["state_5_proposal_refined"]["tasks"][0];
    assert_eq!(refine["inputs"].as_array().unwrap().len(), 7);
    let ci = &refine["conditional_inputs"][0];
    assert_eq!(ci["name"], "proposal_decomposition_plan");
    assert_eq!(ci["from_state"], "state_5a_proposal_decomposition_reviewed");
    assert_eq!(
        ci["when"],
        "proposal_decomposition_plan.requires_split == true"
    );
}

#[test]
fn review_context_legacy_frozen_plan_remains_readable() {
    let mut val = serde_json::to_value(canonical()).unwrap();
    val.as_object_mut()
        .unwrap()
        .remove("review_context_contract_version");
    for s in val["states"].as_object_mut().unwrap().values_mut() {
        for t in s["tasks"].as_array_mut().unwrap() {
            t.as_object_mut().unwrap().remove("conditional_inputs");
        }
    }
    let legacy: RunPlan = serde_json::from_value(val).unwrap();
    assert!(serde_json::to_value(legacy).unwrap()["review_context_contract_version"].is_null());
}

#[test]
fn review_context_default_workflow_keeps_admission_closed() {
    let wf = root().join("examples/workflows/full-mvp-live.yaml");
    let plan = compiler::compile(wf.to_str().unwrap(), &cat_path()).unwrap();
    assert!(plan.review_context_contract_version.is_none());
}

#[test]
fn review_context_compiler_rejects_missing_input_and_unbound_split_transition() {
    let src = v1_source();
    for bad in [
        src.replace(
            "name: proposal_decomposition_plan",
            "name: score_lift_backlog",
        ),
        src.replace(
            "            - run_state\n          outputs:\n            - proposal_current",
            "          outputs:\n            - proposal_current",
        ),
    ] {
        assert!(compile_source(&bad)
            .unwrap_err()
            .to_string()
            .contains("P113"));
    }
}

#[test]
fn review_context_canonical_initial_task_declares_only_the_supported_idea_seed() {
    let plan = canonical();
    let init = &plan.states[&plan.initial_state].tasks[0];
    assert_eq!(init.task_name, "normalize_idea_and_open_run");
    assert_eq!(init.inputs, ["input.idea"]);
}
