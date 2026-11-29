// ---------------------------------------------------------------------------
// Approval / retry parity harness (P027)
// Proves daemon CommandHandler approval and retry semantics match the
// app-owned ExecutionService authority model:
// – Granted approval → stage transitions WaitingApproval → Running
// – Rejected non-manual approval → stage transitions WaitingApproval → Blocked
// – Rejected workflow manual_gate approval → stage settles Completed so transitions can evaluate
// – Retry → old stage settled as Skipped, new stage created with attempt+1
// ---------------------------------------------------------------------------

/// Granting approval must resolve the canonical approval record to Granted
/// and advance the stage from WaitingApproval to Running.
#[tokio::test]
async fn test_approve_stage_resolves_approval_and_advances_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "review_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "review_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "review_stage".into(),
                comment: Some("LGTM".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Approval must now be Granted.
    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.decision,
        ApprovalDecision::Granted,
        "approval decision must be Granted after ApproveStage"
    );
    assert!(resolved.decided_at.is_some(), "decided_at must be set");

    // Stage must have transitioned to Running.
    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Running,
        "stage must advance to Running after approval is granted"
    );
}

/// Rejecting a non-manual approval must resolve the canonical approval record
/// to Rejected and transition the stage from WaitingApproval to Blocked.
#[tokio::test]
async fn test_reject_stage_resolves_approval_and_blocks_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RejectStage(RejectStageCmd {
                run_id,
                stage_id: "gated_stage".into(),
                comment: Some("Not ready".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Approval must now be Rejected.
    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.decision,
        ApprovalDecision::Rejected,
        "approval decision must be Rejected after RejectStage"
    );

    // Stage must have transitioned to Blocked.
    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Blocked,
        "stage must become Blocked after approval is rejected"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejects_mismatched_command_provenance() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let other_run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    runs::insert(&pool, &make_run(other_run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Approved,
                rationale: Some("mismatch should fail".into()),
                run_id: other_run_id,
                stage_id: "gated_stage".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;
    let err = match result {
        Ok(_) => panic!("mismatched ResolveApproval unexpectedly succeeded"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("provenance mismatch"),
        "ResolveApproval must reject command/approval run-stage mismatch: {err}"
    );

    let unresolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        unresolved.decision,
        ApprovalDecision::Pending,
        "mismatched ResolveApproval must not resolve the approval"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejection_matches_reject_stage_semantics() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "gated_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "gated_stage", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("not ready".into()),
                run_id,
                stage_id: "gated_stage".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.decision, ApprovalDecision::Rejected);

    let updated_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_stage.status,
        StageStatus::Blocked,
        "non-manual ResolveApproval rejection must block the stage"
    );

    let advance_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == db::work_item::WorkItemKind::AdvanceRun)
        .count();
    assert_eq!(
        advance_items, 0,
        "non-manual ResolveApproval rejection must not enqueue AdvanceRun"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejects_manual_release_to_implementation_refinement() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::WaitingApproval);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                approval_id: approval.id,
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("implementation review still has code fixes".into()),
                run_id,
                stage_id: "state_11_manual_release".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "approvals.resolve",
            ),
        )
        .await
        .unwrap();

    let resolved = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved.decision, ApprovalDecision::Rejected);

    let rejected_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rejected_stage.status,
        StageStatus::Completed,
        "release rejection must settle the stale release gate"
    );

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(updated_run.status, RunStatus::Running);
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("state_10_implementation_refined"),
        "rejected manual release must loop back to implementation refinement"
    );

    let advance_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == db::work_item::WorkItemKind::AdvanceRun)
        .count();
    assert_eq!(
        advance_items, 1,
        "release rejection loopback must wake the scheduler"
    );
}

/// Rejecting a workflow manual gate must leave durable rejection evidence and
/// allow the workflow transition evaluator to route an explicit loopback.
#[tokio::test]
async fn test_reject_manual_gate_can_transition_on_rejected_approval() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RejectStage(RejectStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                comment: Some("Refine before implementation".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let rejected_stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rejected_stage.status,
        StageStatus::Completed,
        "manual_gate rejection must settle the gate so transition predicates can evaluate"
    );

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("state_5_proposal_refined"),
        "approval.rejected == true must route state_6 back to proposal refinement"
    );

    orchestrator.advance_run(run_id).await.unwrap();
    let refinement_prompt = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.stage_id.as_deref() == Some("state_5_proposal_refined")
        })
        .and_then(|item| {
            serde_json::from_str::<serde_json::Value>(&item.payload_json)
                .ok()
                .and_then(|payload| payload["prompt"].as_str().map(str::to_owned))
        })
        .expect("state_5 refinement prompt should be enqueued");
    assert!(
        refinement_prompt.contains("Rejected Implementation Approval Context"),
        "state_5 prompt must include rejected approval context"
    );
    assert!(
        refinement_prompt.contains("Refine before implementation"),
        "state_5 prompt must include the operator rejection comment"
    );
}

// ---------------------------------------------------------------------------
// P044: Post-approval task detection in manual_gate approval flow
// ---------------------------------------------------------------------------

/// Approving a manual_gate that has post_approval_tasks (state_11_manual_release)
/// must set the stage to Running (not Completed) so the orchestrator can enqueue
/// the post-approval work.
#[tokio::test]
async fn test_approve_manual_gate_with_post_approval_tasks_sets_running() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    // Build a run with real workflow + catalog paths so the command handler
    // can compile the plan and detect post_approval_tasks.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let examples_dir = format!("{}/../../../examples", manifest_dir);
    let wf_path = format!("{examples_dir}/workflows/full-mvp-live.yaml");
    let cat_path = format!("{examples_dir}/agents/agents.yaml");

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    // Insert the pending approval BEFORE calling the command handler.
    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Stage must be Running (not Completed) because post_approval_tasks exist.
    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Running,
        "manual_gate with post_approval_tasks must transition to Running after approval, \
         not Completed, so the orchestrator can enqueue post-approval work"
    );
}

/// Approving a simple manual_gate (state_3, no post_approval_tasks) must
/// settle the stage as Completed.
#[tokio::test]
async fn test_approve_simple_manual_gate_settles_completed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let examples_dir = format!("{}/../../../examples", manifest_dir);
    let wf_path = format!("{examples_dir}/workflows/full-mvp-live.yaml");
    let cat_path = format!("{examples_dir}/agents/agents.yaml");

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_3_initial_proposal_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_3_initial_proposal_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_3_initial_proposal_approval".into(),
                comment: Some("Looks good".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Stage must be Completed because state_3 has no post_approval_tasks.
    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Completed,
        "simple manual_gate without post_approval_tasks must settle as Completed after approval"
    );
}

// ---------------------------------------------------------------------------
// P044 focused proof: post-approval task enqueuing and end-state semantics
// ---------------------------------------------------------------------------

/// After approving state_11 (which has post_approval_tasks), advance_run must
/// enqueue InvokeAgent work items for the post-approval tasks.
#[tokio::test]
async fn test_post_approval_tasks_enqueued_after_approval() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let catalog_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    // Approve via CommandHandler — this transitions the stage to Running.
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    // Now call advance_run — the orchestrator should detect the post-approval
    // context and enqueue InvokeAgent work items for the post-approval tasks.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // Verify InvokeAgent work items were enqueued for post-approval tasks.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();

    assert!(
        !invoke_items.is_empty(),
        "advance_run must enqueue InvokeAgent work items for post-approval tasks on state_11"
    );

    // state_11 has two sequential post-approval tasks (phase 0 then phase 1);
    // phase 0 should be enqueued first.
    let has_commit_push = invoke_items
        .iter()
        .any(|w| w.payload_json.contains("commit_and_push"));
    assert!(
        has_commit_push,
        "at least one InvokeAgent must target the commit_and_push post-approval task"
    );
}

/// An end state with tasks (state_12_workflow_complete) must NOT short-circuit
/// to immediate completion — it must fall through to the compute path, create
/// a Running stage, and enqueue tasks.
#[tokio::test]
async fn test_end_state_with_tasks_does_not_short_circuit() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let workflow_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let catalog_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(workflow_path);
    run.agent_catalog_yaml_path = Some(catalog_path);
    run.current_state = Some("state_12_workflow_complete".into());
    runs::insert(&pool, &run).await.unwrap();

    // No stages yet — the orchestrator should create one and NOT immediately complete.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // A stage must have been created for the end state.
    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let end_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "state_12_workflow_complete")
        .expect("orchestrator must create a stage for end state with tasks");

    // The stage should be Running (tasks enqueued), NOT Completed.
    assert_eq!(
        end_stage.status,
        StageStatus::Running,
        "end state with tasks must enter Running (compute path), not short-circuit to Completed"
    );

    // The run must NOT be Completed yet — tasks haven't finished.
    let refreshed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_ne!(
        refreshed_run.status,
        RunStatus::Completed,
        "run must not be Completed while end-state tasks are still running"
    );

    // InvokeAgent work items must have been enqueued for the end state's tasks.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        !invoke_items.is_empty(),
        "end state with tasks must enqueue InvokeAgent work items"
    );
}

// ---------------------------------------------------------------------------
// P044 strengthened focused proofs: phase ordering, retry semantics, and
// simple-gate non-regression
// ---------------------------------------------------------------------------

/// Proves strict runtime phase ordering for post-approval tasks on state_11.
/// After approval and advance_run, only phase 0 (commit_and_push) must be
/// enqueued; phase 1 (build_and_distribute) must NOT appear until phase 0
/// completes.
#[tokio::test]
async fn test_n_phase_sequence_ordering() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // Only phase 0 tasks should be enqueued — phase 1 waits.
    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items: Vec<_> = work_items
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();

    // Should have exactly 1 InvokeAgent (phase 0 = commit_and_push only)
    assert_eq!(
        invoke_items.len(),
        1,
        "N-phase ordering: only phase 0 task must be enqueued initially, got {} items",
        invoke_items.len()
    );

    // The enqueued task must be commit_and_push (phase 0), not build_and_distribute (phase 1)
    let payload: serde_json::Value = serde_json::from_str(&invoke_items[0].payload_json).unwrap();
    let task_index = payload["task_index"].as_u64().unwrap();
    assert_eq!(
        task_index, 0,
        "first enqueued task must be task_index 0 (phase 0)"
    );
    assert!(
        invoke_items[0].payload_json.contains("commit_and_push"),
        "first enqueued task must be commit_and_push (phase 0)"
    );

    // build_and_distribute (phase 1) must NOT be enqueued yet
    assert!(
        !invoke_items
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 task (build_and_distribute) must NOT be enqueued before phase 0 completes"
    );
}

#[tokio::test]
async fn test_n_phase_does_not_advance_after_failed_agent_execution() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let phase0_item = work_items
        .iter()
        .find(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains("commit_and_push_to_github")
        })
        .expect("phase 0 InvokeAgent must be enqueued");

    let mut failed_exec = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    failed_exec.agent_id = "commit_and_push_to_github".into();
    failed_exec.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &failed_exec).await.unwrap();
    db::repos::work_items::complete(&pool, &phase0_item.id)
        .await
        .unwrap();

    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert!(
        !items_after
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 must not be enqueued after phase 0 agent execution failed"
    );

    let stage_after = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .expect("stage must exist");
    assert_eq!(stage_after.status, StageStatus::Failed);

    let run_after = runs::find_by_id(&pool, run_id)
        .await
        .unwrap()
        .expect("run must exist");
    assert_eq!(run_after.status, RunStatus::Blocked);
}

#[tokio::test]
async fn test_n_phase_fan_in_ignores_historical_failed_attempt_after_valid_claimed_retry() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_11_manual_release".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_11_manual_release".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let work_items = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let phase0_item = work_items
        .iter()
        .find(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains("commit_and_push_to_github")
        })
        .expect("phase 0 InvokeAgent must be enqueued");

    let mut historical_failed_exec = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    historical_failed_exec.agent_id = "commit_and_push_to_github".into();
    historical_failed_exec.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &historical_failed_exec)
        .await
        .unwrap();

    let mut completed_exec = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    completed_exec.agent_id = "commit_and_push_to_github".into();
    completed_exec.completed_at = Some(Utc::now());
    let completed_exec_id = completed_exec.id;
    agent_executions::insert(&pool, &completed_exec)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(completed_exec_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let mut payload: serde_json::Value = serde_json::from_str(&phase0_item.payload_json).unwrap();
    payload["p058_claimed"] = serde_json::json!({
        "agent_execution_id": completed_exec_id.to_string()
    });
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(&phase0_item.id)
        .execute(&pool)
        .await
        .unwrap();

    db::repos::work_items::complete(&pool, &phase0_item.id)
        .await
        .unwrap();

    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert!(
        items_after
            .iter()
            .any(|w| w.payload_json.contains("build_and_distribute")),
        "phase 1 must be enqueued after the latest claimed execution completed with valid outputs"
    );

    let stage_after = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .expect("stage must exist");
    assert_ne!(
        stage_after.status,
        StageStatus::Failed,
        "historical failed executions must not vote after a valid claimed retry"
    );
}

#[tokio::test]
async fn process_next_item_recovers_running_invoke_after_terminal_valid_retry_agent() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let agent_exec_id = AgentExecutionId::new();
    let retry_authority_id = format!("p091-retry-authority:{stage_exec_id}");
    let item_id = "targeted-invoke-close-hung-after-output";
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation_review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_review".into();
    stage.retry_reason = Some("operator_targeted_retry:prepush_code_reviewer".into());
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    agent.id = agent_exec_id;
    agent.agent_id = "prepush_code_reviewer".into();
    agent.provider = "gemini_acp".into();
    agent.completed_at = Some(now);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, source_agent_execution_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"#,
    )
    .bind(&retry_authority_id)
    .bind(run_id.to_string())
    .bind("implementation_review")
    .bind(stage_exec_id.to_string())
    .bind(RetryAuthorityEntryKind::TargetedAgentRetry.to_string())
    .bind("p058-targeted-retry:source-invoke")
    .bind(agent_exec_id.to_string())
    .bind(RetryAuthorityState::Active.to_string())
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: item_id.to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_review",
                "stage_execution_id": stage_exec_id.to_string(),
                "target_stage_execution_id": stage_exec_id.to_string(),
                "retry_authority_id": retry_authority_id,
                "targeted_retry": {
                    "retry_authority_id": retry_authority_id,
                    "target_stage_execution_id": stage_exec_id.to_string(),
                    "reason": "operator_targeted_retry",
                    "source_stage_execution_id": StageExecutionId::new().to_string(),
                    "source_agent_execution_id": AgentExecutionId::new().to_string(),
                    "source_work_item_id": "p058-targeted-retry:source-invoke",
                    "provider_fallback": {
                        "from_backend_profile_id": "claude_design_medium",
                        "from_provider": "claude_acp",
                        "reason": "current_catalog_binding_changed",
                        "to_backend_profile_id": "gemini_review_pro",
                        "to_provider": "gemini_acp"
                    }
                },
                "p058_claimed": {
                    "agent_execution_id": agent_exec_id.to_string(),
                    "session_generation_id": uuid::Uuid::new_v4().to_string(),
                    "artifact_claim_key": {
                        "agent_execution_id": agent_exec_id.to_string(),
                        "owner_id": stage_exec_id.to_string(),
                        "owner_kind": "stage_execution",
                        "run_id": run_id.to_string(),
                        "source_work_item_id": item_id,
                        "stage_execution_id": stage_exec_id.to_string()
                    }
                }
            })
            .to_string(),
            status: WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("implementation_review".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    artifact_contracts::insert_source_generation_claim(
        &pool,
        domain::artifact_contracts::ArtifactSourceGenerationClaim {
            key: domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
                run_id,
                owner_kind: domain::mediation::OwnerKind::StageExecution,
                owner_id: stage_exec_id.to_string(),
                stage_execution_id: Some(stage_exec_id),
                agent_execution_id: agent_exec_id,
                source_work_item_id: item_id.to_string(),
            },
            current_session_generation_id: Some(uuid::Uuid::new_v4().to_string()),
            claim_state: ArtifactSourceClaimState::Closed,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: Some(now),
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    assert!(
        executor.process_next_item().await.unwrap(),
        "idle executor pass should recover the stale invoke and surface queued follow-up work"
    );

    let recovered_item = work_items::find_by_id(&pool, item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered_item.status, WorkItemStatus::Completed);

    let advance_item = work_items::find_by_id(&pool, &format!("advance-after-invoke:{item_id}"))
        .await
        .unwrap()
        .expect("post-invoke advance work item");
    assert_eq!(advance_item.status, WorkItemStatus::Pending);
}

/// Proves that retrying a failed state_11 post-approval stage returns to
/// WaitingApproval-equivalent state: old stage is Skipped, new stage is
/// Pending with incremented attempt_number.
#[tokio::test]
async fn test_post_approval_retry_requires_fresh_approval() {
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    // Use real workflow + catalog so advance_run can compile the plan and
    // detect state_6_implementation_approval as a manual_gate with post_approval_tasks.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    run.current_state = Some("state_6_implementation_approval".into());
    runs::insert(&pool, &run).await.unwrap();

    // Simulate a failed manual approval stage with a resolved approval record
    // from the first (failed) attempt.
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let mut first_approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Granted,
    );
    first_approval.decided_at = Some(Utc::now());
    approvals::insert(&pool, &first_approval).await.unwrap();

    // Step 1: RetryStage command creates the new attempt and enqueues
    // AdvanceRun. The old stage is Skipped, the new attempt is Pending.
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old.status,
        StageStatus::Skipped,
        "old failed stage must be Skipped after retry"
    );

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retried_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "state_6_implementation_approval" && s.attempt_number == 2)
        .expect("retry must create new stage with attempt_number=2")
        .clone();
    assert_eq!(
        retried_stage.status,
        StageStatus::Pending,
        "retried manual_gate stage must start as Pending before advance_run fires"
    );

    // Step 2: P044 §3g — advance_run must restore the retried stage to
    // WaitingApproval on the same stage execution (no lineage fork) and
    // create a fresh Approval record so the operator must re-approve.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    // The retried stage (attempt=2) must now be WaitingApproval, preserved
    // by ID — not superseded by a new create_stage_for_state execution.
    let retried_after = stages::find_by_id(&pool, retried_stage.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retried_after.status,
        StageStatus::WaitingApproval,
        "retried manual_gate stage must return to WaitingApproval after advance_run"
    );
    assert_eq!(
        retried_after.attempt_number, 2,
        "WaitingApproval stage must be the retried attempt, not a forked attempt=1"
    );

    // No additional attempt=1 stage must be created by create_stage_for_state.
    let post_advance_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let attempts_for_state_11: Vec<_> = post_advance_stages
        .iter()
        .filter(|s| s.stage_id == "state_6_implementation_approval")
        .collect();
    assert_eq!(
        attempts_for_state_11.len(),
        2,
        "retry must produce exactly 2 stage executions (Skipped + WaitingApproval), got {}: {:?}",
        attempts_for_state_11.len(),
        attempts_for_state_11
            .iter()
            .map(|s| (s.attempt_number, s.status.clone()))
            .collect::<Vec<_>>()
    );

    // A NEW approval record must exist in Requested state. The original
    // first_approval is still Granted; the new one must be distinct.
    let all_approvals = approvals::list_by_run(&pool, run_id).await.unwrap();
    let fresh_requests: Vec<_> = all_approvals
        .iter()
        .filter(|a| {
            a.stage_id == "state_6_implementation_approval"
                && a.decision == ApprovalDecision::Requested
                && a.id != first_approval.id
        })
        .collect();
    assert_eq!(
        fresh_requests.len(),
        1,
        "retry must create exactly one fresh Requested approval record, got {}",
        fresh_requests.len()
    );
    let pending_inbox = projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap();
    assert!(
        pending_inbox
            .iter()
            .any(|row| row.id == fresh_requests[0].id.to_string()),
        "fresh Requested approval must be visible in approval_inbox projection"
    );

    // Run status must reflect the pending approval checkpoint.
    let refreshed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        refreshed_run.status,
        RunStatus::WaitingApproval,
        "run status must be WaitingApproval after retried manual gate awaits fresh approval"
    );
}

/// Ensures state_6 (simple gate, no post_approval_tasks) still completes
/// immediately after approval — non-regression for the post_approval_tasks
/// detection logic.
#[tokio::test]
async fn test_simple_manual_gate_no_regression() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workflow_yaml_path = Some(wf_path);
    run.agent_catalog_yaml_path = Some(cat_path);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::WaitingApproval);
    stage.stage_id = "state_6_implementation_approval".into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage).await.unwrap();

    let approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Pending,
    );
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_6_implementation_approval".into(),
                comment: Some("Approved".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let updated = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated.status,
        StageStatus::Completed,
        "state_6 (simple gate, no post_approval_tasks) must settle as Completed after approval"
    );
}

// ---------------------------------------------------------------------------
// P044: End-to-end happy path for state_11 -> state_12
// ---------------------------------------------------------------------------

/// Walks the full P044 happy path in a single contiguous fixture:
///   1. state_11 approval -> stage Running
///   2. advance_run enqueues phase 0 (commit_and_push)
///   3. simulate phase 0 completion: write git_push_receipt artifact on disk,
///      mark work item Completed
///   4. advance_run enqueues phase 1 (build_and_distribute); assert strict
///      started_at ordering (phase 0 started before phase 1)
///   5. simulate phase 1 completion: write release_bundle_manifest +
///      connect_upload_receipt, mark work item Completed
///   6. advance_run settles state_11 as Completed and transitions to state_12
///   7. advance_run creates state_12 stage and enqueues
///      finalize_run_and_produce_receipts
///   8. simulate finalize completion: write delivery_receipt + run_report +
///      run_state, mark work item Completed
///   9. advance_run settles state_12 and marks run Completed
///
/// Per P044 §8 we do not execute real ACP side effects; we simulate task
/// completion by writing artifact files and marking work items Completed.
#[tokio::test]
async fn test_state_11_to_state_12_happy_path() {
    use chrono::Utc;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::ids::ArtifactId;
    use engine::orchestrator::Orchestrator;

    let _meta_root_env_lock = META_ROOT_ENV_LOCK.lock().await;
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    // Isolated workspace + artifact root so exists() lookups hit only our files.
    let tmp = tempfile::tempdir().unwrap();
    let meta_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let _meta_root_env = EnvVarRestore::set("CHAINWORKS_META_ROOT", &meta_root.to_string_lossy());
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    std::fs::create_dir_all(&artifact_root).unwrap();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let wf_path = format!(
        "{}/../../../examples/workflows/full-mvp-live.yaml",
        manifest_dir
    );
    let cat_path = format!("{}/../../../examples/agents/agents.yaml", manifest_dir);

    // Seed run: at state_11, running, with worktree_root so the release safety
    // guard (which now inspects post_approval_tasks) is satisfied.
    let worktree_root = tmp.path().join("worktree").to_string_lossy().into_owned();
    std::fs::create_dir_all(&worktree_root).unwrap();

    let run = Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: workspace_root.clone(),
        artifact_root: artifact_root.clone(),
        started_at: Utc::now(),
        current_state: Some("state_11_manual_release".into()),
        workflow_yaml_path: Some(wf_path),
        agent_catalog_yaml_path: Some(cat_path),
        worktree_root: Some(worktree_root.clone()),
        base_branch: Some("main".into()),
        ..crate::test_records::run()
    };
    runs::insert(&pool, &run).await.unwrap();

    // Seed state_11 stage as WaitingApproval with an unresolved approval.
    let stage_11_id = StageExecutionId::new();
    let mut stage_11 = make_stage(stage_11_id, run_id, StageStatus::WaitingApproval);
    stage_11.stage_id = "state_11_manual_release".into();
    stage_11.stage_type = Some("manual_gate".into());
    stages::insert(&pool, &stage_11).await.unwrap();

    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    // ── Step 1: approve state_11 -> stage transitions to Running ──────────
    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ApproveStage(ApproveStageCmd {
                run_id,
                stage_id: "state_11_manual_release".into(),
                comment: Some("Ship it".into()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let s11_after_approval = stages::find_by_id(&pool, stage_11_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s11_after_approval.status,
        StageStatus::Running,
        "state_11 must be Running (not Completed) after approval because it has post_approval_tasks"
    );

    // ── Step 2: advance_run enqueues phase 0 (commit_and_push) only ──────
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events.clone(), work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let items_after_p0 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items_p0: Vec<_> = items_after_p0
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items_p0.len(),
        1,
        "phase 0 only: exactly one InvokeAgent must be enqueued, got {}",
        invoke_items_p0.len()
    );
    assert!(
        invoke_items_p0[0].payload_json.contains("commit_and_push"),
        "phase 0 must be commit_and_push, payload: {}",
        invoke_items_p0[0].payload_json
    );
    let phase0_item_id = invoke_items_p0[0].id.clone();
    let phase0_enqueued_at = invoke_items_p0[0].created_at;

    // ── Step 3: simulate phase 0 completion ──────────────────────────────
    // Write git_push_receipt at the path the catalog declares so exists() resolves.
    let release_dir = tmp.path().join(".chainworks").join("release");
    std::fs::create_dir_all(&release_dir).unwrap();
    let git_push_receipt_path = release_dir.join("git-push.json");
    std::fs::write(
        &git_push_receipt_path,
        r#"{"branch":"main","sha":"deadbeef"}"#,
    )
    .unwrap();

    // Also insert the artifact row so report/projection surfaces see it.
    let now = Utc::now();
    let git_push_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "commit_and_push_to_github".into(),
        name: "git_push_receipt".into(),
        contract_id: "git_push_receipt_v1".into(),
        format: ArtifactFormat::Json,
        file_path: git_push_receipt_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: now,
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &git_push_artifact)
        .await
        .unwrap();

    // Mark phase 0 work item Completed.
    db::repos::work_items::complete(&pool, &phase0_item_id)
        .await
        .unwrap();

    // ── Step 4: advance_run enqueues phase 1 (build_and_distribute) ──────
    orchestrator.advance_run(run_id).await.unwrap();

    let items_after_p1 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let invoke_items_p1: Vec<_> = items_after_p1
        .iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items_p1.len(),
        2,
        "phase 1 must be enqueued alongside completed phase 0, got {} items",
        invoke_items_p1.len()
    );
    let phase1_item = invoke_items_p1
        .iter()
        .find(|w| w.payload_json.contains("build_and_distribute"))
        .expect("phase 1 InvokeAgent for build_and_distribute must exist");
    let phase1_enqueued_at = phase1_item.created_at;

    // Strict phase ordering by enqueue time: phase 0 must have been enqueued
    // before phase 1. created_at is set when the work item is persisted, so
    // phase 0's timestamp must precede or equal phase 1's.
    assert!(
        phase0_enqueued_at <= phase1_enqueued_at,
        "strict phase ordering: phase 0 (enqueued_at={:?}) must come before phase 1 (enqueued_at={:?})",
        phase0_enqueued_at,
        phase1_enqueued_at
    );

    // ── Step 5: simulate phase 1 completion ──────────────────────────────
    // Write release_bundle_manifest and connect_upload_receipt artifacts.
    let rbm_path = release_dir.join("release-bundle.json");
    std::fs::write(&rbm_path, r#"{"bundle":"ok"}"#).unwrap();
    let cur_path = release_dir.join("connect-upload.json");
    std::fs::write(&cur_path, r#"{"connect":"ok"}"#).unwrap();

    let rbm_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "build_archive_and_push_connect".into(),
        name: "release_bundle_manifest".into(),
        contract_id: "release_bundle_manifest_v1".into(),
        format: ArtifactFormat::Json,
        file_path: rbm_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &rbm_artifact)
        .await
        .unwrap();

    let cur_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_11_manual_release".into(),
        agent_id: "build_archive_and_push_connect".into(),
        name: "connect_upload_receipt".into(),
        contract_id: "connect_upload_receipt_v1".into(),
        format: ArtifactFormat::Json,
        file_path: cur_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "claude".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    db::repos::artifacts::insert(&pool, &cur_artifact)
        .await
        .unwrap();

    db::repos::work_items::complete(&pool, &phase1_item.id.clone())
        .await
        .unwrap();

    // ── Step 6: advance_run settles state_11, transitions to state_12 ────
    orchestrator.advance_run(run_id).await.unwrap();

    let s11_settled = stages::find_by_id(&pool, stage_11_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        s11_settled.status,
        StageStatus::Completed,
        "state_11 must be Completed after both phases complete"
    );

    let run_after_s11 = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        run_after_s11.current_state.as_deref(),
        Some("state_12_workflow_complete"),
        "run must have transitioned to state_12 (git_push_receipt exists)"
    );
    assert_ne!(
        run_after_s11.status,
        RunStatus::Completed,
        "run must not be Completed yet — state_12 tasks haven't run"
    );

    // ── Step 7: advance_run creates state_12 stage and enqueues finalizer ─
    orchestrator.advance_run(run_id).await.unwrap();

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let s12 = all_stages
        .iter()
        .find(|s| s.stage_id == "state_12_workflow_complete")
        .expect("state_12 stage must be created after transition");
    assert_eq!(
        s12.status,
        StageStatus::Running,
        "state_12 (end state with tasks) must enter Running, not short-circuit to Completed"
    );

    let items_after_s12 = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap();
    let s12_invokes: Vec<_> = items_after_s12
        .iter()
        .filter(|w| {
            w.kind == db::work_item::WorkItemKind::InvokeAgent
                && w.payload_json.contains(&s12.id.to_string())
        })
        .collect();
    assert_eq!(
        s12_invokes.len(),
        1,
        "state_12 must enqueue exactly one InvokeAgent (finalize_run_and_produce_receipts)"
    );
    assert!(
        s12_invokes[0]
            .payload_json
            .contains("finalize_run_and_produce_receipts"),
        "state_12 task must be finalize_run_and_produce_receipts, payload: {}",
        s12_invokes[0].payload_json
    );
    let finalize_item_id = s12_invokes[0].id.clone();

    // ── Step 8: simulate finalize completion (write receipt + report) ─────
    let delivery_receipt_path = release_dir.join("delivery-receipt.json");
    std::fs::write(&delivery_receipt_path, r#"{"delivery":"ok"}"#).unwrap();
    let run_report_path = release_dir.join("run-report.json");
    std::fs::write(&run_report_path, r#"{"report":"final"}"#).unwrap();
    let run_state_path = release_dir.join("run-state.json");
    std::fs::write(&run_state_path, r#"{"state":"complete"}"#).unwrap();

    let now = Utc::now();
    for (name, path, contract) in [
        (
            "delivery_receipt",
            delivery_receipt_path.clone(),
            "delivery_receipt_v1",
        ),
        ("run_report", run_report_path.clone(), "run_report_v1"),
        ("run_state", run_state_path.clone(), "run_state_v1"),
    ] {
        let art = Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "state_12_workflow_complete".into(),
            agent_id: "lead_orchestrator".into(),
            name: name.into(),
            contract_id: contract.into(),
            format: ArtifactFormat::Json,
            file_path: path.to_string_lossy().into_owned(),
            checksum_sha256: None,
            size_bytes: None,
            provider: "claude".into(),
            model: None,
            created_at: now,
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        };
        db::repos::artifacts::insert(&pool, &art).await.unwrap();
    }

    db::repos::work_items::complete(&pool, &finalize_item_id)
        .await
        .unwrap();

    // ── Step 9: advance_run settles state_12 and marks run Completed ─────
    orchestrator.advance_run(run_id).await.unwrap();

    let s12_settled = stages::find_by_id(&pool, s12.id).await.unwrap().unwrap();
    assert_eq!(
        s12_settled.status,
        StageStatus::Completed,
        "state_12 must be Completed after finalize_run_and_produce_receipts finishes"
    );

    let final_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        final_run.status,
        RunStatus::Completed,
        "run must be Completed after state_12 (end state with tasks) finishes"
    );
    assert!(
        final_run.completed_at.is_some(),
        "completed_at must be set on a completed run"
    );
    let final_projection = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        final_projection.status, "completed",
        "run_summaries/projection status must be refreshed when state_12 completes"
    );
    assert!(
        !final_projection.projection_lag,
        "run projection must not remain lagged after terminal completion"
    );
    let final_run_state = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        final_run_state.run_state_json["status"], "completed",
        "exported run-state projection must mirror canonical completed status"
    );

    // Terminal artifact inventory: all three finalizer outputs must exist.
    let all_artifacts = db::repos::artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap();
    for terminal in ["delivery_receipt", "run_report", "run_state"] {
        assert!(
            all_artifacts.iter().any(|a| a.name == terminal),
            "terminal artifact {terminal} must be present after run completes"
        );
    }
    // Release intermediate artifacts are also present.
    for intermediate in [
        "git_push_receipt",
        "release_bundle_manifest",
        "connect_upload_receipt",
    ] {
        assert!(
            all_artifacts.iter().any(|a| a.name == intermediate),
            "release artifact {intermediate} must be present after run completes"
        );
    }
}
