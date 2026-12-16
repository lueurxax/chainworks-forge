use std::path::PathBuf;
use workflow::transition_lint::scan_workflow_file_for_simultaneous_transitions;

#[test]
fn proposal_017_bundled_workflows_have_no_static_simultaneous_transition_matches() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/workflows");
    let findings: Vec<_> = [
        "workflow.yaml",
        "full-mvp-live.yaml",
        "proposal-to-release.yaml",
    ]
    .into_iter()
    .flat_map(|f| {
        let p = dir.join(f);
        scan_workflow_file_for_simultaneous_transitions(&p)
            .unwrap_or_else(|e| panic!("scan {}: {e:#}", p.display()))
    })
    .collect();
    assert!(
        findings.is_empty(),
        "P017 bundled workflow findings: {findings:#?}"
    );
}
