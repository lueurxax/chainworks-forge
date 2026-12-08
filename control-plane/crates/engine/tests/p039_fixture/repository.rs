// boundary-no-op: carry-forward tests retain the original Git inputs and workspace setup.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use super::preview_types::{InputReference, PreviewInput, PreviewSelection, PreviewTarget};
use domain::ids::RunId;
use serde_json::{json, Value};

pub(crate) fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("/usr/bin/git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

pub(crate) fn git(root: &Path, args: &[&str]) {
    git_output(root, args);
}

pub(crate) fn copy_tree(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &target.join(item.file_name()));
        } else {
            fs::copy(item.path(), target.join(item.file_name())).unwrap();
        }
    }
}

pub(crate) fn commit_fixture_base(root: &Path, message: &str) {
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
}

// Freeze the historical plan before adding the continuation profile to the live workflow.
pub(crate) fn install_restart_workflow(root: &Path) -> (workflow::plan::RunPlan, PathBuf) {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    copy_tree(&repo.join("examples/agents"), &root.join("examples/agents"));
    fs::create_dir_all(root.join("examples/workflows")).unwrap();
    let original = fs::read_to_string(repo.join("examples/workflows/workflow.yaml")).unwrap();
    let workflow = root.join("examples/workflows/current.yaml");
    fs::write(&workflow, &original).unwrap();
    let catalog = root.join("examples/agents/agents.yaml");
    let old = workflow::compiler::compile_for_new_run_v1(
        workflow.to_str().unwrap(),
        catalog.to_str().unwrap(),
    )
    .unwrap()
    .into_plan();
    let mut current: Value = serde_yaml::from_str(&original).unwrap();
    current["blocked_run_continuation"] = json!({
        "schema_version":"blocked_run_continuation_profile_v1", "profile":"implementation_restart_v1",
        "review_state":"state_4_proposal_reviewed", "approval_state":"state_6_implementation_approval",
        "preparation_state":"state_7_implementation_started", "proposal_input":"proposal_current",
        "preparation_task":"freeze_approved_proposal_and_prepare_worktree"
    });
    fs::write(&workflow, serde_yaml::to_string(&current).unwrap()).unwrap();
    (old, catalog)
}

pub(crate) fn preview_input(
    run: RunId,
    delivery_configuration_json: String,
    proposal_input: InputReference,
    limit: Option<u16>,
) -> PreviewInput {
    PreviewInput {
        source_run_id: run,
        target: PreviewTarget {
            workflow_yaml_path: "examples/workflows/current.yaml".into(),
            agent_catalog_yaml_path: "examples/agents/agents.yaml".into(),
            expected_workflow_snapshot_hash: None,
            expected_catalog_snapshot_hash: None,
            delivery_configuration_json,
        },
        selection: PreviewSelection {
            proposal_input,
            reference_inputs: vec![],
            include_dirty_work: true,
            excluded_workspace_paths: BTreeMap::new(),
        },
        profile: "implementation_restart_v1".into(),
        cursor: None,
        limit,
    }
}
