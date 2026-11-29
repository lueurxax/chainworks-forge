fn make_workflow_conflict(
    run_id: RunId,
    current_state_id: &str,
    candidate: CandidateTransitionEvaluation,
    status: WorkflowConflictStatus,
) -> WorkflowConflictRecord {
    let now = Utc::now();
    let candidate_transitions = vec![candidate];
    let candidate_hash = candidate_transition_hash(&candidate_transitions);
    WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: format!("sha256:test-{}", uuid::Uuid::new_v4()),
        run_id: run_id.to_string(),
        stage_execution_id: None,
        lineage_id: None,
        current_state_id: current_state_id.to_string(),
        reason: WorkflowConflictReason::NoDeclarativeTransitionMatched,
        operator_label: "No workflow transition matched".into(),
        status,
        candidate_transitions,
        candidate_transition_hash: candidate_hash,
        advisory_evidence_refs: Vec::new(),
        lead_agent_id: None,
        mediation_record_id: None,
        created_at: now,
        updated_at: now,
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: "operator_safe".into(),
    }
}

#[tokio::test]
async fn proposal_017_operator_can_select_loop_budget_candidate_transition() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.label = "Implementation Continued".into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    let conflict_id = conflict.conflict_id.clone();
    let candidate_hash = conflict.candidate_transition_hash.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: current_state_id.into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some(conflict_id.clone()),
            conflict_fingerprint: Some(conflict.conflict_fingerprint.clone()),
            candidate_transition_hash: Some(candidate_hash.clone()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let caller = CallerContext::mcp(
        "operator-test",
        &PrincipalClass::Operator,
        "workflow_conflicts.resolve",
    );
    let commanded = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: None,
                loop_budget_extension: None,
            }),
            caller,
        )
        .await
        .unwrap();

    assert!(!commanded.journal_id.is_empty());
    assert!(
        workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
            .await
            .unwrap()
            .is_none(),
        "resolved conflict must no longer block the run"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Running);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));

    let cursor = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("selected transition cursor should be recorded");
    assert_eq!(cursor.cursor_status, "operator_transition_selected");
    assert_eq!(cursor.resume_policy, "continue_from_selected_transition");
    assert_eq!(
        cursor.selected_transition_id.as_deref(),
        Some(transition_id)
    );
    assert_eq!(
        cursor.selected_next_state_id.as_deref(),
        Some(current_state_id)
    );
    assert_eq!(cursor.conflict_id.as_deref(), Some(conflict_id.as_str()));
    assert_eq!(
        cursor.candidate_transition_hash.as_deref(),
        Some(candidate_hash.as_str())
    );

    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages
        .iter()
        .find(|stage| stage.status == StageStatus::Pending)
        .expect("selecting an exhausted loop transition must create the next pending stage");
    assert_eq!(pending.stage_id, current_state_id);
    assert_eq!(pending.iteration, 51);
    assert_eq!(pending.attempt_number, 1);

    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(queued[0].stage_id.as_deref(), Some(current_state_id));
}

#[tokio::test]
async fn proposal_017_operator_conflict_resolution_instruction_creates_retry_binding() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.label = "Implementation Continued".into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    let conflict_id = conflict.conflict_id.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let commanded = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: Some("  Refine only the documented P041 blockers.  ".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await
        .unwrap();

    let retry_instruction_binding_id = match commanded.result {
        engine::command_handler::CommandResult::WorkflowConflictTransitionSelected {
            retry_instruction_binding_id,
            ..
        } => retry_instruction_binding_id.expect("operator instruction must create binding"),
        _ => panic!("unexpected command result"),
    };

    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages
        .iter()
        .find(|stage| stage.status == StageStatus::Pending)
        .expect("operator-selected loop transition must create pending stage");

    let bindings = retry_operator_instructions::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].binding_id, retry_instruction_binding_id);
    assert_eq!(
        bindings[0].instruction_text,
        "Refine only the documented P041 blockers."
    );
    assert_eq!(
        bindings[0].scope_kind,
        RetryInstructionScopeKind::FullStageRetry
    );
    assert_eq!(bindings[0].stage_id, current_state_id);
    assert_eq!(bindings[0].source_stage_execution_id, completed_stage_id);
    assert_eq!(bindings[0].retry_stage_execution_id, pending.id);
    assert_eq!(bindings[0].retry_attempt_number, pending.attempt_number);
    assert_eq!(bindings[0].created_by_principal_id, "operator-test");
    assert_eq!(bindings[0].created_by_principal_class, "operator");

    let deliveries =
        retry_operator_instructions::list_deliveries_by_binding(&pool, &bindings[0].binding_id)
            .await
            .unwrap();
    assert!(
        deliveries.is_empty(),
        "workflow conflict resolution defers full-stage delivery to orchestrator fanout"
    );
}

#[tokio::test]
async fn proposal_017_conflict_instruction_validation_rejects_before_state_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    completed_stage.iteration = 50;
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        condition_expression_id: Some("implementation_self_assessment_needs_code_fixes".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "Loop budget exhausted for implementation_progress_count: 50/50 iterations".into(),
        ),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator confirmed one more implementation pass".into(),
                operator_instruction: Some("   ".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("empty operator instruction must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("operator_instruction validation"),
        "unexpected error: {err}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));
    assert!(retry_operator_instructions::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn proposal_017_conflict_instruction_requires_new_retry_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let current_state_id = "review";
    let target_state_id = "complete";
    let transition_id = "review__to__complete__0";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut running_target = make_stage(StageExecutionId::new(), run_id, StageStatus::Running);
    running_target.stage_id = target_state_id.into();
    running_target.iteration = 1;
    stages::insert(&pool, &running_target).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: target_state_id.into(),
        condition_expression_id: Some("ready".into()),
        result: CandidateTransitionResult::Matched,
        required_artifacts: Vec::new(),
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: Vec::new(),
        source_agent_execution_id: None,
        sanitized_diagnostic: None,
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "operator selected matched transition".into(),
                operator_instruction: Some("Apply one more refine instruction.".into()),
                loop_budget_extension: None,
            }),
            CallerContext::mcp(
                "operator-test",
                &PrincipalClass::Operator,
                "workflow_conflicts.resolve",
            ),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("instruction must not be silently dropped"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("requires a newly created retry stage"),
        "unexpected error: {err}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert_eq!(stored_run.current_state.as_deref(), Some(current_state_id));
}

#[tokio::test]
async fn proposal_017_operator_cannot_select_plain_not_matched_transition() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let current_state_id = "state_4_proposal_reviewed";
    let transition_id = "state_4_proposal_reviewed__to__state_6_implementation_approval__1";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: "state_6_implementation_approval".into(),
        condition_expression_id: Some("proposal_review_passed".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["proposal_review_summary".into()],
        missing_artifacts: Vec::new(),
        missing_fields: Vec::new(),
        source_artifact_ids: vec!["proposal_review_summary".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some("condition evaluated to false".into()),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    );
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let caller = CallerContext::mcp(
        "operator-test",
        &PrincipalClass::Operator,
        "workflow_conflicts.resolve",
    );
    let result = handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict.conflict_id.clone(),
                selected_transition_id: transition_id.into(),
                resolution_reason: "try approving anyway".into(),
                operator_instruction: None,
                loop_budget_extension: None,
            }),
            caller,
        )
        .await;
    let error = match result {
        Ok(_) => panic!("plain not_matched transitions must not be operator-selectable"),
        Err(error) => error,
    };

    assert!(
        error
            .to_string()
            .contains("only loop-budget-exhausted not_matched candidates"),
        "unexpected error: {error}"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert!(
        workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
            .await
            .unwrap()
            .is_some(),
        "failed selection must leave conflict blocking"
    );
}

#[tokio::test]
async fn workflow_conflict_resolution_extends_loop_budget_atomically() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let frozen =
        workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path())
            .unwrap();
    let mut workflow_snapshot: serde_json::Value =
        serde_json::from_str(&frozen.workflow_snapshot_json).unwrap();
    workflow_snapshot["variables"]["max_implementation_revision_cycles"] = serde_json::json!(2);

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.workflow_snapshot_json = Some(serde_json::to_string(&workflow_snapshot).unwrap());
    run.catalog_snapshot_json = Some(frozen.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let completed_stage_id = StageExecutionId::new();
    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_stage).await.unwrap();

    let candidates = vec![CandidateTransitionEvaluation {
        transition_id: "state_9_implementation_reviewed__to__state_10_implementation_refined__1"
            .into(),
        from_state_id: "state_9_implementation_reviewed".into(),
        to_state_id: "state_10_implementation_refined".into(),
        condition_expression_id: Some("transition_condition_1".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["implementation_closeout_readiness_v1".into()],
        missing_artifacts: vec![],
        missing_fields: vec![],
        source_artifact_ids: vec!["implementation_closeout_readiness_v1".into()],
        source_agent_execution_id: None,
        sanitized_diagnostic: Some(
            "implementation_review_summary.status=release_evidence_blocked requires refinement, but loop budget exhausted for implementation_revision_cycles: 2/2 iterations"
                .into(),
        ),
    }];
    let reason = WorkflowConflictReason::NoDeclarativeTransitionMatched;
    let candidate_hash = candidate_transition_hash(&candidates);
    let conflict = WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: domain::workflow_conflict::workflow_conflict_fingerprint(
            &run_id.to_string(),
            "state_9_implementation_reviewed",
            &reason,
            &candidate_hash,
            &[],
        ),
        run_id: run_id.to_string(),
        stage_execution_id: Some(completed_stage_id.to_string()),
        lineage_id: None,
        current_state_id: "state_9_implementation_reviewed".into(),
        reason,
        operator_label: "No declarative workflow transition matched".into(),
        status: WorkflowConflictStatus::Unresolved,
        candidate_transitions: candidates,
        candidate_transition_hash: candidate_hash,
        advisory_evidence_refs: vec![],
        lead_agent_id: None,
        mediation_record_id: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        resolved_at: None,
        superseded_by_conflict_id: None,
        resolution_record_json: None,
        terminal_failure_reason: None,
        diagnostic_redaction_tier: "operator_safe".into(),
    };
    let conflict_id = conflict.conflict_id.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResolveWorkflowConflictTransition(ResolveWorkflowConflictTransitionCmd {
                run_id,
                conflict_id: conflict_id.clone(),
                selected_transition_id:
                    "state_9_implementation_reviewed__to__state_10_implementation_refined__1"
                        .into(),
                resolution_reason: "grant 20 more cycles".into(),
                operator_instruction: None,
                loop_budget_extension: Some(WorkflowLoopBudgetExtensionCmd {
                    counter: "implementation_revision_cycles".into(),
                    additional_cycles: 20,
                    reason: "operator granted more implementation refinement budget".into(),
                    target_conflict_id: Some(conflict_id.clone()),
                }),
            }),
            CallerContext {
                surface: domain::commands::CallerSurface::Mcp,
                principal_id: "operator-test".into(),
                principal_class: PrincipalClass::Operator,
                caller_tool: "workflow_conflicts.resolve".into(),
                request_id: None,
                caller_class: None,
                token_id: None,
                mcp_idempotency_key: None,
                mcp_idempotency_request_hash: None,
                boundary_row_id: None,
            },
        )
        .await
        .unwrap();

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(loaded.workflow_snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        snapshot["variables"]["max_implementation_revision_cycles"],
        serde_json::json!(22),
        "operator extension should add 20 cycles to the frozen run-local budget"
    );
    assert_eq!(
        loaded.current_state.as_deref(),
        Some("state_10_implementation_refined")
    );
    assert!(
        loaded
            .workflow_snapshot_hash
            .as_deref()
            .is_some_and(|hash| hash.len() == 64),
        "snapshot hash must be recalculated after budget mutation"
    );
    let resolution_json: String = sqlx::query_scalar(
        "SELECT resolution_record_json FROM workflow_conflicts WHERE conflict_id = ?1",
    )
    .bind(&conflict_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let resolution: serde_json::Value = serde_json::from_str(&resolution_json).unwrap();
    assert_eq!(
        resolution["loop_budget_extension"]["new_max"],
        serde_json::json!(22)
    );
}

// ── P017 Phase B: Lead mediation integration tests ──────────────────────

/// P017 B1-005: Verify lead_conflict_mediations repo insert, find, and status
/// update work end-to-end with both owner kinds.
#[tokio::test]
async fn p017_mediation_record_lifecycle() {
    let pool = test_pool().await;
    let now = Utc::now();

    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-001".to_string(),
        run_id: "run-001".to_string(),
        conflict_id: "conflict-001".to_string(),
        conflict_fingerprint: "fp-001".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::Pending,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Queued for lead mediation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };

    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    // Verify find_by_id
    let found = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-001")
        .await
        .expect("find_by_id")
        .expect("should exist");
    assert_eq!(
        found.status,
        domain::mediation::LeadMediationStatus::Pending
    );
    assert_eq!(found.lead_agent_id, "lead_agent");

    // Verify find_active_for_conflict
    let active =
        db::repos::lead_conflict_mediations::find_active_for_conflict(&pool, "run-001", "fp-001")
            .await
            .expect("find_active_for_conflict");
    assert!(active.is_some(), "should find active mediation");

    // Verify list_by_run
    let list = db::repos::lead_conflict_mediations::list_by_run(&pool, "run-001")
        .await
        .expect("list_by_run");
    assert_eq!(list.len(), 1);

    // Settle the mediation
    let settlement_svc =
        engine::mediation::settlement::MediationSettlementService::new(pool.clone());
    settlement_svc
        .settle_confirmed("med-001", now)
        .await
        .expect("settle_confirmed");

    // Verify terminal status
    let settled = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-001")
        .await
        .expect("find settled")
        .expect("should exist");
    assert_eq!(
        settled.status,
        domain::mediation::LeadMediationStatus::Settled
    );
    assert_eq!(
        settled.settlement_result.as_deref(),
        Some("confirmed_by_operator")
    );
    assert!(settled.settled_at.is_some());

    // Verify no longer active
    let no_active =
        db::repos::lead_conflict_mediations::find_active_for_conflict(&pool, "run-001", "fp-001")
            .await
            .expect("find_active after settlement");
    assert!(
        no_active.is_none(),
        "settled mediation should not be active"
    );
}

/// P017 R2 / REL-001: Run cancellation must atomically transition every
/// active `lead_conflict_mediations` row for the run into `canceled`,
/// alongside `agent_executions::cancel_running_by_run_tx`.
///
/// Without this cascade, a mediation-owned `AgentExecution` ends up
/// `canceled` while its `LeadConflictMediationRecord` lingers in
/// `queued` / `running` / `operator_confirmation_required`, splitting
/// durable mediation truth across two tables and corrupting late-output,
/// resume, and operator readback semantics.
#[tokio::test]
async fn p017_mediation_cancel_run_cascade() {
    let pool = test_pool().await;
    let now = Utc::now();

    // ── Arrange: idea + run + mediation-owned AgentExecution + active mediation ──
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");

    let run_id = RunId::new();
    let run = make_run(run_id, idea_id, RunStatus::Running);
    runs::insert(&pool, &run).await.expect("insert run");

    // Mediation-owned execution: stage_execution_id is None (the entire point
    // of P017's owner-aware model).
    let mediation_id = "med-cancel-001".to_string();
    let agent_exec_id = AgentExecutionId::new();
    let mediation_execution = AgentExecution {
        id: agent_exec_id,
        agent_id: "lead_agent".into(),
        provider: "claude".into(),
        started_at: now,
        status: AgentStatus::Running,
        owner_kind: Some("lead_conflict_mediation".into()),
        owner_id: Some(mediation_id.clone()),
        lead_mediation_record_id: Some(mediation_id.clone()),
        ..crate::test_records::agent_execution()
    };
    agent_executions::insert(&pool, &mediation_execution)
        .await
        .expect("insert mediation-owned agent_execution");

    // Active mediation in `running` status, linked to the agent_execution.
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: mediation_id.clone(),
        run_id: run_id.to_string(),
        conflict_id: "conflict-cancel-001".into(),
        conflict_fingerprint: "fp-cancel-001".into(),
        lead_agent_id: "lead_agent".into(),
        status: domain::mediation::LeadMediationStatus::Running,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Lead is mediating".into()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: Some(agent_exec_id.to_string()),
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert active mediation");

    // ── Act: cancel the run via the canonical settlement entry-point ──
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin_settlement");

    // ── Assert: the mediation-owned agent_execution is canceled ──
    let exec_after = agent_executions::find_by_id(&pool, agent_exec_id)
        .await
        .expect("find agent_execution")
        .expect("agent_execution row");
    assert_eq!(
        exec_after.status,
        AgentStatus::Cancelled,
        "mediation-owned agent_execution must be cancelled"
    );

    // ── Assert: the linked mediation record is also canceled ──
    let mediation_after = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_after.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "linked mediation must be cancelled in the same cascade (REL-001)"
    );
    assert!(
        mediation_after.settled_at.is_some(),
        "cancelled mediation must record settled_at"
    );
    assert_eq!(
        mediation_after.settlement_result.as_deref(),
        Some("cancelled"),
        "cascade should record settlement_result=cancelled"
    );
    assert_eq!(
        mediation_after.recovery_action.as_deref(),
        Some("run_cancelled"),
        "cascade should record recovery_action=run_cancelled"
    );

    // ── Assert: idempotency — re-running cancellation is a no-op for the mediation ──
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("idempotent begin_settlement");
    let mediation_again = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_again.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "second cancellation must not change terminal mediation"
    );
}

/// P017 R2 / ARCH-001 equivalence proof: prove that the substitute fields
/// (join via `stage_executions.run_id` for stage-owned executions, join
/// via `lead_conflict_mediations.run_id` for mediation-owned executions,
/// and `lead_mediation_record_id` as the stable mediation_owner_token)
/// behave identically to the literal `run_id` and `mediation_owner_token`
/// columns the audit named — across cancellation, readback, and
/// idempotency operations.
///
/// See `docs/reference/workflow-conflict-evidence/phase-b-mediation-execution-fields-equivalence.md`
/// for the full rationale; this test is the executable proof.
#[tokio::test]
async fn p017_mediation_execution_fields_equivalence() {
    let pool = test_pool().await;
    let now = Utc::now();

    // ── Arrange: idea + run + stage-owned + mediation-owned (attempt 1 + retry) ──
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let run = make_run(run_id, idea_id, RunStatus::Running);
    runs::insert(&pool, &run).await.expect("insert run");

    // Stage-owned execution
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");
    let stage_exec = make_agent_execution(stage_id, AgentStatus::Running);
    let stage_exec_id = stage_exec.id;
    agent_executions::insert(&pool, &stage_exec)
        .await
        .expect("insert stage exec");

    // Mediation + two mediation-owned executions (an attempt and a retry).
    let mediation_id = "med-equiv-001".to_string();
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: mediation_id.clone(),
        run_id: run_id.to_string(),
        conflict_id: "conflict-equiv-001".into(),
        conflict_fingerprint: "fp-equiv-001".into(),
        lead_agent_id: "lead_agent".into(),
        status: domain::mediation::LeadMediationStatus::Running,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: None,
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    let mut med_exec_one = make_agent_execution(stage_id, AgentStatus::Failed);
    med_exec_one.stage_execution_id = None;
    med_exec_one.owner_kind = Some("lead_conflict_mediation".into());
    med_exec_one.owner_id = Some(mediation_id.clone());
    med_exec_one.lead_mediation_record_id = Some(mediation_id.clone());
    med_exec_one.completed_at = Some(now);
    let med_exec_one_id = med_exec_one.id;
    agent_executions::insert(&pool, &med_exec_one)
        .await
        .expect("insert mediation exec 1");

    let mut med_exec_two = make_agent_execution(stage_id, AgentStatus::Running);
    med_exec_two.id = AgentExecutionId::new();
    med_exec_two.stage_execution_id = None;
    med_exec_two.owner_kind = Some("lead_conflict_mediation".into());
    med_exec_two.owner_id = Some(mediation_id.clone());
    med_exec_two.lead_mediation_record_id = Some(mediation_id.clone());
    med_exec_two.started_at = now + chrono::Duration::seconds(1);
    let med_exec_two_id = med_exec_two.id;
    agent_executions::insert(&pool, &med_exec_two)
        .await
        .expect("insert mediation exec 2 (retry)");

    // ── Property 1: direct identity ─────────────────────────────────────
    // For stage-owned execution, run_id is recoverable via stage_executions.
    let stage_run_id_via_join =
        sqlx::query_scalar::<_, String>("SELECT run_id FROM stage_executions WHERE id = ?")
            .bind(stage_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("query stage run_id");
    assert_eq!(
        stage_run_id_via_join,
        run_id.to_string(),
        "stage-owned exec: stage_executions.run_id must resolve to the owning run id"
    );

    // For mediation-owned execution(s), run_id is recoverable via
    // lead_conflict_mediations.run_id keyed on lead_mediation_record_id.
    let med_run_id_via_join =
        sqlx::query_scalar::<_, String>("SELECT run_id FROM lead_conflict_mediations WHERE id = ?")
            .bind(&mediation_id)
            .fetch_one(&pool)
            .await
            .expect("query mediation run_id");
    assert_eq!(
        med_run_id_via_join,
        run_id.to_string(),
        "mediation-owned exec: lead_conflict_mediations.run_id must resolve to the owning run id"
    );

    // ── Property 2: cancellation cascade visits both owner kinds ────────
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin_settlement");
    for exec_id in [stage_exec_id, med_exec_one_id, med_exec_two_id] {
        let after = agent_executions::find_by_id(&pool, exec_id)
            .await
            .expect("find exec")
            .expect("exec exists");
        // Only Running rows are cancelled; Failed terminal rows stay Failed.
        let exec_was_running = matches!(
            (exec_id == stage_exec_id, exec_id == med_exec_two_id),
            (true, _) | (_, true)
        );
        if exec_was_running {
            assert_eq!(
                after.status,
                AgentStatus::Cancelled,
                "running exec {exec_id} must be cancelled by the cascade"
            );
        }
    }
    let mediation_after = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_after.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "mediation must be cancelled in same transaction (REL-001 cross-link)"
    );

    // ── Property 3: readback works for both owner kinds ─────────────────
    let by_run = agent_executions::list_by_run(&pool, run_id)
        .await
        .expect("list_by_run");
    let by_run_ids: std::collections::HashSet<_> = by_run.iter().map(|e| e.id).collect();
    for exec_id in [stage_exec_id, med_exec_one_id, med_exec_two_id] {
        assert!(
            by_run_ids.contains(&exec_id),
            "list_by_run must include {exec_id} regardless of owner kind"
        );
    }

    // list_by_mediation_id returns only the mediation-owned rows ordered
    // by started_at ASC. Both share the same lead_mediation_record_id
    // (the mediation_owner_token equivalent).
    let by_mediation = db::repos::agent_executions::list_by_mediation_id(&pool, &mediation_id)
        .await
        .expect("list_by_mediation_id");
    assert_eq!(
        by_mediation.len(),
        2,
        "list_by_mediation_id must return only the mediation-owned rows"
    );
    assert_eq!(
        by_mediation[0].id, med_exec_one_id,
        "ordered by started_at ASC: attempt 1 first"
    );
    assert_eq!(
        by_mediation[1].id, med_exec_two_id,
        "ordered by started_at ASC: attempt 2 (retry) second"
    );
    for exec in &by_mediation {
        assert_eq!(
            exec.lead_mediation_record_id.as_deref(),
            Some(mediation_id.as_str()),
            "lead_mediation_record_id is the stable mediation_owner_token across attempts"
        );
    }

    // ── Property 4: idempotency — second cancel is a no-op ──────────────
    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("idempotent cancel");
    let mediation_again = db::repos::lead_conflict_mediations::find_by_id(&pool, &mediation_id)
        .await
        .expect("find mediation")
        .expect("mediation row");
    assert_eq!(
        mediation_again.status,
        domain::mediation::LeadMediationStatus::Canceled,
        "second cancel must not change terminal mediation"
    );
    assert_eq!(
        mediation_again.settled_at, mediation_after.settled_at,
        "settled_at must not be overwritten on idempotent re-cancel"
    );
}

/// P017 B1-005: Verify lead_mediation_confirmations repo lifecycle including
/// pending list, resolution, and deadline expiry.
#[tokio::test]
async fn p017_confirmation_lifecycle_and_expiry() {
    let pool = test_pool().await;
    let now = Utc::now();

    // Insert a mediation record first (confirmations reference it)
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::OperatorConfirmationRequired,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Awaiting operator confirmation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: Some("conf-002".to_string()),
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    // Insert a pending confirmation
    let confirmation = domain::mediation::LeadMediationConfirmation {
        id: "conf-002".to_string(),
        mediation_record_id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        status: domain::mediation::MediationConfirmationStatus::Pending,
        suggested_action: Some("confirm_lead_resolution".to_string()),
        requested_at: now,
        deadline_at: Some(now + chrono::Duration::hours(1)),
        readback_ref: Some("report://run-002/mediation/med-002".to_string()),
        idempotency_scope_key: Some("scope-002".to_string()),
        resolved_at: None,
        resolved_by_principal_id: None,
        resolution_decision: None,
        resolution_comment: None,
    };
    db::repos::lead_mediation_confirmations::insert(&pool, &confirmation)
        .await
        .expect("insert confirmation");

    // Verify list_pending returns the confirmation
    let pending = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "conf-002");

    // Resolve the confirmation
    {
        let mut tx = pool.begin().await.expect("begin tx");
        db::repos::lead_mediation_confirmations::resolve_tx(
            &mut tx,
            "conf-002",
            "confirm",
            Some("Approved by operator"),
            "principal-001",
            now,
        )
        .await
        .expect("resolve confirmation");
        tx.commit().await.expect("commit");
    }

    // Verify resolved confirmation is no longer in pending list
    let pending_after = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending after resolve");
    assert!(
        pending_after.is_empty(),
        "resolved should not be in pending"
    );

    // Test expiry: insert a confirmation with a past deadline
    let past = now - chrono::Duration::hours(2);
    let expired_conf = domain::mediation::LeadMediationConfirmation {
        id: "conf-expired".to_string(),
        mediation_record_id: "med-002".to_string(),
        run_id: "run-002".to_string(),
        conflict_id: "conflict-002".to_string(),
        conflict_fingerprint: "fp-002".to_string(),
        status: domain::mediation::MediationConfirmationStatus::Pending,
        suggested_action: Some("confirm_lead_resolution".to_string()),
        requested_at: past,
        deadline_at: Some(past + chrono::Duration::minutes(30)),
        readback_ref: None,
        idempotency_scope_key: Some("scope-expired".to_string()),
        resolved_at: None,
        resolved_by_principal_id: None,
        resolution_decision: None,
        resolution_comment: None,
    };
    db::repos::lead_mediation_confirmations::insert(&pool, &expired_conf)
        .await
        .expect("insert expired confirmation");

    // Run expiry using the atomic find + expire_one_tx pattern (MF-PRE-ENABLE-001).
    let candidates =
        db::repos::lead_mediation_confirmations::find_pending_past_deadline(&pool, now)
            .await
            .expect("find_pending_past_deadline");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, "conf-expired");

    // Expire atomically inside a transaction.
    {
        let mut tx = pool.begin().await.expect("begin tx");
        let rows =
            db::repos::lead_mediation_confirmations::expire_one_tx(&mut tx, &candidates[0].id, now)
                .await
                .expect("expire_one_tx");
        assert_eq!(rows, 1, "should expire exactly one row");
        tx.commit().await.expect("commit");
    }

    // Verify expired confirmation is no longer pending
    let pending_final = db::repos::lead_mediation_confirmations::list_pending(&pool)
        .await
        .expect("list_pending after expiry");
    assert!(
        pending_final.is_empty(),
        "expired should not be in pending list"
    );
}

/// P017 B1-005: Verify PhaseBLeadResolver fail-closed behavior with multiple
/// entries and ambiguous matches.
#[test]
fn p017_lead_resolver_ambiguous_match_fails_closed() {
    use engine::mediation::lead_resolver::*;

    let map = PhaseBLeadResolverMap {
        schema_version: "phase_b_lead_resolver_v1".to_string(),
        mapping_version: "1".to_string(),
        entries: vec![
            LeadResolverEntry {
                workflow_source_path: "workflows/a.yaml".to_string(),
                catalog_source_path: "agents/a.yaml".to_string(),
                lead_agent_id: "lead_1".to_string(),
                lead_resolution_contract_ref: "contract_1".to_string(),
                mapping_owner: "test".to_string(),
                entry_attested_by: "test".to_string(),
                reviewed_at: "2026-04-24".to_string(),
                phase_c_removal_condition: "Phase C authoritative".to_string(),
            },
            LeadResolverEntry {
                workflow_source_path: "workflows/a.yaml".to_string(),
                catalog_source_path: "agents/a.yaml".to_string(),
                lead_agent_id: "lead_2".to_string(),
                lead_resolution_contract_ref: "contract_2".to_string(),
                mapping_owner: "test".to_string(),
                entry_attested_by: "test".to_string(),
                reviewed_at: "2026-04-24".to_string(),
                phase_c_removal_condition: "Phase C authoritative".to_string(),
            },
        ],
        mapping_owner: "test".to_string(),
        entry_attestation_rule: "Test".to_string(),
        staleness_review_trigger: "30 days".to_string(),
        fail_closed_behavior: "Block".to_string(),
        upgrade_and_removal_criteria: "Phase C".to_string(),
    };

    let resolver = PhaseBLeadResolver::from_map(map);
    match resolver.resolve("workflows/a.yaml", "agents/a.yaml") {
        LeadResolution::FailedClosed { reason } => {
            assert!(
                reason.contains("Ambiguous"),
                "Expected ambiguous match failure, got: {reason}"
            );
        }
        LeadResolution::Resolved { .. } => {
            panic!("Should fail closed on ambiguous match");
        }
    }
}

#[test]
fn p017_phase_b_checked_in_lead_resolver_resolves_bundled_workflows() {
    use engine::mediation::lead_resolver::*;

    let resolver_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../../docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json",
    );
    let resolver = PhaseBLeadResolver::load_from_file(&resolver_path.to_string_lossy())
        .expect("checked-in Phase B resolver loads");

    for workflow_path in [
        "examples/workflows/full-mvp-live.yaml",
        "examples/workflows/workflow.yaml",
    ] {
        match resolver.resolve(workflow_path, "examples/agents/agents.yaml") {
            LeadResolution::Resolved { lead_agent_id, .. } => {
                assert_eq!(lead_agent_id, "lead_orchestrator");
            }
            LeadResolution::FailedClosed { reason } => {
                panic!("{workflow_path} should resolve exactly one lead: {reason}");
            }
        }
    }
}

/// P017 B1-005: Verify WorkflowConflictStatus::is_terminal_or_operator
/// correctly classifies all status variants.
#[test]
fn p017_conflict_status_terminal_or_operator_classification() {
    use domain::workflow_conflict::WorkflowConflictStatus;

    // Unresolved is the only status eligible for mediation initiation
    assert!(
        !WorkflowConflictStatus::Unresolved.is_terminal_or_operator(),
        "Unresolved should be eligible for mediation"
    );

    // All others should be ineligible
    assert!(WorkflowConflictStatus::LeadMediationPending.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::OperatorConfirmationRequired.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::Resolved.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::Superseded.is_terminal_or_operator());
    assert!(WorkflowConflictStatus::TerminalUnverifiable.is_terminal_or_operator());
}

/// P017 B2-003: Verify MediationSettlementService settle_expired correctly
/// transitions mediation to terminal_unverifiable with proper settlement_result.
#[tokio::test]
async fn p017_settlement_service_expire_path() {
    let pool = test_pool().await;
    let now = Utc::now();

    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: "med-expire".to_string(),
        run_id: "run-expire".to_string(),
        conflict_id: "conflict-expire".to_string(),
        conflict_fingerprint: "fp-expire".to_string(),
        lead_agent_id: "lead_agent".to_string(),
        status: domain::mediation::LeadMediationStatus::OperatorConfirmationRequired,
        settlement_result: None,
        recovery_action: None,
        chosen_action: None,
        chosen_next_state_id: None,
        chosen_next_state_label: None,
        operator_rationale: None,
        sanitized_progress: Some("Awaiting confirmation".to_string()),
        validation_errors_json: None,
        cost_summary_json: None,
        metric_event_id: None,
        superseded_by_event_ref: None,
        agent_execution_id: None,
        confirmation_subject_id: None,
        created_at: now,
        updated_at: now,
        settled_at: None,
    };
    db::repos::lead_conflict_mediations::insert(&pool, &mediation)
        .await
        .expect("insert mediation");

    let settlement_svc =
        engine::mediation::settlement::MediationSettlementService::new(pool.clone());
    let outcome = settlement_svc
        .settle_expired("med-expire", now)
        .await
        .expect("settle_expired");

    assert_eq!(outcome.settlement_result, "confirmation_deadline_expired");
    assert_eq!(
        outcome.recovery_action.as_deref(),
        Some("clone_or_manual_fallback")
    );

    let settled = db::repos::lead_conflict_mediations::find_by_id(&pool, "med-expire")
        .await
        .expect("find")
        .expect("should exist");
    assert_eq!(
        settled.status,
        domain::mediation::LeadMediationStatus::TerminalUnverifiable
    );
    assert!(settled.settled_at.is_some());
}
