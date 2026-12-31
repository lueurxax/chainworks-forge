use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use domain::human_presentations::{contract_from_snapshot, PresentationContract};
use workflow::compiler;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CATALOG: &str = "schema_version: 1\npermission_profiles:\n  ORCH: {}\ncontracts:\n  LeadResolutionContract:\n    format: json\n    required_fields: [resolution_mode]\nbackend_profiles:\n  test:\n    provider: codex\n    model: test-model\nagents:\n  - id: lead\n    system_role: lead\n    backend_profile: test\n    permission_profile: ORCH\n    lead_resolution_contract: LeadResolutionContract\n    prompt: Lead the run.\n";

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "p116-compiler-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn compile(
        &self,
        contract: Option<&str>,
        inputs: &[&str],
    ) -> anyhow::Result<workflow::plan::RunPlan> {
        self.compile_with_transport("versioned_api", contract, inputs)
    }
    fn compile_with_transport(
        &self,
        transport: &str,
        contract: Option<&str>,
        inputs: &[&str],
    ) -> anyhow::Result<workflow::plan::RunPlan> {
        let mut state = serde_json::json!({"label":"Proceed to implementation","type":"manual_gate","owner":"lead","approval":"required","inputs":inputs,"transitions":[{"to":"done","when":"approval.granted == true"}]});
        if let Some(value) = contract {
            state["presentation_contract"] = value.into();
        }
        let wf = serde_json::json!({"workflow":{"id":"p116","family":"p116","execution":{"artifact_transport":transport}},"initial_state":"state_6_implementation_approval","states":{"state_6_implementation_approval":state,"done":{"label":"Done","type":"end","owner":"lead"}}});
        fs::write(self.0.join("workflow.yaml"), serde_yaml::to_string(&wf)?)?;
        fs::write(self.0.join("catalog.yaml"), CATALOG)?;
        compiler::compile(
            self.0.join("workflow.yaml").to_str().unwrap(),
            self.0.join("catalog.yaml").to_str().unwrap(),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const INPUTS: &[&str] = &[
    "proposal_current",
    "proposal_review_summary",
    "proposal_decomposition_plan",
    "score_lift_backlog",
];

#[test]
fn legacy_is_unchanged_and_immutable_contract_survives_frozen_resume() {
    let f = Fixture::new();
    let legacy = f.compile(None, &[]).expect("legacy fixture is valid");
    assert_eq!(
        contract_from_snapshot(
            Some(&legacy.workflow_snapshot_json),
            "state_6_implementation_approval"
        )
        .unwrap(),
        PresentationContract::Legacy
    );
    let plan = f.compile(Some("immutable_v1"), INPUTS).unwrap();
    assert_eq!(
        contract_from_snapshot(
            Some(&plan.workflow_snapshot_json),
            "state_6_implementation_approval"
        )
        .unwrap(),
        PresentationContract::ImmutableV1
    );
    let resumed = compiler::compile_from_snapshot_json(
        &plan.workflow_snapshot_json,
        &plan.catalog_snapshot_json,
        f.0.join("catalog.yaml").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(resumed.workflow_snapshot_hash, plan.workflow_snapshot_hash);
    let value: serde_json::Value = serde_json::from_str(&resumed.workflow_snapshot_json).unwrap();
    assert_eq!(
        value["states"]["state_6_implementation_approval"]["inputs"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn unknown_presentation_contract_and_missing_required_inputs_are_rejected() {
    let f = Fixture::new();
    f.compile(None, &[]).expect("legacy fixture is valid");
    assert!(f.compile(Some("future"), INPUTS).is_err());
    assert!(f
        .compile(Some("immutable_v1"), &["proposal_current"])
        .is_err());
}

/// Such a run is older than saved presentations. Its gate keeps the earlier
/// contract even when the YAML at the same path has changed since.
#[test]
fn a_run_without_a_snapshot_still_loads_the_changed_workflow_by_path() {
    let f = Fixture::new();
    f.compile(Some("immutable_v1"), INPUTS).unwrap();
    let path = |name: &str| f.0.join(name).to_str().unwrap().to_owned();
    let plan = compiler::compile_legacy_file_run(&path("workflow.yaml"), &path("catalog.yaml")).unwrap();
    assert!(!plan.versioned_outputs);
    let contract = contract_from_snapshot(Some(&plan.workflow_snapshot_json), "state_6_implementation_approval").unwrap();
    assert_eq!(contract, PresentationContract::Legacy);

    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../examples");
    let stock = compiler::compile_legacy_file_run(
        &format!("{root}/workflows/full-mvp-live.yaml"),
        &format!("{root}/agents/agents.yaml"),
    );
    assert!(!stock.unwrap().versioned_outputs);
}

#[test]
fn a_file_workflow_cannot_declare_an_immutable_approval() {
    let f = Fixture::new();
    f.compile_with_transport("files", None, &[]).expect("a legacy file workflow stays valid");
    let error = f
        .compile_with_transport("files", Some("immutable_v1"), INPUTS)
        .err()
        .expect("saved approval material needs Forge records");
    assert!(error.to_string().contains("versioned_api"), "{error:#}");
}

fn assert_invalid_inputs(inputs: &[&str]) {
    use domain::human_presentations::PresentationError;

    let error = Fixture::new()
        .compile(Some("immutable_v1"), inputs)
        .err()
        .expect("invalid inputs must fail compilation");
    assert_eq!(
        error.downcast_ref::<PresentationError>(),
        Some(&PresentationError::UnsupportedContract),
        "{error:#}"
    );
}

#[test]
fn duplicate_immutable_input_names_are_rejected_by_the_compiler() {
    let mut inputs = INPUTS.to_vec();
    inputs.push("proposal_current");
    assert_invalid_inputs(&inputs);
}

#[test]
fn presentation_component_name_is_reserved_from_immutable_inputs() {
    let mut inputs = INPUTS.to_vec();
    inputs.push("presentation");
    assert_invalid_inputs(&inputs);
}

#[test]
fn immutable_input_names_are_measured_in_utf8_bytes() {
    let valid = "é".repeat(128);
    let invalid = format!("{valid}x");
    let mut inputs = INPUTS.to_vec();
    inputs.push(&valid);
    Fixture::new()
        .compile(Some("immutable_v1"), &inputs)
        .unwrap();
    inputs.pop();
    inputs.push(&invalid);
    assert_invalid_inputs(&inputs);
}

#[test]
fn immutable_input_names_cannot_be_empty_or_contain_controls() {
    for name in ["", "input\u{0007}"] {
        let mut inputs = INPUTS.to_vec();
        inputs.push(name);
        assert_invalid_inputs(&inputs);
    }
}

#[test]
fn immutable_input_limit_accepts_32_and_rejects_33() {
    let extra: Vec<_> = (INPUTS.len()..32).map(|i| format!("extra_{i}")).collect();
    let mut inputs = INPUTS.to_vec();
    inputs.extend(extra.iter().map(String::as_str));
    assert_eq!(inputs.len(), 32);
    Fixture::new()
        .compile(Some("immutable_v1"), &inputs)
        .unwrap();

    inputs.push("overflow");
    assert_invalid_inputs(&inputs);
}
