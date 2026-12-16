use std::path::PathBuf;
use workflow::compiler;

fn assert_review_inputs(agent_id: &str, required: &[&str]) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let plan = compiler::compile(
        root.join("examples/workflows/full-mvp-live.yaml")
            .to_str()
            .unwrap(),
        root.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .expect("full MVP workflow should compile");
    let task = plan.states["state_9_implementation_reviewed"]
        .tasks
        .iter()
        .find(|t| t.agent.agent_id == agent_id)
        .expect("implementation reviewer should have a compiled task");
    for &input in required {
        assert!(
            task.inputs.iter().any(|c| c == input),
            "{agent_id} missing {input}"
        );
    }
}

#[test]
fn security_receives_evidence_for_documentation_only_implementation() {
    assert_review_inputs(
        "security_checker",
        &[
            "approved_proposal",
            "implementation_progress",
            "changed_files_manifest",
            "tests_result",
        ],
    );
}

#[test]
fn auditor_receives_accompanying_proposal_revision_summary() {
    assert_review_inputs(
        "proposal_implementation_auditor",
        &["approved_proposal", "proposal_revision_summary"],
    );
}

#[test]
fn prepush_receives_implementation_evidence_alongside_upstream_dispositions() {
    assert_review_inputs(
        "prepush_code_reviewer",
        &[
            "approved_proposal",
            "implementation_progress",
            "changed_files_manifest",
            "tests_result",
            "audit_report",
            "security_report",
        ],
    );
}
