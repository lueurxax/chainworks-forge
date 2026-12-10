use std::path::PathBuf;

fn canonical() -> workflow::plan::RunPlan {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let source =
        std::fs::read_to_string(root.join("examples/workflows/full-mvp-live.yaml")).unwrap();
    let source = source.replacen(
        "workflow:\n",
        "workflow:\n  review_context_contract_version: v1\n",
        1,
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workflow.yaml");
    std::fs::write(&path, source).unwrap();
    workflow::compiler::compile(
        path.to_str().unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap()
}

#[test]
fn review_context_obligation_revision_is_frozen_only_by_new_compiles() {
    let fresh = canonical();
    let mut snapshot: serde_json::Value = serde_json::from_str(&fresh.workflow_snapshot_json).unwrap();
    assert_eq!(snapshot["workflow"]["review_obligation_schema_version"], 1);
    snapshot["workflow"].as_object_mut().unwrap().remove("review_obligation_schema_version");
    let historical = serde_json::to_string_pretty(&snapshot).unwrap();
    let catalog = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/agents/agents.yaml");
    let restored = workflow::compiler::compile_from_snapshot_json(&historical, &fresh.catalog_snapshot_json, catalog.to_str().unwrap()).unwrap();
    assert_eq!(restored.workflow_snapshot_json, historical);
    assert!(serde_json::to_value(restored).unwrap()["review_obligation_schema_version"].is_null());
}

#[test]
fn review_context_opt_in_freezes_system_ownership_and_split_input() {
    let plan = canonical();
    let value = serde_json::to_value(&plan).unwrap();
    assert_eq!(value["review_context_contract_version"], "v1");
    let aggregate = &plan.states["state_4_proposal_reviewed"].tasks[0];
    assert!(!aggregate
        .outputs
        .iter()
        .any(|name| name == "review_corpus_bundle_v2"));
    for name in ["proposal_review_summary", "score_lift_backlog"] {
        let fields = &aggregate.output_schemas[name].required_fields;
        assert!(fields.iter().any(|field| field == "review_pass_id"));
        assert!(fields.iter().any(|field| field == "review_corpus_ref"));
    }
    let refine = &value["states"]["state_5_proposal_refined"]["tasks"][0];
    assert_eq!(refine["inputs"].as_array().unwrap().len(), 7);
    assert_eq!(
        refine["conditional_inputs"][0]["name"],
        "proposal_decomposition_plan"
    );
    assert_eq!(
        refine["conditional_inputs"][0]["from_state"],
        "state_5a_proposal_decomposition_reviewed"
    );
    assert_eq!(
        refine["conditional_inputs"][0]["when"],
        "proposal_decomposition_plan.requires_split == true"
    );
}

#[test]
fn review_context_legacy_frozen_plan_remains_readable() {
    let mut value = serde_json::to_value(canonical()).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .remove("review_context_contract_version");
    for state in value["states"].as_object_mut().unwrap().values_mut() {
        for task in state["tasks"].as_array_mut().unwrap() {
            task.as_object_mut().unwrap().remove("conditional_inputs");
        }
    }
    let legacy: workflow::plan::RunPlan = serde_json::from_value(value).unwrap();
    let serialized = serde_json::to_value(legacy).unwrap();
    assert!(serialized["review_context_contract_version"].is_null());
}

#[test]
fn review_context_default_workflow_keeps_admission_closed() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let plan = workflow::compiler::compile(
        root.join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap();
    assert!(plan.review_context_contract_version.is_none());
}

#[test]
fn review_context_compiler_rejects_missing_input_and_unbound_split_transition() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let source =
        std::fs::read_to_string(root.join("examples/workflows/full-mvp-live.yaml")).unwrap();
    let source = source.replacen(
        "workflow:\n",
        "workflow:\n  review_context_contract_version: v1\n",
        1,
    );
    for invalid in [
        source.replace(
            "name: proposal_decomposition_plan",
            "name: score_lift_backlog",
        ),
        source.replace(
            "            - run_state\n          outputs:\n            - proposal_current",
            "          outputs:\n            - proposal_current",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invalid.yaml");
        std::fs::write(&path, invalid).unwrap();
        let error = workflow::compiler::compile(
            path.to_str().unwrap(),
            root.join("examples/agents/agents.yaml").to_str().unwrap(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("P113"));
    }
}

#[test]
fn review_context_canonical_initial_task_declares_only_the_supported_idea_seed() {
    let plan = canonical();
    let initial = &plan.states[&plan.initial_state].tasks[0];
    assert_eq!(initial.task_name, "normalize_idea_and_open_run");
    // Idea has no structured file slot. Unknown future file inputs must require
    // explicit provenance rather than a legacy placeholder being inferred absent.
    assert_eq!(initial.inputs, vec!["input.idea"]);
}
