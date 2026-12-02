use workflow::plan::{OutputSchema, RunPlan};

pub(crate) fn full_mvp_plan() -> RunPlan {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    workflow::compiler::compile(
        root.join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap()
}

pub(crate) fn json_output_schema(contract_id: &str, required_fields: &[&str]) -> OutputSchema {
    OutputSchema {
        contract_id: contract_id.into(),
        format: "json".into(),
        human_format: None,
        machine_format: Some("json".into()),
        validation_mode: Some("strict_structured".into()),
        normalized_artifact_name: None,
        raw_artifact_name: None,
        required_fields: required_fields
            .iter()
            .map(|field| (*field).to_owned())
            .collect(),
    }
}
