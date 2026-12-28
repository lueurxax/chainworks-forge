// ---------------------------------------------------------------------------
// Approval / retry parity harness (P027)
// ---------------------------------------------------------------------------

async fn ar_reject_stage(handler: &CommandHandler, run_id: RunId, stage_id: &str, comment: &str) {
    fixture_command(
        handler,
        Command::RejectStage(RejectStageCmd {
            run_id,
            stage_id: stage_id.into(),
            comment: Some(comment.into()),
        }),
    )
    .await
    .unwrap();
}

async fn ar_seed_release_stage(
    pool: &sqlx::PgPool,
    stage_exec_id: StageExecutionId,
    run_id: RunId,
    stage_id: &str,
    status: StageStatus,
) {
    let mut stage = make_stage(stage_exec_id, run_id, status);
    stage.stage_id = stage_id.into();
    stage.stage_type = Some("manual_gate".into());
    stages::insert(pool, &stage).await.unwrap();
}

async fn ar_assert_simple_manual_gate_completes(stage_id: &str, comment: &str, msg: &str) {
    let pool = test_pool().await;
    let (run_id, stage_exec_id) = ar_seed_release_run(&pool, RunStatus::Running, None).await;
    seed_pending_approval(&pool, run_id, stage_exec_id, stage_id, Some("manual_gate")).await;
    let handler = make_command_handler(pool.clone());
    ar_approve_stage(&handler, run_id, stage_id, comment).await;
    assert_eq!(stored_stage(&pool, stage_exec_id).await.status, StageStatus::Completed, "{msg}");
}

async fn ar_insert_phase0_agent(
    pool: &sqlx::PgPool,
    stage_exec_id: StageExecutionId,
    status: AgentStatus,
) -> AgentExecutionId {
    let mut exec = make_agent_execution(stage_exec_id, status);
    exec.agent_id = "commit_and_push_to_github".into();
    exec.completed_at = Some(Utc::now());
    let id = exec.id;
    agent_executions::insert(pool, &exec).await.unwrap();
    id
}

async fn ar_insert_valid_facts(
    pool: &sqlx::PgPool,
    agent_exec_id: AgentExecutionId,
    now: chrono::DateTime<Utc>,
) {
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_exec_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(pool, &facts)
        .await
        .unwrap();
}

async fn ar_write_and_insert_release_artifact(
    pool: &sqlx::PgPool,
    dir: &std::path::Path,
    run_id: RunId,
    stage_agent: (&str, &str),
    name_contract: (&str, &str),
    filename: &str,
    body: &str,
    now: chrono::DateTime<Utc>,
) -> std::path::PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, body).unwrap();
    let art = release_artifact(run_id, stage_agent, name_contract, &path, now);
    db::repos::artifacts::insert(pool, &art).await.unwrap();
    path
}

/// Granting approval must resolve the canonical approval record to Granted
/// and advance the stage from WaitingApproval to Running.
#[tokio::test]
async fn test_approve_stage_resolves_approval_and_advances_stage() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let approval = seed_pending_approval(&pool, run_id, stage_exec_id, "review_stage", None).await;

    let handler = make_command_handler(pool.clone());
    ar_approve_stage(&handler, run_id, "review_stage", "LGTM").await;

    let resolved = stored_approval(&pool, approval.id).await;
    assert_eq!(resolved.decision, ApprovalDecision::Granted, "approval decision must be Granted after ApproveStage");
    assert!(resolved.decided_at.is_some(), "decided_at must be set");
    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
        StageStatus::Running,
        "stage must advance to Running after approval is granted"
    );
}

/// Rejecting a non-manual approval must resolve the canonical approval record
/// to Rejected and transition the stage from WaitingApproval to Blocked.
#[tokio::test]
async fn test_reject_stage_resolves_approval_and_blocks_stage() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let approval = seed_pending_approval(&pool, run_id, stage_exec_id, "gated_stage", None).await;

    let handler = make_command_handler(pool.clone());
    ar_reject_stage(&handler, run_id, "gated_stage", "Not ready").await;

    assert_eq!(
        stored_approval(&pool, approval.id).await.decision,
        ApprovalDecision::Rejected,
        "approval decision must be Rejected after RejectStage"
    );
    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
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
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    runs::insert(&pool, &make_run(other_run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    let approval = seed_pending_approval(&pool, run_id, stage_exec_id, "gated_stage", None).await;

    let handler = make_command_handler(pool.clone());
    let err = fixture_command(
        &handler,
        Command::ResolveApproval(ResolveApprovalCmd {
            rationale: Some("mismatch should fail".into()),
            ..base_resolve_approval_cmd(approval.id, other_run_id, "gated_stage".into())
        }),
    )
    .await
    .err().expect("mismatched ResolveApproval unexpectedly succeeded");
    assert!(
        err.to_string().contains("provenance mismatch"),
        "ResolveApproval must reject command/approval run-stage mismatch: {err}"
    );
    assert_eq!(
        stored_approval(&pool, approval.id).await.decision,
        ApprovalDecision::Pending,
        "mismatched ResolveApproval must not resolve the approval"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejection_matches_reject_stage_semantics() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let approval = seed_pending_approval(&pool, run_id, stage_exec_id, "gated_stage", None).await;

    let handler = make_command_handler(pool.clone());
    fixture_command(
        &handler,
        Command::ResolveApproval(ResolveApprovalCmd {
            decision: ApprovalResolutionDecision::Rejected,
            rationale: Some("not ready".into()),
            ..base_resolve_approval_cmd(approval.id, run_id, "gated_stage".into())
        }),
    )
    .await
    .unwrap();

    assert_eq!(stored_approval(&pool, approval.id).await.decision, ApprovalDecision::Rejected);
    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
        StageStatus::Blocked,
        "non-manual ResolveApproval rejection must block the stage"
    );
    assert_eq!(
        work_of_kind(&pool, run_id, WorkItemKind::AdvanceRun).await.count(),
        0,
        "non-manual ResolveApproval rejection must not enqueue AdvanceRun"
    );
}

#[tokio::test]
async fn test_resolve_approval_rejects_manual_release_to_implementation_refinement() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_run_at(
        &pool,
        idea_id,
        run_id,
        RunStatus::WaitingApproval,
        "state_11_manual_release",
    )
    .await;
    let approval = seed_pending_approval(
        &pool,
        run_id,
        stage_exec_id,
        "state_11_manual_release",
        Some("manual_gate"),
    )
    .await;

    make_command_handler(pool.clone())
        .handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                decision: ApprovalResolutionDecision::Rejected,
                rationale: Some("implementation review still has code fixes".into()),
                ..base_resolve_approval_cmd(approval.id, run_id, "state_11_manual_release".into())
            }),
            CallerContext::mcp("operator-test", &PrincipalClass::Operator, "approvals.resolve"),
        )
        .await
        .unwrap();

    assert_eq!(stored_approval(&pool, approval.id).await.decision, ApprovalDecision::Rejected);
    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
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
    assert_eq!(
        work_of_kind(&pool, run_id, WorkItemKind::AdvanceRun).await.count(),
        1,
        "release rejection loopback must wake the scheduler"
    );
}

/// Rejecting a workflow manual gate must leave durable rejection evidence and
/// allow the workflow transition evaluator to route an explicit loopback.
#[tokio::test]
async fn test_reject_manual_gate_can_transition_on_rejected_approval() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();
    seed_pending_approval(
        &pool,
        run_id,
        stage_exec_id,
        "state_6_implementation_approval",
        Some("manual_gate"),
    )
    .await;

    let handler = make_command_handler(pool.clone());
    ar_reject_stage(&handler, run_id, "state_6_implementation_approval", "Refine before implementation").await;
    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
        StageStatus::Completed,
        "manual_gate rejection must settle the gate so transition predicates can evaluate"
    );

    let orchestrator = test_orchestrator(&pool);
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
            item.kind == WorkItemKind::InvokeAgent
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

/// A real gate leaves the run in WaitingApproval. The next AdvanceRun only
/// selects a transition for a running run, so a rejection must end the wait
/// in the same commit, exactly as a grant does.
#[tokio::test]
async fn rejected_manual_gate_ends_the_wait_with_its_decision() {
    for through_approval in [false, true] {
        let pool = test_pool().await;
        let (idea_id, run_id, stage_exec_id) = new_stage_ids();
        let gate = "state_6_implementation_approval";
        seed_run_at(&pool, idea_id, run_id, RunStatus::WaitingApproval, gate).await;
        let approval =
            seed_pending_approval(&pool, run_id, stage_exec_id, gate, Some("manual_gate")).await;
        let handler = make_command_handler(pool.clone());
        if through_approval {
            fixture_command(
                &handler,
                Command::ResolveApproval(ResolveApprovalCmd {
                    decision: ApprovalResolutionDecision::Rejected,
                    rationale: Some("refine first".into()),
                    ..base_resolve_approval_cmd(approval.id, run_id, gate.into())
                }),
            )
            .await
            .unwrap();
        } else {
            ar_reject_stage(&handler, run_id, gate, "refine first").await;
        }
        assert_eq!(
            stored_approval(&pool, approval.id).await.decision,
            ApprovalDecision::Rejected
        );
        assert_eq!(
            stored_stage(&pool, stage_exec_id).await.status,
            StageStatus::Completed
        );
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        assert_eq!(
            run.status,
            RunStatus::Running,
            "through_approval={through_approval}"
        );
        assert_eq!(run.current_state.as_deref(), Some(gate));
        assert_eq!(
            work_of_kind(&pool, run_id, WorkItemKind::AdvanceRun)
                .await
                .count(),
            1
        );
    }
}

// ---------------------------------------------------------------------------
// P044: Post-approval task detection in manual_gate approval flow
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_approve_manual_gate_with_post_approval_tasks_sets_running() {
    let pool = test_pool().await;
    let (run_id, stage_exec_id) = ar_seed_release_run(&pool, RunStatus::Running, None).await;
    ar_seed_release_stage(&pool, stage_exec_id, run_id, "state_11_manual_release", StageStatus::WaitingApproval).await;
    let approval = make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending);
    approvals::insert(&pool, &approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    approve_manual_release(&handler, run_id).await;

    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
        StageStatus::Running,
        "manual_gate with post_approval_tasks must transition to Running after approval, \
         not Completed, so the orchestrator can enqueue post-approval work"
    );
}

#[tokio::test]
async fn test_approve_simple_manual_gate_settles_completed() {
    ar_assert_simple_manual_gate_completes(
        "state_3_initial_proposal_approval",
        "Looks good",
        "simple manual_gate without post_approval_tasks must settle as Completed after approval",
    )
    .await;
}

#[tokio::test]
async fn test_post_approval_tasks_enqueued_after_approval() {
    let (pool, run_id, _, _) = advance_approved_release().await;

    let invoke_items = ar_invoke_items(&pool, run_id).await;
    assert!(
        !invoke_items.is_empty(),
        "advance_run must enqueue InvokeAgent work items for post-approval tasks on state_11"
    );
    assert!(
        invoke_items.iter().any(|w| invokes_release_task(w, "commit_and_push")),
        "at least one InvokeAgent must target the commit_and_push post-approval task"
    );
}

#[tokio::test]
async fn test_end_state_with_tasks_does_not_short_circuit() {
    let pool = test_pool().await;
    let (run_id, _) =
        ar_seed_release_run(&pool, RunStatus::Running, Some("state_12_workflow_complete")).await;
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let end_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "state_12_workflow_complete")
        .expect("orchestrator must create a stage for end state with tasks");
    assert_eq!(
        end_stage.status,
        StageStatus::Running,
        "end state with tasks must enter Running (compute path), not short-circuit to Completed"
    );
    let refreshed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_ne!(
        refreshed_run.status,
        RunStatus::Completed,
        "run must not be Completed while end-state tasks are still running"
    );
    assert!(
        !ar_invoke_items(&pool, run_id).await.is_empty(),
        "end state with tasks must enqueue InvokeAgent work items"
    );
}

// ---------------------------------------------------------------------------
// P044 helpers
// ---------------------------------------------------------------------------

async fn ar_seed_release_run(
    pool: &sqlx::PgPool,
    status: RunStatus,
    current_state: Option<&str>,
) -> (RunId, StageExecutionId) {
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, status);
    run.workflow_yaml_path = Some(release_workflow_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    if let Some(state) = current_state {
        run.current_state = Some(state.into());
    }
    runs::insert(pool, &run).await.unwrap();
    (run_id, stage_exec_id)
}

async fn ar_approve_stage(handler: &CommandHandler, run_id: RunId, stage_id: &str, comment: &str) {
    fixture_command(
        handler,
        Command::ApproveStage(ApproveStageCmd {
            run_id,
            stage_id: stage_id.into(),
            comment: Some(comment.into()),
        }),
    )
    .await
    .unwrap();
}

async fn ar_invoke_items(pool: &sqlx::PgPool, run_id: RunId) -> Vec<db::work_item::WorkItem> {
    work_items::list_by_run(pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == WorkItemKind::InvokeAgent)
        .collect()
}

fn release_workflow_path() -> String {
    format!("{}/../../../examples/workflows/full-mvp-live.yaml", env!("CARGO_MANIFEST_DIR"))
}

async fn approve_manual_release(handler: &CommandHandler, run_id: RunId) {
    ar_approve_stage(handler, run_id, "state_11_manual_release", "Ship it").await;
}

fn release_artifact(
    run_id: RunId,
    (stage, agent): (&str, &str),
    (name, contract): (&str, &str),
    path: &std::path::Path,
    created_at: chrono::DateTime<Utc>,
) -> Artifact {
    Artifact {
        stage_id: stage.into(),
        agent_id: agent.into(),
        name: name.into(),
        contract_id: contract.into(),
        file_path: path.to_string_lossy().into_owned(),
        provider: "claude".into(),
        created_at,
        ..crate::test_records::test_artifact(run_id)
    }
}

fn invokes_release_task(item: &db::work_item::WorkItem, task_name: &str) -> bool {
    item.kind == WorkItemKind::InvokeAgent
        && serde_json::from_str::<serde_json::Value>(&item.payload_json).unwrap()["task_name"] == task_name
}

async fn advance_approved_release() -> (sqlx::PgPool, RunId, StageExecutionId, Orchestrator) {
    let pool = test_pool().await;
    let (run_id, stage_exec_id) =
        ar_seed_release_run(&pool, RunStatus::Running, Some("state_11_manual_release")).await;
    seed_pending_approval(&pool, run_id, stage_exec_id, "state_11_manual_release", Some("manual_gate")).await;
    let handler = make_command_handler(pool.clone());
    approve_manual_release(&handler, run_id).await;
    let orchestrator = test_orchestrator(&pool);
    orchestrator.advance_run(run_id).await.unwrap();
    (pool, run_id, stage_exec_id, orchestrator)
}

#[tokio::test]
async fn test_n_phase_sequence_ordering() {
    let (pool, run_id, _, orchestrator) = advance_approved_release().await;
    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items = ar_invoke_items(&pool, run_id).await;
    assert_eq!(
        invoke_items.len(),
        1,
        "N-phase ordering: only phase 0 task must be enqueued initially, got {} items",
        invoke_items.len()
    );
    let payload: serde_json::Value = serde_json::from_str(&invoke_items[0].payload_json).unwrap();
    assert_eq!(payload["task_index"].as_u64().unwrap(), 0, "first enqueued task must be task_index 0 (phase 0)");
    assert!(invokes_release_task(&invoke_items[0], "commit_and_push"), "first enqueued task must be commit_and_push (phase 0)");
    assert!(
        !invoke_items.iter().any(|w| invokes_release_task(w, "build_and_distribute")),
        "phase 1 task (build_and_distribute) must NOT be enqueued before phase 0 completes"
    );
}

#[tokio::test]
async fn test_n_phase_does_not_advance_after_failed_agent_execution() {
    let (pool, run_id, stage_exec_id, orchestrator) = advance_approved_release().await;
    let items = db::repos::work_items::list_by_run(&pool, run_id).await.unwrap();
    let phase0_item = items
        .iter()
        .find(|w| invokes_release_task(w, "commit_and_push"))
        .expect("phase 0 InvokeAgent must be enqueued");

    ar_insert_phase0_agent(&pool, stage_exec_id, AgentStatus::Failed).await;
    db::repos::work_items::complete(&pool, &phase0_item.id).await.unwrap();
    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        !items_after.iter().any(|w| invokes_release_task(w, "build_and_distribute")),
        "phase 1 must not be enqueued after phase 0 agent execution failed"
    );
    assert_eq!(stored_stage(&pool, stage_exec_id).await.status, StageStatus::Failed);
    assert_eq!(runs::find_by_id(&pool, run_id).await.unwrap().expect("run must exist").status, RunStatus::Blocked);
}

#[tokio::test]
async fn test_n_phase_fan_in_ignores_historical_failed_attempt_after_valid_claimed_retry() {
    let (pool, run_id, stage_exec_id, orchestrator) = advance_approved_release().await;
    let items = db::repos::work_items::list_by_run(&pool, run_id).await.unwrap();
    let phase0_item = items
        .iter()
        .find(|w| invokes_release_task(w, "commit_and_push"))
        .expect("phase 0 InvokeAgent must be enqueued");

    ar_insert_phase0_agent(&pool, stage_exec_id, AgentStatus::Failed).await;
    let completed_exec_id = ar_insert_phase0_agent(&pool, stage_exec_id, AgentStatus::Completed).await;
    ar_insert_valid_facts(&pool, completed_exec_id, Utc::now()).await;

    let mut payload: serde_json::Value = serde_json::from_str(&phase0_item.payload_json).unwrap();
    payload["p058_claimed"] = serde_json::json!({ "agent_execution_id": completed_exec_id.to_string() });
    sqlx::query("UPDATE work_items SET payload_json = $1 WHERE id = $2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(&phase0_item.id)
        .execute(&pool)
        .await
        .unwrap();
    db::repos::work_items::complete(&pool, &phase0_item.id).await.unwrap();

    orchestrator.advance_run(run_id).await.unwrap();

    let items_after = db::repos::work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        items_after.iter().any(|w| invokes_release_task(w, "build_and_distribute")),
        "phase 1 must be enqueued after the latest claimed execution completed with valid outputs"
    );
    assert_ne!(
        stored_stage(&pool, stage_exec_id).await.status,
        StageStatus::Failed,
        "historical failed executions must not vote after a valid claimed retry"
    );
}

#[tokio::test]
async fn process_next_item_recovers_running_invoke_after_terminal_valid_retry_agent() {
    use acp::AcpRuntimeManager;

    let pool = test_pool().await;
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let agent_exec_id = AgentExecutionId::new();
    let retry_authority_id = format!("p091-retry-authority:{stage_exec_id}");
    let item_id = "targeted-invoke-close-hung-after-output";
    let now = Utc::now();

    seed_run_at(&pool, idea_id, run_id, RunStatus::Running, "implementation_review").await;
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_review".into();
    stage.retry_reason = Some("operator_targeted_retry:prepush_code_reviewer".into());
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    agent.id = agent_exec_id;
    agent.agent_id = "prepush_code_reviewer".into();
    agent.provider = "codex_acp".into();
    agent.completed_at = Some(now);
    agent_executions::insert(&pool, &agent).await.unwrap();
    ar_insert_valid_facts(&pool, agent_exec_id, now).await;

    pg_test_support::execute!(
        &pool,
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, source_agent_execution_id, authority_state, created_at, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"#,
        &retry_authority_id,
        run_id.to_string(),
        "implementation_review",
        stage_exec_id.to_string(),
        RetryAuthorityEntryKind::TargetedAgentRetry.to_string(),
        "p058-targeted-retry:source-invoke",
        agent_exec_id.to_string(),
        RetryAuthorityState::Active.to_string(),
        now.to_rfc3339(),
        now.to_rfc3339(),
    );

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
                        "to_backend_profile_id": "codex_architect_high",
                        "to_provider": "codex_acp"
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

    let (events, work_queue, orchestrator) = runtime_parts(&pool);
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
    assert_eq!(stored_work_item(&pool, item_id).await.status, WorkItemStatus::Completed);
    let advance_item = work_items::find_by_id(&pool, &format!("advance-after-invoke:{item_id}"))
        .await
        .unwrap()
        .expect("post-invoke advance work item");
    assert_eq!(advance_item.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn test_post_approval_retry_requires_fresh_approval() {
    let pool = test_pool().await;
    let (run_id, stage_exec_id) =
        ar_seed_release_run(&pool, RunStatus::Blocked, Some("state_6_implementation_approval")).await;
    ar_seed_release_stage(&pool, stage_exec_id, run_id, "state_6_implementation_approval", StageStatus::Failed).await;
    let mut first_approval =
        make_approval(run_id, "state_6_implementation_approval", ApprovalDecision::Granted);
    first_approval.decided_at = Some(Utc::now());
    approvals::insert(&pool, &first_approval).await.unwrap();

    let handler = make_command_handler(pool.clone());
    fixture_command(
        &handler,
        Command::RetryStage(retry_stage_command(run_id, "state_6_implementation_approval".into())),
    )
    .await
    .unwrap();

    assert_eq!(
        stored_stage(&pool, stage_exec_id).await.status,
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

    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let retried_after = stored_stage(&pool, retried_stage.id).await;
    assert_eq!(
        retried_after.status,
        StageStatus::WaitingApproval,
        "retried manual_gate stage must return to WaitingApproval after advance_run"
    );
    assert_eq!(
        retried_after.attempt_number, 2,
        "WaitingApproval stage must be the retried attempt, not a forked attempt=1"
    );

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
    let pending_inbox = projections::list_pending_inbox_projection(&pool).await.unwrap();
    assert!(
        pending_inbox.iter().any(|row| row.id == fresh_requests[0].id.to_string()),
        "fresh Requested approval must be visible in approval_inbox projection"
    );
    assert_eq!(
        runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status,
        RunStatus::WaitingApproval,
        "run status must be WaitingApproval after retried manual gate awaits fresh approval"
    );
}

#[tokio::test]
async fn test_simple_manual_gate_no_regression() {
    ar_assert_simple_manual_gate_completes(
        "state_6_implementation_approval",
        "Approved",
        "state_6 (simple gate, no post_approval_tasks) must settle as Completed after approval",
    )
    .await;
}

// ---------------------------------------------------------------------------
// P044: End-to-end happy path for state_11 -> state_12
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_state_11_to_state_12_happy_path() {
    use chrono::Utc;

    let _meta_root_env_lock = META_ROOT_ENV_LOCK.lock().await;
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    let tmp = tempfile::tempdir().unwrap();
    let meta_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let _meta_root_env = EnvVarRestore::set("CHAINWORKS_META_ROOT", &meta_root.to_string_lossy());
    let artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    let worktree_root = tmp.path().join("worktree").to_string_lossy().into_owned();
    std::fs::create_dir_all(&artifact_root).unwrap();
    std::fs::create_dir_all(&worktree_root).unwrap();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let run = Run {
        id: run_id,
        workflow_id: "wf-test".into(),
        workflow_title: "Test Workflow".into(),
        workspace_root: tmp.path().to_string_lossy().into_owned(),
        artifact_root,
        current_state: Some("state_11_manual_release".into()),
        workflow_yaml_path: Some(release_workflow_path()),
        agent_catalog_yaml_path: Some(test_agent_catalog_yaml_path()),
        worktree_root: Some(worktree_root),
        base_branch: Some("main".into()),
        ..crate::test_records::test_run(idea_id)
    };
    runs::insert(&pool, &run).await.unwrap();

    let stage_11_id = StageExecutionId::new();
    ar_seed_release_stage(&pool, stage_11_id, run_id, "state_11_manual_release", StageStatus::WaitingApproval).await;
    approvals::insert(&pool, &make_approval(run_id, "state_11_manual_release", ApprovalDecision::Pending))
        .await
        .unwrap();

    // Step 1: approve state_11 -> stage transitions to Running.
    let handler = make_command_handler(pool.clone());
    approve_manual_release(&handler, run_id).await;
    assert_eq!(
        stored_stage(&pool, stage_11_id).await.status,
        StageStatus::Running,
        "state_11 must be Running (not Completed) after approval because it has post_approval_tasks"
    );

    // Step 2: advance_run enqueues phase 0 (commit_and_push) only.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items_p0 = ar_invoke_items(&pool, run_id).await;
    assert_eq!(
        invoke_items_p0.len(),
        1,
        "phase 0 only: exactly one InvokeAgent must be enqueued, got {}",
        invoke_items_p0.len()
    );
    assert!(
        invokes_release_task(&invoke_items_p0[0], "commit_and_push"),
        "phase 0 must be commit_and_push, payload: {}",
        invoke_items_p0[0].payload_json
    );
    let phase0_item_id = invoke_items_p0[0].id.clone();
    let phase0_enqueued_at = invoke_items_p0[0].created_at;

    // Step 3: simulate phase 0 completion.
    let release_dir = meta_root.join("release");
    std::fs::create_dir_all(&release_dir).unwrap();
    ar_write_and_insert_release_artifact(
        &pool,
        &release_dir,
        run_id,
        ("state_11_manual_release", "commit_and_push_to_github"),
        ("git_push_receipt", "git_push_receipt_v1"),
        "git-push.json",
        r#"{"branch":"main","sha":"deadbeef"}"#,
        Utc::now(),
    )
    .await;
    db::repos::work_items::complete(&pool, &phase0_item_id).await.unwrap();

    // Step 4: advance_run enqueues phase 1 (build_and_distribute).
    orchestrator.advance_run(run_id).await.unwrap();
    let invoke_items_p1 = ar_invoke_items(&pool, run_id).await;
    assert_eq!(
        invoke_items_p1.len(),
        2,
        "phase 1 must be enqueued alongside completed phase 0, got {} items",
        invoke_items_p1.len()
    );
    let phase1_item = invoke_items_p1
        .iter()
        .find(|w| invokes_release_task(w, "build_and_distribute"))
        .expect("phase 1 InvokeAgent for build_and_distribute must exist");
    let phase1_enqueued_at = phase1_item.created_at;
    assert!(
        phase0_enqueued_at <= phase1_enqueued_at,
        "strict phase ordering: phase 0 (enqueued_at={phase0_enqueued_at:?}) must come before phase 1 (enqueued_at={phase1_enqueued_at:?})"
    );

    // Step 5: simulate phase 1 completion.
    let now = Utc::now();
    for (name, contract, filename, body) in [
        ("release_bundle_manifest", "release_bundle_manifest_v1", "release-bundle.json", r#"{"bundle":"ok"}"#),
        ("connect_upload_receipt", "connect_upload_receipt_v1", "connect-upload.json", r#"{"connect":"ok"}"#),
    ] {
        ar_write_and_insert_release_artifact(
            &pool,
            &release_dir,
            run_id,
            ("state_11_manual_release", "build_archive_and_push_connect"),
            (name, contract),
            filename,
            body,
            now,
        )
        .await;
    }
    db::repos::work_items::complete(&pool, &phase1_item.id.clone()).await.unwrap();

    // Step 6: advance_run settles state_11 and transitions to state_12.
    orchestrator.advance_run(run_id).await.unwrap();
    assert_eq!(
        stored_stage(&pool, stage_11_id).await.status,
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

    // Step 7: advance_run creates state_12 stage and enqueues finalizer.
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
    let items_after_s12 = db::repos::work_items::list_by_run(&pool, run_id).await.unwrap();
    let s12_invokes: Vec<_> = items_after_s12
        .iter()
        .filter(|w| w.kind == WorkItemKind::InvokeAgent && w.payload_json.contains(&s12.id.to_string()))
        .collect();
    assert_eq!(
        s12_invokes.len(),
        1,
        "state_12 must enqueue exactly one InvokeAgent (finalize_run_and_produce_receipts)"
    );
    assert!(
        s12_invokes[0].payload_json.contains("finalize_run_and_produce_receipts"),
        "state_12 task must be finalize_run_and_produce_receipts, payload: {}",
        s12_invokes[0].payload_json
    );
    let finalize_item_id = s12_invokes[0].id.clone();

    // Step 8: simulate finalize completion.
    let now = Utc::now();
    for (name, contract, filename, body) in [
        ("delivery_receipt", "delivery_receipt_v1", "delivery-receipt.json", r#"{"delivery":"ok"}"#),
        ("run_report", "run_report_v1", "run-report.json", r#"{"report":"final"}"#),
        ("run_state", "run_state_v1", "run-state.json", r#"{"state":"complete"}"#),
    ] {
        ar_write_and_insert_release_artifact(
            &pool,
            &release_dir,
            run_id,
            ("state_12_workflow_complete", "lead_orchestrator"),
            (name, contract),
            filename,
            body,
            now,
        )
        .await;
    }
    db::repos::work_items::complete(&pool, &finalize_item_id).await.unwrap();

    // Step 9: advance_run settles state_12 and marks run Completed.
    orchestrator.advance_run(run_id).await.unwrap();
    assert_eq!(
        stored_stage(&pool, s12.id).await.status,
        StageStatus::Completed,
        "state_12 must be Completed after finalize_run_and_produce_receipts finishes"
    );
    let final_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(final_run.status, RunStatus::Completed, "run must be Completed after state_12 (end state with tasks) finishes");
    assert!(final_run.completed_at.is_some(), "completed_at must be set on a completed run");
    let final_projection = projections::find_run_projection(&pool, &run_id.to_string()).await.unwrap().unwrap();
    assert_eq!(final_projection.status, "completed", "run_summaries/projection status must be refreshed when state_12 completes");
    assert!(!final_projection.projection_lag, "run projection must not remain lagged after terminal completion");
    let final_run_state = artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        final_run_state.run_state_json["status"], "completed",
        "exported run-state projection must mirror canonical completed status"
    );

    let all_artifacts = db::repos::artifacts::list_by_run(&pool, run_id).await.unwrap();
    for expected in [
        "delivery_receipt",
        "run_report",
        "run_state",
        "git_push_receipt",
        "release_bundle_manifest",
        "connect_upload_receipt",
    ] {
        assert!(
            all_artifacts.iter().any(|a| a.name == expected),
            "artifact {expected} must be present after run completes"
        );
    }
}
