// ---------------------------------------------------------------------------
// Recovery parity harness (P027)
// Proves daemon RecoveryService matches app-side ResumeManager semantics:
// stages stuck in Running after a crash must become Blocked.
// ---------------------------------------------------------------------------

/// RecoveryService must mark stuck-Running stages as Blocked and re-enqueue
/// AdvanceRun, mirroring Swift ResumeManager.normalizeInterruptedRunsForManualResume.
#[tokio::test]
async fn steward_drift_tests_startup_repair_clears_stuck_running_stage_and_marks_drift() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();
    agent_executions::insert(&pool, &make_agent_execution(stage_id, AgentStatus::Running))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(
        summary.runs_inspected, 1,
        "one active run must be inspected"
    );
    assert_eq!(summary.runs_repaired, 1, "stuck run must be repaired");
    assert!(
        summary.work_items_requeued >= 1,
        "at least one AdvanceRun must be re-enqueued"
    );

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Blocked,
        "stage stuck in Running must become Blocked after startup repair"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_some(),
        "startup recovery drift classification must persist run-owned drift timestamp"
    );
    let drift_details: serde_json::Value =
        serde_json::from_str(&repaired_run.drift_details_json.unwrap()).unwrap();
    assert_eq!(drift_details["source"], "startup_repair");
    assert_eq!(drift_details["reason"], "stage_stuck_running");
}

/// A Running stage that has no agent executions is a resumable start edge, not
/// an abandoned provider invocation. Startup recovery should kick the
/// orchestrator instead of making the operator retry the stage manually.
#[tokio::test]
async fn startup_repair_kickstarts_empty_running_stage_without_blocking() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Running,
        "empty running stage must remain running for orchestrator kickstart"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_none(),
        "empty running stage kickstart should not classify run as drifted"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(work_items.iter().any(|item| {
        item.kind == db::work_item::WorkItemKind::AdvanceRun
            && item
                .payload_json
                .contains("startup_empty_running_stage_kickstart")
    }));

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending kickstart AdvanceRun must make startup repair idempotent"
    );
}

/// A Running stage whose provider executions are already terminal is not an
/// abandoned live provider invocation. Startup recovery should let AdvanceRun
/// settle the stage instead of forcing an operator retry hold.
#[tokio::test]
async fn startup_repair_kickstarts_terminal_running_stage_without_blocking() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();
    let mut execution = make_agent_execution(stage_id, AgentStatus::Completed);
    execution.completed_at = Some(Utc::now());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);

    let repaired_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        repaired_stage.status,
        StageStatus::Running,
        "terminal running stage must remain running for AdvanceRun settlement"
    );
    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert!(
        repaired_run.drift_detected_at.is_none(),
        "terminal running stage kickstart should not classify run as drifted"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(work_items.iter().any(|item| {
        item.kind == db::work_item::WorkItemKind::AdvanceRun
            && item
                .payload_json
                .contains("startup_terminal_running_stage_kickstart")
            && item.payload_json.contains(&stage_id.to_string())
    }));

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending terminal-stage kickstart AdvanceRun must make startup repair idempotent"
    );
}

#[tokio::test]
async fn startup_repair_enqueues_blocked_stage_catchup_when_terminal_work_is_stranded() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let current_state_id = "state_review";

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some(current_state_id.into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Blocked);
    stage.stage_id = current_state_id.into();
    stage.validation_failure_json = None;
    stages::insert(&pool, &stage).await.unwrap();

    let mut completed = make_agent_execution(stage_id, AgentStatus::Completed);
    completed.completed_at = Some(Utc::now());
    completed.agent_id = "docs_guardian".into();
    agent_executions::insert(&pool, &completed).await.unwrap();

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
            conflict_id: Some("conflict-fixture".into()),
            conflict_fingerprint: Some("conflict-fixture".into()),
            candidate_transition_hash: Some("candidate-fixture".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let catchup = items
        .iter()
        .find(|item| {
            item.kind == WorkItemKind::AdvanceRun
                && item.payload_json.contains("startup_blocked_stage_catchup")
        })
        .expect("startup recovery must enqueue blocked-stage catchup");
    let payload: serde_json::Value = serde_json::from_str(&catchup.payload_json).unwrap();
    assert_eq!(payload["target_stage_execution_id"], stage_id.to_string());

    let second = recovery.run_startup_repair().await.unwrap();
    assert_eq!(
        second.work_items_requeued, 0,
        "pending blocked-stage catchup must make startup repair idempotent"
    );
}

#[tokio::test]
async fn proposal_087_projection_cache_rebuilds_after_restart() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    let continuation_agent = make_agent_execution(stage_id, AgentStatus::Completed);
    let continuation_agent_id = continuation_agent.id;
    agent_executions::insert(&pool, &continuation_agent)
        .await
        .unwrap();

    for suffix in ["a", "b"] {
        artifacts::insert(
            &pool,
            &Artifact {
                id: ArtifactId::new(),
                run_id,
                stage_id: "stage_test".into(),
                agent_id: "worker".into(),
                name: "duplicate-output".into(),
                contract_id: "duplicate-output-v1".into(),
                format: ArtifactFormat::Json,
                file_path: format!("/tmp/p087-restart-{suffix}.json"),
                checksum_sha256: None,
                size_bytes: Some(2),
                provider: "test".into(),
                model: None,
                created_at: Utc::now(),
                is_pinned: false,
                report_kind: None,
                report_version: None,
                agent_execution_id: None,
            },
        )
        .await
        .unwrap();
    }

    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO side_effects
           (id, run_id, stage_execution_id, effect_kind, target_key, idempotency_key,
            request_fingerprint, status, created_at, updated_at)
           VALUES (?1, ?2, ?3, 'git_commit', 'p087-restart-target', ?4,
                   'sha256:p087-restart', 'prepared', ?5, ?5)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(run_id.to_string())
    .bind(stage_id.to_string())
    .bind(format!("p087-restart-{}", uuid::Uuid::new_v4()))
    .bind(&now)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO agent_work_continuations
           (id, run_id, stage_execution_id, agent_execution_id,
            mode, trigger_kind, status, idempotency_scope, idempotency_key,
            request_fingerprint_sha256, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4,
                   'live_handle_continuation', 'operator_mcp', 'queued',
                   'p087-runtime-health-test', ?5,
                   'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                   ?6, ?6)"#,
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(run_id.to_string())
    .bind(stage_id.to_string())
    .bind(continuation_agent_id.to_string())
    .bind(format!(
        "p087-restart-continuation-{}",
        uuid::Uuid::new_v4()
    ))
    .bind(now.clone())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"INSERT OR REPLACE INTO artifact_noise_summary
           (run_id, artifact_count, superseded_count, duplicate_candidate_count,
            archive_eligible_count, updated_at_ms)
           VALUES (?1, 0, 0, 0, 0, 1)"#,
    )
    .bind(run_id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"UPDATE runtime_health_summary
           SET active_sessions = 0,
               open_hot_read_circuits = 0,
               side_effect_unresolved_count = 0,
               continuation_active_count = 0,
               runtime_families_json = '[]',
               updated_at_ms = 1
           WHERE id = 1"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();
    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.work_items_requeued, 1,
        "startup catchup AdvanceRun should be queued before the P087 runtime projection rebuild"
    );

    let artifact_noise = sqlx::query(
        r#"SELECT artifact_count, superseded_count, duplicate_candidate_count,
                  archive_eligible_count, updated_at_ms
           FROM artifact_noise_summary
           WHERE run_id = ?1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(artifact_noise.get::<i64, _>("artifact_count"), 2);
    assert_eq!(artifact_noise.get::<i64, _>("superseded_count"), 1);
    assert_eq!(artifact_noise.get::<i64, _>("duplicate_candidate_count"), 1);
    assert_eq!(artifact_noise.get::<i64, _>("archive_eligible_count"), 2);
    assert!(
        artifact_noise.get::<i64, _>("updated_at_ms") > 1,
        "startup rebuild must refresh stale artifact noise projection"
    );

    let runtime_health = sqlx::query(
        r#"SELECT side_effect_unresolved_count, continuation_active_count, updated_at_ms
           FROM runtime_health_summary
           WHERE id = 1"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        runtime_health.get::<i64, _>("side_effect_unresolved_count"),
        1
    );
    assert_eq!(
        runtime_health.get::<i64, _>("continuation_active_count"),
        1,
        "startup rebuild must refresh active continuation count from canonical P086 rows"
    );
    assert!(
        runtime_health.get::<i64, _>("updated_at_ms") > 1,
        "startup rebuild must refresh stale runtime health projection"
    );
}

/// A run with no stuck stages must not be counted as repaired.
#[tokio::test]
async fn test_startup_repair_skips_clean_runs() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    // Stage is already Completed — nothing to repair.
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 1,
        "active run with completed stage needs catchup AdvanceRun"
    );
    assert_eq!(
        summary.work_items_requeued, 1,
        "one AdvanceRun must be re-enqueued for startup catchup"
    );

    let unchanged_stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
    assert_eq!(
        unchanged_stage.status,
        StageStatus::Completed,
        "clean stage must not be modified by startup repair"
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_requeues_abandoned_steward_analysis() {
    let pool = test_pool().await;
    let now = Utc::now();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "abandoned-steward-analysis".into(),
            kind: db::work_item::WorkItemKind::StewardAnalysis,
            payload_json: serde_json::json!({
                "reason": "config_change",
                "completed_run_id": RunId::new().to_string()
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: None,
            stage_id: None,
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 0);
    assert_eq!(summary.work_items_requeued, 1);

    let row: (String, i64, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, attempt_count, started_at, last_error FROM work_items WHERE id = ?1",
    )
    .bind("abandoned-steward-analysis")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "pending");
    assert_eq!(row.1, 2);
    assert_eq!(row.2, None);
    assert_eq!(
        row.3.as_deref(),
        Some("startup_repair_abandoned_steward_analysis")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_respects_conflict_cursor_resume_policy() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-startup".into()),
            conflict_fingerprint: Some("sha256:startup-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 0,
        "workflow conflict cursor must keep restart repair at the conflict boundary"
    );
    assert_eq!(
        summary.work_items_requeued, 0,
        "startup repair must not enqueue AdvanceRun while conflict resolution is awaited"
    );
    assert!(
        work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .is_empty(),
        "no catchup work item should be created for a cursor-blocked run"
    );
    let stored = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("cursor remains readable after startup repair");
    assert_eq!(stored.resume_policy, "await_conflict_resolution");
    assert_eq!(stored.conflict_id.as_deref(), Some("conflict-startup"));
}

#[tokio::test]
async fn proposal_017_startup_repair_cancels_stale_advance_for_conflict_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-startup".into()),
            conflict_fingerprint: Some("sha256:startup-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "stale-advance-cursor".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: None,
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.work_items_requeued, 0);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Cancelled);
    assert_eq!(
        items[0].last_error.as_deref(),
        Some("startup_repair_transition_cursor_parked")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_respects_terminal_failure_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "review".into(),
            cursor_status: "terminal_unverifiable".into(),
            resume_policy: "terminal_failure".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("conflict-terminal".into()),
            conflict_fingerprint: Some("sha256:terminal-conflict".into()),
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: Some("workflow_conflict_unverifiable".into()),
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 0,
        "terminal failure cursor must stay parked at the workflow boundary"
    );
    assert_eq!(
        summary.work_items_requeued, 0,
        "startup repair must not enqueue AdvanceRun after terminal-unverifiable settlement"
    );
    assert!(
        work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .is_empty(),
        "terminal cursor must not create catchup work"
    );
    let stored = workflow_conflicts::get_transition_cursor(&pool, run_id)
        .await
        .unwrap()
        .expect("terminal cursor remains readable after startup repair");
    assert_eq!(stored.resume_policy, "terminal_failure");
    assert_eq!(stored.cursor_status, "terminal_unverifiable");
    assert_eq!(stored.conflict_id.as_deref(), Some("conflict-terminal"));
    assert_eq!(
        stored.terminal_failure_reason.as_deref(),
        Some("workflow_conflict_unverifiable")
    );
}

#[tokio::test]
async fn proposal_017_startup_repair_resumes_selected_transition_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: run_id.to_string(),
            current_state_id: "review".into(),
            cursor_status: "graph_transition_selected".into(),
            resume_policy: "continue_from_selected_transition".into(),
            selected_transition_id: Some("review__to__refine__0".into()),
            selected_next_state_id: Some("refine".into()),
            conflict_id: None,
            conflict_fingerprint: None,
            candidate_transition_hash: Some("sha256:candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_inspected, 1);
    assert_eq!(
        summary.runs_repaired, 1,
        "selected-transition cursor should still allow startup catchup"
    );
    assert_eq!(summary.work_items_requeued, 1);
    let work = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(work[0].stage_id, None);
}

#[tokio::test]
async fn proposal_017_startup_repair_requeues_abandoned_advance_without_blocking_cursor() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("review".into());
    runs::insert(&pool, &run).await.unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Completed))
        .await
        .unwrap();
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "abandoned-advance".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "reason": "startup_catchup"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: None,
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );
    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_repaired, 1);
    assert_eq!(summary.work_items_requeued, 1);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Pending);
    assert_eq!(items[0].attempt_count, 2);
    assert_eq!(
        items[0].last_error.as_deref(),
        Some("startup_repair_abandoned_advance_run")
    );
}

#[tokio::test]
async fn test_startup_repair_recommendation_includes_execution_session_provenance() {
    use sqlx::Row;

    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .unwrap();

    let mut execution = make_agent_execution(stage_id, AgentStatus::Running);
    execution.session_reuse_disposition = Some("fresh_after_reset".into());
    execution.session_reset_reason = Some("operator_reset".into());
    execution.rehydrated_from_checkpoint_artifact_id = Some("checkpoint-artifact-1".into());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);

    let summary = recovery.run_startup_repair().await.unwrap();

    assert_eq!(summary.runs_repaired, 1);

    let row = sqlx::query(
        r#"SELECT reason
           FROM recovery_recommendations
           WHERE run_id = ?1 AND stage_id = ?2
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .bind("stage_test")
    .fetch_one(&pool)
    .await
    .unwrap();

    let reason: String = row.get("reason");
    assert!(reason.contains("reuse_disposition=fresh_after_reset"));
    assert!(reason.contains("reset_reason=operator_reset"));
    assert!(reason.contains("checkpoint_artifact_id=checkpoint-artifact-1"));
}

#[tokio::test]
async fn startup_repair_restores_cancelled_run_terminal_invariant() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let settled_at = Utc::now() - chrono::Duration::hours(1);

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("flaky_stage".into());
    run.cancellation_requested_at = Some(settled_at - chrono::Duration::minutes(1));
    run.cancellation_settled_at = Some(settled_at);
    runs::insert(&pool, &run).await.unwrap();

    let mut retry_stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    retry_stage.stage_id = "flaky_stage".into();
    retry_stage.attempt_number = 2;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();
    approvals::insert(
        &pool,
        &make_approval(run_id, "flaky_stage", ApprovalDecision::Requested),
    )
    .await
    .unwrap();

    let work_queue = WorkQueue::new(pool.clone());
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::AdvanceRun,
            Some(run_id),
            Some("flaky_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "flaky_stage",
                "target_stage_execution_id": stage_execution_id.to_string(),
                "retry_authority_id": format!("p091-retry-authority:{stage_execution_id}"),
                "enqueue_reason": "retry_stage"
            }),
        )
        .await
        .unwrap();
    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: format!("p091-retry-authority:{stage_execution_id}"),
            run_id,
            stage_id: "flaky_stage".into(),
            target_stage_execution_id: stage_execution_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: Some("retry-journal".into()),
            source_retry_work_item_id: Some(stage_execution_id.to_string()),
            source_invoke_work_item_id: None,
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            terminal_reason: None,
        },
    )
    .await
    .unwrap();
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();
    let stale_projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("stale projection");
    assert_eq!(stale_projection.run_state_json["status"], "blocked");

    let events = event_bus::new_bus(64);
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);
    recovery.run_startup_repair().await.unwrap();

    let repaired_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(repaired_run.status, RunStatus::Cancelled);
    let repaired_stage = stages::find_by_id(&pool, stage_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired_stage.status, StageStatus::Skipped);
    assert_eq!(
        repaired_stage.settlement_kind,
        Some(StageSettlementKind::Skipped)
    );
    let active_authority =
        retry_stage_execution_authorities::find_active_by_run_stage(&pool, run_id, "flaky_stage")
            .await
            .unwrap();
    assert!(active_authority.is_none());
    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("repaired projection");
    assert_eq!(projection.run_state_json["status"], "cancelled");
    let approvals_after = approvals::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(approvals_after.len(), 1);
    assert_eq!(approvals_after[0].decision, ApprovalDecision::Expired);
    assert_eq!(
        approvals_after[0].comment.as_deref(),
        Some("startup_repair_cancelled_run_terminal_invariant")
    );
    let inbox = projections::list_pending_inbox_projection(&pool)
        .await
        .unwrap();
    assert!(inbox.is_empty());
    let run_projection = projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .expect("run projection");
    assert_eq!(run_projection.pending_approvals, 0);
}
