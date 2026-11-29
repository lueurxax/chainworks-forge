#[tokio::test]
async fn test_retry_stage_creates_missing_run_meta_root_before_new_attempt() {
    let pool = test_pool().await;

    let workspace = tempfile::tempdir().unwrap();
    let meta_root = ".chainworks/runs/retry-meta-root";
    let absolute_meta_root = workspace.path().join(meta_root);
    assert!(
        !absolute_meta_root.exists(),
        "test fixture must start with a missing run meta-root"
    );

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace.path().to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "flaky_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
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

    for child in ["", "artifacts", "context", "state", "summaries"] {
        let path = if child.is_empty() {
            absolute_meta_root.clone()
        } else {
            absolute_meta_root.join(child)
        };
        assert!(
            path.is_dir(),
            "RetryStage must recreate missing run meta-root directory {}",
            path.display()
        );
    }
}

#[tokio::test]
async fn test_retry_stage_legacy_discovery_override_validation_failure_leaves_no_journal() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "retry_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "retry_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: Some(LegacyBroadDiscoveryPolicy::WorkflowOptIn),
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("invalid legacy discovery override retry should fail before journaling"),
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("legacy_discovery_override_reason is required"),
        "unexpected retry validation error: {error}"
    );

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE command_type = 'RetryStage'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        journal_count, 0,
        "failed retry override validation must not leave a dangling command journal row"
    );

    let override_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM legacy_discovery_overrides")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_count, 0);
}

#[tokio::test]
async fn p082_retry_stage_rejects_stage_execution_uuid_stage_id_before_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 2;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: stage_execution_id.to_string(),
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
    {
        Ok(_) => panic!("stage_execution_uuid in stage_id must be rejected before mutation"),
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("wrong_identifier_kind"),
        "unexpected retry validation error: {error}"
    );
    assert!(
        error.contains("stage_execution_uuid"),
        "error must name the received identifier kind: {error}"
    );
    assert!(
        error.contains("stage_id 'implementation'"),
        "error must guide the operator to the logical stage_id: {error}"
    );

    let row = sqlx::query(
        r#"SELECT result_status, payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("wrong-kind retry rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "wrong-kind retry validation must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("wrong-kind RetryStage rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("workflow_stage_id")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!(["implementation"])
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stage_count, 1, "wrong-kind retry must not clone the stage");

    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "wrong-kind retry must not enqueue follow-up work"
    );
}

#[tokio::test]
async fn p082_retry_stage_rejects_stage_execution_uuid_agent_execution_id_before_mutation() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Failed);
    stage.stage_id = "audit".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let mut execution = make_agent_execution(stage_execution_id, AgentStatus::Failed);
    execution.agent_id = "audit_agent".into();
    let valid_agent_execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let error = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "audit".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(AgentExecutionId::from(stage_execution_id.inner())),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => {
            panic!("stage_execution_uuid in agent_execution_id must be rejected before mutation")
        }
        Err(error) => error.to_string(),
    };

    assert!(
        error.contains("wrong_identifier_kind"),
        "unexpected retry validation error: {error}"
    );
    assert!(
        error.contains("targeted retry field"),
        "error must identify the rejected targeted retry field: {error}"
    );
    assert!(
        error.contains("received stage_execution_uuid"),
        "error must name the received identifier kind: {error}"
    );
    assert!(
        error.contains("stage_id 'audit'"),
        "error must guide the operator to the logical stage_id: {error}"
    );

    let row = sqlx::query(
        r#"SELECT result_status, payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("wrong-kind targeted retry rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "wrong-kind targeted retry validation must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("wrong-kind targeted RetryStage rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!([valid_agent_execution_id.to_string()])
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stage_count, 1, "wrong-kind retry must not clone the stage");

    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "wrong-kind retry must not enqueue follow-up work"
    );
}

#[tokio::test]
async fn test_override_legacy_discovery_policy_rolls_back_journal_on_duplicate_failure() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Pending);
    stage.stage_id = "retry_stage".into();
    stage.attempt_number = 2;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let cmd = OverrideLegacyDiscoveryPolicyCmd {
        run_id,
        stage_id: "retry_stage".into(),
        target_stage_execution_id: stage_exec_id,
        target_attempt_number: 2,
        legacy_discovery_override_policy: LegacyBroadDiscoveryPolicy::WorkflowOptIn,
        legacy_discovery_override_reason: "legacy workflow fallback".into(),
    };

    handler
        .handle(
            Command::OverrideLegacyDiscoveryPolicy(cmd.clone()),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let duplicate = match handler
        .handle(
            Command::OverrideLegacyDiscoveryPolicy(cmd),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("duplicate legacy discovery override should fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        duplicate.contains("already exists"),
        "unexpected duplicate override error: {duplicate}"
    );

    let journal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE command_type = 'OverrideLegacyDiscoveryPolicy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        journal_count, 1,
        "failed duplicate override must not leave a dangling command journal row"
    );

    let override_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM legacy_discovery_overrides")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(override_count, 1);
}

#[tokio::test]
async fn test_retry_stage_targets_latest_matching_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let first_stage_exec_id = StageExecutionId::new();
    let latest_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Blocked))
        .await
        .unwrap();

    let mut first = make_stage(first_stage_exec_id, run_id, StageStatus::Failed);
    first.stage_id = "flaky_stage".into();
    first.attempt_number = 1;
    first.started_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    stages::insert(&pool, &first).await.unwrap();

    let mut latest = make_stage(latest_stage_exec_id, run_id, StageStatus::Failed);
    latest.stage_id = "flaky_stage".into();
    latest.attempt_number = 2;
    latest.started_at = chrono::Utc::now();
    stages::insert(&pool, &latest).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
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

    let first_after = stages::find_by_id(&pool, first_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    let latest_after = stages::find_by_id(&pool, latest_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_after.status, StageStatus::Failed);
    assert_eq!(latest_after.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        all_stages
            .iter()
            .any(|s| s.stage_id == "flaky_stage" && s.attempt_number == 3),
        "retry must create the next attempt after the latest matching stage"
    );
}

#[tokio::test]
async fn test_retry_stage_allows_completed_current_stage_when_run_is_blocked() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("blocked_stage".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    stage.stage_id = "blocked_stage".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "blocked_stage".into(),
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

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let new_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "blocked_stage" && s.attempt_number == 2)
        .expect("blocked completed current stage retry must create a new attempt");
    assert_eq!(new_stage.status, StageStatus::Pending);
}

#[tokio::test]
async fn test_retry_stage_supersedes_workflow_conflict_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();
    let current_state_id = "blocked_stage";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    stage.stage_id = current_state_id.into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let candidate = CandidateTransitionEvaluation {
        transition_id: "blocked_stage__to__next_stage__0".into(),
        from_state_id: current_state_id.into(),
        to_state_id: "next_stage".into(),
        condition_expression_id: Some("required_artifact_present".into()),
        result: CandidateTransitionResult::NotMatched,
        required_artifacts: vec!["audit_report_v1".into()],
        missing_artifacts: vec!["audit_report_v1".into()],
        missing_fields: Vec::new(),
        source_artifact_ids: Vec::new(),
        source_agent_execution_id: None,
        sanitized_diagnostic: Some("required artifact missing".into()),
    };
    let conflict = make_workflow_conflict(
        run_id,
        current_state_id,
        candidate,
        WorkflowConflictStatus::Unresolved,
    );
    let conflict_id = conflict.conflict_id.clone();
    let conflict_fingerprint = conflict.conflict_fingerprint.clone();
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
            conflict_fingerprint: Some(conflict_fingerprint),
            candidate_transition_hash: Some(candidate_hash),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: current_state_id.into(),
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

    let superseded = workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
        .await
        .unwrap();
    assert!(
        superseded.is_none(),
        "stage retry should supersede the stale blocking workflow conflict"
    );

    let cursor = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("retry must leave a non-blocking transition cursor");
    assert_eq!(cursor.cursor_status, "stage_retry_scheduled");
    assert_eq!(
        cursor.resume_policy, "continue_from_selected_transition",
        "startup recovery must not park a run on a superseded conflict after retry"
    );
    assert_eq!(cursor.conflict_id.as_deref(), Some(conflict_id.as_str()));
    assert_eq!(
        cursor.selected_next_state_id.as_deref(),
        Some(current_state_id)
    );
}

#[tokio::test]
async fn test_retry_stage_with_agent_execution_id_schedules_single_invoke_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.completed_at = Some(Utc::now());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:4");
    let now = Utc::now();
    escalation::insert_ledger(
        &pool,
        &domain::escalation::EscalationLedger {
            id: "ledger-targeted-retry".into(),
            run_id,
            stage_id: "review".into(),
            stage_execution_id: Some(old_stage_exec_id.to_string()),
            agent_id: "lead_orchestrator".into(),
            policy_id: "proposal-review-escalation".into(),
            policy_hash: "policy-hash".into(),
            status_raw: "active".into(),
            current_tier_id: Some("claude_fallback".into()),
            current_tier_kind_raw: Some("backend_profile".into()),
            chain_attempt_index: 1,
            trigger_raw: Some("stale_no_output".into()),
            created_at: now,
            updated_at: now,
            ..crate::test_records::escalation_ledger()
        },
    )
    .await
    .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "aggregate_proposal_reviews",
                "agent_id": "lead_orchestrator",
                "provider": "claude",
                "model": "opus",
                "task_index": 4,
                "total_tasks": 5,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "orchestration_loop",
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string(),
                    "artifact_claim_key": {
                        "run_id": run_id.to_string(),
                        "stage_execution_id": old_stage_exec_id.to_string(),
                        "agent_execution_id": failed_lead_id.to_string(),
                        "source_work_item_id": source_work_item_id
                    },
                    "session_policy_decision": {}
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| stage.stage_id == "review" && stage.attempt_number == 2)
        .expect("targeted retry stage should be created");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:lead_orchestrator")
    );

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Running);

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    let queue_summaries = scheduler::list_queue_summaries_by_run(&pool, &run_id.to_string())
        .await
        .expect("targeted retry must refresh its scheduler read model atomically");
    assert!(
        queue_summaries.iter().any(|summary| {
            summary.queued_count == 1
                && summary.stage_execution_id.as_deref() == Some(&retry_stage.id.to_string())
        }),
        "targeted retry must publish a schedulable pending InvokeAgent item"
    );
    let payload: serde_json::Value = serde_json::from_str(&retry_invokes[0].payload_json).unwrap();
    assert_eq!(
        payload["stage_execution_id"],
        serde_json::json!(retry_stage.id.to_string())
    );
    assert_eq!(
        payload["target_stage_execution_id"],
        serde_json::json!(retry_stage.id.to_string())
    );
    assert!(payload.get("p058_claimed").is_none());
    assert!(payload.get("source_stage_execution_id").is_none());
    assert!(payload.get("source_agent_execution_id").is_none());
    assert!(payload.get("source_work_item_id").is_none());
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_lead_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_stage_execution_id"),
        Some(&serde_json::json!(old_stage_exec_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/ledger_id"),
        Some(&serde_json::json!("ledger-targeted-retry"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/tier_id"),
        Some(&serde_json::json!("claude_fallback"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/escalation/trigger_raw"),
        Some(&serde_json::json!("stale_no_output"))
    );
}

#[tokio::test]
async fn test_retry_stage_on_blocked_implementation_review_targets_single_failed_agent_by_default()
{
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "state_9_implementation_reviewed".into();
    old_stage.label = "Implementation Review".into();
    old_stage.attempt_number = 3;
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut successful_security = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
    successful_security.agent_id = "security_checker".into();
    successful_security.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &successful_security)
        .await
        .unwrap();

    let mut successful_docs = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
    successful_docs.agent_id = "docs_guardian".into();
    successful_docs.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &successful_docs)
        .await
        .unwrap();

    let mut failed_auditor = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_auditor.agent_id = "proposal_implementation_auditor".into();
    failed_auditor.provider = "codex_acp".into();
    failed_auditor.completed_at = Some(Utc::now());
    let failed_auditor_id = failed_auditor.id;
    agent_executions::insert(&pool, &failed_auditor)
        .await
        .unwrap();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts {
            agent_execution_id: failed_auditor_id,
            failure_kind: Some(AgentFailureKind::ProviderTimeout),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(failed_auditor_id, Utc::now())
        },
    )
    .await
    .unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:2");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_9_implementation_reviewed",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "audit_implementation",
                "agent_id": "proposal_implementation_auditor",
                "provider": "codex_acp",
                "model": "gpt-5.6",
                "task_index": 2,
                "total_tasks": 4,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_auditor_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_9_implementation_reviewed".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_9_implementation_reviewed".into(),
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

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| {
            stage.stage_id == "state_9_implementation_reviewed" && stage.attempt_number == 4
        })
        .expect("implicit targeted retry should create the next implementation review attempt");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:proposal_implementation_auditor")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(
        pending_items.len(),
        1,
        "default retry should enqueue only the failed review agent"
    );
    assert_eq!(
        pending_items[0].kind,
        db::work_item::WorkItemKind::InvokeAgent
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(
        payload["agent_id"],
        serde_json::json!("proposal_implementation_auditor")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_auditor_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );

    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "state_9_implementation_reviewed",
    )
    .await
    .unwrap()
    .expect("implicit targeted retry should create a targeted retry authority");
    assert_eq!(
        authority.entry_kind,
        RetryAuthorityEntryKind::TargetedAgentRetry
    );
    assert_eq!(
        authority.source_agent_execution_id.as_deref(),
        Some(failed_auditor_id.to_string().as_str())
    );
}

#[tokio::test]
async fn test_retry_stage_on_blocked_review_stage_retries_only_failed_reviewer() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("state_9_implementation_reviewed".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Blocked);
    old_stage.stage_id = "state_9_implementation_reviewed".into();
    old_stage.label = "Implementation Review".into();
    old_stage.attempt_number = 7;
    stages::insert(&pool, &old_stage).await.unwrap();

    for agent_id in ["security_checker", "docs_guardian"] {
        let mut completed = make_agent_execution(old_stage_exec_id, AgentStatus::Completed);
        completed.agent_id = agent_id.into();
        completed.completed_at = Some(Utc::now());
        agent_executions::insert(&pool, &completed).await.unwrap();
    }

    let mut failed_prepush = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_prepush.agent_id = "prepush_code_reviewer".into();
    failed_prepush.provider = "codex_acp".into();
    failed_prepush.completed_at = Some(Utc::now());
    let failed_prepush_id = failed_prepush.id;
    agent_executions::insert(&pool, &failed_prepush)
        .await
        .unwrap();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts {
            agent_execution_id: failed_prepush_id,
            failure_kind: Some(AgentFailureKind::ProviderTimeout),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(failed_prepush_id, Utc::now())
        },
    )
    .await
    .unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:3");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_9_implementation_reviewed",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "prepush_review",
                "agent_id": "prepush_code_reviewer",
                "provider": "codex_acp",
                "model": "gpt-5.6",
                "output_contract": "prepush_review_v1",
                "task_index": 3,
                "total_tasks": 4,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_prepush_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("state_9_implementation_reviewed".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "state_9_implementation_reviewed".into(),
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

    let retry_stage = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|stage| {
            stage.stage_id == "state_9_implementation_reviewed" && stage.attempt_number == 8
        })
        .expect("blocked review should create targeted retry stage");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:prepush_code_reviewer")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(
        pending_items.len(),
        1,
        "blocked review retry must preserve successful reviewers and enqueue only failed reviewer"
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(
        payload["agent_id"],
        serde_json::json!("prepush_code_reviewer")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_prepush_id.to_string()))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/source_work_item_id"),
        Some(&serde_json::json!(source_work_item_id))
    );
}

#[tokio::test]
async fn test_retry_stage_with_dead_target_generation_keeps_targeted_retry() {
    use acp::AcpRuntimeManager;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Completed);
    old_stage.stage_id = "review".into();
    stages::insert(&pool, &old_stage).await.unwrap();

    let mut failed_lead = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    failed_lead.agent_id = "lead_orchestrator".into();
    failed_lead.completed_at = Some(Utc::now());
    failed_lead.session_generation_id = Some("dead-generation".into());
    let failed_lead_id = failed_lead.id;
    agent_executions::insert(&pool, &failed_lead).await.unwrap();

    let source_work_item_id = format!("p058-invoke:{old_stage_exec_id}:4");
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review",
                "stage_execution_id": old_stage_exec_id.to_string(),
                "task_name": "aggregate_proposal_reviews",
                "agent_id": "lead_orchestrator",
                "provider": "claude",
                "model": "opus",
                "task_index": 4,
                "total_tasks": 5,
                "declared_outputs": [],
                "p058_claimed": {
                    "agent_execution_id": failed_lead_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("review".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let handler = Arc::new(CommandHandler::new_with_acp(
        pool.clone(),
        events,
        work_queue,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
    ));
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(failed_lead_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|stage| stage.stage_id == "review" && stage.attempt_number == 2)
        .expect("targeted retry stage should be created");
    assert_eq!(retry_stage.status, StageStatus::Running);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("operator_targeted_retry:lead_orchestrator")
    );

    let pending_items = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
        .collect::<Vec<_>>();
    assert_eq!(pending_items.len(), 1);
    assert_eq!(
        pending_items[0].kind,
        db::work_item::WorkItemKind::InvokeAgent
    );
    assert!(
        pending_items[0].id.starts_with("p058-targeted-retry:"),
        "dead source generation must create a fresh targeted retry from persisted payload"
    );
    let payload: serde_json::Value = serde_json::from_str(&pending_items[0].payload_json).unwrap();
    assert_eq!(payload["agent_id"], serde_json::json!("lead_orchestrator"));
    assert_eq!(
        payload.pointer("/targeted_retry/source_agent_execution_id"),
        Some(&serde_json::json!(failed_lead_id.to_string()))
    );
}

struct TargetedRetryCase {
    stage_id: &'static str,
    agent_id: &'static str,
    execution_provider: &'static str,
    model: &'static str,
    failure_kind: Option<AgentFailureKind>,
    work_item_id: fn(StageExecutionId) -> String,
    workflow_snapshot: Option<serde_json::Value>,
    catalog_snapshot: serde_json::Value,
    invoke_payload: serde_json::Value,
}

async fn replay_targeted_retry(mut case: TargetedRetryCase) -> serde_json::Value {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(case.stage_id.into());
    let workflow_snapshot = case.workflow_snapshot.unwrap_or_else(|| {
        // Keep the scaffolding lead separate from the agent whose retry binding is under test.
        let agents = case
            .catalog_snapshot
            .as_object_mut()
            .expect("fixture catalog object")
            .entry("agents")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .expect("fixture agent list");
        agents.push(serde_json::json!({
            "id": "fixture_lead",
            "system_role": "lead",
            "backend_profile": case.invoke_payload["backend_profile_id"],
            "permission_profile": "lead",
            "lead_resolution_contract": "lead_resolution"
        }));
        case.catalog_snapshot["permission_profiles"] = serde_json::json!({"lead": {}});
        case.catalog_snapshot["contracts"] =
            serde_json::json!({"lead_resolution": {"format": "json"}});
        serde_json::json!({
            "workflow": {"id": "targeted_retry_fixture"},
            "initial_state": case.stage_id,
            "states": {
                (case.stage_id): {"label": "Targeted retry", "owner": "fixture_lead", "type": "end"}
            }
        })
    });
    let workflow_json = workflow_snapshot.to_string();
    let catalog_json = case.catalog_snapshot.to_string();
    run.workflow_snapshot_hash = Some(sha256_hex(&workflow_json));
    run.catalog_snapshot_hash = Some(sha256_hex(&catalog_json));
    run.workflow_snapshot_json = Some(workflow_json);
    run.catalog_snapshot_json = Some(catalog_json);
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Failed);
    stage.stage_id = case.stage_id.into();
    stages::insert(&pool, &stage).await.unwrap();

    let mut execution = make_agent_execution(stage_execution_id, AgentStatus::Failed);
    execution.agent_id = case.agent_id.into();
    execution.provider = case.execution_provider.into();
    execution.model = Some(case.model.into());
    execution.completed_at = Some(Utc::now());
    let execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();
    if let Some(failure_kind) = case.failure_kind {
        let facts = AgentExecutionRuntimeFacts {
            failure_kind: Some(failure_kind),
            output_settlement: AgentOutputSettlement::MissingRequiredOutputs,
            ..AgentExecutionRuntimeFacts::defaults_for(execution_id, Utc::now())
        };
        agent_execution_runtime_facts::upsert(&pool, &facts)
            .await
            .unwrap();
    }

    let payload = &mut case.invoke_payload;
    payload["run_id"] = serde_json::json!(run_id.to_string());
    payload["stage_id"] = serde_json::json!(case.stage_id);
    payload["stage_execution_id"] = serde_json::json!(stage_execution_id.to_string());
    payload["agent_id"] = serde_json::json!(case.agent_id);
    payload["model"] = serde_json::json!(case.model);
    payload["declared_outputs"] = serde_json::json!([]);
    payload["p058_claimed"] = serde_json::json!({ "agent_execution_id": execution_id.to_string() });
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: (case.work_item_id)(stage_execution_id),
            kind: WorkItemKind::InvokeAgent,
            payload_json: payload.to_string(),
            status: WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some(case.stage_id.into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    make_command_handler(pool.clone())
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: case.stage_id.into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(execution_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let retry_invokes: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == WorkItemKind::InvokeAgent && item.status == WorkItemStatus::Pending
        })
        .collect();
    assert_eq!(retry_invokes.len(), 1);
    serde_json::from_str(&retry_invokes[0].payload_json).unwrap()
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_gemini_proposal_reviewer_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "proposal_reviewer_macos",
        execution_provider: "gemini_acp",
        model: "gemini-3.1-pro-preview",
        failure_kind: None,
        work_item_id: |stage_execution_id| format!("p060-dynamic:{stage_execution_id}:plan:3"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "gemini_review_pro": {
                    "provider": "gemini_acp",
                    "model": "gemini-3.1-pro-preview",
                    "effort": "medium",
                    "max_turns": 12
                },
                "claude_design_medium": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "medium",
                    "max_turns": 12
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "gemini",
            "backend_profile_id": "gemini_review_pro",
            "effort": "medium",
            "max_turns": 12,
            "output_contract": "proposal_review_v1",
            "targeted_retry": {
                "provider_fallback": {
                    "from_provider": "claude_acp",
                    "to_provider": "codex_acp",
                    "from_backend_profile_id": "claude_product_high",
                    "to_backend_profile_id": "codex_architect_high"
                }
            },
        }),
    })
    .await;

    assert_eq!(
        payload["agent_id"],
        serde_json::json!("proposal_reviewer_macos")
    );
    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_design_medium")
    );
    assert_eq!(payload["model"], serde_json::json!("opus"));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/to_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("gemini"))
    );
}

#[tokio::test]
async fn test_targeted_retry_uses_current_catalog_binding_when_agent_profile_changed() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "lead_orchestrator",
        execution_provider: "junie",
        model: "junie-default",
        failure_kind: None,
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:0"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "agents": [
                {
                    "id": "lead_orchestrator",
                    "backend_profile": "gemini_reasoning_pro_high"
                }
            ],
            "backend_profiles": {
                "junie_orchestrator_acp": {
                    "provider": "junie",
                    "model": "junie-default",
                    "effort": "medium",
                    "max_turns": 16
                },
                "gemini_reasoning_pro_high": {
                    "provider": "gemini_acp",
                    "model": "gemini-3.1-pro-preview",
                    "effort": "high",
                    "max_turns": 16,
                    "temperature": 0.1
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "junie",
            "backend_profile_id": "junie_orchestrator_acp",
            "effort": "medium",
            "max_turns": 16,
            "task_outputs": ["proposal_review_summary"],
        }),
    })
    .await;

    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("gemini_reasoning_pro_high")
    );
    assert_eq!(payload["provider"], serde_json::json!("gemini_acp"));
    assert_eq!(
        payload["model"],
        serde_json::json!("gemini-3.1-pro-preview")
    );
    assert_eq!(payload["effort"], serde_json::json!("high"));
    assert_eq!(payload["temperature"], serde_json::json!(0.1));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/reason"),
        Some(&serde_json::json!("current_catalog_binding_changed"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_gemini_docs_guardian_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "docs_guardian",
        execution_provider: "gemini_acp",
        model: "gemini-3.6-flash",
        failure_kind: Some(AgentFailureKind::ProviderTimeout),
        work_item_id: |stage_execution_id| format!("docs-guardian:{stage_execution_id}:attempt:1"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "gemini_docs_flash": {
                    "provider": "gemini_acp",
                    "model": "gemini-3.6-flash",
                    "effort": "medium",
                    "max_turns": 12
                },
                "claude_docs_medium": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "medium",
                    "max_turns": 12
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "gemini",
            "backend_profile_id": "gemini_docs_flash",
            "effort": "medium",
            "max_turns": 12,
            "output_contract": "docs_report_v1",
        }),
    })
    .await;

    assert_eq!(payload["agent_id"], serde_json::json!("docs_guardian"));
    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_docs_medium")
    );
    assert_eq!(payload["model"], serde_json::json!("opus"));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/to_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("gemini"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_security_checker_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "state_9_implementation_reviewed",
        agent_id: "security_checker",
        execution_provider: "claude_acp",
        model: "opus",
        failure_kind: Some(AgentFailureKind::MissingRequiredOutputs),
        work_item_id: |stage_execution_id| {
            format!("security-checker:{stage_execution_id}:attempt:1")
        },
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "claude_security_high": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 16
                },
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "claude_acp",
            "backend_profile_id": "claude_security_high",
            "effort": "high",
            "max_turns": 16,
            "output_contract": "security_report_v1",
            "task_outputs": ["security_report"],
        }),
    })
    .await;

    assert_eq!(payload["agent_id"], serde_json::json!("security_checker"));
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_architect_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_quota_proposal_reviewer_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "proposal_reviewer_product_owner",
        execution_provider: "claude",
        model: "opus",
        failure_kind: Some(AgentFailureKind::ProviderQuota),
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:0"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "claude_product_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 14
                },
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "claude",
            "backend_profile_id": "claude_product_high",
            "effort": "high",
            "max_turns": 14,
            "output_contract": "proposal_review_v1",
        }),
    })
    .await;

    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_architect_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_junie_code_writer_quota_to_sonnet() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "state_10_implementation_refined",
        agent_id: "code_writer",
        execution_provider: "junie",
        model: "junie-default",
        failure_kind: Some(AgentFailureKind::ProviderQuota),
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:0"),
        workflow_snapshot: Some(serde_json::json!({
            "workflow": {"id": "frozen_junie"},
            "initial_state": "state_10_implementation_refined",
            "states": {
                "state_10_implementation_refined": {
                    "label": "Implementation refined", "owner": "code_writer", "type": "end"
                }
            }
        })),
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "junie_code_editor_acp": {
                    "provider": "junie", "model": "junie-default", "effort": "high", "max_turns": 24
                },
                "claude_builder_high": {
                    "provider": "claude_acp", "model": "sonnet", "effort": "high",
                    "max_turns": 24, "temperature": 0.1
                }
            },
            "permission_profiles": {"lead": {}},
            "contracts": {"lead_resolution": {"format": "json"}},
            "agents": [
                {"id": "code_writer", "backend_profile": "junie_code_editor_acp"},
                {"id": "lead", "system_role": "lead", "backend_profile": "claude_builder_high",
                 "permission_profile": "lead", "lead_resolution_contract": "lead_resolution"}
            ]
        }),
        invoke_payload: serde_json::json!({
            "provider": "junie",
            "backend_profile_id": "junie_code_editor_acp",
            "effort": "high",
            "max_turns": 24,
            "output_contract": "implementation_self_assessment_v2",
            "task_outputs": [
                "implementation_progress",
                "implementation_self_assessment",
                "changed_files_manifest",
                "tests_result"
            ],
        }),
    })
    .await;

    assert_eq!(payload["agent_id"], serde_json::json!("code_writer"));
    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_builder_high")
    );
    assert_eq!(payload["model"], serde_json::json!("sonnet"));
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("junie"))
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/to_provider"),
        Some(&serde_json::json!("claude_acp"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_codex_timeout_proposal_reviewer_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "proposal_reviewer_reliability",
        execution_provider: "codex_acp",
        model: "gpt-5.6",
        failure_kind: Some(AgentFailureKind::ProviderTimeout),
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:0"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "codex_architect_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 16
                },
                "claude_product_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 14
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "provider": "codex_acp",
            "backend_profile_id": "codex_architect_high",
            "effort": "xhigh",
            "max_turns": 16,
            "output_contract": "proposal_review_v1",
        }),
    })
    .await;

    assert_eq!(payload["provider"], serde_json::json!("claude"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_product_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("codex_acp"))
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_codex_timeout_proposal_writer_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "refine",
        agent_id: "proposal_writer",
        execution_provider: "codex_acp",
        model: "gpt-5.6",
        failure_kind: Some(AgentFailureKind::ProviderTimeout),
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:0"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "codex_writer_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "high",
                    "max_turns": 18
                },
                "claude_writer_high": {
                    "provider": "claude_acp",
                    "model": "opus",
                    "effort": "high",
                    "max_turns": 18
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "task_name": "refine_proposal",
            "task_outputs": [
                "proposal_current",
                "proposal_revision_summary",
                "proposal_feedback_coverage"
            ],
            "provider": "codex_acp",
            "backend_profile_id": "codex_writer_high",
            "effort": "high",
            "max_turns": 18,
        }),
    })
    .await;

    assert_eq!(payload["provider"], serde_json::json!("claude_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("claude_writer_high")
    );
}

#[tokio::test]
async fn test_targeted_retry_falls_back_from_claude_quota_proposal_aggregation_backend() {
    let payload = replay_targeted_retry(TargetedRetryCase {
        stage_id: "review",
        agent_id: "lead_orchestrator",
        execution_provider: "claude",
        model: "opus",
        failure_kind: Some(AgentFailureKind::ProviderQuota),
        work_item_id: |stage_execution_id| format!("p058-invoke:{stage_execution_id}:5"),
        workflow_snapshot: None,
        catalog_snapshot: serde_json::json!({
            "backend_profiles": {
                "claude_orchestrator_high": {
                    "provider": "claude",
                    "model": "opus",
                    "effort": "xhigh",
                    "max_turns": 18
                },
                "codex_writer_high": {
                    "provider": "codex_acp",
                    "model": "gpt-5.6",
                    "effort": "xhigh",
                    "max_turns": 18
                }
            }
        }),
        invoke_payload: serde_json::json!({
            "task_name": "aggregate_proposal_reviews",
            "task_outputs": [
                "proposal_review_summary",
                "review_corpus_bundle_v2",
                "score_lift_backlog"
            ],
            "provider": "claude",
            "backend_profile_id": "claude_orchestrator_high",
            "effort": "xhigh",
            "max_turns": 18,
        }),
    })
    .await;

    assert_eq!(payload["agent_id"], serde_json::json!("lead_orchestrator"));
    assert_eq!(payload["provider"], serde_json::json!("codex_acp"));
    assert_eq!(
        payload["backend_profile_id"],
        serde_json::json!("codex_writer_high")
    );
    assert_eq!(
        payload.pointer("/targeted_retry/provider_fallback/from_provider"),
        Some(&serde_json::json!("claude"))
    );
}

#[tokio::test]
async fn test_advance_run_rebuilds_projection_after_blocking_run() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_4_proposal_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut failed_stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    failed_stage.stage_id = "state_4_proposal_reviewed".into();
    failed_stage.label = "Proposal reviewed".into();
    stages::insert(&pool, &failed_stage).await.unwrap();

    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();
    let initial_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("initial run-state projection");
    assert_eq!(initial_projection.run_state_json["status"], "running");

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::AdvanceRun,
            Some(run_id),
            Some("state_4_proposal_reviewed".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_4_proposal_reviewed"
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let blocked_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(blocked_run.status, RunStatus::Blocked);

    let refreshed_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("refreshed run-state projection");
    assert_eq!(
        refreshed_projection.run_state_json["status"], "blocked",
        "executor-driven AdvanceRun must keep projection status in parity with canonical runs.status"
    );
}

#[tokio::test]
async fn test_retry_stage_rejects_active_latest_attempt() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut failed = make_stage(StageExecutionId::new(), run_id, StageStatus::Failed);
    failed.stage_id = "flaky_stage".into();
    failed.attempt_number = 1;
    failed.started_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    stages::insert(&pool, &failed).await.unwrap();

    let mut running = make_stage(StageExecutionId::new(), run_id, StageStatus::Running);
    running.stage_id = "flaky_stage".into();
    running.attempt_number = 2;
    running.started_at = chrono::Utc::now();
    stages::insert(&pool, &running).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    assert!(
        result.is_err(),
        "retry must reject while the latest stage attempt is still active"
    );
}

#[tokio::test]
async fn retry_stage_rejects_cancelled_run_even_when_stage_is_blocked() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut blocked = make_stage(StageExecutionId::new(), run_id, StageStatus::Blocked);
    blocked.stage_id = "flaky_stage".into();
    blocked.attempt_number = 1;
    stages::insert(&pool, &blocked).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: true,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("cancelled run retry must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("cannot be retried"),
        "unexpected error: {err}"
    );
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        stages_after.len(),
        1,
        "rejected retry must not create a new stage attempt"
    );
    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    assert!(stored_run.cancellation_settled_at.is_some());
}

#[tokio::test]
async fn retry_stage_targeted_rejects_settled_cancelled_run_even_when_status_regressed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let agent_id = AgentExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut blocked = make_stage(stage_id, run_id, StageStatus::Blocked);
    blocked.stage_id = "flaky_stage".into();
    blocked.attempt_number = 1;
    stages::insert(&pool, &blocked).await.unwrap();

    let mut agent = make_agent_execution(stage_id, AgentStatus::Failed);
    agent.id = agent_id;
    agent.agent_id = "proposal_implementation_auditor".into();
    agent_executions::insert(&pool, &agent).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "flaky_stage".into(),
                consume_quota_budget_now: true,
                agent_execution_id: Some(agent_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("targeted retry must reject settled cancelled run"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("cannot be retried"),
        "unexpected error: {err}"
    );
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        stages_after.len(),
        1,
        "rejected targeted retry must not create a new stage attempt"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work_items.is_empty(),
        "rejected targeted retry must not enqueue work items: {work_items:?}"
    );
}

#[tokio::test]
async fn retry_run_rejects_settled_cancelled_run_even_when_status_regressed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryRun(domain::commands::RetryRunCmd {
                run_id,
                request_id: uuid::Uuid::new_v4().to_string(),
            }),
            CallerContext::test_fixture(),
        )
        .await;

    let err = match result {
        Ok(_) => panic!("settled cancelled run retry must be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("RUN_NOT_RETRIABLE"),
        "unexpected error: {err}"
    );
    let queued_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM work_items WHERE run_id = ?1 AND kind = 'advance_run'",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        queued_count, 0,
        "rejected run retry must not enqueue advance_run"
    );
}
