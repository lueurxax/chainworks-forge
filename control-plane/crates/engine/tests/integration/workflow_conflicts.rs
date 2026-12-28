fn make_workflow_conflict(
    run_id: RunId,
    current_state_id: &str,
    candidate: CandidateTransitionEvaluation,
    status: WorkflowConflictStatus,
) -> WorkflowConflictRecord {
    let now = Utc::now();
    let candidate_transitions = vec![candidate];
    let candidate_transition_hash = candidate_transition_hash(&candidate_transitions);
    WorkflowConflictRecord {
        conflict_id: uuid::Uuid::new_v4().to_string(),
        conflict_fingerprint: format!("sha256:test-{}", uuid::Uuid::new_v4()),
        run_id: run_id.to_string(),
        current_state_id: current_state_id.to_string(),
        reason: WorkflowConflictReason::NoDeclarativeTransitionMatched,
        operator_label: "No workflow transition matched".into(),
        status,
        candidate_transitions,
        candidate_transition_hash,
        created_at: now,
        updated_at: now,
        diagnostic_redaction_tier: "operator_safe".into(),
        ..crate::test_records::workflow_conflict()
    }
}

fn base_resolve_conflict_cmd(
    run_id: RunId,
    conflict_id: String,
    selected_transition_id: String,
    resolution_reason: String,
) -> ResolveWorkflowConflictTransitionCmd {
    ResolveWorkflowConflictTransitionCmd {
        run_id,
        conflict_id,
        selected_transition_id,
        resolution_reason,
        operator_instruction: None,
        loop_budget_extension: None,
    }
}

fn wc_operator_caller() -> CallerContext {
    CallerContext::mcp("operator-test", &PrincipalClass::Operator, "workflow_conflicts.resolve")
}

async fn wc_resolve(
    pool: &sqlx::PgPool,
    cmd: ResolveWorkflowConflictTransitionCmd,
) -> anyhow::Result<engine::command_handler::Commanded> {
    make_command_handler(pool.clone())
        .handle(Command::ResolveWorkflowConflictTransition(cmd), wc_operator_caller())
        .await
}

async fn wc_seed_conflict(
    pool: &sqlx::PgPool,
    run_id: RunId,
    current_state_id: &str,
    candidate: CandidateTransitionEvaluation,
    status: WorkflowConflictStatus,
) -> WorkflowConflictRecord {
    let conflict = make_workflow_conflict(run_id, current_state_id, candidate, status);
    workflow_conflicts::upsert_conflict_by_fingerprint(pool, &conflict).await.unwrap();
    conflict
}

async fn seed_exhausted_impl_loop_conflict(
    pool: &sqlx::PgPool,
    stage_label: Option<&str>,
) -> (RunId, StageExecutionId, WorkflowConflictRecord, &'static str, &'static str) {
    let (idea_id, run_id, completed_stage_id) = new_stage_ids();
    let current_state_id = "state_8_implementation_continued";
    let transition_id = "state_8_implementation_continued__to__state_8_implementation_continued__0";
    seed_run_at(pool, idea_id, run_id, RunStatus::Blocked, current_state_id).await;
    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = current_state_id.into();
    if let Some(label) = stage_label {
        completed_stage.label = label.into();
    }
    completed_stage.iteration = 50;
    stages::insert(pool, &completed_stage).await.unwrap();
    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: current_state_id.into(),
        required_artifacts: vec!["implementation_self_assessment_v2".into()],
        source_artifact_ids: vec!["implementation_self_assessment_v2".into()],
        sanitized_diagnostic: Some("Loop budget exhausted for implementation_progress_count: 50/50 iterations".into()),
        ..crate::test_records::test_transition_evaluation()
    };
    let conflict = wc_seed_conflict(
        pool,
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::OperatorConfirmationRequired,
    )
    .await;
    (run_id, completed_stage_id, conflict, current_state_id, transition_id)
}

#[allow(clippy::too_many_arguments)]
async fn wc_seed_mediation(
    pool: &sqlx::PgPool,
    id: &str,
    run_id: &str,
    conflict_id: &str,
    conflict_fingerprint: &str,
    status: domain::mediation::LeadMediationStatus,
    sanitized_progress: Option<&str>,
    confirmation_subject_id: Option<&str>,
    agent_execution_id: Option<String>,
    now: chrono::DateTime<Utc>,
) {
    let mediation = domain::mediation::LeadConflictMediationRecord {
        id: id.into(),
        run_id: run_id.into(),
        conflict_id: conflict_id.into(),
        conflict_fingerprint: conflict_fingerprint.into(),
        lead_agent_id: "lead_agent".into(),
        status,
        sanitized_progress: sanitized_progress.map(str::to_string),
        confirmation_subject_id: confirmation_subject_id.map(str::to_string),
        agent_execution_id,
        created_at: now,
        updated_at: now,
        ..crate::test_records::lead_mediation()
    };
    db::repos::lead_conflict_mediations::insert(pool, &mediation).await.expect("insert mediation");
}

async fn wc_seed_mediation_exec(
    pool: &sqlx::PgPool,
    base_stage_id: Option<StageExecutionId>,
    status: AgentStatus,
    mediation_id: &str,
    started_at: chrono::DateTime<Utc>,
    completed_at: Option<chrono::DateTime<Utc>>,
) -> AgentExecutionId {
    let mut exec = match base_stage_id {
        Some(stage_id) => {
            let mut e = make_agent_execution(stage_id, status);
            e.id = AgentExecutionId::new();
            e.stage_execution_id = None;
            e
        }
        None => AgentExecution {
            id: AgentExecutionId::new(),
            agent_id: "lead_agent".into(),
            provider: "claude".into(),
            status,
            ..crate::test_records::agent_execution()
        },
    };
    exec.owner_kind = Some("lead_conflict_mediation".into());
    exec.owner_id = Some(mediation_id.into());
    exec.lead_mediation_record_id = Some(mediation_id.into());
    exec.started_at = started_at;
    exec.completed_at = completed_at;
    let exec_id = exec.id;
    agent_executions::insert(pool, &exec).await.expect("insert mediation-owned agent_execution");
    exec_id
}

fn wc_confirmation(
    id: &str,
    mediation_record_id: &str,
    requested_at: chrono::DateTime<Utc>,
    deadline_at: chrono::DateTime<Utc>,
    readback_ref: Option<&str>,
    scope_key: &str,
) -> domain::mediation::LeadMediationConfirmation {
    domain::mediation::LeadMediationConfirmation {
        id: id.into(),
        mediation_record_id: mediation_record_id.into(),
        run_id: "run-002".into(),
        conflict_id: "conflict-002".into(),
        conflict_fingerprint: "fp-002".into(),
        status: domain::mediation::MediationConfirmationStatus::Pending,
        suggested_action: Some("confirm_lead_resolution".into()),
        requested_at,
        deadline_at: Some(deadline_at),
        readback_ref: readback_ref.map(str::to_string),
        idempotency_scope_key: Some(scope_key.into()),
        resolved_at: None,
        resolved_by_principal_id: None,
        resolution_decision: None,
        resolution_comment: None,
    }
}

async fn wc_seed_idea_run(pool: &sqlx::PgPool) -> RunId {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(pool, &make_idea(idea_id)).await.expect("insert idea");
    runs::insert(pool, &make_run(run_id, idea_id, RunStatus::Running)).await.expect("insert run");
    run_id
}

async fn wc_find_mediation(pool: &sqlx::PgPool, id: &str) -> domain::mediation::LeadConflictMediationRecord {
    db::repos::lead_conflict_mediations::find_by_id(pool, id)
        .await
        .expect("find mediation")
        .expect("mediation row")
}

#[tokio::test]
async fn proposal_017_operator_can_select_loop_budget_candidate_transition() {
    let pool = test_pool().await;
    let (run_id, _completed_stage_id, conflict, current_state_id, transition_id) =
        seed_exhausted_impl_loop_conflict(&pool, Some("Implementation Continued")).await;
    let (conflict_id, candidate_hash) = (conflict.conflict_id.clone(), conflict.candidate_transition_hash.clone());
    upsert_awaiting_conflict_cursor(&pool, run_id, current_state_id, &conflict).await;

    let commanded = wc_resolve(
        &pool,
        base_resolve_conflict_cmd(run_id, conflict_id.clone(), transition_id.into(), "operator confirmed one more implementation pass".into()),
    )
    .await
    .unwrap();

    assert!(!commanded.journal_id.is_empty());
    assert!(workflow_conflicts::get_current_blocking_conflict(&pool, run_id).await.unwrap().is_none(), "resolved conflict must no longer block the run");
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!((stored_run.status, stored_run.current_state.as_deref()), (RunStatus::Running, Some(current_state_id)));

    let cursor = workflow_conflicts::get_transition_cursor(&pool, run_id).await.unwrap().expect("selected transition cursor should be recorded");
    assert_eq!(
        (
            cursor.cursor_status.as_str(),
            cursor.resume_policy.as_str(),
            cursor.selected_transition_id.as_deref(),
            cursor.selected_next_state_id.as_deref(),
            cursor.conflict_id.as_deref(),
            cursor.candidate_transition_hash.as_deref(),
        ),
        (
            "operator_transition_selected",
            "continue_from_selected_transition",
            Some(transition_id),
            Some(current_state_id),
            Some(conflict_id.as_str()),
            Some(candidate_hash.as_str()),
        )
    );

    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages.iter().find(|s| s.status == StageStatus::Pending).expect("selecting an exhausted loop transition must create the next pending stage");
    assert_eq!((pending.stage_id.as_str(), pending.iteration, pending.attempt_number), (current_state_id, 51, 1));
    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!((queued[0].kind.clone(), queued[0].stage_id.as_deref()), (db::work_item::WorkItemKind::AdvanceRun, Some(current_state_id)));
}

#[tokio::test]
async fn proposal_017_operator_conflict_resolution_instruction_creates_retry_binding() {
    let pool = test_pool().await;
    let (run_id, completed_stage_id, conflict, current_state_id, transition_id) =
        seed_exhausted_impl_loop_conflict(&pool, Some("Implementation Continued")).await;
    let commanded = wc_resolve(
        &pool,
        ResolveWorkflowConflictTransitionCmd {
            operator_instruction: Some("  Refine only the documented P041 blockers.  ".into()),
            ..base_resolve_conflict_cmd(run_id, conflict.conflict_id.clone(), transition_id.into(), "operator confirmed one more implementation pass".into())
        },
    )
    .await
    .unwrap();

    let engine::command_handler::CommandResult::WorkflowConflictTransitionSelected { retry_instruction_binding_id, .. } = commanded.result else {
        panic!("unexpected command result");
    };
    let retry_instruction_binding_id = retry_instruction_binding_id.expect("operator instruction must create binding");
    let stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let pending = stages.iter().find(|s| s.status == StageStatus::Pending).expect("operator-selected loop transition must create pending stage");
    let bindings = retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(bindings.len(), 1);
    let b = &bindings[0];
    assert_eq!(
        (
            b.binding_id.as_str(),
            b.instruction_text.as_str(),
            b.scope_kind.clone(),
            b.stage_id.as_str(),
            b.source_stage_execution_id,
            b.retry_stage_execution_id,
            b.retry_attempt_number,
            b.created_by_principal_id.as_str(),
            b.created_by_principal_class.as_str(),
        ),
        (
            retry_instruction_binding_id.as_str(),
            "Refine only the documented P041 blockers.",
            RetryInstructionScopeKind::FullStageRetry,
            current_state_id,
            completed_stage_id,
            pending.id,
            pending.attempt_number,
            "operator-test",
            "operator",
        )
    );
    assert!(
        retry_operator_instructions::list_deliveries_by_binding(&pool, &b.binding_id).await.unwrap().is_empty(),
        "workflow conflict resolution defers full-stage delivery to orchestrator fanout"
    );
}

#[tokio::test]
async fn proposal_017_conflict_instruction_validation_rejects_before_state_mutation() {
    let pool = test_pool().await;
    let (run_id, _completed_stage_id, conflict, current_state_id, transition_id) =
        seed_exhausted_impl_loop_conflict(&pool, None).await;
    let err = wc_resolve(
        &pool,
        ResolveWorkflowConflictTransitionCmd {
            operator_instruction: Some("   ".into()),
            ..base_resolve_conflict_cmd(run_id, conflict.conflict_id.clone(), transition_id.into(), "operator confirmed one more implementation pass".into())
        },
    )
    .await
    .err()
    .expect("empty operator instruction must be rejected");
    assert!(err.to_string().contains("operator_instruction validation"), "unexpected error: {err}");
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!((stored_run.status, stored_run.current_state.as_deref()), (RunStatus::Blocked, Some(current_state_id)));
    assert!(retry_operator_instructions::list_by_run(&pool, run_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn proposal_017_conflict_instruction_requires_new_retry_stage() {
    let pool = test_pool().await;
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    let (current_state_id, target_state_id, transition_id) = ("review", "complete", "review__to__complete__0");
    seed_run_at(&pool, idea_id, run_id, RunStatus::Blocked, current_state_id).await;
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
        ..crate::test_records::test_transition_evaluation()
    };
    let conflict = wc_seed_conflict(&pool, run_id, current_state_id, candidate, WorkflowConflictStatus::OperatorConfirmationRequired).await;
    let err = wc_resolve(
        &pool,
        ResolveWorkflowConflictTransitionCmd {
            operator_instruction: Some("Apply one more refine instruction.".into()),
            ..base_resolve_conflict_cmd(run_id, conflict.conflict_id.clone(), transition_id.into(), "operator selected matched transition".into())
        },
    )
    .await
    .err()
    .expect("instruction must not be silently dropped");
    assert!(err.to_string().contains("requires a newly created retry stage"), "unexpected error: {err}");
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!((stored_run.status, stored_run.current_state.as_deref()), (RunStatus::Blocked, Some(current_state_id)));
}

#[tokio::test]
async fn proposal_017_operator_cannot_select_plain_not_matched_transition() {
    let pool = test_pool().await;
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    let current_state_id = "state_4_proposal_reviewed";
    let transition_id = "state_4_proposal_reviewed__to__state_6_implementation_approval__1";
    seed_run_at(&pool, idea_id, run_id, RunStatus::Blocked, current_state_id).await;
    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: current_state_id.into(),
        to_state_id: "state_6_implementation_approval".into(),
        condition_expression_id: Some("proposal_review_passed".into()),
        required_artifacts: vec!["proposal_review_summary".into()],
        source_artifact_ids: vec!["proposal_review_summary".into()],
        sanitized_diagnostic: Some("condition evaluated to false".into()),
        ..crate::test_records::test_transition_evaluation()
    };
    let conflict = wc_seed_conflict(&pool, run_id, current_state_id, candidate, WorkflowConflictStatus::OperatorConfirmationRequired).await;
    let error = wc_resolve(&pool, base_resolve_conflict_cmd(run_id, conflict.conflict_id.clone(), transition_id.into(), "try approving anyway".into()))
        .await
        .err()
        .expect("plain not_matched transitions must not be operator-selectable");
    assert!(error.to_string().contains("only loop-budget-exhausted not_matched candidates"), "unexpected error: {error}");
    assert_eq!(runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status, RunStatus::Blocked);
    assert!(workflow_conflicts::get_current_blocking_conflict(&pool, run_id).await.unwrap().is_some(), "failed selection must leave conflict blocking");
}

#[tokio::test]
async fn workflow_conflict_resolution_extends_loop_budget_atomically() {
    let pool = test_pool().await;
    let (idea_id, run_id, completed_stage_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let frozen = workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path()).unwrap();
    let mut workflow_snapshot: serde_json::Value = serde_json::from_str(&frozen.workflow_snapshot_json).unwrap();
    workflow_snapshot["variables"]["max_implementation_revision_cycles"] = serde_json::json!(2);

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.workflow_snapshot_json = Some(serde_json::to_string(&workflow_snapshot).unwrap());
    run.catalog_snapshot_json = Some(frozen.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_stage).await.unwrap();

    let transition_id = "state_9_implementation_reviewed__to__state_10_implementation_refined__1";
    let candidate = CandidateTransitionEvaluation {
        transition_id: transition_id.into(),
        from_state_id: "state_9_implementation_reviewed".into(),
        to_state_id: "state_10_implementation_refined".into(),
        condition_expression_id: Some("transition_condition_1".into()),
        required_artifacts: vec!["implementation_closeout_readiness_v1".into()],
        source_artifact_ids: vec!["implementation_closeout_readiness_v1".into()],
        sanitized_diagnostic: Some("implementation_review_summary.status=release_evidence_blocked requires refinement, but loop budget exhausted for implementation_revision_cycles: 2/2 iterations".into()),
        ..crate::test_records::test_transition_evaluation()
    };
    let mut conflict = make_workflow_conflict(run_id, "state_9_implementation_reviewed", candidate, WorkflowConflictStatus::Unresolved);
    conflict.conflict_fingerprint = domain::workflow_conflict::workflow_conflict_fingerprint(
        &run_id.to_string(),
        "state_9_implementation_reviewed",
        &conflict.reason,
        &conflict.candidate_transition_hash,
        &[],
    );
    conflict.stage_execution_id = Some(completed_stage_id.to_string());
    conflict.operator_label = "No declarative workflow transition matched".into();
    let conflict_id = conflict.conflict_id.clone();
    workflow_conflicts::upsert_conflict_by_fingerprint(&pool, &conflict).await.unwrap();

    wc_resolve(
        &pool,
        ResolveWorkflowConflictTransitionCmd {
            loop_budget_extension: Some(WorkflowLoopBudgetExtensionCmd {
                counter: "implementation_revision_cycles".into(),
                additional_cycles: 20,
                reason: "operator granted more implementation refinement budget".into(),
                target_conflict_id: Some(conflict_id.clone()),
            }),
            ..base_resolve_conflict_cmd(run_id, conflict_id.clone(), transition_id.into(), "grant 20 more cycles".into())
        },
    )
    .await
    .unwrap();

    let loaded = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(loaded.workflow_snapshot_json.as_deref().unwrap()).unwrap();
    assert_eq!(snapshot["variables"]["max_implementation_revision_cycles"], serde_json::json!(22), "operator extension should add 20 cycles to the frozen run-local budget");
    assert_eq!(loaded.current_state.as_deref(), Some("state_10_implementation_refined"));
    assert!(loaded.workflow_snapshot_hash.as_deref().is_some_and(|h| h.len() == 64), "snapshot hash must be recalculated after budget mutation");
    let resolution_json: String = pg_test_support::scalar!(&pool, "SELECT resolution_record_json FROM workflow_conflicts WHERE conflict_id = $1", &conflict_id);
    let resolution: serde_json::Value = serde_json::from_str(&resolution_json).unwrap();
    assert_eq!(resolution["loop_budget_extension"]["new_max"], serde_json::json!(22));
}

// ── P017 Phase B: Lead mediation integration tests ──────────────────────

#[tokio::test]
async fn p017_mediation_record_lifecycle() {
    use db::repos::lead_conflict_mediations as med_repo;
    use domain::mediation::LeadMediationStatus;

    let pool = test_pool().await;
    let now = Utc::now();
    wc_seed_mediation(&pool, "med-001", "run-001", "conflict-001", "fp-001", LeadMediationStatus::Pending, Some("Queued for lead mediation"), None, None, now).await;

    let found = wc_find_mediation(&pool, "med-001").await;
    assert_eq!((found.status, found.lead_agent_id.as_str()), (LeadMediationStatus::Pending, "lead_agent"));
    assert!(med_repo::find_active_for_conflict(&pool, "run-001", "fp-001").await.expect("find_active_for_conflict").is_some(), "should find active mediation");
    assert_eq!(med_repo::list_by_run(&pool, "run-001").await.expect("list_by_run").len(), 1);

    engine::mediation::settlement::MediationSettlementService::new(pool.clone()).settle_confirmed("med-001", now).await.expect("settle_confirmed");
    let settled = wc_find_mediation(&pool, "med-001").await;
    assert_eq!((settled.status, settled.settlement_result.as_deref()), (LeadMediationStatus::Settled, Some("confirmed_by_operator")));
    assert!(settled.settled_at.is_some());
    assert!(med_repo::find_active_for_conflict(&pool, "run-001", "fp-001").await.expect("find_active after settlement").is_none(), "settled mediation should not be active");
}

#[tokio::test]
async fn p017_mediation_cancel_run_cascade() {
    use domain::mediation::LeadMediationStatus;

    let pool = test_pool().await;
    let now = Utc::now();
    let run_id = wc_seed_idea_run(&pool).await;
    let mediation_id = "med-cancel-001";
    let agent_exec_id = wc_seed_mediation_exec(&pool, None, AgentStatus::Running, mediation_id, now, None).await;
    wc_seed_mediation(&pool, mediation_id, &run_id.to_string(), "conflict-cancel-001", "fp-cancel-001", LeadMediationStatus::Running, Some("Lead is mediating"), None, Some(agent_exec_id.to_string()), now).await;

    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("begin_settlement");
    assert_eq!(agent_executions::find_by_id(&pool, agent_exec_id).await.expect("find agent_execution").expect("agent_execution row").status, AgentStatus::Cancelled, "mediation-owned agent_execution must be cancelled");

    let m = wc_find_mediation(&pool, mediation_id).await;
    assert_eq!((m.status, m.settlement_result.as_deref(), m.recovery_action.as_deref()), (LeadMediationStatus::Canceled, Some("cancelled"), Some("run_cancelled")));
    assert!(m.settled_at.is_some(), "cancelled mediation must record settled_at");

    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("idempotent begin_settlement");
    assert_eq!(wc_find_mediation(&pool, mediation_id).await.status, LeadMediationStatus::Canceled, "second cancellation must not change terminal mediation");
}

#[tokio::test]
async fn p017_mediation_execution_fields_equivalence() {
    use domain::mediation::LeadMediationStatus;

    let pool = test_pool().await;
    let now = Utc::now();
    let run_id = wc_seed_idea_run(&pool).await;
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running)).await.expect("insert stage");
    let stage_exec = make_agent_execution(stage_id, AgentStatus::Running);
    let stage_exec_id = stage_exec.id;
    agent_executions::insert(&pool, &stage_exec).await.expect("insert stage exec");

    let mediation_id = "med-equiv-001";
    wc_seed_mediation(&pool, mediation_id, &run_id.to_string(), "conflict-equiv-001", "fp-equiv-001", LeadMediationStatus::Running, None, None, None, now).await;
    let med_exec_one_id = wc_seed_mediation_exec(&pool, Some(stage_id), AgentStatus::Failed, mediation_id, now, Some(now)).await;
    let med_exec_two_id = wc_seed_mediation_exec(&pool, Some(stage_id), AgentStatus::Running, mediation_id, now + chrono::Duration::seconds(1), None).await;

    // Property 1: direct identity via join columns.
    for (sql, bind_id, msg) in [
        ("SELECT run_id FROM stage_executions WHERE id = $1", stage_id.to_string(), "stage-owned exec: stage_executions.run_id must resolve to the owning run id"),
        ("SELECT run_id FROM lead_conflict_mediations WHERE id = $1", mediation_id.to_string(), "mediation-owned exec: lead_conflict_mediations.run_id must resolve to the owning run id"),
    ] {
        let resolved: String = sqlx::query_scalar(sql).bind(bind_id).fetch_one(&pool).await.expect("query owner run_id");
        assert_eq!(resolved, run_id.to_string(), "{msg}");
    }

    // Property 2: cancellation cascade visits both owner kinds.
    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("begin_settlement");
    for exec_id in [stage_exec_id, med_exec_two_id] {
        assert_eq!(agent_executions::find_by_id(&pool, exec_id).await.expect("find exec").expect("exec exists").status, AgentStatus::Cancelled, "running exec {exec_id} must be cancelled by the cascade");
    }
    let mediation_after = wc_find_mediation(&pool, mediation_id).await;
    assert_eq!(mediation_after.status, LeadMediationStatus::Canceled, "mediation must be cancelled in same transaction (REL-001 cross-link)");

    // Property 3: readback works for both owner kinds.
    let by_run_ids: std::collections::HashSet<_> = agent_executions::list_by_run(&pool, run_id).await.expect("list_by_run").into_iter().map(|e| e.id).collect();
    for exec_id in [stage_exec_id, med_exec_one_id, med_exec_two_id] {
        assert!(by_run_ids.contains(&exec_id), "list_by_run must include {exec_id} regardless of owner kind");
    }
    let by_mediation = agent_executions::list_by_mediation_id(&pool, mediation_id).await.expect("list_by_mediation_id");
    assert_eq!(by_mediation.len(), 2, "list_by_mediation_id must return only the mediation-owned rows");
    assert_eq!((by_mediation[0].id, by_mediation[1].id), (med_exec_one_id, med_exec_two_id), "ordered by started_at ASC");
    for exec in &by_mediation {
        assert_eq!(exec.lead_mediation_record_id.as_deref(), Some(mediation_id), "lead_mediation_record_id is the stable mediation_owner_token across attempts");
    }

    // Property 4: idempotency — second cancel is a no-op.
    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("idempotent cancel");
    let mediation_again = wc_find_mediation(&pool, mediation_id).await;
    assert_eq!((mediation_again.status, mediation_again.settled_at), (LeadMediationStatus::Canceled, mediation_after.settled_at));
}

#[tokio::test]
async fn p017_confirmation_lifecycle_and_expiry() {
    use db::repos::lead_mediation_confirmations as conf_repo;

    let pool = test_pool().await;
    let now = Utc::now();
    wc_seed_mediation(&pool, "med-002", "run-002", "conflict-002", "fp-002", domain::mediation::LeadMediationStatus::OperatorConfirmationRequired, Some("Awaiting operator confirmation"), Some("conf-002"), None, now).await;

    conf_repo::insert(&pool, &wc_confirmation("conf-002", "med-002", now, now + chrono::Duration::hours(1), Some("report://run-002/mediation/med-002"), "scope-002")).await.expect("insert confirmation");
    let pending = conf_repo::list_pending(&pool).await.expect("list_pending");
    assert_eq!((pending.len(), pending[0].id.as_str()), (1, "conf-002"));

    let mut tx = pool.begin().await.expect("begin tx");
    conf_repo::resolve_tx(&mut tx, "conf-002", "confirm", Some("Approved by operator"), "principal-001", now).await.expect("resolve confirmation");
    tx.commit().await.expect("commit");
    assert!(conf_repo::list_pending(&pool).await.expect("list_pending after resolve").is_empty(), "resolved should not be in pending");

    let past = now - chrono::Duration::hours(2);
    conf_repo::insert(&pool, &wc_confirmation("conf-expired", "med-002", past, past + chrono::Duration::minutes(30), None, "scope-expired")).await.expect("insert expired confirmation");
    let candidates = conf_repo::find_pending_past_deadline(&pool, now).await.expect("find_pending_past_deadline");
    assert_eq!((candidates.len(), candidates[0].id.as_str()), (1, "conf-expired"));

    let mut tx = pool.begin().await.expect("begin tx");
    assert_eq!(conf_repo::expire_one_tx(&mut tx, &candidates[0].id, now).await.expect("expire_one_tx"), 1, "should expire exactly one row");
    tx.commit().await.expect("commit");
    assert!(conf_repo::list_pending(&pool).await.expect("list_pending after expiry").is_empty(), "expired should not be in pending list");
}

#[test]
fn p017_lead_resolver_ambiguous_match_fails_closed() {
    use engine::mediation::lead_resolver::*;

    let entry = |lead_id: &str, contract_ref: &str| LeadResolverEntry {
        workflow_source_path: "workflows/a.yaml".into(),
        catalog_source_path: "agents/a.yaml".into(),
        lead_agent_id: lead_id.into(),
        lead_resolution_contract_ref: contract_ref.into(),
        mapping_owner: "test".into(),
        entry_attested_by: "test".into(),
        reviewed_at: "2026-04-24".into(),
        phase_c_removal_condition: "Phase C authoritative".into(),
    };
    let resolver = PhaseBLeadResolver::from_map(PhaseBLeadResolverMap {
        schema_version: "phase_b_lead_resolver_v1".into(),
        mapping_version: "1".into(),
        entries: vec![entry("lead_1", "contract_1"), entry("lead_2", "contract_2")],
        mapping_owner: "test".into(),
        entry_attestation_rule: "Test".into(),
        staleness_review_trigger: "30 days".into(),
        fail_closed_behavior: "Block".into(),
        upgrade_and_removal_criteria: "Phase C".into(),
    });
    match resolver.resolve("workflows/a.yaml", "agents/a.yaml") {
        LeadResolution::FailedClosed { reason } => assert!(reason.contains("Ambiguous"), "Expected ambiguous match failure, got: {reason}"),
        LeadResolution::Resolved { .. } => panic!("Should fail closed on ambiguous match"),
    }
}

#[test]
fn p017_phase_b_checked_in_lead_resolver_resolves_bundled_workflows() {
    use engine::mediation::lead_resolver::*;

    let resolver_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../docs/reference/workflow-conflict-evidence/phase-0-phase-b-lead-resolver.json");
    let resolver = PhaseBLeadResolver::load_from_file(&resolver_path.to_string_lossy()).expect("checked-in Phase B resolver loads");
    for workflow_path in ["examples/workflows/full-mvp-live.yaml", "examples/workflows/workflow.yaml"] {
        match resolver.resolve(workflow_path, "examples/agents/agents.yaml") {
            LeadResolution::Resolved { lead_agent_id, .. } => assert_eq!(lead_agent_id, "lead_orchestrator"),
            LeadResolution::FailedClosed { reason } => panic!("{workflow_path} should resolve exactly one lead: {reason}"),
        }
    }
}

#[test]
fn p017_conflict_status_terminal_or_operator_classification() {
    use WorkflowConflictStatus::*;
    assert!(!Unresolved.is_terminal_or_operator(), "Unresolved should be eligible for mediation");
    for status in [LeadMediationPending, OperatorConfirmationRequired, Resolved, Superseded, TerminalUnverifiable] {
        assert!(status.is_terminal_or_operator());
    }
}

#[tokio::test]
async fn p017_settlement_service_expire_path() {
    use domain::mediation::LeadMediationStatus;

    let pool = test_pool().await;
    let now = Utc::now();
    wc_seed_mediation(&pool, "med-expire", "run-expire", "conflict-expire", "fp-expire", LeadMediationStatus::OperatorConfirmationRequired, Some("Awaiting confirmation"), None, None, now).await;
    let outcome = engine::mediation::settlement::MediationSettlementService::new(pool.clone()).settle_expired("med-expire", now).await.expect("settle_expired");
    assert_eq!((outcome.settlement_result.as_str(), outcome.recovery_action.as_deref()), ("confirmation_deadline_expired", Some("clone_or_manual_fallback")));
    let settled = wc_find_mediation(&pool, "med-expire").await;
    assert_eq!(settled.status, LeadMediationStatus::TerminalUnverifiable);
    assert!(settled.settled_at.is_some());
}
