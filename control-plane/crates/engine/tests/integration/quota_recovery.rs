async fn assert_terminal_quota_preclaim_replay(valid_outputs: bool, same_owner: bool) {
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = run.workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    queue.enqueue(WorkItemKind::InvokeAgent, Some(run_id), Some("implementation".into()),
        serde_json::json!({
            "run_id": run_id.to_string(), "stage_execution_id": stage_id.to_string(),
            "stage_id": "implementation", "agent_id": "proposal_writer", "provider": "claude",
            "model": "sonnet", "prompt": "write proposal", "task_name": "proposal",
            "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal_writer",
            "declared_outputs": [], "requested_mcp_server_ids": [], "worktree_write_enabled": false
        })).await.unwrap();
    sqlx::query("UPDATE work_items SET scheduled_at = ?1 WHERE run_id = ?2")
        .bind((Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let claimed = engine::executor::claim_next_invoke_agent_with_start(&pool)
        .await
        .unwrap()
        .unwrap();
    let failed_at = Utc::now() - chrono::Duration::minutes(31);
    let retry_after = failed_at + chrono::Duration::minutes(30);
    agent_executions::update_completed(
        &pool,
        claimed.agent_execution_id,
        AgentStatus::Failed,
        failed_at,
    )
    .await
    .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_id,
        claimed.agent_execution_id,
        Some(retry_after),
    )
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(claimed.agent_execution_id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    facts.failure_message_redacted = Some("Provider session limit reached".into());
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    facts.quota_ledger_id = Some(ledger.id.clone());
    if valid_outputs {
        facts.output_settlement = AgentOutputSettlement::ValidOutputsFromFailedExecution;
        facts.valid_required_outputs = true;
    }
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    // A persistence retry retains the original preclaim after terminal settlement.
    assert!(
        work_items::requeue_attempt_after_transient_persistence_contention(
            &pool,
            &claimed.work_item_id,
            failed_at,
            "database is locked",
            Some(claimed.agent_execution_id)
        )
        .await
        .unwrap()
    );
    if !same_owner {
        sqlx::query("UPDATE artifact_source_generation_claims SET source_work_item_id = 'foreign-item' WHERE agent_execution_id = ?1")
            .bind(claimed.agent_execution_id.to_string()).execute(&pool).await.unwrap();
    }
    let generations_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_generations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    // No external provider can run; the regression is in executor session bookkeeping.
    let executor = engine::executor::BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    let result = executor.process_next_item().await;
    let expected_status = if valid_outputs && same_owner {
        assert!(
            result.is_ok(),
            "verified terminal outputs must settle without provider replay: {result:?}"
        );
        WorkItemStatus::Completed
    } else {
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("do not prove the same run owner with valid required outputs"),
            "strict completion must reject unproven output: {result:?}"
        );
        WorkItemStatus::Failed
    };
    assert_eq!(
        work_items::find_by_id(&pool, &claimed.work_item_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        expected_status
    );
    let generations_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_generations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        generations_after, generations_before,
        "terminal replay must not create a provider session generation"
    );
    let after =
        agent_execution_runtime_facts::find_by_execution_id(&pool, claimed.agent_execution_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        after.failure_kind,
        Some(AgentFailureKind::ProviderQuota),
        "terminal quota evidence was erased: {result:?}"
    );
    assert_eq!(after.retry_after, Some(retry_after));
    assert_eq!(
        after.failure_message_redacted,
        facts.failure_message_redacted
    );
    assert_eq!(after.operator_action_hint, facts.operator_action_hint);
    assert_eq!(after.quota_ledger_id, Some(ledger.id));
    assert_eq!(
        agent_executions::find_by_stage(&pool, stage_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_preserves_failure_evidence() {
    assert_terminal_quota_preclaim_replay(false, true).await;
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_settles_verified_failed_outputs() {
    assert_terminal_quota_preclaim_replay(true, true).await;
}

#[tokio::test]
async fn quota_ledger_terminal_preclaim_replay_rejects_foreign_output_claim() {
    assert_terminal_quota_preclaim_replay(true, false).await;
}

#[tokio::test]
async fn quota_ledger_missing_facts_requires_explicit_retry_after_verified_reset() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    stages::insert(&pool, &stage).await.unwrap();
    let mut agent = make_agent_execution(stage_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = stage.completed_at;
    agent_executions::insert(&pool, &agent).await.unwrap();
    // The operator has verified the original receipt deadline is in the past.
    let reset = Utc::now() - chrono::Duration::minutes(1);
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_id,
        agent.id,
        Some(reset),
    )
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.quota_ledger_id = Some(ledger.id.clone());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let handler = make_command_handler(pool.clone());
    assert_eq!(
        handler
            .auto_resume_elapsed_quota_ledgers(Utc::now())
            .await
            .unwrap(),
        0,
        "NULL facts must not be treated as proof of quota failure for automatic retry"
    );
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "proposal_refined".into(),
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
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(stages_after.len(), 2);
    let target = stages_after
        .iter()
        .find(|stage| stage.attempt_number == 2)
        .unwrap();
    assert_eq!(target.status, StageStatus::Pending);
    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "proposal_refined",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.target_stage_execution_id, target.id);
    let after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.failure_kind, None,
        "normal retry must not fabricate historical facts"
    );
    assert_eq!(after.retry_after, None);
    assert_eq!(after.quota_ledger_id, Some(ledger.id.clone()));
    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "reset_elapsed");
    assert!(!ledger_after.normal_budget_consumed);
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_schedules_stage_retry_once() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 1;
    stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 1);

    let old_after = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_after.status, StageStatus::Skipped);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let retry_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "implementation" && s.attempt_number == 2)
        .expect("elapsed quota ledger should create retry attempt");
    assert_eq!(retry_stage.status, StageStatus::Pending);
    assert_eq!(
        retry_stage.retry_reason.as_deref(),
        Some("quota_ledger_reset_elapsed_auto_retry")
    );

    let authority = retry_stage_execution_authorities::find_active_by_run_stage(
        &pool,
        run_id,
        "implementation",
    )
    .await
    .unwrap()
    .expect("auto retry should create an active retry authority");
    assert_eq!(authority.target_stage_execution_id, retry_stage.id);

    let pending = work_items::list_by_status(&pool, WorkItemStatus::Pending)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, WorkItemKind::AdvanceRun);
    assert!(pending[0]
        .payload_json
        .contains("quota_ledger_reset_elapsed_auto_retry"));

    let mut tx = pool.begin().await.unwrap();
    let consumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(consumed.normal_budget_consumed);
    assert_eq!(consumed.state, "reset_elapsed_retry_scheduled");
    assert!(consumed.early_retry_journal_id.is_some());

    let scheduled_again = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled_again, 0);

    let retry_stage_count = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "implementation" && s.attempt_number > 1)
        .count();
    assert_eq!(retry_stage_count, 1, "auto retry must be idempotent");
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_does_not_roll_clock_reset_into_next_day() {
    let pool = test_pool().await;
    let failed_at = chrono::DateTime::parse_from_rfc3339("2026-08-31T22:41:36Z")
        .unwrap()
        .with_timezone(&Utc);
    let retry_after = chrono::DateTime::parse_from_rfc3339("2026-09-01T02:40:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let poll_after_reset = chrono::DateTime::parse_from_rfc3339("2026-09-01T02:40:14Z")
        .unwrap()
        .with_timezone(&Utc);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.completed_at = Some(failed_at);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(failed_at);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "completed_at": "2026-08-31T22:41:36Z",
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 5:40am (Asia/Nicosia)"
            })
            .to_string(),
            created_at: failed_at,
            updated_at: failed_at,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(poll_after_reset)
        .await
        .unwrap();
    assert_eq!(scheduled, 1, "elapsed quota reset must schedule a retry");

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "reset_elapsed_retry_scheduled");
    assert!(ledger_after.normal_budget_consumed);
    assert_eq!(ledger_after.retry_after, Some(retry_after));
}

#[tokio::test]
async fn quota_ledger_auto_resume_reconciles_historical_daily_reset_before_retrying() {
    let pool = test_pool().await;
    let failed_at = chrono::DateTime::parse_from_rfc3339("2026-08-15T17:36:32Z")
        .unwrap()
        .with_timezone(&Utc);
    let original_retry_after = chrono::DateTime::parse_from_rfc3339("2026-08-15T21:40:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let incorrectly_deferred_retry_after =
        chrono::DateTime::parse_from_rfc3339("2026-09-01T21:40:00Z")
            .unwrap()
            .with_timezone(&Utc);
    let recovery_now = chrono::DateTime::parse_from_rfc3339("2026-09-01T09:17:56Z")
        .unwrap()
        .with_timezone(&Utc);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(failed_at);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = Some(failed_at);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, failed_at);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(original_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(original_retry_after),
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    agent_retry_budget_ledger::defer_reset_elapsed_retry_tx(
        &mut tx,
        &ledger.id,
        incorrectly_deferred_retry_after,
        failed_at,
    )
    .await
    .unwrap();
    agent_execution_runtime_facts::update_provider_quota_retry_after_tx(
        &mut tx,
        agent.id,
        incorrectly_deferred_retry_after,
        failed_at,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 12:40am (Asia/Nicosia)"
            })
            .to_string(),
            created_at: failed_at,
            updated_at: failed_at,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(recovery_now)
        .await
        .unwrap();
    assert_eq!(
        scheduled, 1,
        "historical quota reset should schedule one retry"
    );

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.retry_after, Some(original_retry_after));
    assert_eq!(ledger_after.state, "reset_elapsed_retry_scheduled");
    assert!(ledger_after.normal_budget_consumed);

    let facts_after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(facts_after.retry_after, Some(original_retry_after));
}

#[tokio::test]
async fn quota_ledger_auto_resume_defers_fallback_before_explicit_claude_reset() {
    let pool = test_pool().await;
    let retry_now = Utc::now();
    let fallback_retry_after = retry_now - chrono::Duration::minutes(1);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "proposal_refined".into();
    stage.completed_at = Some(fallback_retry_after);
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "proposal_writer".into();
    agent.completed_at = Some(fallback_retry_after);
    agent_executions::insert(&pool, &agent).await.unwrap();

    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, fallback_retry_after);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(fallback_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_exec_id,
        agent.id,
        Some(fallback_retry_after),
    )
    .await
    .unwrap();
    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id: agent.id,
            provider: "claude_acp".into(),
            transport_family: "acp_stdio".into(),
            status: "failed".into(),
            failure_phase: Some("provider_quota".into()),
            event_count: 1,
            last_event_kind: Some("provider_failure".into()),
            last_event_at_ms: Some(1),
            receipt_json: serde_json::json!({
                "provider_error_message_redacted":
                    "You've hit your session limit; resets 11:59pm (Asia/Nicosia)"
            })
            .to_string(),
            created_at: fallback_retry_after,
            updated_at: fallback_retry_after,
        },
    )
    .await
    .unwrap();

    let scheduled = make_command_handler(pool.clone())
        .auto_resume_elapsed_quota_ledgers(retry_now)
        .await
        .unwrap();
    assert_eq!(scheduled, 0, "must not retry before the provider reset");

    let mut tx = pool.begin().await.unwrap();
    let ledger_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ledger_after.state, "waiting_for_reset");
    assert!(!ledger_after.normal_budget_consumed);
    assert!(ledger_after.retry_after.expect("explicit reset time") > retry_now);

    let facts_after = agent_execution_runtime_facts::find_by_execution_id(&pool, agent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(facts_after.retry_after, ledger_after.retry_after);
    assert!(stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .iter()
        .all(|stage| stage.attempt_number == 1));
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_selects_current_stage_despite_newer_historical_ledger() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let earlier_stage_exec_id = StageExecutionId::new();
    let latest_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("proposal_refined".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut earlier_stage = make_stage(earlier_stage_exec_id, run_id, StageStatus::Failed);
    earlier_stage.stage_id = "proposal_reviewed".into();
    earlier_stage.started_at = Utc::now() - chrono::Duration::minutes(3);
    earlier_stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    stages::insert(&pool, &earlier_stage).await.unwrap();
    let mut earlier_agent = make_agent_execution(earlier_stage_exec_id, AgentStatus::Failed);
    earlier_agent.agent_id = "proposal_reviewer".into();
    earlier_agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(2));
    agent_executions::insert(&pool, &earlier_agent)
        .await
        .unwrap();

    let mut latest_stage = make_stage(latest_stage_exec_id, run_id, StageStatus::Failed);
    latest_stage.stage_id = "proposal_refined".into();
    latest_stage.started_at = Utc::now() - chrono::Duration::minutes(15);
    latest_stage.completed_at = Some(Utc::now() - chrono::Duration::minutes(10));
    stages::insert(&pool, &latest_stage).await.unwrap();
    let mut latest_agent = make_agent_execution(latest_stage_exec_id, AgentStatus::Failed);
    latest_agent.agent_id = "proposal_writer".into();
    latest_agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(10));
    agent_executions::insert(&pool, &latest_agent)
        .await
        .unwrap();

    let earlier_retry_after = Utc::now() - chrono::Duration::minutes(2);
    let mut earlier_facts = AgentExecutionRuntimeFacts::defaults_for(earlier_agent.id, Utc::now());
    earlier_facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    earlier_facts.retry_after = Some(earlier_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &earlier_facts)
        .await
        .unwrap();
    let earlier_ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        earlier_stage_exec_id,
        earlier_agent.id,
        Some(earlier_retry_after),
    )
    .await
    .unwrap();

    let latest_retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut latest_facts = AgentExecutionRuntimeFacts::defaults_for(latest_agent.id, Utc::now());
    latest_facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    latest_facts.retry_after = Some(latest_retry_after);
    agent_execution_runtime_facts::upsert(&pool, &latest_facts)
        .await
        .unwrap();
    let latest_ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        latest_stage_exec_id,
        latest_agent.id,
        Some(latest_retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    assert_eq!(
        handler
            .auto_resume_elapsed_quota_ledgers(Utc::now())
            .await
            .unwrap(),
        1
    );

    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    assert!(stages_after
        .iter()
        .any(|stage| { stage.stage_id == "proposal_refined" && stage.attempt_number == 2 }));
    assert!(!stages_after
        .iter()
        .any(|stage| { stage.stage_id == "proposal_reviewed" && stage.attempt_number == 2 }));

    let mut tx = pool.begin().await.unwrap();
    let earlier_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &earlier_ledger.id)
        .await
        .unwrap();
    let latest_after = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &latest_ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!earlier_after.normal_budget_consumed);
    assert!(latest_after.normal_budget_consumed);
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_skips_when_run_has_active_work() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "active-work-for-run".into(),
            kind: WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "implementation"
            })
            .to_string(),
            status: WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some("implementation".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 0);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        all_stages
            .iter()
            .filter(|s| s.stage_id == "implementation")
            .count(),
        1
    );

    let mut tx = pool.begin().await.unwrap();
    let unconsumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!unconsumed.normal_budget_consumed);
    assert_eq!(unconsumed.state, "reset_elapsed");
}

#[tokio::test]
async fn quota_ledger_elapsed_auto_resume_skips_settled_cancelled_run() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("implementation".into());
    run.cancellation_requested_at = Some(Utc::now() - chrono::Duration::minutes(10));
    run.cancellation_settled_at = Some(Utc::now() - chrono::Duration::minutes(9));
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    stage.stage_id = "implementation".into();
    stage.attempt_number = 1;
    stages::insert(&pool, &stage).await.unwrap();

    let mut agent = make_agent_execution(old_stage_exec_id, AgentStatus::Failed);
    agent.agent_id = "code_writer".into();
    agent.completed_at = Some(Utc::now() - chrono::Duration::minutes(5));
    agent_executions::insert(&pool, &agent).await.unwrap();

    let retry_after = Utc::now() - chrono::Duration::minutes(1);
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent.id, Utc::now());
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.retry_after = Some(retry_after);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        old_stage_exec_id,
        agent.id,
        Some(retry_after),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    let scheduled = handler
        .auto_resume_elapsed_quota_ledgers(Utc::now())
        .await
        .unwrap();
    assert_eq!(scheduled, 0);

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        all_stages
            .iter()
            .filter(|s| s.stage_id == "implementation")
            .count(),
        1,
        "auto-resume must not create a retry stage for a settled cancelled run"
    );

    let mut tx = pool.begin().await.unwrap();
    let unconsumed = agent_retry_budget_ledger::find_by_id_tx(&mut tx, &ledger.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!unconsumed.normal_budget_consumed);
    assert_eq!(unconsumed.state, "reset_elapsed");
}
