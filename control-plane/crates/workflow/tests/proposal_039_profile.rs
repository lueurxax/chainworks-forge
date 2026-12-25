use serde_json::{json, Value};
use std::{path::PathBuf, sync::OnceLock};
use workflow::{carry_forward::validate_continuation_target_v1, plan::RunPlan};

const REVIEW: &str = "state_4_proposal_reviewed";
const GATE: &str = "state_6_implementation_approval";
const PREPARE: &str = "state_7_implementation_started";

fn cat_path() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../examples/agents/agents.yaml")
        .to_str()
        .unwrap()
        .to_string()
}

fn base() -> RunPlan {
    static PLAN: OnceLock<RunPlan> = OnceLock::new();
    PLAN.get_or_init(|| {
        let wf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../examples/workflows/workflow.yaml");
        workflow::compiler::compile_for_new_run_v1(wf.to_str().unwrap(), &cat_path())
            .unwrap()
            .into_plan()
    })
    .clone()
}

fn with_edit(edit: impl FnOnce(&mut Value, &mut Value)) -> RunPlan {
    let baseline = base();
    let mut wf: Value = serde_json::from_str(&baseline.workflow_snapshot_json).unwrap();
    let mut cat: Value = serde_json::from_str(&baseline.catalog_snapshot_json).unwrap();
    wf["blocked_run_continuation"] = json!({
        "schema_version": "blocked_run_continuation_profile_v1",
        "profile": "implementation_restart_v1",
        "review_state": REVIEW,
        "approval_state": GATE,
        "preparation_state": PREPARE,
        "proposal_input": "proposal_current",
        "preparation_task": "freeze_approved_proposal_and_prepare_worktree"
    });
    edit(&mut wf, &mut cat);
    workflow::compiler::compile_from_snapshot_json(&wf.to_string(), &cat.to_string(), &cat_path())
        .unwrap()
}

fn assert_readonly_shared(plan: &RunPlan) -> usize {
    for id in [REVIEW, "state_5_proposal_refined", GATE] {
        let s = &plan.states[id];
        for a in std::iter::once(&s.owner).chain(s.tasks.iter().map(|t| &t.agent)) {
            assert!(!a.worktree_write_enabled);
            assert_eq!(
                a.worktree_strategy.as_deref(),
                Some("shared_implementation_worktree")
            );
        }
    }
    let mut reviewers = 0;
    for b in plan
        .dynamic_candidate_bindings
        .iter()
        .filter(|b| b.enabled_for_proposal_review)
    {
        let a: workflow::plan::ResolvedAgent =
            serde_json::from_str(&b.resolved_agent_snapshot_json).unwrap();
        assert!(!a.worktree_write_enabled);
        assert_eq!(
            a.worktree_strategy.as_deref(),
            Some("shared_implementation_worktree")
        );
        reviewers += 1;
    }
    reviewers
}

fn assert_err_contains(plan: RunPlan, needle: &str) {
    let err = validate_continuation_target_v1(plan)
        .unwrap_err()
        .to_string();
    assert!(err.contains(needle), "{err}");
}

#[test]
fn continuation_enters_fresh_review_and_freezes_all_review_roots() {
    let plan = with_edit(|_, _| {});
    let (old_wf, old_cat) = (
        plan.workflow_snapshot_json.clone(),
        plan.catalog_snapshot_json.clone(),
    );
    let target = validate_continuation_target_v1(plan).unwrap();
    assert_eq!(
        (
            target.plan.initial_state.as_str(),
            target.profile.approval_state.as_str()
        ),
        (REVIEW, GATE)
    );
    assert_eq!(target.plan.workflow_snapshot_json, old_wf);
    assert_eq!(target.plan.catalog_snapshot_json, old_cat);
    assert!(assert_readonly_shared(&target.plan) > 0);
}

#[test]
fn frozen_successor_retains_derived_policy_after_snapshot_recompile() {
    let orig = with_edit(|_, _| {});
    let (orig_wf, orig_cat) = (
        orig.workflow_snapshot_json.clone(),
        orig.catalog_snapshot_json.clone(),
    );
    let target =
        workflow::carry_forward::freeze_continuation_target_v1(orig.clone(), &cat_path()).unwrap();
    let reloaded = workflow::compiler::compile_from_snapshot_json(
        &target.plan.workflow_snapshot_json,
        &target.plan.catalog_snapshot_json,
        &cat_path(),
    )
    .unwrap();
    assert_eq!(reloaded.initial_state, REVIEW);
    assert_readonly_shared(&reloaded);
    let bw = orig.states[PREPARE]
        .tasks
        .iter()
        .find(|t| t.agent.agent_id == "code_writer")
        .unwrap();
    let aw = reloaded.states[PREPARE]
        .tasks
        .iter()
        .find(|t| t.agent.agent_id == "code_writer")
        .unwrap();
    assert_eq!(
        bw.agent.worktree_write_enabled,
        aw.agent.worktree_write_enabled
    );
    assert_eq!(bw.agent.worktree_strategy, aw.agent.worktree_strategy);
    assert_eq!(
        (orig.workflow_snapshot_json, orig.catalog_snapshot_json),
        (orig_wf, orig_cat)
    );
    assert_ne!(
        target.plan.workflow_snapshot_hash,
        orig.workflow_snapshot_hash
    );
    assert_ne!(
        target.plan.catalog_snapshot_hash,
        orig.catalog_snapshot_hash
    );
    assert_eq!(
        target.plan.workflow_snapshot_hash,
        reloaded.workflow_snapshot_hash
    );
    assert_eq!(
        target.plan.catalog_snapshot_hash,
        reloaded.catalog_snapshot_hash
    );
}

#[test]
fn ordinary_workflow_without_opt_in_cannot_be_a_continuation_target() {
    let plan = with_edit(|wf, _| {
        wf.as_object_mut()
            .unwrap()
            .remove("blocked_run_continuation");
    });
    assert_err_contains(plan, "target_profile_invalid");
}

#[test]
fn checked_in_target_opts_in_without_changing_ordinary_run_entry() {
    let orig = base();
    assert_eq!(orig.initial_state, "state_1_idea_received");
    let target = validate_continuation_target_v1(orig).unwrap();
    assert_eq!(
        (
            target.profile.profile.as_str(),
            target.plan.initial_state.as_str()
        ),
        ("implementation_restart_v1", REVIEW)
    );
}

#[test]
fn profile_unknown_version_fields_or_entry_are_rejected() {
    for (k, v) in [
        ("schema_version", "future"),
        ("profile", "arbitrary_jump"),
        ("review_state", PREPARE),
        ("extra", "override"),
    ] {
        let plan = with_edit(|wf, _| wf["blocked_run_continuation"][k] = json!(v));
        assert!(validate_continuation_target_v1(plan).is_err(), "{k}");
    }
}

#[test]
fn review_to_code_bypass_cannot_inherit_historical_approval() {
    let plan = with_edit(|wf, _| {
        wf["states"][REVIEW]["transitions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"to": PREPARE, "when": "true"}))
    });
    assert_err_contains(plan, "target_profile_invalid");
}

#[test]
fn review_success_and_refinement_predicates_are_not_replaceable_by_unconditional_edges() {
    for i in [0, 1] {
        let plan =
            with_edit(|wf, _| wf["states"][REVIEW]["transitions"][i]["when"] = json!("true"));
        assert_err_contains(plan, "target_profile_invalid: review outcome routing");
    }
}

#[test]
fn gate_requires_granted_transition_and_rejected_review_loop() {
    for (i, f, v) in [(0, "when", "true"), (1, "to", PREPARE)] {
        let plan = with_edit(|wf, _| wf["states"][GATE]["transitions"][i][f] = json!(v));
        assert!(validate_continuation_target_v1(plan).is_err());
    }
}

#[test]
fn refinement_cannot_skip_a_new_review_after_rejection() {
    let plan = with_edit(|wf, _| {
        wf["states"]["state_5_proposal_refined"]["transitions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"to": GATE, "when": "true"}))
    });
    assert!(validate_continuation_target_v1(plan).is_err());
}

#[test]
fn pre_gate_permission_cannot_write_product_code_even_if_worktree_flag_is_false() {
    let plan = with_edit(|_, cat| {
        cat["permission_profiles"]["RO_REVIEW"]["filesystem"]["write"] =
            json!(["${CHAINWORKS_REPO_ROOT:-.}/**"])
    });
    assert_err_contains(plan, "target_policy_incompatible");
}

#[test]
fn dynamic_reviewer_with_writer_authority_is_rejected() {
    let plan = with_edit(|_, cat| {
        let a = cat["agents"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|a| a["routing"]["enabled_for_proposal_review"] == true)
            .unwrap();
        a["worktree_policy"] = json!({"strategy": "dedicated", "write_enabled": true});
    });
    assert!(validate_continuation_target_v1(plan).is_err());
}

#[test]
fn legacy_xcode_policy_without_headless_grant_is_not_current_authority() {
    let plan = with_edit(|_, cat| {
        cat["permission_profiles"]["CODE_WRITE"]
            .as_object_mut()
            .unwrap()
            .remove("xcode_headless");
    });
    assert_err_contains(plan, "target_policy_incompatible");
}

#[test]
fn approval_pin_requires_the_authored_gate_output_in_both_transports() {
    for mode in ["files", "versioned_api"] {
        let valid = with_edit(|wf, _| {
            wf["workflow"]["execution"]["artifact_transport"] = json!(mode);
        });
        let task = &valid.states[PREPARE].tasks[0];
        assert_eq!(
            task.inputs.iter().any(|s| s == "approved_proposal"),
            mode == "versioned_api"
        );
        assert_eq!(
            task.outputs.iter().any(|s| s == "approved_proposal"),
            mode == "files"
        );
        validate_continuation_target_v1(valid).unwrap();

        let forged = with_edit(|wf, _| {
            wf["workflow"]["execution"]["artifact_transport"] = json!(mode);
            let task = &mut wf["states"][PREPARE]["run"]["sequence"][0];
            task["outputs"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v != "approved_proposal");
            task["inputs"]
                .as_array_mut()
                .unwrap()
                .push(json!("approved_proposal"));
        });
        assert_err_contains(forged, "fresh preparation contracts required");
    }
}

#[test]
fn missing_preparation_output_cannot_be_supplied_by_historical_seed() {
    let plan = with_edit(|wf, _| {
        wf["states"][PREPARE]["run"]["sequence"][0]["outputs"] = json!(["run_state"])
    });
    assert!(validate_continuation_target_v1(plan).is_err());
}
