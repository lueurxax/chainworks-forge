use std::collections::HashMap;

use chrono::Utc;
use domain::ids::RunId;
use domain::stage::{StageExecution, StageStatus};
use engine::closeout_loop_budget::closeout_loop_budget_remaining;
use std::collections::HashMap as StdHashMap;
use workflow::plan::{
    CompiledLoop, CompiledState, CompiledTask, DegradedOutputPolicy, LegacyBroadDiscoveryPolicy,
    ResolvedAgent, RunPlan,
};

fn test_plan(loop_max: Option<u64>) -> RunPlan {
    let task = CompiledTask {
        conditional_inputs: Vec::new(),
        task_name: "review".into(),
        agent: workflow_builders::resolved_agent("reviewer", "codex"),
        inputs: Vec::new(),
        outputs: Vec::new(),
        output_policies: StdHashMap::new(),
        output_schemas: StdHashMap::new(),
        parallel: false,
        phase: 0,
        selected_outputs_from: None,
    };
    let mut states = HashMap::new();
    states.insert(
        "state_10_implementation_refined".into(),
        CompiledState {
            id: "state_10_implementation_refined".into(),
            label: "Refine".into(),
            state_type: None,
            owner: task.agent.clone(),
            is_manual_gate: false,
            is_end: false,
            tasks: vec![task],
            post_approval_tasks: Vec::new(),
            transitions: Vec::new(),
            loop_config: loop_max.map(|max| CompiledLoop {
                counter: "implementation_refine".into(),
                max,
            }),
            degraded_output_policy: DegradedOutputPolicy::default(),
            dynamic_parallel: None,
            system_task: None,
        },
    );

    RunPlan {
        review_context_contract_version: None,
        review_obligation_schema_version: None,
        versioned_outputs: false,
        initial_state: "state_10_implementation_refined".into(),
        states,
        variables: HashMap::new(),
        artifact_paths: HashMap::new(),
        workflow_family: None,
        risk_class: None,
        stack: None,
        legacy_broad_discovery_policy: LegacyBroadDiscoveryPolicy::Disabled,
        workflow_snapshot_hash: "workflow".into(),
        catalog_snapshot_hash: "catalog".into(),
        workflow_snapshot_json: "{}".into(),
        catalog_snapshot_json: "{}".into(),
        dynamic_candidate_bindings: Vec::new(),
        run_plan_snapshot_format_version: None,
        closeout_readiness_mode: None,
        escalation_policies: Vec::new(),
        mission_context_version: None,
    }
}

fn stage(stage_id: &str, iteration: i64) -> StageExecution {
    StageExecution {
        stage_id: stage_id.into(),
        label: stage_id.into(),
        status: StageStatus::Completed,
        iteration,
        started_at: Utc::now(),
        completed_at: Some(Utc::now()),
        ..crate::test_records::test_stage(RunId::new())
    }
}

fn stage_with_status(stage_id: &str, iteration: i64, status: StageStatus) -> StageExecution {
    let mut stage = stage(stage_id, iteration);
    stage.status = status;
    stage
}

#[test]
fn closeout_loop_budget_remaining_is_false_when_refine_loop_is_exhausted() {
    let plan = test_plan(Some(2));
    let stages = vec![
        stage("state_10_implementation_refined", 1),
        stage("state_10_implementation_refined", 2),
    ];

    assert!(!closeout_loop_budget_remaining(
        &plan,
        &stages,
        "state_10_implementation_refined"
    ));
}

#[test]
fn closeout_loop_budget_ignores_skipped_retry_rows() {
    let plan = test_plan(Some(2));
    let stages = vec![
        stage("state_10_implementation_refined", 1),
        stage_with_status("state_10_implementation_refined", 2, StageStatus::Skipped),
        stage_with_status("state_10_implementation_refined", 3, StageStatus::Skipped),
    ];

    assert!(closeout_loop_budget_remaining(
        &plan,
        &stages,
        "state_10_implementation_refined"
    ));
}

#[test]
fn closeout_loop_budget_counts_completed_logical_iteration_once() {
    let plan = test_plan(Some(2));
    let stages = vec![
        stage("state_10_implementation_refined", 1),
        stage("state_10_implementation_refined", 1),
    ];

    assert!(closeout_loop_budget_remaining(
        &plan,
        &stages,
        "state_10_implementation_refined"
    ));
}

#[test]
fn closeout_loop_budget_remaining_is_true_without_loop_config() {
    let plan = test_plan(None);
    let stages = vec![stage("state_10_implementation_refined", 12)];

    assert!(closeout_loop_budget_remaining(
        &plan,
        &stages,
        "state_10_implementation_refined"
    ));
}

#[path = "support/workflow_builders.rs"]
mod workflow_builders;

#[path = "../../domain/test-support/records.rs"]
mod test_records;
